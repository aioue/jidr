//! Synced folders (#27): `file.sync.start`, `file.sync.stop`, `file.sync.list`.
//!
//! One way, host to device. A sync copies the host folder to the device
//! once, then watches it ([`FolderWatcher`]: FSEvents on macOS, inotify on
//! Linux, where ignored folders get no watch) and mirrors each debounced batch of changes with `adb push` and `rm`.
//! Deleting on the host deletes on the device; files that were only on the
//! device are left alone.
//!
//! A sync lives as long as its device runs: when the device stops,
//! hibernates, crashes or is deleted, the sync ends with
//! `file.sync.stopped`. It isn't resumed at the next boot, nor kept across
//! a daemon restart: the folder may have changed a lot meanwhile, and a new
//! `file.sync.start` checks its size again instead of writing to a device
//! that was started for something else.
//!
//! A remote connection (D53) can't name a folder on the server. Without
//! `local`, `file.sync.start` creates a staging folder,
//! `<transfers>/sync/<sync id>/`, and syncs it like any folder; the client
//! mirrors its own folder into it. Such a sync belongs to its connection: it
//! ends with `client_gone` when the connection closes, and its staging
//! folder is deleted whenever it ends, once its watcher has stopped, except
//! that a `replace` moves it to the new sync instead. Only the client that
//! started a remote sync (the same TLS key or ssh address, on any of its
//! connections) may replace it, and only with a sync on the same device.

pub mod plan;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use jidr_adb::Adb;
use jidr_core::provider::{
    CallCtx, CommandProvider, CommandSpec, DaemonContext, PathNote, parse_params,
};
use jidr_core::{ErrorCode, JidrError, JidrResult, display_path};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::core_provider::json;
use crate::state::{State, lock};
use jidr_core::sync::{DEFAULT_MAX_FILES, Debouncer, Ignore, device_folder};
use jidr_core::watch::FolderWatcher;
use plan::{Batch, Mirror, Need, Op};

/// adb pushes of one batch and the shell scripts.
const ADB_TIMEOUT: Duration = Duration::from_secs(600);
/// The wait before paths that didn't reach the device are sent again,
/// doubled after each try that fails. The cap keeps a file that never copies
/// from being pushed in a hot loop, while a freed-up device catches up within
/// about a minute.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// How many files in a row may fail to copy before the rest of a round waits
/// for the next one: on a full device each would cost an `adb push`.
const GIVE_UP_AFTER: usize = 3;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartParams {
    /// Device name or id (must be running).
    pub device: String,
    /// Folder on this machine (an absolute path). Required on a local
    /// connection; refused on a remote one, which leaves it out and fills
    /// the returned `staging` folder instead.
    #[serde(default)]
    pub local: Option<PathBuf>,
    /// Folder on the device; default `/sdcard/Download/<the local folder's
    /// name>`. Required without `local`.
    #[serde(default)]
    pub remote: Option<String>,
    /// More file or folder names to skip at any depth (exact names, not
    /// patterns), besides `.git`, `node_modules` and `.DS_Store`.
    #[serde(default)]
    pub ignore: Vec<String>,
    /// Sync `.git`, `node_modules` and `.DS_Store` too.
    #[serde(default)]
    pub no_default_ignore: bool,
    /// Refuse a folder with more files than this, after skips (default 10000).
    #[serde(default)]
    pub max_files: Option<u64>,
    /// A remote sync (one with a staging folder) to stop first, such as the
    /// one this client started before it reconnected. It must be this
    /// client's (the same TLS key or ssh address) and on the same device.
    /// An id that names no sync is ignored.
    #[serde(default)]
    pub replace: Option<Uuid>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StopParams {
    /// Sync id (`file.sync.list`), or its first characters when they name one sync.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    /// Only this device's syncs (name or id).
    #[serde(default)]
    pub device: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    /// The first full copy is running.
    Mirroring,
    /// Copying a batch of changes.
    Syncing,
    /// Up to date, waiting for changes.
    Watching,
}

/// A sync, as `file.sync.start` and `file.sync.list` return it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SyncInfo {
    pub id: Uuid,
    pub device: Uuid,
    /// The device's name when the sync started.
    pub name: String,
    /// The synced folder on this machine: the staging folder of a remote sync.
    pub local: PathBuf,
    /// A remote sync's staging folder (`<transfers>/sync/<id>`), for the
    /// client to fill; absent for a sync of a local folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staging: Option<PathBuf>,
    pub remote: String,
    pub state: SyncState,
    /// Files in the folder when the sync started, after skips.
    pub files: u64,
    pub bytes: u64,
    /// Names skipped at any depth.
    pub ignore: Vec<String>,
    /// Files copied so far, the first copy included.
    pub pushed: u64,
    /// Paths deleted on the device so far.
    pub removed: u64,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub last_synced_at: Option<DateTime<Utc>>,
    /// The last failure; cleared once nothing is left to send again.
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Why a sync ended (`file.sync.stopped`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Requested,
    DeviceStopped,
    DeviceDeleted,
    FolderGone,
    WatchFailed,
    /// The connection that started a remote sync closed.
    ClientGone,
}

/// The folder under the transfers folder that holds staging folders.
pub const STAGING_DIR: &str = "sync";

/// A remote sync's staging folder, the connection it belongs to, and who
/// may replace it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedSync {
    pub connection: u64,
    pub folder: PathBuf,
    /// The client that started it (`CallCtx::client`).
    pub client: Option<String>,
    pub device: Uuid,
}

/// What a sync's end runs when its staging entry goes: `transfers` drops
/// the sync's open puts (their parts and table entries), and the audit log
/// writes the deletes it only counted.
pub type EndHook = Box<dyn Fn(Uuid) + Send + Sync>;

/// Remote syncs' staging folders by sync id (D53), shared by the sync and
/// transfers providers. Whoever forgets an entry deletes its folder (or, for
/// a `replace`, moves it to the new sync).
#[derive(Default)]
pub struct Staging {
    inner: Mutex<StagingInner>,
    on_end: Mutex<Vec<EndHook>>,
}

#[derive(Default)]
struct StagingInner {
    syncs: HashMap<Uuid, StagedSync>,
    /// Remote `file.sync.start`s in flight, by connection.
    starting: HashMap<u64, usize>,
    /// Connections that closed while a start of theirs was in flight: their
    /// starts can't register a staging folder any more.
    closed: HashSet<u64>,
}

impl Staging {
    /// Sync `id`'s staging folder and connection; `None` when it isn't a
    /// remote sync (or has ended).
    pub fn get(&self, id: Uuid) -> Option<StagedSync> {
        lock(&self.inner).syncs.get(&id).cloned()
    }

    /// The remote syncs of connection `conn`, those still starting included.
    pub fn of_connection(&self, conn: u64) -> Vec<Uuid> {
        lock(&self.inner)
            .syncs
            .iter()
            .filter(|(_, s)| s.connection == conn)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Adds something to run when a sync ends.
    pub fn on_end(&self, hook: EndHook) {
        lock(&self.on_end).push(hook);
    }

    /// Runs the end hooks for sync `id` (blocking file work).
    fn ended(&self, id: Uuid) {
        for hook in lock(&self.on_end).iter() {
            hook(id);
        }
    }

    /// A remote start of connection `conn` is in flight until the guard
    /// drops.
    fn begin(&self, conn: u64) -> Starting<'_> {
        *lock(&self.inner).starting.entry(conn).or_default() += 1;
        Starting {
            staging: self,
            conn,
        }
    }

    /// Connection `conn` closed: a start of it still in flight can no longer
    /// register its staging folder.
    fn connection_closed(&self, conn: u64) {
        let mut inner = lock(&self.inner);
        if inner.starting.get(&conn).is_some_and(|n| *n > 0) {
            inner.closed.insert(conn);
        }
    }

    /// Registers a staging folder; refused when its connection closed while
    /// the start ran.
    fn insert(&self, id: Uuid, staged: StagedSync) -> JidrResult<()> {
        let mut inner = lock(&self.inner);
        if inner.closed.contains(&staged.connection) {
            return Err(JidrError::unexpected(
                "the connection closed while the sync started",
            ));
        }
        inner.syncs.insert(id, staged);
        Ok(())
    }

    /// Forgets sync `id`, leaving its folder to the caller.
    fn forget(&self, id: Uuid) -> Option<StagedSync> {
        lock(&self.inner).syncs.remove(&id)
    }

    /// Forgets sync `id` and deletes its staging folder at once (a start
    /// that failed). `false` when it wasn't there.
    fn remove(&self, id: Uuid) -> bool {
        let Some(staged) = self.forget(id) else {
            return false;
        };
        delete_folder(id, &staged.folder);
        true
    }
}

/// Deletes a staging folder (blocking).
fn delete_folder(id: Uuid, folder: &Path) {
    if let Err(e) = std::fs::remove_dir_all(folder)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(sync = %id, "removing {}: {e}", folder.display());
    }
}

/// A remote start in flight ([`Staging::begin`]). Dropping the last one of
/// a connection clears its closed mark.
struct Starting<'a> {
    staging: &'a Staging,
    conn: u64,
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        let mut inner = lock(&self.staging.inner);
        let left = inner.starting.get_mut(&self.conn).map(|n| {
            *n = n.saturating_sub(1);
            *n
        });
        if left.unwrap_or(0) == 0 {
            inner.starting.remove(&self.conn);
            inner.closed.remove(&self.conn);
        }
    }
}

/// A staging entry that is removed again, folder and all, unless the start
/// that made it went through.
struct Staged<'a> {
    staging: &'a Staging,
    id: Uuid,
    keep: bool,
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        if !self.keep {
            self.staging.remove(self.id);
        }
    }
}

struct Entry {
    info: Arc<Mutex<SyncInfo>>,
    task: JoinHandle<()>,
}

type Syncs = Mutex<HashMap<Uuid, Entry>>;

pub struct SyncProvider {
    state: Arc<State>,
    syncs: Arc<Syncs>,
    staging: Arc<Staging>,
    listening: AtomicBool,
}

impl SyncProvider {
    pub fn new(state: Arc<State>, staging: Arc<Staging>) -> Self {
        Self {
            state,
            syncs: Arc::new(Mutex::new(HashMap::new())),
            staging,
            listening: AtomicBool::new(false),
        }
    }

    /// Ends syncs whose device stops or goes away, from the daemon's own
    /// events. Started by the first `file.sync.start`.
    fn listen(&self) {
        if self.listening.swap(true, Ordering::SeqCst) {
            return;
        }
        let rx = self.state.subscribe();
        let syncs = Arc::downgrade(&self.syncs);
        let state = Arc::downgrade(&self.state);
        tokio::spawn(watch_devices(rx, syncs, self.staging.clone(), state));
    }

    async fn start(&self, ctx: &CallCtx, p: StartParams) -> JidrResult<Value> {
        self.listen();
        match (&p.local, ctx.remote) {
            // `confine` refuses it first; kept here so a remote connection
            // can never name a folder on this machine.
            (Some(_), true) => {
                return Err(JidrError::usage(
                    "file.sync.start is not available on remote hosts yet",
                ));
            }
            (Some(_), false) if p.replace.is_some() => {
                return Err(JidrError::usage(
                    "replace only applies to a remote sync, started without local",
                ));
            }
            (None, false) => {
                return Err(JidrError::usage("invalid params: missing field `local`"));
            }
            (None, true) if p.remote.is_none() => {
                return Err(JidrError::usage(
                    "remote (the device folder) is required on a remote connection",
                ));
            }
            _ => {}
        }
        let conn = ctx.connection.unwrap_or(0);
        // Before the first await: a close of the connection while this
        // remote start runs keeps it from registering its staging folder.
        let _starting = p.local.is_none().then(|| self.staging.begin(conn));
        let d = self.state.device(&p.device).await?;
        let info = self.state.connect_info(d.id).await?;
        let adopted = match p.replace {
            Some(old) => self.replace(old, ctx.client.as_deref(), d.id).await?,
            None => None,
        };
        let id = Uuid::new_v4();
        let (local, remote, mut staged) = match &p.local {
            Some(local) => {
                let local = host_folder(local)?;
                let remote = device_folder(p.remote.as_deref(), &local)?;
                taken(&lock(&self.syncs), d.id, &d.name, &remote)?;
                (local, remote, None)
            }
            None => {
                // Staged first, so a failure below deletes an adopted folder too.
                let owner = StagedSync {
                    connection: conn,
                    folder: PathBuf::new(),
                    client: ctx.client.clone(),
                    device: d.id,
                };
                let (folder, guard) = self.stage(id, owner, adopted)?;
                let remote = device_folder(p.remote.as_deref(), Path::new(""))?;
                taken(&lock(&self.syncs), d.id, &d.name, &remote)?;
                (folder, remote, Some(guard))
            }
        };
        let ignore = Ignore::new(!p.no_default_ignore, &p.ignore);
        let max = p.max_files.unwrap_or(DEFAULT_MAX_FILES);
        let mirror = {
            let (local, ignore) = (local.clone(), ignore.clone());
            tokio::task::spawn_blocking(move || plan::scan(&local, Path::new(""), &ignore, max))
                .await
                .map_err(|e| JidrError::unexpected(format!("scanning the folder: {e}")))??
        };
        let (tx, rx) = mpsc::unbounded_channel();
        // Ignored folders get no watch (#181).
        let watcher = FolderWatcher::start(&local, ignore.clone(), move |ev| {
            let _ = tx.send(ev);
        })?;
        let sync = SyncInfo {
            id,
            device: d.id,
            name: d.name.clone(),
            local: local.clone(),
            staging: staged.is_some().then(|| local.clone()),
            remote,
            state: SyncState::Mirroring,
            files: mirror.files,
            bytes: mirror.bytes,
            ignore: ignore.names(),
            pushed: 0,
            removed: 0,
            started_at: Utc::now(),
            last_synced_at: None,
            last_error: None,
        };
        let shared = Arc::new(Mutex::new(sync.clone()));
        let run = Run {
            id: sync.id,
            device: d.id,
            root: local,
            remote: sync.remote.clone(),
            ignore,
            max_files: max,
            adb: Adb::new(info.adb_path)
                .device(info.adb_serial)
                .with_timeout(ADB_TIMEOUT),
            info: shared.clone(),
            state: Arc::downgrade(&self.state),
            syncs: Arc::downgrade(&self.syncs),
            staging: self.staging.clone(),
        };
        {
            // Checked again under the lock: another start may have won
            // while this one scanned.
            let mut syncs = lock(&self.syncs);
            taken(&syncs, d.id, &d.name, &sync.remote)?;
            // The connection closed, or a `replace` ended this sync, while
            // it started.
            if staged.is_some() && self.staging.get(id).is_none() {
                return Err(JidrError::unexpected(
                    "the sync was stopped while it started",
                ));
            }
            if let Some(g) = staged.as_mut() {
                g.keep = true;
            }
            self.state.emit("file.sync.started", json(&sync)?);
            // The watcher lives as long as the run: stopped before the
            // staging folder goes.
            let task = tokio::spawn(async move {
                let reason = run.run(mirror, rx, watcher).await;
                run.stop(reason).await;
            });
            syncs.insert(sync.id, Entry { info: shared, task });
        }
        // The device may have stopped before the listener saw it.
        if self.state.instance(d.id).is_none() {
            end(
                &self.syncs,
                &self.staging,
                &self.state,
                sync.id,
                StopReason::DeviceStopped,
            )
            .await;
            return Err(JidrError::not_found(format!("{} stopped", d.name)));
        }
        json(&sync)
    }

    /// Creates sync `id`'s staging folder, `<transfers>/sync/<id>`, and
    /// registers it with `owner`'s connection, client and device: its
    /// canonical path, and the entry to keep. With `adopted` (a replaced
    /// sync's staging folder) that folder is renamed to it, files and all;
    /// if the rename fails it is deleted instead and the new folder starts
    /// empty.
    fn stage(
        &self,
        id: Uuid,
        owner: StagedSync,
        adopted: Option<PathBuf>,
    ) -> JidrResult<(PathBuf, Staged<'_>)> {
        let transfers = self.state.paths.transfers_dir();
        let dir = transfers.join(STAGING_DIR).join(id.to_string());
        let made = crate::transfers::create_dir(&transfers)
            .and_then(|()| std::fs::create_dir_all(transfers.join(STAGING_DIR)))
            .and_then(|()| match adopted {
                Some(old) => std::fs::rename(&old, &dir).or_else(|e| {
                    tracing::warn!(sync = %id, "keeping {}: {e}", old.display());
                    delete_folder(id, &old);
                    std::fs::create_dir_all(&dir)
                }),
                None => std::fs::create_dir_all(&dir),
            })
            .and_then(|()| std::fs::canonicalize(&dir));
        let folder = match made {
            Ok(folder) => folder,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(JidrError::unexpected(format!(
                    "creating the staging folder {}: {e}",
                    dir.display()
                )));
            }
        };
        let staged = StagedSync {
            folder: folder.clone(),
            ..owner
        };
        if let Err(e) = self.staging.insert(id, staged) {
            delete_folder(id, &folder);
            return Err(e);
        }
        let guard = Staged {
            staging: &self.staging,
            id,
            keep: false,
        };
        Ok((folder, guard))
    }

    /// `replace`: ends remote sync `old` (its connection may stay open a
    /// while after the client reconnected) and returns its staging folder,
    /// which the new sync adopts: the old end leaves it in place, after its
    /// watcher stopped. An unknown id is ignored; a sync of a local folder,
    /// another client's sync (ST-22: `client` differs) and a sync on
    /// another device than `device` are `usage`, which says nothing about
    /// whose it is.
    async fn replace(
        &self,
        old: Uuid,
        client: Option<&str>,
        device: Uuid,
    ) -> JidrResult<Option<PathBuf>> {
        let Some(staged) = self.staging.get(old) else {
            if lock(&self.syncs).contains_key(&old) {
                return Err(JidrError::usage(format!(
                    "sync {old} is not a remote sync; stop it with file.sync.stop"
                )));
            }
            return Ok(None);
        };
        if staged.client.as_deref() != client || staged.device != device {
            return Err(JidrError::usage(format!(
                "sync {old} can't be replaced: only the client that started it can replace it, with a sync on the same device"
            )));
        }
        let mut ending = detach(&self.syncs, &self.staging, old);
        let folder = ending.staged.take().map(|s| s.folder);
        ending
            .finish(&self.staging, &self.state, StopReason::Requested)
            .await;
        Ok(folder)
    }

    fn find(&self, sel: &str) -> JidrResult<Uuid> {
        let sel = sel.trim().to_ascii_lowercase();
        let syncs = lock(&self.syncs);
        let hits: Vec<Uuid> = syncs
            .keys()
            .filter(|id| !sel.is_empty() && id.to_string().starts_with(&sel))
            .copied()
            .collect();
        match hits.as_slice() {
            [id] => Ok(*id),
            [] => Err(JidrError::not_found(format!("no sync {sel}"))),
            _ => Err(JidrError::usage(format!(
                "{sel} names {} syncs; give more of the id",
                hits.len()
            ))),
        }
    }

    async fn list(&self, p: ListParams) -> JidrResult<Value> {
        let device = match &p.device {
            Some(sel) => Some(self.state.device(sel).await?.id),
            None => None,
        };
        let mut all: Vec<SyncInfo> = lock(&self.syncs)
            .values()
            .map(|e| lock(&e.info).clone())
            .filter(|s| device.is_none_or(|d| s.device == d))
            .collect();
        all.sort_by_key(|s| s.started_at);
        json(&all)
    }
}

#[async_trait]
impl CommandProvider for SyncProvider {
    fn name(&self) -> &str {
        "sync"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new::<StartParams>(
                "file.sync.start",
                "Keep a folder on this machine copied to a running device: a first full copy, then every change (one way)",
            )
            .path_in("local")
            .path_note(PathNote::LocalFolder),
            CommandSpec::new::<StopParams>("file.sync.stop", "Stop a folder sync"),
            CommandSpec::new::<ListParams>("file.sync.list", "Folder syncs and their state"),
        ]
    }

    async fn call(&self, ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value> {
        match method {
            "file.sync.start" => self.start(ctx, parse_params(params)?).await,
            "file.sync.stop" => {
                let p: StopParams = parse_params(params)?;
                let id = self.find(&p.id)?;
                let info = end(
                    &self.syncs,
                    &self.staging,
                    &self.state,
                    id,
                    StopReason::Requested,
                )
                .await
                .ok_or_else(|| JidrError::not_found(format!("no sync {id}")))?;
                json(&info)
            }
            "file.sync.list" => self.list(parse_params(params)?).await,
            other => Err(JidrError::usage(format!(
                "sync provider has no command {other}"
            ))),
        }
    }

    /// A remote sync belongs to its connection: it ends with `client_gone`.
    /// Its entries go at once (so a start still in flight fails); the
    /// folder's deletion and `file.sync.stopped` follow in a task.
    fn connection_closed(&self, conn: u64) {
        // Marked first: a start that registers after this is refused, one
        // that registered before is in `of_connection`.
        self.staging.connection_closed(conn);
        for id in self.staging.of_connection(conn) {
            let ending = detach(&self.syncs, &self.staging, id);
            let (staging, state) = (self.staging.clone(), self.state.clone());
            tokio::spawn(async move {
                ending
                    .finish(&staging, &state, StopReason::ClientGone)
                    .await;
            });
        }
    }
}

/// The host folder, canonical (FSEvents reports `/private/var/…` for
/// `/var/…`, so event paths only match a canonical root).
fn host_folder(local: &Path) -> JidrResult<PathBuf> {
    if !local.is_absolute() {
        return Err(JidrError::usage(format!(
            "local must be an absolute path, not {}",
            local.display()
        )));
    }
    let dir = std::fs::canonicalize(local)
        .map_err(|e| JidrError::usage(format!("can't open {}: {e}", local.display())))?;
    if !dir.is_dir() {
        return Err(JidrError::usage(format!(
            "{} is not a folder; use file.push for a file",
            local.display()
        )));
    }
    Ok(dir)
}

/// `usage` when `remote` on `device` is already synced, or holds or sits in
/// a synced folder.
fn taken(syncs: &HashMap<Uuid, Entry>, device: Uuid, name: &str, remote: &str) -> JidrResult<()> {
    let hit = syncs.values().find_map(|e| {
        let s = lock(&e.info);
        (s.device == device && overlaps(&s.remote, remote)).then(|| (s.id, s.remote.clone()))
    });
    match hit {
        Some((id, other)) => Err(JidrError::usage(format!(
            "{other} on {name} is already synced (sync {id}); stop it first"
        ))
        .with_data(json!({ "id": id }))),
        None => Ok(()),
    }
}

/// Whether two device folders are the same or one holds the other.
pub fn overlaps(a: &str, b: &str) -> bool {
    let inside = |x: &str, y: &str| x.strip_prefix(y).is_some_and(|r| r.starts_with('/'));
    a == b || inside(a, b) || inside(b, a)
}

/// A sync taken out of the tables ([`detach`]), still to be torn down.
struct Ending {
    id: Uuid,
    entry: Option<Entry>,
    staged: Option<StagedSync>,
}

/// Takes sync `id` out of both tables at once and aborts its task.
fn detach(syncs: &Syncs, staging: &Staging, id: Uuid) -> Ending {
    let (entry, staged) = {
        let mut syncs = lock(syncs);
        (syncs.remove(&id), staging.forget(id))
    };
    if let Some(e) = &entry {
        e.task.abort();
    }
    Ending { id, entry, staged }
}

impl Ending {
    /// Waits for the task (and the watcher it holds) to stop, tears the
    /// sync down and announces it. `None` if it wasn't running.
    async fn finish(
        self,
        staging: &Arc<Staging>,
        state: &State,
        reason: StopReason,
    ) -> Option<SyncInfo> {
        let info = match self.entry {
            Some(e) => {
                let info = lock(&e.info).clone();
                let _ = e.task.await;
                Some(info)
            }
            None => None,
        };
        teardown(staging, self.id, self.staged).await;
        let info = info?;
        state.emit(
            "file.sync.stopped",
            json!({ "id": self.id, "device": info.device, "reason": reason }),
        );
        Some(info)
    }
}

/// Removes a sync, stops its task, deletes a remote sync's staging folder
/// (also of one still starting) and announces it. `None` if it was gone.
async fn end(
    syncs: &Syncs,
    staging: &Arc<Staging>,
    state: &State,
    id: Uuid,
    reason: StopReason,
) -> Option<SyncInfo> {
    detach(syncs, staging, id)
        .finish(staging, state, reason)
        .await
}

/// The end of sync `id`, off the async runtime: its open puts go, then its
/// staging folder, if it had one.
async fn teardown(staging: &Arc<Staging>, id: Uuid, staged: Option<StagedSync>) {
    let staging = staging.clone();
    let done = tokio::task::spawn_blocking(move || {
        staging.ended(id);
        if let Some(s) = staged {
            delete_folder(id, &s.folder);
        }
    })
    .await;
    if let Err(e) = done {
        tracing::warn!(sync = %id, "tearing the sync down: {e}");
    }
}

/// Ends the syncs of devices that stop running (`device.status`) or are
/// deleted. After missed events it checks every sync's device.
async fn watch_devices(
    mut rx: broadcast::Receiver<jidr_core::rpc::Event>,
    syncs: Weak<Syncs>,
    staging: Arc<Staging>,
    state: Weak<State>,
) {
    loop {
        let ev = rx.recv().await;
        let (Some(syncs), Some(state)) = (syncs.upgrade(), state.upgrade()) else {
            return;
        };
        let device_of = |e: &Entry| lock(&e.info).device;
        let ended: Vec<(Uuid, StopReason)> = match ev {
            Ok(ev) => {
                let reason = match ev.topic.as_str() {
                    "device.status" if ev.data["status"]["state"] != "running" => {
                        StopReason::DeviceStopped
                    }
                    "device.deleted" => StopReason::DeviceDeleted,
                    _ => continue,
                };
                let device = ev.data["device"].as_str().unwrap_or_default().to_string();
                lock(&syncs)
                    .iter()
                    .filter(|(_, e)| device_of(e).to_string() == device)
                    .map(|(id, _)| (*id, reason))
                    .collect()
            }
            Err(broadcast::error::RecvError::Lagged(_)) => lock(&syncs)
                .iter()
                .filter(|(_, e)| state.instance(device_of(e)).is_none())
                .map(|(id, _)| (*id, StopReason::DeviceStopped))
                .collect(),
            Err(broadcast::error::RecvError::Closed) => return,
        };
        for (id, reason) in ended {
            end(&syncs, &staging, &state, id, reason).await;
        }
    }
}

/// Which copy a `file.sync.progress` event is about.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Mirror,
    Change,
}

/// Paths (relative to the synced folder) that didn't reach the device.
#[derive(Debug, Default)]
struct Failed {
    paths: BTreeSet<PathBuf>,
    /// Those of `paths` that must overwrite the device's copy: a folder is
    /// otherwise re-sent with only what is newer than the device's files.
    overwrite: BTreeSet<PathBuf>,
    /// Those of `paths` that were given up on without a try. They go first,
    /// so files that never copy can't keep them waiting.
    untried: BTreeSet<PathBuf>,
}

impl Failed {
    /// What the next retry sends.
    fn next(&self) -> BTreeSet<PathBuf> {
        if self.untried.is_empty() {
            self.paths.clone()
        } else {
            self.untried.clone()
        }
    }

    /// The paths in `sent`'s folders that are `gone` on the host: sending a
    /// folder deletes nothing, so these must be named to go too.
    fn deletions_in(&self, sent: &BTreeSet<PathBuf>, gone: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
        self.paths
            .iter()
            .filter(|p| p.ancestors().skip(1).any(|a| sent.contains(a)) && gone(p))
            .cloned()
            .collect()
    }

    /// Takes the outcome of sending `sent` (with all that is in its folders):
    /// of those paths, only `failed` are still to be sent.
    fn update(&mut self, sent: &BTreeSet<PathBuf>, failed: Failed) {
        let left = |p: &PathBuf| !p.ancestors().any(|a| sent.contains(a));
        self.paths.retain(left);
        self.overwrite.retain(left);
        self.untried.retain(left);
        self.extend(failed);
    }

    fn extend(&mut self, other: Failed) {
        self.paths.extend(other.paths);
        self.overwrite.extend(other.overwrite);
        self.untried.extend(other.untried);
    }
}

/// `changed` when none of it was sent. A file counts as one that must
/// overwrite: a later copy of its folder could skip it as old.
fn unsent(root: &Path, changed: &BTreeSet<PathBuf>, overwrite: &BTreeSet<PathBuf>) -> Failed {
    let files = changed
        .iter()
        .filter(|p| plan::probe(root, p) == plan::Now::File);
    Failed {
        paths: changed.clone(),
        overwrite: files.chain(overwrite).cloned().collect(),
        untried: BTreeSet::new(),
    }
}

/// Takes what is `unmet` out of `batches`: nothing is pushed into a folder
/// that isn't there, nor a file where a folder is. Returns what to send again.
fn hold_back(root: &Path, unmet: &[Need], ops: &[Op], batches: &mut Vec<Batch>) -> Failed {
    let mut failed = Failed::default();
    let changed_files: HashSet<&Path> = ops
        .iter()
        .filter_map(|o| match o {
            Op::PushFile(r) => Some(r.as_path()),
            _ => None,
        })
        .collect();
    for need in unmet {
        match need {
            Need::Gone(p) => {
                failed.paths.insert(p.clone());
            }
            Need::NoFolder(p) => {
                let source = root.join(p);
                for b in batches.iter_mut() {
                    if b.sources.contains(&source) {
                        b.sources.retain(|s| *s != source);
                        b.files = b.files.saturating_sub(1);
                    }
                }
                failed.paths.insert(p.clone());
                failed.overwrite.insert(p.clone());
            }
            Need::Folder(dir) => {
                let (held, rest) = std::mem::take(batches)
                    .into_iter()
                    .partition::<Vec<_>, _>(|b| b.dir == *dir);
                *batches = rest;
                // Changed files go again by themselves, the rest with its folder.
                let mut whole = held.is_empty();
                for b in held {
                    let files: Vec<PathBuf> = b
                        .sources
                        .iter()
                        .filter_map(|s| s.strip_prefix(root).ok())
                        .filter(|r| changed_files.contains(r))
                        .map(Path::to_path_buf)
                        .collect();
                    if files.is_empty() {
                        whole = true;
                        if !b.newer_only {
                            failed.overwrite.insert(dir.clone());
                        }
                    }
                    failed.paths.extend(files.iter().cloned());
                    failed.overwrite.extend(files);
                }
                if whole {
                    failed.paths.insert(dir.clone());
                }
            }
        }
    }
    batches.retain(|b| !b.sources.is_empty());
    failed
}

/// What one copy did.
#[derive(Debug, Default)]
struct Sent {
    pushed: u64,
    removed: u64,
    failed: Failed,
    /// The first failure.
    error: Option<String>,
}

/// What is waiting to be sent again, and when.
#[derive(Debug, Default)]
struct Retry {
    failed: Failed,
    at: Option<Instant>,
    delay: Option<Duration>,
}

struct Run {
    id: Uuid,
    device: Uuid,
    root: PathBuf,
    remote: String,
    ignore: Ignore,
    max_files: u64,
    adb: Adb,
    info: Arc<Mutex<SyncInfo>>,
    state: Weak<State>,
    syncs: Weak<Syncs>,
    staging: Arc<Staging>,
}

impl Run {
    /// Mirrors, then follows the folder until the sync must end by itself:
    /// returns why.
    async fn run(
        &self,
        mirror: Mirror,
        mut rx: mpsc::UnboundedReceiver<notify::Result<notify::Event>>,
        mut watcher: FolderWatcher,
    ) -> StopReason {
        let mut retry = Retry::default();
        let sent = self.mirror(&mirror).await;
        self.settle(&mut retry, &BTreeSet::new(), sent);
        let mut pending = Debouncer::default();
        loop {
            let due = [pending.deadline(), retry.at]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
            tokio::select! {
                ev = rx.recv() => match ev {
                    Some(Ok(ev)) => {
                        // New folders are watched before their files are looked for.
                        if let Err(e) = watcher.follow(&ev) {
                            self.error(&e.message);
                        }
                        self.note(&ev, &mut pending);
                    }
                    Some(Err(e)) => self.error(&format!("watching {}: {e}", display_path(&self.root))),
                    None => return StopReason::WatchFailed,
                },
                () = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                    let now = Instant::now();
                    // New changes go alone: what failed before has its own
                    // timer, so a file that doesn't fit can't hold them up.
                    let mut paths = match pending.take(now) {
                        Some(changed) => changed,
                        None if retry.at.is_some_and(|at| at <= now) => {
                            retry.at = None;
                            retry.failed.next()
                        }
                        None => continue,
                    };
                    if !self.root.is_dir() {
                        return StopReason::FolderGone;
                    }
                    let gone = |p: &Path| plan::probe(&self.root, p) == plan::Now::Gone;
                    paths.extend(retry.failed.deletions_in(&paths, gone));
                    match self.apply(&paths, &retry.failed.overwrite).await {
                        Some(sent) => self.settle(&mut retry, &paths, sent),
                        // What had failed is nothing to send any more.
                        None if !retry.failed.paths.is_empty() => {
                            self.settle(&mut retry, &paths, Sent::default());
                        }
                        None => {}
                    }
                }
            }
        }
    }

    /// Records the outcome of sending `paths`. What failed is sent again when
    /// `retry.at` comes; that is set here unless it is still ahead.
    fn settle(&self, retry: &mut Retry, paths: &BTreeSet<PathBuf>, sent: Sent) {
        retry.failed.update(paths, sent.failed);
        let all_there = retry.failed.paths.is_empty();
        if all_there {
            *retry = Retry::default();
        } else if retry.at.is_none() {
            let delay = retry.delay.map_or(RETRY_FIRST, |d| (d * 2).min(RETRY_MAX));
            retry.at = Some(Instant::now() + delay);
            retry.delay = Some(delay);
        }
        // Not a failure when the files went through one by one.
        let error = sent.error.filter(|_| !all_there);
        {
            let mut info = lock(&self.info);
            info.state = SyncState::Watching;
            info.pushed += sent.pushed;
            info.removed += sent.removed;
            if error.is_none() {
                info.last_synced_at = Some(Utc::now());
            }
            if all_there {
                info.last_error = None;
            }
        }
        // One of the two ends each batch: the app waits for it.
        match error {
            Some(e) => self.error(&e),
            None => self.emit(
                "file.sync.synced",
                json!({ "pushed": sent.pushed, "removed": sent.removed }),
            ),
        }
    }

    /// Adds an event's paths to the pending batch (a rescan request
    /// re-copies the whole folder).
    fn note(&self, ev: &notify::Event, pending: &mut Debouncer) {
        if matches!(ev.kind, notify::EventKind::Access(_)) {
            return;
        }
        let now = Instant::now();
        if ev.need_rescan() {
            pending.add(PathBuf::new(), now);
        }
        for path in &ev.paths {
            // The folder itself only counts through a rescan: re-copying
            // everything for its own metadata would be a waste.
            if let Ok(rel) = path.strip_prefix(&self.root)
                && !rel.as_os_str().is_empty()
                && !self.ignore.skips(rel)
            {
                pending.add(rel.to_path_buf(), now);
            }
        }
    }

    /// Mirrors a batch of changed paths; `None` when there was nothing to do
    /// (a temporary file came and went).
    async fn apply(
        &self,
        changed: &BTreeSet<PathBuf>,
        overwrite: &BTreeSet<PathBuf>,
    ) -> Option<Sent> {
        let ops = plan::plan(changed, &self.ignore, |r| plan::probe(&self.root, r));
        if ops.is_empty() {
            return None;
        }
        self.set_state(SyncState::Syncing);
        let removed = ops.iter().filter(|o| matches!(o, Op::Remove(_))).count() as u64;
        let mut mkdirs = Vec::new();
        let mut batches = plan::file_batches(&self.root, &ops);
        // Folders that can't be scanned: only they fail, not the batch.
        let mut unscanned = Failed::default();
        let mut scan_error = None;
        for o in &ops {
            if let Op::PushDir(rel) = o {
                let (root, dir, ignore, max) = (
                    self.root.clone(),
                    rel.clone(),
                    self.ignore.clone(),
                    self.max_files,
                );
                let scanned =
                    tokio::task::spawn_blocking(move || plan::scan(&root, &dir, &ignore, max))
                        .await
                        .map_err(|e| JidrError::unexpected(format!("scanning: {e}")))
                        .and_then(|m| m);
                let m = match scanned {
                    Ok(m) => m,
                    Err(e) => {
                        scan_error.get_or_insert(e.message);
                        unscanned.paths.insert(rel.clone());
                        let inside = overwrite.iter().filter(|o| o.starts_with(rel));
                        unscanned.overwrite.extend(inside.cloned());
                        continue;
                    }
                };
                mkdirs.extend(m.mkdirs);
                // A folder event is often only its metadata changing, or a
                // rescan: send just what is newer than the device's copy
                // (adb push keeps modification times). Not when a copy into
                // it failed that must overwrite.
                let newer_only = !overwrite.iter().any(|o| o.starts_with(rel));
                batches.extend(m.batches.into_iter().map(|b| Batch { newer_only, ..b }));
            }
        }
        let mut sent = match self.prepare(&ops, &mkdirs, &mut batches).await {
            Ok(prepared) => {
                let kept = prepared.failed.paths.iter();
                let kept = kept.filter(|p| ops.contains(&Op::Remove((*p).clone())));
                let removed = removed - kept.count() as u64;
                let sent = Sent {
                    removed,
                    ..prepared
                };
                self.run_batches(&batches, Phase::Change, sent).await
            }
            Err(error) => Sent {
                failed: unsent(&self.root, changed, overwrite),
                error: Some(error),
                ..Default::default()
            },
        };
        sent.failed.extend(unscanned);
        sent.error = sent.error.or(scan_error);
        Some(sent)
    }

    /// The first copy.
    async fn mirror(&self, m: &Mirror) -> Sent {
        let mut batches = m.batches.clone();
        match self.prepare(&[], &m.mkdirs, &mut batches).await {
            Ok(sent) => self.run_batches(&batches, Phase::Mirror, sent).await,
            Err(error) => {
                // The empty path: the whole folder, over whatever the device has.
                let all = BTreeSet::from([PathBuf::new()]);
                Sent {
                    failed: unsent(&self.root, &all, &all),
                    error: Some(error),
                    ..Default::default()
                }
            }
        }
    }

    /// Readies the device for `batches`: removes what `ops` say and makes the
    /// folders. When that fails, each command runs by itself and what still
    /// isn't as it should be is taken out of `batches`, as [`Sent::failed`]:
    /// a path the device never takes holds up nothing else. `Err` when the
    /// device can't even tell; then nothing must be pushed.
    async fn prepare(
        &self,
        ops: &[Op],
        mkdirs: &[PathBuf],
        batches: &mut Vec<Batch>,
    ) -> Result<Sent, String> {
        let limit = plan::SCRIPT_LIMIT / 2;
        let commands = plan::prepare(&self.remote, ops, mkdirs, limit);
        if self.run_scripts(&commands).await?.is_ok() {
            return Ok(Sent::default());
        }
        // `rm` and `mkdir` say why on stderr, which isn't in the answer.
        let alone: Vec<String> = plan::prepare(&self.remote, ops, mkdirs, 0)
            .iter()
            .map(|c| format!("{c} 2>&1 || :"))
            .collect();
        let why = self.run_scripts(&alone).await??;
        let needs = plan::needs(ops, mkdirs, batches);
        let checks = plan::checks(&self.remote, &needs);
        let unmet: Vec<Need> = self
            .run_scripts(&checks)
            .await??
            .lines()
            .filter_map(|l| needs.get(l.trim().parse::<usize>().ok()?).cloned())
            .collect();
        if unmet.is_empty() {
            return Ok(Sent::default());
        }
        let why = why.lines().find(|l| !l.trim().is_empty());
        Ok(Sent {
            failed: hold_back(&self.root, &unmet, ops, batches),
            error: Some(self.unprepared(why.unwrap_or_default())),
            ..Default::default()
        })
    }

    /// What the device printed for `commands`, or the error of the script that
    /// failed; the outer `Err` when adb can't reach the device.
    async fn run_scripts(&self, commands: &[String]) -> Result<Result<String, String>, String> {
        let mut said = String::new();
        for script in plan::scripts(commands, plan::SCRIPT_LIMIT) {
            match self.adb.shell_status(&script).await {
                Ok((0, out)) => said.push_str(&out),
                Ok((_, out)) => return Ok(Err(self.unprepared(&out))),
                Err(e) => return Err(e.message),
            }
        }
        Ok(Ok(said))
    }

    fn unprepared(&self, why: &str) -> String {
        let why = match why.trim() {
            "" => "adb gave no reason",
            why => why,
        };
        format!("preparing {} on the device failed: {why}", self.remote)
    }

    /// Runs the pushes, reporting progress, and adds what they did to `sent`.
    /// A push that fails doesn't stop the others, unless [`GIVE_UP_AFTER`] in
    /// a row do or adb can't reach the device.
    async fn run_batches(&self, batches: &[Batch], phase: Phase, mut sent: Sent) -> Sent {
        let total: u64 = batches.iter().map(|b| b.files).sum();
        let mut done = 0;
        let mut in_a_row = 0;
        for b in batches {
            let dest = format!("{}/", plan::remote_path(&self.remote, &b.dir));
            // The sources that aren't on the device, and whether each was tried.
            let mut lost: Vec<(&PathBuf, bool)> = Vec::new();
            for chunk in b.sources.chunks(plan::PUSH_CHUNK) {
                if in_a_row >= GIVE_UP_AFTER {
                    lost.extend(chunk.iter().map(|s| (s, false)));
                    continue;
                }
                let Err(e) = self.adb.push_many(chunk, &dest, b.newer_only).await else {
                    in_a_row = 0;
                    continue;
                };
                let refused = e.code == ErrorCode::Sdk;
                sent.error.get_or_insert(e.message);
                if !refused {
                    // A timeout or a lost device: every other push would fail too.
                    in_a_row = GIVE_UP_AFTER;
                    lost.extend(chunk.iter().map(|s| (s, true)));
                    continue;
                }
                if chunk.len() == 1 {
                    in_a_row += 1;
                    lost.extend(chunk.iter().map(|s| (s, true)));
                    continue;
                }
                // adb stops at the first file it can't copy, so send the
                // chunk's sources one by one.
                for source in chunk {
                    if in_a_row >= GIVE_UP_AFTER {
                        lost.push((source, false));
                        continue;
                    }
                    let one = std::slice::from_ref(source);
                    if self.adb.push_many(one, &dest, b.newer_only).await.is_ok() {
                        in_a_row = 0;
                    } else {
                        in_a_row += 1;
                        lost.push((source, true));
                    }
                }
            }
            let mut lost_files = 0;
            for (source, tried) in lost {
                let Ok(rel) = source.strip_prefix(&self.root) else {
                    continue;
                };
                lost_files += if source.is_dir() {
                    let (root, dir, ignore, max) = (
                        self.root.clone(),
                        rel.to_path_buf(),
                        self.ignore.clone(),
                        self.max_files,
                    );
                    tokio::task::spawn_blocking(move || plan::scan(&root, &dir, &ignore, max))
                        .await
                        .map_or(0, |m| m.map_or(0, |m| m.files))
                } else {
                    1
                };
                sent.failed.paths.insert(rel.to_path_buf());
                if !tried {
                    sent.failed.untried.insert(rel.to_path_buf());
                }
                if !b.newer_only {
                    sent.failed.overwrite.insert(rel.to_path_buf());
                }
            }
            done += b.files.saturating_sub(lost_files);
            self.emit(
                "file.sync.progress",
                json!({ "phase": phase, "done": done, "total": total }),
            );
        }
        sent.pushed = done;
        sent
    }

    fn set_state(&self, s: SyncState) {
        lock(&self.info).state = s;
    }

    /// Reports a failure; the sync keeps watching.
    fn error(&self, message: &str) {
        let before = lock(&self.info).last_error.replace(message.to_string());
        let mut data = json!({ "error": message });
        if before.as_deref() == Some(message) {
            // A file that never copies fails at each retry.
            tracing::debug!(sync = %self.id, "file.sync: {message}");
            data["repeated"] = json!(true);
        } else {
            tracing::warn!(sync = %self.id, "file.sync: {message}");
        }
        self.emit("file.sync.error", data);
    }

    fn emit(&self, topic: &str, mut data: Value) {
        if let Some(state) = self.state.upgrade() {
            data["id"] = json!(self.id);
            data["device"] = json!(self.device);
            state.emit(topic, data);
        }
    }

    /// Ends this sync from inside its task, once its watcher is dropped
    /// (the task isn't aborted: it returns right after).
    async fn stop(&self, reason: StopReason) {
        let (Some(syncs), Some(state)) = (self.syncs.upgrade(), self.state.upgrade()) else {
            return;
        };
        let staged = {
            let mut syncs = lock(&syncs);
            if syncs.remove(&self.id).is_none() {
                return;
            }
            self.staging.forget(self.id)
        };
        teardown(&self.staging, self.id, staged).await;
        state.emit(
            "file.sync.stopped",
            json!({ "id": self.id, "device": self.device, "reason": reason }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_deletions_go_with_the_folder_they_are_in() {
        let set = |l: &[&str]| -> BTreeSet<PathBuf> { l.iter().map(PathBuf::from).collect() };
        let mut failed = Failed {
            paths: set(&["d/old.js", "d/big.bin", "e/old.js"]),
            overwrite: set(&["d/big.bin"]),
            untried: set(&["e/old.js"]),
        };
        let gone = |p: &Path| p.ends_with("old.js");
        assert_eq!(
            failed.deletions_in(&set(&["d"]), gone),
            [Path::new("d/old.js")]
        );
        assert_eq!(
            failed.deletions_in(&set(&["d/old.js"]), gone),
            [] as [&Path; 0]
        );
        // Untried ones first; then all.
        assert_eq!(failed.next(), set(&["e/old.js"]));
        failed.update(&set(&["d", "e/old.js"]), Failed::default());
        assert!(failed.next().is_empty() && failed.overwrite.is_empty());
    }

    #[test]
    fn only_what_is_not_ready_is_held_back() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let set = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<BTreeSet<_>>();
        let batch = |dir: &str, files: &[&str], newer_only| Batch {
            dir: dir.into(),
            sources: files.iter().map(|f| root.join(f)).collect(),
            files: files.len() as u64,
            newer_only,
        };
        let ops = [
            Op::Remove("old".into()),
            Op::PushFile("a".into()),
            Op::PushFile("b".into()),
            Op::PushFile("bad/c".into()),
            Op::PushDir("d".into()),
            Op::PushDir("e".into()),
        ];
        let mut batches = vec![
            batch("", &["a", "b"], false),
            batch("bad", &["bad/c"], false),
            batch("d", &["d/1", "d/2"], true),
            batch("e", &["e/1"], false),
            batch("e/ok", &["e/ok/1"], false),
        ];
        let unmet = [
            Need::Gone("old".into()),
            Need::NoFolder("a".into()),
            Need::Folder("bad".into()),
            Need::Folder("d".into()),
            Need::Folder("e".into()),
        ];
        let failed = hold_back(root, &unmet, &ops, &mut batches);
        assert_eq!(
            batches,
            [batch("", &["b"], false), batch("e/ok", &["e/ok/1"], false)]
        );
        assert_eq!(failed.paths, set(&["old", "a", "bad/c", "d", "e"]));
        assert_eq!(failed.overwrite, set(&["a", "bad/c", "e"]));
        assert!(failed.untried.is_empty());
    }

    #[test]
    fn unsent_files_must_overwrite_later() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("d/sub")).unwrap();
        std::fs::write(tmp.path().join("d/f"), "1").unwrap();
        let set = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<BTreeSet<_>>();
        let changed = set(&["d/f", "d/gone", "d/sub"]);
        let failed = unsent(tmp.path(), &changed, &set(&["d/sub/x"]));
        assert_eq!(failed.paths, changed);
        assert_eq!(failed.overwrite, set(&["d/f", "d/sub/x"]));
    }

    #[test]
    fn overlapping_device_folders() {
        assert!(overlaps("/sdcard/a", "/sdcard/a"));
        assert!(overlaps("/sdcard/a", "/sdcard/a/b"));
        assert!(overlaps("/sdcard/a/b", "/sdcard/a"));
        assert!(!overlaps("/sdcard/a", "/sdcard/ab"));
        assert!(!overlaps("/sdcard/a", "/sdcard/b"));
    }

    fn staged(conn: u64) -> StagedSync {
        StagedSync {
            connection: conn,
            folder: PathBuf::from("/nowhere"),
            client: Some("ssh:10.0.0.2".into()),
            device: Uuid::nil(),
        }
    }

    /// ST-15 / CR-2: a connection that closes while its remote start runs
    /// keeps that start from registering a staging folder.
    #[test]
    fn a_start_in_flight_when_its_connection_closes_cant_register() {
        let staging = Staging::default();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());

        let first = staging.begin(7);
        let second = staging.begin(7);
        staging.connection_closed(7);
        assert!(staging.insert(a, staged(7)).is_err());
        assert!(staging.get(a).is_none());
        // Other connections aren't touched.
        staging.insert(b, staged(8)).unwrap();
        // One start ending doesn't clear the mark while another runs.
        drop(first);
        assert!(staging.insert(a, staged(7)).is_err());
        // The last one does.
        drop(second);
        staging.insert(a, staged(7)).unwrap();
        assert_eq!(staging.of_connection(7), vec![a]);
    }

    #[test]
    fn a_close_with_no_start_in_flight_marks_nothing() {
        let staging = Staging::default();
        staging.connection_closed(3);
        let _starting = staging.begin(3);
        staging.insert(Uuid::new_v4(), staged(3)).unwrap();
    }

    #[test]
    fn host_folder_must_be_an_absolute_folder() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("f"), b"x").unwrap();
        assert!(host_folder(Path::new("relative")).is_err());
        assert!(host_folder(&t.path().join("f")).is_err());
        assert!(host_folder(&t.path().join("missing")).is_err());
        assert_eq!(
            host_folder(t.path()).unwrap(),
            std::fs::canonicalize(t.path()).unwrap()
        );
    }
}
