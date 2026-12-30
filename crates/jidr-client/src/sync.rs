//! A folder on this machine mirrored into a remote sync (D53, #27).
//!
//! A remote host can't read a folder here, so [`RemoteSync::start`] asks it
//! for a sync of a staging folder (`file.sync.start` without `local`) and
//! keeps that folder equal to the local one: every file goes up with
//! `transfer.put` (content the server already holds is linked there, not
//! sent), and a [`FolderWatcher`] with the shared [`Debouncer`] puts each
//! written file and `transfer.delete`s each path deleted or renamed away.
//! The server's own sync engine pushes the staging folder to the device.
//! Skipped names and the file limit are the ones a local sync uses
//! ([`jidr_core::sync`]).
//!
//! Nothing runs in the background: [`RemoteSync::run`] does the first copy,
//! then watches, until the sync ends. Dropping the `RemoteSync` (or the
//! `run` future) stops the watcher; [`RemoteSync::stop`] also ends the sync
//! on the server, which otherwise ends when the connection closes
//! (`client_gone`). After the connection is re-established the sync starts
//! again with `replace: <old id>`, which keeps the old staging folder's
//! files: the folder is mirrored again (content the server holds isn't
//! sent) and every path sent before that is gone here now is deleted there.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, Instant, SystemTime};

use futures::StreamExt as _;
use jidr_core::rpc::Event;
use jidr_core::sync::{DEFAULT_MAX_FILES, Debouncer, Ignore, device_folder, list_files};
use jidr_core::watch::FolderWatcher;
use jidr_core::{ErrorCode, JidrError, JidrResult, ResultExt, display_path};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, watch};
use uuid::Uuid;

use crate::{Client, is_lost};

/// Puts at once: the daemon keeps at most 4 uploads open per connection.
const PUTS_AT_ONCE: usize = 4;

/// What a remote sync copies, besides the folder and the device.
#[derive(Debug, Clone, Default)]
pub struct SyncOptions {
    /// The device folder; default `/sdcard/Download/<the local folder's name>`.
    pub remote: Option<String>,
    /// More file or folder names to skip at any depth (exact names).
    pub ignore: Vec<String>,
    /// Sync `.git`, `node_modules` and `.DS_Store` too.
    pub no_default_ignore: bool,
    /// Refuse a folder with more files than this, after skips (default 10000).
    pub max_files: Option<u64>,
}

/// What a [`RemoteSync`] reports while it runs ([`RemoteSync::events`]).
/// `bytes` count the files' sizes; `sent` the bytes that actually went over
/// the connection (content the server held is linked, not sent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncEvent {
    /// The server started the sync again after a reconnect (`replace`).
    Restarted {
        id: Uuid,
        replaced: Uuid,
        staging: String,
    },
    /// A full copy begins: at the start, and again after a reconnect.
    Copying { files: u64, bytes: u64 },
    /// One more file of the full copy is on the server (counts so far).
    Copied {
        files: u64,
        bytes: u64,
        sent: u64,
        total_files: u64,
        total_bytes: u64,
    },
    /// The full copy is on the server.
    Mirrored { files: u64, bytes: u64, sent: u64 },
    /// A batch of changes is on the server.
    Batch {
        put: u64,
        deleted: u64,
        bytes: u64,
        sent: u64,
    },
    /// A path couldn't be sent or deleted; the sync goes on.
    Failed { path: String, message: String },
    /// The connection broke: the sync starts again once it is back.
    Reconnecting,
    /// The device has a batch (the server's `file.sync.synced`).
    Pushed { pushed: u64, removed: u64 },
    /// Pushing to the device failed (the server's `file.sync.error`); the
    /// server keeps watching.
    DeviceError { message: String },
    /// The sync ended; [`RemoteSync::run`] returns the same.
    Stopped(Stopped),
}

/// Why a remote sync ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopped {
    /// The sync's id when it ended.
    pub id: Uuid,
    /// `file.sync.stopped`'s reason (`requested`, `device_stopped`,
    /// `device_deleted`, `folder_gone`, `watch_failed`), `folder_gone` when
    /// the local folder went (or can't be read), `watch_failed` when the
    /// local watcher did, `too_many_files` when the folder grew past the file
    /// limit while the connection was down, and `unknown` when the sync went
    /// while its events were missed or the server's answer to the restart
    /// was unusable.
    pub reason: String,
}

/// A file as it was when it was sent: a change to either sends it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    /// The stamp of a regular file (not a link); `None` for anything else.
    fn of(path: &Path) -> Option<Self> {
        let m = std::fs::symlink_metadata(path).ok()?;
        m.is_file().then(|| Self {
            len: m.len(),
            modified: m.modified().ok(),
        })
    }
}

/// What the staging folder holds, as this client sent it: relative path →
/// the local file's stamp then.
type Sent = BTreeMap<PathBuf, Stamp>;

/// A local folder mirrored into a remote sync's staging folder. See the
/// module docs.
pub struct RemoteSync<'a> {
    client: &'a Client,
    /// The canonical local folder (watcher paths are canonical).
    root: PathBuf,
    /// `file.sync.start`'s params, without `replace`.
    params: Value,
    ignore: Ignore,
    max_files: u64,
    id: Uuid,
    staging: String,
    remote: String,
    info: Value,
    sent: Sent,
    /// The full copy that `run` does next: every file, after deleting what
    /// was sent and is gone here now.
    copy: Option<Plan>,
    pending: Debouncer,
    events: broadcast::Receiver<Event>,
    reconnects: watch::Receiver<u64>,
    changes: mpsc::UnboundedReceiver<notify::Result<notify::Event>>,
    watcher: FolderWatcher,
    progress: Option<mpsc::UnboundedSender<SyncEvent>>,
    ended: Option<Stopped>,
    /// A job was running when `run` was cancelled: check the whole folder.
    busy: bool,
    /// A restart was cut off by a cancelled `run`: do it again.
    restarting: bool,
}

impl std::fmt::Debug for RemoteSync<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteSync")
            .field("id", &self.id)
            .field("local", &self.root)
            .field("staging", &self.staging)
            .field("remote", &self.remote)
            .finish_non_exhaustive()
    }
}

impl<'a> RemoteSync<'a> {
    /// Starts syncing the local folder `local` to `device` on the remote host
    /// `client` is connected to. The folder is listed before the sync starts,
    /// so a folder over the file limit is `usage` before anything starts on
    /// the server, and after the watcher, so a file made in between isn't
    /// missed.
    /// Nothing is copied until [`run`](Self::run). A local connection is
    /// `usage` (it syncs the folder itself, with `file.sync.start {local}`);
    /// a server without `transfer.put` is `daemon_stale`.
    pub async fn start(
        client: &'a Client,
        device: &str,
        local: &Path,
        opts: SyncOptions,
    ) -> JidrResult<Self> {
        if !client.is_remote() {
            return Err(JidrError::usage(
                "a remote sync needs a remote host; a local daemon syncs the folder itself (file.sync.start with local)",
            ));
        }
        let root = std::fs::canonicalize(local)
            .map_err(|e| JidrError::usage(format!("can't open {}: {e}", local.display())))?;
        if !root.is_dir() {
            return Err(JidrError::usage(format!(
                "{} is not a folder",
                local.display()
            )));
        }
        let remote = device_folder(opts.remote.as_deref(), &root)?;
        let ignore = Ignore::new(!opts.no_default_ignore, &opts.ignore);
        let max_files = opts.max_files.unwrap_or(DEFAULT_MAX_FILES);
        client.require_command("transfer.put").await?;

        // Subscribed and watching before the folder is listed and the sync
        // starts: nothing is missed. A file the watcher reports that the
        // first copy sends too is sent once (`sent` holds its stamp).
        let events = client.subscribe(&["file.sync."]).await?;
        let mut reconnects = client.subscribe_reconnects();
        reconnects.borrow_and_update();
        let (tx, changes) = mpsc::unbounded_channel();
        // Ignored folders get no watch (#181).
        let watcher = FolderWatcher::start(&root, ignore.clone(), move |ev| {
            let _ = tx.send(ev);
        })?;
        let files = listing(&root, &ignore, max_files).await?;

        let params = json!({
            "device": device,
            "remote": remote,
            "ignore": opts.ignore,
            "no_default_ignore": opts.no_default_ignore,
            "max_files": max_files,
        });
        let info = client.call("file.sync.start", params.clone()).await?;
        let (id, staging) = match started(&info) {
            Ok(s) => s,
            Err(e) => {
                stop_started(client, &info).await;
                return Err(e);
            }
        };
        Ok(Self {
            client,
            root,
            params,
            ignore,
            max_files,
            id,
            staging,
            remote,
            info,
            sent: Sent::new(),
            copy: Some(Plan {
                deletes: Vec::new(),
                puts: files,
            }),
            pending: Debouncer::default(),
            events,
            reconnects,
            changes,
            watcher,
            progress: None,
            ended: None,
            busy: false,
            restarting: false,
        })
    }

    /// The sync's id (it changes when the sync starts again after a reconnect).
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// The staging folder on the server.
    pub fn staging(&self) -> &str {
        &self.staging
    }

    /// The device folder.
    pub fn remote(&self) -> &str {
        &self.remote
    }

    /// The local folder (canonical).
    pub fn local(&self) -> &Path {
        &self.root
    }

    /// The sync as the server last answered `file.sync.start`.
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// A receiver of what the sync does from now on (a new one replaces the
    /// last). Events are only produced while [`run`](Self::run) runs.
    pub fn events(&mut self) -> mpsc::UnboundedReceiver<SyncEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.progress = Some(tx);
        rx
    }

    /// Copies the folder, then keeps the staging folder equal to it, until
    /// the sync ends: on the server (`file.sync.stopped`, also when someone
    /// runs `file.sync.stop`), or here when the local folder or its watcher
    /// goes (the sync is then stopped on the server). A broken connection is
    /// waited for and the sync started again; when it can't come back (see
    /// [`Client::wait_connected`]), or the server refuses the new sync, this
    /// is that error. Cancelling this future and calling it again goes on
    /// where it was.
    pub async fn run(&mut self) -> JidrResult<Stopped> {
        if let Some(done) = &self.ended {
            return Ok(done.clone());
        }
        if self.restarting {
            self.restart().await?;
        }
        if std::mem::take(&mut self.busy) {
            self.pending.add(PathBuf::new(), Instant::now());
        }
        let mut job: Option<Job<'a>> = None;
        loop {
            if job.is_none()
                && let Some(copy) = self.copy.take()
            {
                job = Some(self.job(Kind::Copy, copy.deletes, copy.puts));
            }
            let due = self
                .pending
                .deadline()
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
            let idle = job.is_none();
            let step = tokio::select! {
                done = finish(&mut job) => Step::Done(done),
                ev = self.events.recv() => Step::Server(ev),
                ch = self.changes.recv() => Step::Change(ch),
                r = self.reconnects.changed() => Step::Reconnected(r.is_ok()),
                () = tokio::time::sleep_until(tokio::time::Instant::from_std(due)), if idle => Step::Due,
            };
            match step {
                Step::Done(done) => {
                    job = None;
                    self.busy = false;
                    if let Some(e) = self.absorb(done) {
                        if !is_lost(&e) {
                            return Err(e);
                        }
                        self.restart().await?;
                    }
                }
                Step::Server(ev) => match self.server_event(ev).await {
                    Some(Next::End(reason)) => return Ok(self.end(reason)),
                    Some(Next::Restart) => {
                        job = None;
                        self.restart().await?;
                    }
                    None => {}
                },
                Step::Change(Some(Ok(ev))) => {
                    // New folders are watched before their files are looked for.
                    if let Err(e) = self.watcher.follow(&ev) {
                        self.send(SyncEvent::Failed {
                            path: self.root.display().to_string(),
                            message: e.message,
                        });
                    }
                    self.note(&ev);
                }
                Step::Change(Some(Err(e))) => self.send(SyncEvent::Failed {
                    path: self.root.display().to_string(),
                    message: format!("watching {}: {e}", display_path(&self.root)),
                }),
                Step::Change(None) => return Ok(self.stop_here("watch_failed").await),
                Step::Reconnected(true) => {
                    job = None;
                    self.restart().await?;
                }
                // Only when the client is gone: nothing more can come.
                Step::Reconnected(false) => return Ok(self.end("unknown".into())),
                Step::Due => {
                    let Some(changed) = self.pending.take(Instant::now()) else {
                        continue;
                    };
                    if !self.root.is_dir() {
                        return Ok(self.stop_here("folder_gone").await);
                    }
                    let planned = off_runtime({
                        let (root, ignore, sent) =
                            (self.root.clone(), self.ignore.clone(), self.sent.clone());
                        let max_files = self.max_files;
                        move || plan_batch(&root, &changed, &ignore, max_files, &sent)
                    })
                    .await;
                    match planned {
                        Ok(plan) if plan.is_empty() => {}
                        Ok(plan) => job = Some(self.job(Kind::Batch, plan.deletes, plan.puts)),
                        Err(e) => self.send(SyncEvent::Failed {
                            path: self.root.display().to_string(),
                            message: e.message,
                        }),
                    }
                }
            }
        }
    }

    /// Ends the sync on the server (`file.sync.stop`, which deletes the
    /// staging folder) and the watcher here. The sync as it was, or `None`
    /// when it had already ended.
    pub async fn stop(self) -> JidrResult<Option<Value>> {
        if self.ended.is_some() {
            return Ok(None);
        }
        match self
            .client
            .call("file.sync.stop", json!({ "id": self.id }))
            .await
        {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.code == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn send(&self, ev: SyncEvent) {
        if let Some(tx) = &self.progress {
            let _ = tx.send(ev);
        }
    }

    /// Adds a watcher event's paths to the pending batch (a rescan request
    /// checks the whole folder).
    fn note(&mut self, ev: &notify::Event) {
        if matches!(ev.kind, notify::EventKind::Access(_)) {
            return;
        }
        let now = Instant::now();
        if ev.need_rescan() {
            self.pending.add(PathBuf::new(), now);
        }
        for path in &ev.paths {
            if let Ok(rel) = path.strip_prefix(&self.root)
                && !rel.as_os_str().is_empty()
                && !self.ignore.skips(rel)
            {
                self.pending.add(rel.to_path_buf(), now);
            }
        }
    }

    /// A unit of work for the current sync: deletes, then puts.
    fn job(&mut self, kind: Kind, deletes: Vec<PathBuf>, puts: Vec<PathBuf>) -> Job<'a> {
        self.busy = true;
        let target = Target {
            sync: self.id,
            staging: self.staging.clone(),
            root: self.root.clone(),
            progress: self.progress.clone(),
        };
        Box::pin(work(self.client, target, kind, deletes, puts))
    }

    /// Records what a job did; the error that ends it early, if any.
    fn absorb(&mut self, done: Done) -> Option<JidrError> {
        // A job of a sync that has since been replaced changed nothing here.
        if done.sync != self.id {
            return None;
        }
        for d in &done.deleted {
            self.sent.retain(|k, _| !k.starts_with(d));
        }
        for (rel, stamp) in &done.put {
            self.sent.insert(rel.clone(), *stamp);
        }
        if done.error.is_none() {
            let (files, bytes, sent) = (done.put.len() as u64, done.bytes, done.sent);
            self.send(match done.kind {
                Kind::Copy => SyncEvent::Mirrored { files, bytes, sent },
                Kind::Batch => SyncEvent::Batch {
                    put: files,
                    deleted: done.deleted.len() as u64,
                    bytes,
                    sent,
                },
            });
        }
        done.error
    }

    /// What a server event means for this sync.
    async fn server_event(
        &mut self,
        ev: Result<Event, broadcast::error::RecvError>,
    ) -> Option<Next> {
        let ev = match ev {
            Ok(ev) => ev,
            Err(broadcast::error::RecvError::Lagged(_)) => {
                // Events were missed: is the sync still there?
                let list = self.client.call("file.sync.list", json!({})).await;
                return match list {
                    Ok(l) if !listed(&l, self.id) => Some(Next::End("unknown".into())),
                    Err(e) if is_lost(&e) => Some(Next::Restart),
                    _ => None,
                };
            }
            // Only when the client is gone.
            Err(broadcast::error::RecvError::Closed) => {
                return Some(Next::End("unknown".into()));
            }
        };
        if ev.data["id"].as_str() != Some(self.id.to_string().as_str()) {
            return None;
        }
        let count = |k: &str| ev.data[k].as_u64().unwrap_or(0);
        match ev.topic.as_str() {
            "file.sync.stopped" => {
                let reason = ev.data["reason"].as_str().unwrap_or("unknown").to_owned();
                // Only this client's connection closing ends its sync so: the
                // connection broke and is coming back.
                if reason == "client_gone" {
                    return Some(Next::Restart);
                }
                Some(Next::End(reason))
            }
            "file.sync.synced" => {
                self.send(SyncEvent::Pushed {
                    pushed: count("pushed"),
                    removed: count("removed"),
                });
                None
            }
            // Said before: a file that never copies fails at each retry.
            "file.sync.error" if ev.data["repeated"] == true => None,
            "file.sync.error" => {
                self.send(SyncEvent::DeviceError {
                    message: ev.data["error"].as_str().unwrap_or_default().to_owned(),
                });
                None
            }
            _ => None,
        }
    }

    /// Once the connection is back, starts the sync again in place of the
    /// old one (`replace`), then copies the whole folder again. The new sync
    /// keeps the old staging folder's files, so `sent` stays and every path
    /// in it that is gone here now is deleted there first (files deleted
    /// while the connection was down); every file is put again, but content
    /// the server holds isn't sent. A server that started the new staging
    /// folder empty (the old sync had already ended) answers those deletes
    /// `not_found`, which is as good.
    async fn restart(&mut self) -> JidrResult<()> {
        self.send(SyncEvent::Reconnecting);
        self.restarting = true;
        self.busy = false;
        loop {
            self.client.wait_connected().await?;
            self.reconnects.borrow_and_update();
            let mut params = self.params.clone();
            params["replace"] = json!(self.id);
            let info = match self.client.call("file.sync.start", params).await {
                Ok(info) => info,
                Err(e) if is_lost(&e) => continue,
                Err(e) => {
                    self.ended = Some(Stopped {
                        id: self.id,
                        reason: "unknown".into(),
                    });
                    return Err(e);
                }
            };
            // The answer came on the new connection, so its count is final
            // now (it may still have moved just after `wait_connected`).
            self.reconnects.borrow_and_update();
            let (id, staging) = match started(&info) {
                Ok(s) => s,
                Err(e) => {
                    // The old sync was replaced and the new one is unusable:
                    // stop it rather than leave it running unfed.
                    stop_started(self.client, &info).await;
                    self.end("unknown".into());
                    return Err(e);
                }
            };
            let replaced = std::mem::replace(&mut self.id, id);
            self.staging = staging;
            self.info = info;
            self.pending = Debouncer::default();
            self.send(SyncEvent::Restarted {
                id,
                replaced,
                staging: self.staging.clone(),
            });
            let planned = off_runtime({
                let (root, ignore, sent) =
                    (self.root.clone(), self.ignore.clone(), self.sent.clone());
                let max_files = self.max_files;
                move || recopy(&root, &ignore, max_files, &sent)
            })
            .await;
            match planned {
                Ok(copy) => {
                    self.copy = Some(copy);
                    self.restarting = false;
                }
                Err(e) => {
                    let reason = if e
                        .data
                        .as_ref()
                        .is_some_and(|d| d.get("max_files").is_some())
                    {
                        "too_many_files"
                    } else {
                        "folder_gone"
                    };
                    self.stop_here(reason).await;
                    return Err(e);
                }
            }
            return Ok(());
        }
    }

    /// Records the end of the sync and reports it.
    fn end(&mut self, reason: String) -> Stopped {
        let done = Stopped {
            id: self.id,
            reason,
        };
        self.ended = Some(done.clone());
        self.send(SyncEvent::Stopped(done.clone()));
        done
    }

    /// Ends the sync on the server for a reason found here.
    async fn stop_here(&mut self, reason: &str) -> Stopped {
        let _ = self
            .client
            .call("file.sync.stop", json!({ "id": self.id }))
            .await;
        self.end(reason.to_owned())
    }
}

/// One turn of [`RemoteSync::run`]'s loop.
enum Step {
    Done(Done),
    Server(Result<Event, broadcast::error::RecvError>),
    Change(Option<notify::Result<notify::Event>>),
    Reconnected(bool),
    Due,
}

enum Next {
    End(String),
    Restart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The full copy, reported file by file.
    Copy,
    /// A batch of changes.
    Batch,
}

type Job<'a> = Pin<Box<dyn Future<Output = Done> + Send + 'a>>;

/// Waits for the job, if there is one (else for ever).
async fn finish(job: &mut Option<Job<'_>>) -> Done {
    match job {
        Some(j) => j.await,
        None => std::future::pending().await,
    }
}

/// Where a job sends its files.
struct Target {
    sync: Uuid,
    staging: String,
    root: PathBuf,
    progress: Option<mpsc::UnboundedSender<SyncEvent>>,
}

impl Target {
    fn send(&self, ev: SyncEvent) {
        if let Some(tx) = &self.progress {
            let _ = tx.send(ev);
        }
    }

    fn failed(&self, rel: &Path, e: &JidrError) {
        self.send(SyncEvent::Failed {
            path: self.root.join(rel).display().to_string(),
            message: e.message.clone(),
        });
    }
}

/// What a job did.
struct Done {
    sync: Uuid,
    kind: Kind,
    deleted: Vec<PathBuf>,
    put: Vec<(PathBuf, Stamp)>,
    bytes: u64,
    sent: u64,
    /// The error that ended the job early: a lost connection.
    error: Option<JidrError>,
}

/// Deletes `deletes` in the staging folder, then puts `puts`, at most
/// [`PUTS_AT_ONCE`] at a time. A path that fails is reported and skipped;
/// a lost connection ends the job.
async fn work(
    client: &Client,
    target: Target,
    kind: Kind,
    deletes: Vec<PathBuf>,
    puts: Vec<PathBuf>,
) -> Done {
    let mut done = Done {
        sync: target.sync,
        kind,
        deleted: Vec::new(),
        put: Vec::new(),
        bytes: 0,
        sent: 0,
        error: None,
    };
    for rel in deletes {
        let Some(wire) = wire_path(&rel) else {
            continue;
        };
        let path = in_staging(&target.staging, &wire);
        match client
            .call("transfer.delete", json!({ "path": path }))
            .await
        {
            // Already gone is as good.
            Ok(_) => done.deleted.push(rel),
            Err(e) if e.code == ErrorCode::NotFound => done.deleted.push(rel),
            Err(e) if is_lost(&e) => {
                done.error = Some(e);
                return done;
            }
            Err(e) => target.failed(&rel, &e),
        }
    }
    let (total_files, total_bytes) = match kind {
        Kind::Copy => {
            let bytes = off_runtime({
                let (root, files) = (target.root.clone(), puts.clone());
                move || {
                    Ok(files
                        .iter()
                        .filter_map(|r| Stamp::of(&root.join(r)))
                        .map(|s| s.len)
                        .sum::<u64>())
                }
            })
            .await
            .unwrap_or(0);
            let files = puts.len() as u64;
            target.send(SyncEvent::Copying { files, bytes });
            (files, bytes)
        }
        Kind::Batch => (0, 0),
    };
    let target = &target;
    let mut running = futures::stream::iter(puts.into_iter().map(|rel| async move {
        let r = put(client, target, &rel).await;
        (rel, r)
    }))
    .buffer_unordered(PUTS_AT_ONCE);
    while let Some((rel, r)) = running.next().await {
        match r {
            Ok(Some(p)) => {
                done.bytes += p.stamp.len;
                done.sent += p.sent;
                done.put.push((rel, p.stamp));
                if kind == Kind::Copy {
                    target.send(SyncEvent::Copied {
                        files: done.put.len() as u64,
                        bytes: done.bytes,
                        sent: done.sent,
                        total_files,
                        total_bytes,
                    });
                }
            }
            // Gone or changed meanwhile: the watcher has it.
            Ok(None) => {}
            Err(e) if is_lost(&e) => {
                done.error.get_or_insert(e);
            }
            Err(e) => target.failed(&rel, &e),
        }
    }
    done
}

/// One file put into the staging folder.
struct Put {
    stamp: Stamp,
    /// Bytes written (0 when the server held the content).
    sent: u64,
}

/// `transfer.put`, then, unless the server placed the file at once, the
/// writes it still needs and `transfer.finish`. `None` when the file went or
/// changed while it was sent (the watcher reports it again). When `finish`
/// finds another hash than the one sent, the file is hashed again: it is
/// sent once more if it changed, and fails (reported) if it didn't.
async fn put(client: &Client, target: &Target, rel: &Path) -> JidrResult<Option<Put>> {
    let Some(wire) = wire_path(rel) else {
        return Err(JidrError::usage(format!(
            "{} has a name that isn't UTF-8",
            rel.display()
        )));
    };
    let abs = target.root.join(rel);
    let mut retried = false;
    loop {
        let Some(stamp) = Stamp::of(&abs) else {
            return Ok(None);
        };
        let Some((size, sha256)) = hash(&abs).await? else {
            return Ok(None);
        };
        let up = client
            .call(
                "transfer.put",
                json!({ "sync": target.sync, "path": wire, "size": size, "sha256": sha256 }),
            )
            .await;
        let up = match up {
            Ok(up) => up,
            // The sync ended: its `file.sync.stopped` says why.
            Err(e) if e.code == ErrorCode::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let Some(id) = up["id"].as_str() else {
            return Err(JidrError::unexpected("bad transfer.put reply"));
        };
        let offset = up["offset"].as_u64().unwrap_or(0);
        if is_placed(&up, offset, size) {
            return Ok(Some(Put { stamp, sent: 0 }));
        }
        let chunk = up["chunk_size"].as_u64().unwrap_or(1 << 20).max(1);
        let written = client.write_upload(&abs, id, size, offset, chunk).await;
        let finished = match written {
            Ok(_) => client.call("transfer.finish", json!({ "id": id })).await,
            Err(e) => Err(e),
        };
        match finished {
            Ok(_) => {
                return Ok(Some(Put {
                    stamp,
                    sent: size.saturating_sub(offset),
                }));
            }
            Err(e) if is_lost(&e) => return Err(e),
            // The server dropped the upload. A file that changed while it
            // was sent goes again (once; after that the watcher has it).
            Err(e) if reason(&e) == Some("hash_mismatch") => match hash(&abs).await? {
                None => return Ok(None),
                Some((s, h)) if s == size && h == sha256 => return Err(e),
                Some(_) if retried => return Ok(None),
                Some(_) => retried = true,
            },
            Err(e) => {
                // The file went or shrank here, or the sync ended there: drop
                // the open upload, which counts against the connection's 4
                // (the server already did when the sync ended).
                if let Some(part) = part_path(&target.staging, target.sync, id) {
                    let _ = client
                        .call("transfer.delete", json!({ "path": part }))
                        .await;
                }
                if e.code == ErrorCode::NotFound || Stamp::of(&abs) != Some(stamp) {
                    return Ok(None);
                }
                return Err(e);
            }
        }
    }
}

/// Whether a `transfer.put` answer placed the file at once, so there is
/// nothing to write or finish. A server that answers `placed` says so; an
/// older one placed known content (`offset == size`) but not an empty file,
/// which it left open until `finish`.
fn is_placed(up: &Value, offset: u64, size: u64) -> bool {
    match up["placed"].as_bool() {
        Some(placed) => placed,
        None => offset >= size && size > 0,
    }
}

/// A file's size and SHA-256, read off the async runtime; `None` when it is
/// gone.
async fn hash(abs: &Path) -> JidrResult<Option<(u64, String)>> {
    let abs = abs.to_owned();
    let hashed = tokio::task::spawn_blocking(move || crate::files::hash_file(&abs))
        .await
        .ctx(ErrorCode::Unexpected, "hashing a file")?;
    match hashed {
        Ok(h) => Ok(Some(h)),
        Err(e) if e.code == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Stops the sync a `file.sync.start` answer names, if it names one: the
/// answer was unusable, so nothing would feed that sync.
async fn stop_started(client: &Client, info: &Value) {
    if let Some(id) = info["id"].as_str() {
        let _ = client.call("file.sync.stop", json!({ "id": id })).await;
    }
}

fn reason(e: &JidrError) -> Option<&str> {
    e.data.as_ref().and_then(|d| d["reason"].as_str())
}

/// The id and staging folder of a `file.sync.start` answer.
fn started(info: &Value) -> JidrResult<(Uuid, String)> {
    let id = info["id"].as_str().and_then(|s| Uuid::parse_str(s).ok());
    match (id, info["staging"].as_str()) {
        (Some(id), Some(staging)) => Ok((id, staging.to_owned())),
        _ => Err(JidrError::unexpected(
            "file.sync.start answered without a staging folder",
        )),
    }
}

/// Whether a `file.sync.list` answer has sync `id`.
fn listed(list: &Value, id: Uuid) -> bool {
    let id = id.to_string();
    list.as_array()
        .is_some_and(|l| l.iter().any(|s| s["id"].as_str() == Some(id.as_str())))
}

/// The folder's files, listed off the async runtime.
async fn listing(root: &Path, ignore: &Ignore, max_files: u64) -> JidrResult<Vec<PathBuf>> {
    let (root, ignore) = (root.to_owned(), ignore.clone());
    off_runtime(move || list_files(&root, &ignore, max_files)).await
}

/// Runs filesystem work (walks, stats) on the blocking pool, so the runtime
/// keeps forwarding events and noticing a broken connection meanwhile.
async fn off_runtime<T: Send + 'static>(
    work: impl FnOnce() -> JidrResult<T> + Send + 'static,
) -> JidrResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .ctx(ErrorCode::Unexpected, "reading the folder")?
}

/// `wire` (parts joined with `/`) inside the staging folder, joined with the
/// separator the staging path itself uses: a Windows server's `\\?\…`
/// paths don't take `/` as one.
fn in_staging(staging: &str, wire: &str) -> String {
    let staging = staging.trim_end_matches(['/', '\\']);
    let sep = staging
        .chars()
        .rev()
        .find(|c| matches!(c, '/' | '\\'))
        .unwrap_or('/');
    let wire = if sep == '/' {
        wire.to_owned()
    } else {
        wire.replace('/', &sep.to_string())
    };
    format!("{staging}{sep}{wire}")
}

/// A relative path as `transfer.put` takes it: its parts joined with `/`
/// whatever this client's OS is. `None` for a name that isn't UTF-8, or a
/// path that isn't plainly relative.
fn wire_path(rel: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(n) => parts.push(n.to_str()?),
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The unfinished file of put `upload`: `<id>.part` in the transfers
/// folder's root, which is two levels above the staging folder
/// (`<transfers>/sync/<sync id>`). `None` when the staging folder doesn't
/// look like that.
fn part_path(staging: &str, sync: Uuid, upload: &str) -> Option<String> {
    let staging = staging.trim_end_matches(['/', '\\']);
    let id = sync.to_string();
    let rest = staging.strip_suffix(id.as_str())?;
    let sep = rest.chars().last().filter(|c| matches!(c, '/' | '\\'))?;
    let transfers = rest[..rest.len() - 1].strip_suffix("sync")?;
    let transfers = transfers.strip_suffix(sep)?;
    if transfers.is_empty() {
        return None;
    }
    Some(format!("{transfers}{sep}{upload}.part"))
}

/// What a batch does in the staging folder: deletes first, then puts.
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    deletes: Vec<PathBuf>,
    puts: Vec<PathBuf>,
}

impl Plan {
    fn is_empty(&self) -> bool {
        self.deletes.is_empty() && self.puts.is_empty()
    }
}

/// The deletes and puts that make the staging folder follow the changed
/// paths (relative to `root`; the empty path is the whole folder), given
/// what was `sent`. A file is put when it is new or its size or time
/// changed; a path is deleted when something was sent there and it is gone
/// (or became a folder, or a file); a folder that went is deleted as one.
fn plan_batch(
    root: &Path,
    changed: &BTreeSet<PathBuf>,
    ignore: &Ignore,
    max_files: u64,
    sent: &Sent,
) -> JidrResult<Plan> {
    let mut deletes = BTreeSet::new();
    let mut puts = BTreeSet::new();
    let is_new = |rel: &Path| Stamp::of(&root.join(rel)).is_some_and(|s| sent.get(rel) != Some(&s));
    for rel in changed {
        let meta = std::fs::symlink_metadata(root.join(rel)).ok();
        let is_dir = rel.as_os_str().is_empty() || meta.as_ref().is_some_and(|m| m.is_dir());
        if is_dir {
            if sent.contains_key(rel) {
                deletes.insert(rel.clone());
            }
            let files: BTreeSet<PathBuf> = list_files(&root.join(rel), ignore, max_files)?
                .into_iter()
                .map(|f| rel.join(f))
                .collect();
            for k in under(sent, rel).filter(|k| !files.contains(*k)) {
                deletes.insert(gone_from(root, rel, k));
            }
            puts.extend(files.into_iter().filter(|f| is_new(f)));
        } else if meta.as_ref().is_some_and(|m| m.is_file()) {
            if under(sent, rel).next().is_some() {
                deletes.insert(rel.clone());
            }
            if is_new(rel) {
                puts.insert(rel.clone());
            }
        } else if sent.contains_key(rel) || under(sent, rel).next().is_some() {
            // Gone, or a link or another kind of file now: nothing to send.
            deletes.insert(rel.clone());
        }
    }
    Ok(Plan {
        deletes: outermost(deletes),
        puts: puts.into_iter().collect(),
    })
}

/// The full copy after a reconnect: every file is put, after deleting each
/// path that was `sent` and is no longer there (a folder that went is one
/// delete).
fn recopy(root: &Path, ignore: &Ignore, max_files: u64, sent: &Sent) -> JidrResult<Plan> {
    let files = list_files(root, ignore, max_files)?;
    let listed: BTreeSet<&PathBuf> = files.iter().collect();
    let gone = sent
        .keys()
        .filter(|k| !listed.contains(k))
        .map(|k| gone_from(root, Path::new(""), k))
        .collect();
    Ok(Plan {
        deletes: outermost(gone),
        puts: files,
    })
}

/// The deletes that aren't inside another one (which covers them).
fn outermost(deletes: BTreeSet<PathBuf>) -> Vec<PathBuf> {
    deletes
        .iter()
        .filter(|d| !deletes.iter().any(|o| o != *d && d.starts_with(o)))
        .cloned()
        .collect()
}

/// The paths sent inside `rel` (all of them for the empty path).
fn under<'s>(sent: &'s Sent, rel: &'s Path) -> impl Iterator<Item = &'s PathBuf> + 's {
    sent.keys()
        .filter(move |k| k.starts_with(rel) && k.as_path() != rel)
}

/// The shallowest part of `sent` (a file under `base`) that is no longer
/// there: a folder that went takes everything in it at once.
fn gone_from(root: &Path, base: &Path, sent: &Path) -> PathBuf {
    let Ok(rest) = sent.strip_prefix(base) else {
        return sent.to_path_buf();
    };
    let mut at = base.to_path_buf();
    let parts: Vec<_> = rest.components().collect();
    for (i, c) in parts.iter().enumerate() {
        at.push(c);
        let last = i + 1 == parts.len();
        let still = std::fs::symlink_metadata(root.join(&at))
            .is_ok_and(|m| if last { m.is_file() } else { m.is_dir() });
        if !still {
            return at;
        }
    }
    sent.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn write(root: &Path, rel: &str, bytes: &[u8]) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// What `sent` would hold after everything in `rels` was put.
    fn sent_of(root: &Path, rels: &[&str]) -> Sent {
        rels.iter()
            .map(|r| (p(r), Stamp::of(&root.join(r)).unwrap()))
            .collect()
    }

    fn plan(root: &Path, changed: &[&str], sent: &Sent) -> Plan {
        let changed = changed.iter().map(|c| p(c)).collect();
        plan_batch(root, &changed, &Ignore::new(true, &[]), 100, sent).unwrap()
    }

    #[test]
    fn wire_paths_use_slashes_and_only_plain_parts() {
        assert_eq!(wire_path(&p("a")).as_deref(), Some("a"));
        assert_eq!(
            wire_path(&Path::new("a").join("b").join("c.txt")).as_deref(),
            Some("a/b/c.txt")
        );
        assert_eq!(wire_path(&p("")), None);
        assert_eq!(wire_path(&p("../x")), None);
    }

    #[test]
    fn the_part_of_a_put_is_in_the_transfers_root() {
        let sync = Uuid::new_v4();
        assert_eq!(
            part_path(&format!("/data/transfers/sync/{sync}"), sync, "u1").as_deref(),
            Some("/data/transfers/u1.part")
        );
        assert_eq!(
            part_path(&format!("C:\\J\\transfers\\sync\\{sync}\\"), sync, "u1").as_deref(),
            Some("C:\\J\\transfers\\u1.part")
        );
        assert_eq!(part_path(&format!("/data/other/{sync}"), sync, "u1"), None);
        assert_eq!(part_path(&format!("sync/{sync}"), sync, "u1"), None);
        assert_eq!(part_path("/data/transfers/sync/x", sync, "u1"), None);
    }

    #[test]
    fn staging_paths_use_the_staging_folders_separator() {
        let sync = Uuid::nil();
        assert_eq!(
            in_staging(&format!("/data/transfers/sync/{sync}"), "a/b.txt"),
            format!("/data/transfers/sync/{sync}/a/b.txt")
        );
        assert_eq!(
            in_staging(&format!("/data/transfers/sync/{sync}/"), "a.txt"),
            format!("/data/transfers/sync/{sync}/a.txt")
        );
        // A Windows server's canonical (verbatim) staging folder.
        assert_eq!(
            in_staging(&format!("\\\\?\\C:\\J\\transfers\\sync\\{sync}"), "a/b.txt"),
            format!("\\\\?\\C:\\J\\transfers\\sync\\{sync}\\a\\b.txt")
        );
    }

    /// Regression (CR-1): an empty file is finished unless the server says
    /// it placed it; an older server's known content (`offset == size`) was
    /// placed.
    #[test]
    fn only_a_placed_put_skips_finish() {
        assert!(is_placed(&json!({ "placed": true, "offset": 0 }), 0, 0));
        assert!(!is_placed(&json!({ "placed": false, "offset": 5 }), 5, 5));
        assert!(!is_placed(&json!({ "placed": false, "offset": 0 }), 0, 0));
        // No `placed`: an older server.
        assert!(is_placed(&json!({ "offset": 5 }), 5, 5));
        assert!(!is_placed(&json!({ "offset": 0 }), 0, 0));
        assert!(!is_placed(&json!({ "offset": 2 }), 2, 5));
    }

    /// Regression (CR-5): after a reconnect, paths sent before and gone here
    /// now are deleted in the (kept) staging folder; every file is put.
    #[test]
    fn a_recopy_deletes_what_went_and_puts_every_file() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "keep.txt", b"k");
        write(t.path(), "gone.txt", b"g");
        write(t.path(), "dir/a.txt", b"a");
        write(t.path(), "x", b"file");
        let sent = sent_of(t.path(), &["keep.txt", "gone.txt", "dir/a.txt", "x"]);
        std::fs::remove_file(t.path().join("gone.txt")).unwrap();
        std::fs::remove_dir_all(t.path().join("dir")).unwrap();
        std::fs::remove_file(t.path().join("x")).unwrap();
        write(t.path(), "x/inner.txt", b"i");
        write(t.path(), "new.txt", b"n");
        let got = recopy(t.path(), &Ignore::new(true, &[]), 100, &sent).unwrap();
        assert_eq!(got.deletes, [p("dir"), p("gone.txt"), p("x")]);
        assert_eq!(got.puts, [p("keep.txt"), p("new.txt"), p("x/inner.txt")]);
        // Nothing was sent yet: nothing to delete.
        let fresh = recopy(t.path(), &Ignore::new(true, &[]), 100, &Sent::new()).unwrap();
        assert!(fresh.deletes.is_empty());
    }

    #[test]
    fn new_and_changed_files_are_put_unchanged_ones_are_not() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "a.txt", b"a");
        write(t.path(), "b.txt", b"b");
        let sent = sent_of(t.path(), &["a.txt", "b.txt"]);
        write(t.path(), "b.txt", b"bigger");
        write(t.path(), "c/d.txt", b"d");
        let got = plan(t.path(), &["a.txt", "b.txt", "c"], &sent);
        assert_eq!(got.puts, [p("b.txt"), p("c/d.txt")]);
        assert!(got.deletes.is_empty());
    }

    #[test]
    fn a_folder_that_went_is_one_delete() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "keep.txt", b"k");
        write(t.path(), "dir/a.txt", b"a");
        write(t.path(), "dir/sub/b.txt", b"b");
        let sent = sent_of(t.path(), &["keep.txt", "dir/a.txt", "dir/sub/b.txt"]);
        std::fs::remove_dir_all(t.path().join("dir")).unwrap();
        let got = plan(t.path(), &["dir", "dir/a.txt", "dir/sub/b.txt"], &sent);
        assert_eq!(got.deletes, [p("dir")]);
        assert!(got.puts.is_empty());
        // A rescan finds the same.
        assert_eq!(plan(t.path(), &[""], &sent).deletes, [p("dir")]);
    }

    #[test]
    fn a_rename_deletes_the_old_path_and_puts_the_new() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "old.txt", b"x");
        let sent = sent_of(t.path(), &["old.txt"]);
        std::fs::rename(t.path().join("old.txt"), t.path().join("new.txt")).unwrap();
        let got = plan(t.path(), &["old.txt", "new.txt"], &sent);
        assert_eq!(got.deletes, [p("old.txt")]);
        assert_eq!(got.puts, [p("new.txt")]);
    }

    #[test]
    fn a_file_that_became_a_folder_is_deleted_first() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "x", b"file");
        let sent = sent_of(t.path(), &["x"]);
        std::fs::remove_file(t.path().join("x")).unwrap();
        write(t.path(), "x/inner.txt", b"i");
        let got = plan(t.path(), &["x"], &sent);
        assert_eq!(got.deletes, [p("x")]);
        assert_eq!(got.puts, [p("x/inner.txt")]);
    }

    #[test]
    fn unsent_paths_that_went_need_nothing_and_ignored_names_stay_out() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "node_modules/x.js", b"x");
        write(t.path(), "a.txt", b"a");
        let got = plan(t.path(), &["gone.txt", ""], &Sent::new());
        assert!(got.deletes.is_empty());
        assert_eq!(got.puts, [p("a.txt")]);
    }
}
