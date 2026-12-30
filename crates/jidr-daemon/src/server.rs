//! JSON-RPC 2.0 over newline-delimited JSON on a Unix socket, or a named
//! pipe on Windows ([`crate::transport`]).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jidr_adb::Adb;
use jidr_core::provider::{
    BytesFn, CallCtx, CommandSpec, DaemonContext, PathDir, PathNote, ProgressFn, parse_params,
};
use jidr_core::rpc::{DIAL_METHOD, DialParams, Notification, PAIR_METHOD};
use jidr_core::{Endpoint, ErrorCode, JidrError, JidrResult, RemotePaths};
use jidr_tls::{PendingLimit, Pin};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::broadcast;
use tokio::sync::{OwnedSemaphorePermit, mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::Daemon;
use crate::audit::{Origin, RemoteConn};
use crate::core_provider::check_logcat_filter;
use crate::idle::Busy;
use crate::pairing;
use crate::rpc::{
    self, HelloParams, HelloResult, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, Request,
    Response, RpcError,
};
use crate::streams::{self, Prepared, STREAM_OPEN};
use crate::tls_listener::UNPAIRED_MAX_LINE;
use crate::transport::{Listener, Reader, Writer};

/// Longest request line we accept (APK paths, not APK bytes, go over the wire).
pub const MAX_LINE: usize = 4 * 1024 * 1024;

/// Starts listening at `endpoint`: a Unix socket (mode 0600, replacing a
/// stale one) or an owner-only named pipe on Windows. Fails with `busy` if
/// another daemon is listening.
pub fn bind(endpoint: &Endpoint) -> JidrResult<Listener> {
    Listener::bind(endpoint)
}

/// The answer to an unpaired TLS key's first request (D57).
fn not_paired() -> JidrError {
    JidrError::usage(
        "this client's key is not paired with the server; pair it with `jidr server pair` on the server",
    )
    .with_data(json!({ "reason": "not_paired" }))
}

/// How long the writer of a revoked or an unpaired connection may take to
/// send what is queued (its last answer) before it is stopped (D57).
const UNPAIRED_FLUSH: Duration = Duration::from_millis(500);

/// The key of a paired TLS connection (D57).
fn paired_key(remote: Option<&RemoteConn>) -> Option<Pin> {
    match remote.map(|r| &r.origin) {
        Some(Origin::Tls {
            pin,
            client: Some(_),
            ..
        }) => Some(*pin),
        _ => None,
    }
}

/// Resolves once `server.revoke` has unpaired the connection's key; never
/// on a connection without a key.
async fn revoked(signal: &mut Option<watch::Receiver<bool>>) {
    if let Some(rx) = signal
        && rx.wait_for(|r| *r).await.is_ok()
    {
        return;
    }
    std::future::pending().await
}

fn line(v: &impl serde::Serialize) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"encoding failed"}}"#.into()
    })
}

/// The request on a line, or the answer that says why it isn't one.
fn parse_request(text: &str) -> Result<Request, Box<Response>> {
    let refuse = |id, code, why: String| Box::new(Response::err(id, RpcError::new(code, why)));
    let value: Value = serde_json::from_str(text)
        .map_err(|e| refuse(Value::Null, PARSE_ERROR, format!("parse error: {e}")))?;
    let id = value.get("id").cloned().unwrap_or(Value::Null);
    match serde_json::from_value::<Request>(value) {
        Ok(r) if r.jsonrpc == "2.0" => Ok(r),
        Ok(_) => Err(refuse(
            id,
            INVALID_REQUEST,
            "jsonrpc must be \"2.0\"".into(),
        )),
        Err(e) => Err(refuse(id, INVALID_REQUEST, format!("invalid request: {e}"))),
    }
}

/// Serves one connection. `origin` is `None` on the daemon's socket, where
/// a `dial` line may mark the connection remote; a transport that already
/// knows the origin (the TLS listener, D57) passes it, and the connection
/// starts out remote. `slot` is an unpaired TLS connection's place among
/// the listener's unpaired connections, given back when it pairs or its
/// writer has ended. `pending` is a TLS connection's limit on unacknowledged
/// data, lifted when it turns into a stream.
pub(crate) async fn handle_connection(
    daemon: Arc<Daemon>,
    r: Reader,
    mut w: Writer,
    origin: Option<Origin>,
    mut slot: Option<OwnedSemaphorePermit>,
    mut pending: Option<PendingLimit>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let mut writer = tokio::spawn(async move {
        while let Some(mut l) = rx.recv().await {
            l.push('\n');
            // Flushed, so a TLS stream doesn't keep the line buffered.
            if w.write_all(l.as_bytes()).await.is_err() || w.flush().await.is_err() {
                break;
            }
        }
        // Handed back so `stream.open` can carry on writing frames.
        w
    });
    let conn = daemon.client_connected();
    let hello = Arc::new(AtomicBool::new(false));
    // A TLS key that isn't paired (D57): small lines, a deadline, and only
    // `pair` keeps the connection open.
    let mut unpaired = matches!(origin, Some(Origin::Tls { client: None, .. }));
    let mut max_line = if unpaired {
        UNPAIRED_MAX_LINE
    } else {
        MAX_LINE
    };
    let deadline = tokio::time::Instant::now() + daemon.tls.limits.pair_timeout;
    // Set by a `dial` line before anything else (D53), or by the transport.
    let mut remote: Option<Arc<RemoteConn>> = origin.map(|o| Arc::new(RemoteConn::new(o)));
    if remote.is_some() {
        daemon.remote_connected();
    }
    // A paired TLS connection's key, and the signal `server.revoke` sets to
    // close it (D57).
    let mut key = paired_key(remote.as_deref());
    let mut revoke = key.map(|pin| daemon.tls.paired.connect(conn, pin));
    // Set once the key is unpaired: the connection closes and none of its
    // requests outlive it.
    let mut unpaired_now = false;
    // Requests in flight, so a revoke can stop them.
    let mut requests = JoinSet::new();
    // True once any request line has been read: `dial` is too late.
    let mut started = false;
    let mut subscription: Option<JoinHandle<()>> = None;
    let mut closing = daemon.closing.subscribe();
    let mut streams: Vec<JoinHandle<()>> = Vec::new();
    // Requests after `hello`: `stream.open` must be the first.
    let mut since_hello = 0u32;
    // Set by a successful `stream.open`: the loop ends and the stream runs.
    let mut opened: Option<Prepared> = None;
    let mut reader = BufReader::new(r);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let mut limited = tokio::io::AsyncReadExt::take(&mut reader, max_line as u64 + 1);
        let read = limited.read_until(b'\n', &mut buf);
        let n = tokio::select! {
            r = read => match r {
                Ok(n) => n,
                Err(_) => break,
            },
            _ = closing.wait_for(|c| *c) => break,
            _ = tokio::time::sleep_until(deadline), if unpaired => break,
            () = revoked(&mut revoke) => {
                unpaired_now = true;
                break;
            }
        };
        if n == 0 {
            break;
        }
        if buf.len() > max_line {
            let _ = tx.send(line(&Response::err(
                Value::Null,
                RpcError::new(INVALID_REQUEST, "request line too long"),
            )));
            break;
        }
        let text = String::from_utf8_lossy(&buf);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let req = match parse_request(text) {
            Ok(r) => r,
            Err(resp) => {
                let _ = tx.send(line(&resp));
                // An unpaired peer gets one answer, so it can't queue them.
                if unpaired {
                    break;
                }
                continue;
            }
        };
        if req.method == DIAL_METHOD {
            // A notification: there is no `id` to answer a bad one with, so
            // a second `dial`, a late one or one with an `id` closes the
            // connection.
            let source = if req.id.is_some() || started || remote.is_some() {
                None
            } else {
                serde_json::from_value::<DialParams>(match req.params {
                    Value::Null => json!({}),
                    p => p,
                })
                .ok()
            };
            let Some(source) = source else {
                break;
            };
            remote = Some(Arc::new(RemoteConn::new(Origin::Ssh(source))));
            daemon.remote_connected();
            continue;
        }
        if unpaired {
            // Before `daemon.shutdown`, `hello` and every connection-scoped
            // method (D57).
            let id = req.id.clone().unwrap_or(Value::Null);
            if req.method == PAIR_METHOD
                && let Some(r) = remote.as_deref()
            {
                match pairing::pair(&daemon, conn, r, req.params) {
                    Ok((name, paired)) => {
                        // Paired: a remote connection like any other, with
                        // its unpaired slot given back and the full line
                        // length.
                        key = paired_key(Some(&paired));
                        revoke = key.map(|pin| daemon.tls.paired.connect(conn, pin));
                        remote = Some(Arc::new(paired));
                        unpaired = false;
                        max_line = MAX_LINE;
                        drop(slot.take());
                        let _ = tx.send(line(&Response::ok(id, json!({ "name": name }))));
                        continue;
                    }
                    Err(e) => {
                        let _ = tx.send(line(&Response::err(id, RpcError::from_jidr(&e))));
                        break;
                    }
                }
            }
            let _ = tx.send(line(&Response::err(id, RpcError::from_jidr(&not_paired()))));
            break;
        }
        // Every request of a paired key checks it is still paired, so none
        // runs after `server.revoke` (D57).
        if let Some(pin) = key
            && daemon.tls.paired.lookup(&pin).is_none()
        {
            let id = req.id.clone().unwrap_or(Value::Null);
            let _ = tx.send(line(&Response::err(id, RpcError::from_jidr(&not_paired()))));
            unpaired_now = true;
            break;
        }
        started = true;
        let Some(id) = req.id.clone() else {
            // Notifications from clients have no meaning here.
            continue;
        };
        if req.method == PAIR_METHOD {
            // A paired key gets a reason, so a client that lost its host can
            // tell it from a refusal and carry on (D57). Its token is spent
            // all the same (TL-26).
            let e = if key.is_some() {
                if pairing::spend(&daemon, req.params) {
                    tracing::info!("a paired TLS client sent a pairing token; the token is spent");
                }
                JidrError::usage("this client's key is already paired with the server")
                    .with_data(json!({ "reason": "already_paired" }))
            } else {
                JidrError::usage("pair is only for a TLS connection whose key isn't paired yet")
            };
            let _ = tx.send(line(&Response::err(id, RpcError::from_jidr(&e))));
            continue;
        }
        if req.method == "daemon.shutdown" {
            // Allowed before hello, so a newer client can replace a stale
            // daemon. Running emulators keep running and are re-adopted.
            if remote.is_some() {
                let _ = tx.send(line(&Response::err(
                    id,
                    RpcError::from_jidr(&JidrError::usage(
                        "daemon.shutdown is not available on remote connections",
                    )),
                )));
                continue;
            }
            let _ = tx.send(line(&Response::ok(id, json!({ "stopping": true }))));
            daemon.stop.notify_one();
            continue;
        }
        if req.method == "hello" {
            if hello.load(Ordering::Relaxed) {
                since_hello += 1;
            }
            let resp = match daemon.hello(req.params, conn, remote.as_deref()) {
                Ok(r) => {
                    hello.store(true, Ordering::Relaxed);
                    Response::ok(id, r)
                }
                Err(e) => Response::err(id, RpcError::from_jidr(&e)),
            };
            let _ = tx.send(line(&resp));
            continue;
        }
        if !hello.load(Ordering::Relaxed) {
            let _ = tx.send(line(&Response::err(
                id,
                RpcError::new(INVALID_REQUEST, "call hello first"),
            )));
            continue;
        }
        if req.method == STREAM_OPEN {
            if since_hello > 0 {
                let _ = tx.send(line(&Response::err(
                    id,
                    RpcError::from_jidr(&JidrError::usage(
                        "stream.open must be the first request after hello",
                    )),
                )));
                since_hello += 1;
                continue;
            }
            since_hello += 1;
            match daemon
                .stream_prepare(conn, remote.as_deref(), req.params)
                .await
            {
                Ok((result, prepared)) => {
                    let resp = Response::ok(id, serde_json::to_value(result).unwrap_or_default());
                    let _ = tx.send(line(&resp));
                    opened = Some(prepared);
                    // A person may pause what reads a stream (`| less`).
                    if let Some(Err(e)) = pending.take().map(PendingLimit::lift) {
                        tracing::warn!("a stream keeps its limit on unacknowledged data: {e}");
                    }
                    break;
                }
                Err(e) => {
                    let _ = tx.send(line(&Response::err(id, RpcError::from_jidr(&e))));
                    continue;
                }
            }
        }
        since_hello += 1;
        // Connection-scoped streams.
        let stream = match req.method.as_str() {
            "events.subscribe" => Some(daemon.subscribe(req.params.clone(), tx.clone())),
            "logcat.follow" => Some(daemon.logcat_follow(req.params.clone(), tx.clone()).await),
            _ => None,
        };
        if let Some(started) = stream {
            let resp = match started {
                Ok((result, task)) => {
                    if req.method == "events.subscribe" {
                        // A new subscription replaces the previous filter.
                        if let Some(old) = subscription.replace(task) {
                            old.abort();
                        }
                    } else {
                        streams.push(task);
                    }
                    Response::ok(id, result)
                }
                Err(e) => Response::err(id, RpcError::from_jidr(&e)),
            };
            let _ = tx.send(line(&resp));
            continue;
        }
        let (daemon, tx, remote) = (daemon.clone(), tx.clone(), remote.clone());
        // Finished requests are let go.
        while requests.try_join_next().is_some() {}
        requests.spawn(async move {
            let resp = daemon
                .dispatch(conn, remote, id, req.method, req.params)
                .await;
            let _ = tx.send(line(&resp));
        });
    }
    for t in streams.into_iter().chain(subscription) {
        t.abort();
    }
    drop(tx);
    if unpaired_now {
        requests.abort_all();
    }
    // The writer ends once every request in flight has answered. A revoked
    // key's connection doesn't wait for them: its requests and its writer
    // are stopped, after a moment to send a `not_paired` answer (D57). A key
    // that never paired gets the same moment.
    let limited = unpaired || unpaired_now;
    let written = tokio::select! {
        w = &mut writer => w.ok(),
        () = revoked(&mut revoke), if !unpaired_now => None,
        () = tokio::time::sleep(UNPAIRED_FLUSH), if limited => None,
    };
    if written.is_none() {
        requests.abort_all();
        writer.abort();
        // The slot stands for what the connection holds, so it is given back
        // only once the queue is gone.
        if slot.is_some() && !writer.is_finished() {
            let _ = writer.await;
        }
    } else {
        // Not revoked: requests still in flight run to completion even when
        // the writer stopped early (the peer went away), as they always did.
        requests.detach_all();
    }
    drop(slot);
    // The writer has flushed every line, `stream.open`'s answer included.
    if let (Some(mut w), Some(prepared)) = (written, opened) {
        // Inline, so the connection counts as open until the stream ends
        // or the key is revoked.
        tokio::select! {
            () = streams::serve(prepared, &mut reader, &mut w, &mut closing) => {}
            () = revoked(&mut revoke) => {}
        }
    }
    if key.is_some() {
        daemon.tls.paired.disconnect(conn);
    }
    if remote.is_some() {
        daemon.remote_disconnected();
    }
    daemon.client_disconnected(conn);
}

impl Daemon {
    /// `hello`. A local client must run the daemon's release; a remote one
    /// (after `dial`) only has to speak its protocol (D53).
    fn hello(&self, params: Value, conn: u64, remote: Option<&RemoteConn>) -> JidrResult<Value> {
        let p: HelloParams = jidr_core::provider::parse_params(params)?;
        match (remote, p.protocol.as_deref()) {
            (Some(_), Some(protocol)) if protocol != rpc::PROTOCOL_VERSION => {
                return Err(JidrError::new(
                    ErrorCode::DaemonStale,
                    format!(
                        "the server speaks protocol {} but this client speaks {protocol}; update the older side",
                        rpc::PROTOCOL_VERSION
                    ),
                )
                .with_data(json!({
                    "remote": true,
                    "daemon_version": self.version,
                    "client_version": p.version,
                    "daemon_protocol": rpc::PROTOCOL_VERSION,
                    "client_protocol": protocol,
                })));
            }
            // A remote client that names a matching protocol may run another
            // release; one that doesn't name any is held to the release.
            (Some(_), Some(_)) => {}
            _ if p.version != self.version => {
                return Err(JidrError::new(
                    ErrorCode::DaemonStale,
                    format!(
                        "the running daemon is {} but this client is {}; restart the daemon",
                        self.version, p.version
                    ),
                )
                .with_data(json!({
                    "daemon_version": self.version,
                    "client_version": p.version,
                    "remote": remote.is_some(),
                })));
            }
            _ => {}
        }
        if let Some(pin) = paired_key(remote) {
            self.tls.paired.seen(&pin, chrono::Utc::now());
        }
        if let Some(r) = remote {
            // Only the first `hello` is a new connection for the audit log.
            if r.client.set(p.client.unwrap_or_default()).is_ok() {
                self.audit.connection(conn, r);
            }
        }
        serde_json::to_value(HelloResult {
            version: self.version.clone(),
            protocol: rpc::PROTOCOL_VERSION.into(),
            pid: std::process::id(),
            host: Some(self.host.clone()),
        })
        .map_err(|e| JidrError::unexpected(e.to_string()))
    }

    /// The rules for a remote connection (D53): a command whose paths are
    /// folders on this machine (`file.sync.start`) can't name one, and with
    /// `remote_paths: confined` every declared path param must be inside the
    /// transfers folder.
    fn confine(&self, spec: &CommandSpec, params: &Value) -> JidrResult<()> {
        let names_a_path = || {
            spec.paths
                .keys()
                .any(|p| params.get(p).is_some_and(|v| !v.is_null()))
        };
        if spec.path_note == Some(PathNote::LocalFolder) && names_a_path() {
            return Err(JidrError::usage(format!(
                "{} is not available on remote hosts yet",
                spec.id
            )));
        }
        if self.state.settings().remote_paths != RemotePaths::Confined {
            return Ok(());
        }
        let dir = self.state.paths.transfers_dir();
        for param in spec.paths.keys() {
            let entries = match params.get(param) {
                Some(Value::Array(a)) => a.iter().collect(),
                Some(v) if !v.is_null() => vec![v],
                _ => continue,
            };
            for path in entries.into_iter().filter_map(Value::as_str) {
                if !crate::transfers::is_inside(&dir, Path::new(path)) {
                    return Err(JidrError::usage(format!(
                        "{param} must be a file in the transfers folder on this host; upload it with transfer.upload"
                    ))
                    .with_data(json!({ "param": param, "reason": "outside_transfers" })));
                }
                if spec.paths.get(param) == Some(&PathDir::Out)
                    && crate::transfers::is_reserved(&dir, Path::new(path))
                {
                    return Err(JidrError::usage(format!(
                        "{param} can't be a <sha256> folder, a .part file or the sync folder of the transfers folder; those belong to transfer.upload and remote syncs"
                    ))
                    .with_data(json!({ "param": param, "reason": "reserved" })));
                }
            }
        }
        Ok(())
    }

    /// Runs one request.
    pub(crate) async fn dispatch(
        self: &Arc<Self>,
        conn: u64,
        remote: Option<Arc<RemoteConn>>,
        id: Value,
        method: String,
        params: Value,
    ) -> Response {
        if method == "commands.list" {
            return Response::ok(
                id,
                serde_json::to_value(self.registry.list()).unwrap_or(Value::Null),
            );
        }
        let Some((provider, spec)) = self.registry.get(&method) else {
            return Response::err(
                id,
                RpcError::new(METHOD_NOT_FOUND, format!("unknown method {method}")),
            );
        };
        let (provider, spec) = (provider.clone(), spec.clone());
        // Set when the audit log only counted the command: who ran what, in
        // case it needs a line of its own after all.
        let counted = match &remote {
            Some(r) if spec.destructive => self
                .audit_command(conn, r, &method, &params)
                .then(|| (r.clone(), method.clone())),
            _ => None,
        };
        let is_remote = remote.is_some();
        let client = remote.as_deref().map(RemoteConn::identity);
        // A confined connection's outputs with no `path` land in the
        // transfers folder (D53).
        let capture = (is_remote && self.state.settings().remote_paths == RemotePaths::Confined)
            .then(|| self.state.paths.transfers_dir());
        if let Some(dir) = &capture {
            let _ = crate::transfers::create_dir(dir);
        }
        // Any command naming a device is activity on it (auto-hibernate).
        let mut named = None;
        if let Some(sel) = params.get("device").and_then(Value::as_str)
            && let Ok(d) = self.state.device(sel).await
        {
            self.state.touch(d.id);
            named = Some(d.id);
        }
        let result: JidrResult<Value> = async {
            crate::validate::validate(&spec.params, &params)?;
            if is_remote {
                self.confine(&spec, &params)?;
            }
            let (guard, device) = if spec.locks_device {
                let selector = params
                    .get("device")
                    .and_then(Value::as_str)
                    .ok_or_else(|| JidrError::usage("invalid params: missing field `device`"))?;
                let device = self.state.device(selector).await?;
                let guard = self
                    .state
                    .locks
                    .try_lock(device.id, &device.name, &method, None)?;
                (Some(guard), Some(device.id))
            } else {
                (None, None)
            };
            let daemon: Arc<dyn DaemonContext> = self.state.clone();
            if !spec.long_running {
                return provider
                    .call(
                        &CallCtx::new(daemon)
                            .on_connection(conn)
                            .remote(is_remote)
                            .from_client(client)
                            .capture_folder(capture),
                        &method,
                        params,
                    )
                    .await;
            }
            // Long-running: answer now with the job; the lock moves into it.
            let (job, cancel) = self.jobs.create(&method, device);
            if let Some(d) = device {
                self.state.locks.set_job(d, job);
            }
            let (jobs, events) = (self.jobs.clone(), daemon.clone());
            let progress: ProgressFn = Arc::new(move |fraction, message| {
                jobs.progress(job, fraction, message);
                events.emit(
                    "job.progress",
                    json!({ "job": job, "progress": fraction, "message": message }),
                );
            });
            let (jobs, events) = (self.jobs.clone(), daemon.clone());
            let due = crate::jobs::DownloadEvents::default();
            let bytes: BytesFn = Arc::new(move |fraction, message, done, total| {
                // The job itself always has the latest numbers.
                jobs.progress_bytes(job, fraction, message, done, total);
                if !due.due(message, done, total, std::time::Instant::now()) {
                    return;
                }
                events.emit(
                    "job.progress",
                    json!({
                        "job": job,
                        "progress": fraction,
                        "message": message,
                        "bytes": { "done": done, "total": total },
                    }),
                );
            });
            let ctx = CallCtx {
                daemon: daemon.clone(),
                progress,
                bytes,
                cancel,
                connection: Some(conn),
                remote: is_remote,
                client,
                capture_folder: capture,
            };
            // A job still running (a recording, a GPS route) keeps its device
            // from auto-hibernating, however long ago the command arrived.
            let busy = named.map(|id| Busy::new(self.state.clone(), id));
            let jobs = self.jobs.clone();
            daemon.emit(
                "job.started",
                json!({ "job": job, "kind": method, "device": device }),
            );
            tokio::spawn(async move {
                let _guard = guard;
                let call = async {
                    // Released before the job is reported as ended.
                    let _busy = busy;
                    provider.call(&ctx, &method, params).await
                };
                crate::jobs::run_job(jobs, daemon, job, call).await;
            });
            Ok(json!({ "job": job, "pending": true }))
        }
        .await;
        match result {
            Ok(v) => Response::ok(id, v),
            Err(e) => {
                // Refused after all (the sync ended meanwhile, or the file
                // can't be deleted): a line of its own.
                if e.code != ErrorCode::NotFound
                    && let Some((r, method)) = &counted
                {
                    self.audit.command(conn, r, method);
                }
                Response::err(id, RpcError::from_jidr(&e))
            }
        }
    }

    /// Audits a destructive command of a remote connection, before it runs.
    /// `true` when it was only counted: a delete in the staging folder of
    /// the connection's own sync, after another one (#182).
    fn audit_command(
        &self,
        conn: u64,
        remote: &Arc<RemoteConn>,
        method: &str,
        params: &Value,
    ) -> bool {
        let sync = (method == "transfer.delete")
            .then(|| {
                let dir = self.state.paths.transfers_dir();
                crate::transfers::own_staging_delete(&dir, conn, &self.staging, params)
            })
            .flatten();
        match sync {
            Some(sync) => self.audit.staging_delete(conn, remote, method, sync),
            None => {
                self.audit.command(conn, remote, method);
                false
            }
        }
    }

    /// `events.subscribe {topics}`: forwards matching events to this connection.
    fn subscribe(
        &self,
        params: Value,
        tx: mpsc::UnboundedSender<String>,
    ) -> JidrResult<(Value, JoinHandle<()>)> {
        let p: SubscribeParams = parse_params(params)?;
        let mut rx = self.state.subscribe();
        let topics = p.topics.clone();
        let task = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if topics.is_empty()
                            || topics.iter().any(|t| ev.topic.starts_with(t.as_str()))
                        {
                            let n = Notification::new(
                                rpc::EVENT_METHOD,
                                serde_json::to_value(&ev).unwrap_or(Value::Null),
                            );
                            if tx.send(line(&n)).is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        let n = Notification::new(
                            rpc::EVENT_METHOD,
                            json!({ "topic": "events.lagged", "data": { "missed": n } }),
                        );
                        let _ = tx.send(line(&n));
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Ok((json!({ "subscribed": p.topics }), task))
    }

    /// `logcat.follow {device, filter, lines}`: streams `logcat` events to this connection.
    async fn logcat_follow(
        &self,
        params: Value,
        tx: mpsc::UnboundedSender<String>,
    ) -> JidrResult<(Value, JoinHandle<()>)> {
        let p: LogcatFollowParams = parse_params(params)?;
        check_logcat_filter(&p.filter)?;
        // A Jidr device by name or id, else a ready phone by serial (#92).
        let (adb, id, busy) = match self.state.device(&p.device).await {
            Ok(device) => {
                let info = self.state.connect_info(device.id).await?;
                (
                    Adb::new(info.adb_path).device(info.adb_serial),
                    json!(device.id),
                    Some(Busy::new(self.state.clone(), device.id)),
                )
            }
            Err(e) if e.code == jidr_core::ErrorCode::NotFound => {
                let adb = Adb::new(self.state.adb_path()?);
                let serial = crate::physical::ready_serial(self.state.clone(), &p.device).await?;
                (adb.device(serial.clone()), json!(serial), None)
            }
            Err(e) => return Err(e),
        };
        let mut args = vec!["-v", "threadtime"];
        // `-T`, not `-t`: that one implies `-d` and wouldn't follow.
        let lines = p.lines.map(|n| n.to_string());
        if let Some(n) = &lines {
            args.extend(["-T", n]);
        }
        args.extend(p.filter.iter().map(String::as_str));
        let mut stream = adb.logcat_follow(&args)?;
        let following = id.clone();
        let task = tokio::spawn(async move {
            // Dropped when the follow ends or its connection closes.
            let _busy = busy;
            while let Some(l) = stream.lines.recv().await {
                let ev = json!({ "topic": "logcat", "data": { "device": id, "line": l } });
                if tx
                    .send(line(&Notification::new(rpc::EVENT_METHOD, ev)))
                    .is_err()
                {
                    return stream.stop().await;
                }
            }
            // adb ended by itself: the device stopped, or the phone is gone.
            let (exit_code, stderr) = stream.end().await;
            let ev = json!({ "topic": "logcat.end", "data": { "device": id, "exit_code": exit_code, "stderr": stderr } });
            let _ = tx.send(line(&Notification::new(rpc::EVENT_METHOD, ev)));
        });
        Ok((json!({ "following": following }), task))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubscribeParams {
    /// Topic prefixes, e.g. `["device.", "job."]`; empty = everything.
    #[serde(default)]
    pub topics: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogcatFollowParams {
    pub device: String,
    /// logcat filter specs.
    #[serde(default)]
    pub filter: Vec<String>,
    /// Start with only the last N log lines (default: the whole buffer).
    /// logcat counts them before it applies `filter`.
    #[serde(default)]
    pub lines: Option<u32>,
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Mutex;
    use std::task::{Context, Poll};

    use tokio::io::AsyncWrite;
    use tokio::sync::Semaphore;

    use super::*;

    /// The writer of a peer that never reads. Notes how many slots were free
    /// when it was dropped.
    struct Stuck {
        slots: Arc<Semaphore>,
        free_at_drop: Arc<Mutex<Option<usize>>>,
    }

    impl AsyncWrite for Stuck {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Pending
        }

        fn poll_flush(self: std::pin::Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Pending
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Pending
        }
    }

    impl Drop for Stuck {
        fn drop(&mut self) {
            *self.free_at_drop.lock().unwrap() = Some(self.slots.available_permits());
        }
    }

    /// Regression: an unpaired peer that didn't read its answer kept the
    /// connection's writer for as long as it liked, with its slot already
    /// given back.
    #[tokio::test]
    async fn an_unpaired_peer_that_does_not_read_is_dropped_with_its_slot() {
        let tmp = tempfile::tempdir().unwrap();
        let d = crate::testing::TestDaemon::start(tmp.path()).await.unwrap();
        let slots = Arc::new(Semaphore::new(1));
        let slot = slots.clone().try_acquire_owned().unwrap();
        let free_at_drop = Arc::new(Mutex::new(None));
        let writer = Stuck {
            slots: slots.clone(),
            free_at_drop: free_at_drop.clone(),
        };
        let origin = Origin::Tls {
            peer: "127.0.0.1:1".parse().unwrap(),
            pin: jidr_tls::KeyPair::generate().unwrap().pin(),
            client: None,
        };
        let served = handle_connection(
            d.daemon.clone(),
            Box::new(&b"not json\n"[..]),
            Box::new(writer),
            Some(origin),
            Some(slot),
            None,
        );
        tokio::time::timeout(Duration::from_secs(5), served)
            .await
            .expect("the writer was waited for without a limit");
        assert_eq!(
            *free_at_drop.lock().unwrap(),
            Some(0),
            "slot given back early"
        );
        assert_eq!(slots.available_permits(), 1);
        d.stop().await;
    }
}
