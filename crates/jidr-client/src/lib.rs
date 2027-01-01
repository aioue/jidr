//! Jidr daemon protocol client used by the CLI, the GUI and the MCP server.
//!
//! ```no_run
//! # async fn demo() -> jidr_core::JidrResult<()> {
//! let paths = jidr_core::JidrPaths::discover()?;
//! let client = jidr_client::Client::connect_or_spawn(&paths, "cli", &Default::default()).await?;
//! let devices = client.call("device.list", serde_json::json!({})).await?;
//! let booted = client.run("device.start", serde_json::json!({"device": "Phone"}), |_| {}).await?;
//! # Ok(()) }
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use jidr_core::rpc::{EVENT_METHOD, Event, HelloResult, PAIR_METHOD, PROTOCOL_VERSION, Response};
use jidr_core::stream::StreamOpenParams;
use jidr_core::{Endpoint, ErrorCode, JidrError, JidrPaths, JidrResult, Job, JobState, ResultExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub mod files;
pub mod hosts;
pub mod outline;
pub mod pick;
pub mod placement;
pub mod probe;
pub mod resolve;
pub mod ssh;
pub mod stream;
pub mod sync;
mod tls;
pub mod transport;

/// The client version sent in `hello`; must equal the daemon's.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// How long to wait for a freshly spawned daemon's endpoint.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(15);

/// The first release that has each command a remote server may lack, for
/// [`Client::require_command`]. Commands older than D53 are not listed.
/// `transfer.*`, `simulator.renew` and `stream.open` landed after v0.11.0, so
/// they name the release after it. `stream.open.screen` is `stream.open`'s
/// `kind: "screen"` (#140), which isn't a command of its own.
const FIRST_RELEASE: &[(&str, &str)] = &[
    ("input.tap", "0.11.0"),
    ("input.swipe", "0.11.0"),
    ("input.text", "0.11.0"),
    ("input.screen", "0.11.0"),
    ("ui.dump", "0.11.0"),
    ("simulator.renew", "0.12.0"),
    ("transfer.upload", "0.12.0"),
    ("transfer.write", "0.12.0"),
    ("transfer.finish", "0.12.0"),
    ("transfer.read", "0.12.0"),
    ("transfer.list", "0.12.0"),
    ("transfer.delete", "0.12.0"),
    ("stream.open", "0.12.0"),
    ("transfer.put", "0.12.0"),
    (SCREEN_STREAMS, SCREEN_RELEASE),
];

/// The key of screen streams in [`first_release`].
const SCREEN_STREAMS: &str = "stream.open.screen";
/// The first release with screen streams.
const SCREEN_RELEASE: &str = "0.12.0";

/// The release that first had `command`, when the table knows it.
pub fn first_release(command: &str) -> Option<&'static str> {
    FIRST_RELEASE
        .iter()
        .find(|(c, _)| *c == command)
        .map(|(_, v)| *v)
}

/// Whether the release `server` (`1.2.3`, maybe with a `-pre` or `+build`
/// suffix, which is ignored) comes before `release`. A version that doesn't
/// parse is never older.
fn older_than(server: &str, release: &str) -> bool {
    fn parts(v: &str) -> Option<(u64, u64, u64)> {
        let core = v.split(['-', '+']).next()?;
        let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
        let parsed = (it.next()??, it.next()??, it.next()??);
        it.next().is_none().then_some(parsed)
    }
    matches!((parts(server), parts(release)), (Some(s), Some(r)) if s < r)
}

/// Whether `refusal` of a screen's `stream.open` is what a server without
/// screen streams answers: it has no `stream.open`, or it refuses `codecs`
/// as an unknown field before it reads `kind` (the client always sends
/// `codecs`). Any other refusal (`not_found` for a mistyped device…) is the
/// server's own answer, whatever version it says.
fn refuses_screens(refusal: &JidrError) -> bool {
    is_unknown_method(refusal)
        || (refusal.code == ErrorCode::Usage && refusal.message.contains("unknown field `codecs`"))
}

/// The `daemon_stale` error for a server older than screen streams that
/// refused a screen's `stream.open` as [`refuses_screens`] says.
fn screen_missing(server: &str, refusal: &JidrError) -> JidrError {
    let mut e = command_missing(server, SCREEN_STREAMS);
    e.message = format!(
        "the server runs jidr {server}, which has no screen streams; it needs jidr \
         {SCREEN_RELEASE} or later (it answered: {})",
        refusal.message
    );
    e
}

/// What a daemon answers to a method it doesn't have (`unknown method …`).
fn is_unknown_method(e: &JidrError) -> bool {
    e.code == ErrorCode::Usage && e.message.starts_with("unknown method ")
}

/// The `daemon_stale` error for a server (running jidr `server`) that lacks
/// `command`, saying which release adds it when the table knows.
fn command_missing(server: &str, command: &str) -> JidrError {
    let needs = first_release(command);
    let message = match needs {
        Some(v) => format!(
            "the server runs jidr {server} and has no '{command}'; it needs jidr {v} or later"
        ),
        None => format!("the server runs jidr {server} and has no command '{command}'"),
    };
    JidrError::new(ErrorCode::DaemonStale, message).with_data(json!({
        "remote": true,
        "server_too_old": true,
        "command": command,
        "server_version": server,
        "needs_version": needs,
    }))
}

type Pending = Arc<std::sync::Mutex<HashMap<u64, oneshot::Sender<Response>>>>;

/// How to start the daemon when none is running (D4: on demand).
#[derive(Debug, Clone, Default)]
pub struct SpawnOptions {
    /// The `jidr` binary. Default: `$JIDR_DAEMON_BIN` (not with
    /// `ssh_session`), then the `jidr` shipped with the current executable
    /// ([`bundled_jidr`]), then `jidr` on `PATH`.
    pub program: Option<PathBuf>,
    /// Replace a daemon of another version instead of failing with `daemon_stale`.
    pub restart_stale: bool,
    /// How long to wait for a spawned daemon (default 15 s).
    pub timeout: Option<Duration>,
    /// The environment came with an `ssh` session (`jidr daemon dial`,
    /// D53), where a client's own variables can reach it (an sshd with
    /// `AcceptEnv JIDR_*`). Then `JIDR_DAEMON_BIN` is ignored and the daemon
    /// gets no `JIDR_*` variable but `JIDR_HOME`, so a client can't choose
    /// a program the server runs (GAPS RF29).
    pub ssh_session: bool,
}

impl SpawnOptions {
    pub fn program(&self) -> PathBuf {
        if let Some(p) = &self.program {
            return p.clone();
        }
        if let Some(p) = std::env::var_os("JIDR_DAEMON_BIN").filter(|_| !self.ssh_session) {
            return PathBuf::from(p);
        }
        std::env::current_exe()
            .ok()
            .and_then(|exe| bundled_jidr(&exe))
            .unwrap_or_else(|| PathBuf::from("jidr"))
    }
}

/// The `jidr` binary shipped with `exe`: `Contents/Helpers/jidr` in the macOS
/// app bundle, else a `jidr` (`jidr.exe` on Windows) next to it. Never `exe`
/// itself: on the default case-insensitive APFS volume,
/// `Jidr.app/Contents/MacOS/jidr` *is* the GUI `MacOS/Jidr`, and spawning
/// the GUI as the daemon makes every copy spawn another one. NTFS is
/// case-insensitive too, which is why the Windows GUI is `jidr-gui.exe`.
pub fn bundled_jidr(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let name = format!("jidr{}", std::env::consts::EXE_SUFFIX);
    [dir.join("../Helpers").join(&name), dir.join(&name)]
        .into_iter()
        .find(|p| p.is_file() && !same_file(p, exe))
}

/// Whether two paths name the same file on disk (case aliases included).
#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(a: &Path, b: &Path) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

type SharedWriter = Arc<Mutex<transport::Writer>>;
/// The `ssh` of a remote connection; replaced on a reconnect, killed when the
/// client drops.
type SshSlot = Arc<std::sync::Mutex<Option<ssh::Ssh>>>;
/// The topic lists of the `subscribe` calls, sent again after a reconnect.
type Subscriptions = Arc<std::sync::Mutex<Vec<Vec<String>>>>;

/// Where the events of a connection go.
#[derive(Clone)]
struct Events {
    /// For [`Client::subscribe`] and [`Client::events`]: a receiver that falls
    /// behind loses the oldest.
    broadcast: broadcast::Sender<Event>,
    /// For [`Client::queued_events`]: loses nothing.
    queues: Arc<std::sync::Mutex<Vec<Queue>>>,
}

struct Queue {
    topic: String,
    tx: mpsc::UnboundedSender<Event>,
}

impl Events {
    fn new(capacity: usize) -> Self {
        Self {
            broadcast: broadcast::channel(capacity).0,
            queues: Arc::default(),
        }
    }

    fn queue(&self, topic: &str) -> mpsc::UnboundedReceiver<Event> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.queues
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Queue {
                topic: topic.to_owned(),
                tx,
            });
        rx
    }

    fn send(&self, ev: Event) {
        self.queues
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|q| {
                if ev.topic.starts_with(&q.topic) {
                    q.tx.send(ev.clone()).is_ok()
                } else {
                    !q.tx.is_closed()
                }
            });
        // An error only says that nobody listens.
        let _ = self.broadcast.send(ev);
    }

    /// Ends the queues: the connection is gone for good.
    fn close(&self) {
        self.queues
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

/// Why a remote connection is down: the error of the last reconnect attempt,
/// and whether a retry can't fix it (a refused key, an untrusted host key, a
/// server without `jidr` or too old, a changed TLS server key, a revoked TLS
/// client).
#[derive(Debug, Clone)]
struct Failure {
    error: JidrError,
    permanent: bool,
}

type FailureSlot = Arc<watch::Sender<Option<Failure>>>;

pub struct Client {
    writer: SharedWriter,
    pending: Pending,
    events: Events,
    next: AtomicU64,
    reader: JoinHandle<()>,
    hello: HelloResult,
    ssh: SshSlot,
    /// The host name of a remote connection (`None`: local, never reconnects).
    host: Option<String>,
    /// Whether the connection is up (always true for a local one).
    connected: Arc<watch::Sender<bool>>,
    /// How many times a remote connection has been re-established.
    reconnects: Arc<watch::Sender<u64>>,
    /// The last reconnect error while the connection is down.
    failure: FailureSlot,
    /// How long a call waits for a reconnect.
    wait: Duration,
    subs: Subscriptions,
    /// What `files` caches for this connection.
    files: files::FileState,
    /// How this client connected, for [`open_stream`](Self::open_stream).
    origin: Origin,
}

/// How a client reached its daemon: what a stream's own connection repeats.
#[derive(Clone)]
enum Origin {
    Local {
        endpoint: Endpoint,
        client: String,
    },
    Remote {
        // Boxed: on Windows `Local` is far smaller (clippy::large_enum_variant).
        paths: Box<JidrPaths>,
        name: String,
        client: String,
        dialer: Dialer,
    },
}

/// How a remote connection is opened: the first time, on each reconnect and
/// for each stream (D53, D57).
#[derive(Clone)]
enum Dialer {
    /// `ssh ... jidr daemon dial`. `slot` holds the `ssh` of the client's own
    /// connection (a stream holds its own).
    Ssh {
        target: hosts::SshTarget,
        opts: ssh::SshOptions,
        slot: SshSlot,
    },
    /// A TLS connection to a `jidr://` host's listener. `opts` gives only
    /// the reconnect timings, the same as an `ssh` host's.
    Tls {
        target: tls::TlsTarget,
        opts: ssh::SshOptions,
    },
}

/// A connection a [`Dialer`] opened, after `hello`.
struct Dialed {
    r: BufReader<transport::Reader>,
    w: transport::Writer,
    hello: HelloResult,
    /// The `ssh` that carries the connection, if any; dropping it kills it.
    ssh: Option<ssh::Ssh>,
}

impl Dialer {
    /// Opens a connection to the host `name` and says `hello` with the
    /// client's `protocol`, for a `stream.open` if `stream`. Failures are
    /// explained as in [`Client::connect_host`].
    async fn open(
        &self,
        paths: &JidrPaths,
        name: &str,
        client: &str,
        stream: bool,
        events: &Events,
    ) -> JidrResult<Dialed> {
        match self {
            Self::Ssh { target, opts, .. } => {
                let (ssh, r, w) = ssh::Ssh::spawn(paths, name, target, opts)?;
                match Client::hello(r, w, client, true, events).await {
                    Ok((r, w, hello)) => Ok(Dialed {
                        r,
                        w,
                        hello,
                        ssh: Some(ssh),
                    }),
                    Err(e) if ssh::is_old_hello(&e) => Err(ssh::server_too_old(name)),
                    Err(e) => Err(ssh.explain(e).await),
                }
            }
            Self::Tls { target, .. } => {
                let (r, w) = target.connect(name, stream).await?;
                let (r, w, hello) = Client::hello(r, w, client, true, events).await?;
                Ok(Dialed {
                    r,
                    w,
                    hello,
                    ssh: None,
                })
            }
        }
    }

    /// Makes `ssh` the client's own connection, replacing (and killing) the
    /// one before it. A TLS connection has none.
    fn keep(&self, ssh: Option<ssh::Ssh>) {
        match self {
            Self::Ssh { slot, .. } => *slot.lock().unwrap_or_else(|e| e.into_inner()) = ssh,
            Self::Tls { .. } => {}
        }
    }

    /// Where the client's own `ssh` is kept, killed when the client drops
    /// (always empty for a TLS connection).
    fn slot(&self) -> SshSlot {
        match self {
            Self::Ssh { slot, .. } => slot.clone(),
            Self::Tls { .. } => SshSlot::default(),
        }
    }

    /// The reconnect timings.
    fn opts(&self) -> &ssh::SshOptions {
        match self {
            Self::Ssh { opts, .. } | Self::Tls { opts, .. } => opts,
        }
    }

    /// Whether reconnecting can't fix `e`.
    fn is_permanent(&self, e: &JidrError) -> bool {
        match self {
            Self::Ssh { .. } => ssh::is_permanent(e),
            Self::Tls { .. } => tls::is_permanent(e),
        }
    }
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("daemon", &self.hello)
            .finish_non_exhaustive()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.reader.abort();
        // Kills the `ssh` (the aborted reader may hold it no longer).
        drop(self.ssh.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
}

/// Everything the reader task needs to reopen a remote connection.
struct Remote {
    paths: JidrPaths,
    name: String,
    client: String,
    dialer: Dialer,
    subs: Subscriptions,
    writer: SharedWriter,
    connected: Arc<watch::Sender<bool>>,
    reconnects: Arc<watch::Sender<u64>>,
    failure: FailureSlot,
}

impl Remote {
    /// Waits, then dials again (`ssh` or TLS) until a connection says hello
    /// (backoff doubling up to the cap), re-subscribes the events and swaps
    /// the writer. Every failed attempt is recorded for the calls that wait;
    /// one a retry can't fix (a refused key, an untrusted host key, no
    /// `jidr`, a server that is too old, a changed TLS server key, a revoked
    /// TLS client) ends the reconnecting: `None`.
    async fn redial(&self, events: &Events) -> Option<BufReader<transport::Reader>> {
        let (mut delay, max) = self.dialer.opts().backoff();
        loop {
            tokio::time::sleep(delay).await;
            match self.dial(events).await {
                Ok(r) => return Some(r),
                Err(error) => {
                    let permanent = self.dialer.is_permanent(&error);
                    self.failure
                        .send_replace(Some(Failure { error, permanent }));
                    if permanent {
                        return None;
                    }
                    delay = (delay * 2).min(max);
                }
            }
        }
    }

    async fn dial(&self, events: &Events) -> JidrResult<BufReader<transport::Reader>> {
        let Dialed {
            mut r, mut w, ssh, ..
        } = self
            .dialer
            .open(&self.paths, &self.name, &self.client, false, events)
            .await?;
        let topics = self.subs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (i, topics) in topics.iter().enumerate() {
            let params = json!({ "topics": topics });
            exchange(
                &mut r,
                &mut w,
                2 + i as u64,
                "events.subscribe",
                params,
                events,
            )
            .await?;
        }
        self.dialer.keep(ssh);
        *self.writer.lock().await = w;
        self.failure.send_replace(None);
        self.connected.send_replace(true);
        self.reconnects.send_modify(|n| *n += 1);
        Ok(r)
    }
}

fn hello_params(client: &str, remote: bool) -> Value {
    let mut params = json!({ "version": VERSION, "client": client });
    if remote {
        params["protocol"] = json!(PROTOCOL_VERSION);
    }
    params
}

fn into_result(resp: Response) -> JidrResult<Value> {
    match (resp.result, resp.error) {
        (_, Some(e)) => Err(e.to_jidr()),
        (Some(v), None) => Ok(v),
        (None, None) => Ok(Value::Null),
    }
}

/// A request and its answer on a connection that has no reader task yet
/// (`hello`, and the re-subscribe of a reconnect). Events that arrive meanwhile
/// are forwarded to `events`.
async fn exchange(
    r: &mut BufReader<transport::Reader>,
    w: &mut transport::Writer,
    id: u64,
    method: &str,
    params: Value,
    events: &Events,
) -> JidrResult<Value> {
    let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    let mut line = serde_json::to_string(&req).ctx(ErrorCode::Unexpected, "encoding request")?;
    line.push('\n');
    let lost = |e: std::io::Error| JidrError::unexpected(format!("daemon connection lost: {e}"));
    w.write_all(line.as_bytes()).await.map_err(lost)?;
    w.flush().await.map_err(lost)?;
    line.clear();
    loop {
        line.clear();
        match r.read_line(&mut line).await {
            Ok(0) | Err(_) => {
                return Err(JidrError::unexpected("the daemon closed the connection"));
            }
            Ok(_) => {}
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if forward_event(&v, events) {
            continue;
        }
        let Ok(resp) = serde_json::from_value::<Response>(v) else {
            continue;
        };
        if resp.id.as_u64() == Some(id) {
            return into_result(resp);
        }
    }
}

/// Sends `v` to `events` when it is an event notification; says whether it was.
fn forward_event(v: &Value, events: &Events) -> bool {
    if v.get("method").and_then(Value::as_str) != Some(EVENT_METHOD) {
        return false;
    }
    if let Some(ev) = v
        .get("params")
        .and_then(|p| serde_json::from_value::<Event>(p.clone()).ok())
    {
        events.send(ev);
    }
    true
}

/// Whether `e` is the error of a call that met a lost remote connection.
pub fn is_lost(e: &JidrError) -> bool {
    e.data.as_ref().and_then(|d| d.get("lost")) == Some(&Value::Bool(true))
}

fn is_unavailable(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}

impl Client {
    /// Connects to a running daemon and says hello.
    pub async fn connect(endpoint: &Endpoint, client: &str) -> JidrResult<Self> {
        let (r, w) = transport::connect(endpoint).await.map_err(|e| {
            JidrError::new(
                ErrorCode::Unexpected,
                format!("no Jidr daemon at {endpoint}: {e}"),
            )
            .with_data(json!({ "unavailable": is_unavailable(&e) }))
        })?;
        let events = Events::new(1024);
        let (r, w, hello) = Self::hello(r, w, client, false, &events).await?;
        let origin = Origin::Local {
            endpoint: endpoint.clone(),
            client: client.to_owned(),
        };
        Ok(Self::start(r, w, hello, events, None, origin))
    }

    /// Connects to the host `name` from `hosts.json` through `ssh ... jidr
    /// daemon dial` (D53), or over TLS to a `jidr://` host's listener with
    /// this install's client key, trusting only the host's `pin` (D57). The
    /// server may run another release: the client sends its `protocol` in
    /// `hello`. Failures of `ssh` are `unexpected` with `details.ssh` of
    /// `host_key`, `auth`, `no_jidr` or `unreachable`; failures of TLS are
    /// `unexpected` with `details.tls` of `pin_mismatch`, `unreachable` or
    /// `handshake` (10 s for the connection and the handshake). A client
    /// whose key isn't paired gets `usage` with `details.reason:
    /// "not_paired"`. Both reconnect with the same backoff when the
    /// connection breaks.
    pub async fn connect_host(paths: &JidrPaths, name: &str, client: &str) -> JidrResult<Self> {
        Self::connect_host_with(paths, name, client, &ssh::SshOptions::default()).await
    }

    /// [`connect_host`](Self::connect_host) with an explicit `ssh` program
    /// and reconnect timings (also used by a `jidr://` host).
    pub async fn connect_host_with(
        paths: &JidrPaths,
        name: &str,
        client: &str,
        opts: &ssh::SshOptions,
    ) -> JidrResult<Self> {
        let hosts = hosts::Hosts::load(paths)?;
        let host = hosts
            .get(name)
            .ok_or_else(|| JidrError::not_found(format!("no host named '{name}'")))?;
        let dialer = match host.target()? {
            hosts::Target::Ssh(target) => Dialer::Ssh {
                target,
                opts: opts.clone(),
                slot: SshSlot::default(),
            },
            hosts::Target::Tls { host: addr, port } => {
                let pin = jidr_tls::Pin::parse(host.pin.as_deref().unwrap_or_default())?;
                Dialer::Tls {
                    target: tls::TlsTarget::new(paths, &addr, port, pin)?,
                    opts: opts.clone(),
                }
            }
        };
        let events = Events::new(1024);
        let Dialed { r, w, hello, ssh } = dialer.open(paths, name, client, false, &events).await?;
        dialer.keep(ssh);
        let origin = Origin::Remote {
            paths: Box::new(paths.clone()),
            name: name.to_owned(),
            client: client.to_owned(),
            dialer: dialer.clone(),
        };
        let setup = RemoteSetup {
            paths: paths.clone(),
            name: name.to_owned(),
            client: client.to_owned(),
            dialer,
        };
        Ok(Self::start(r, w, hello, events, Some(setup), origin))
    }

    /// Says `hello` on a fresh connection.
    async fn hello(
        r: transport::Reader,
        mut w: transport::Writer,
        client: &str,
        remote: bool,
        events: &Events,
    ) -> JidrResult<(BufReader<transport::Reader>, transport::Writer, HelloResult)> {
        let mut r = BufReader::new(r);
        let params = hello_params(client, remote);
        let hello = exchange(&mut r, &mut w, 1, "hello", params, events).await?;
        let hello = serde_json::from_value(hello).ctx(ErrorCode::Unexpected, "bad hello reply")?;
        Ok((r, w, hello))
    }

    /// Starts the reader task on a connection that has said hello. With
    /// `remote`, the task re-runs `ssh` when the connection breaks.
    fn start(
        r: BufReader<transport::Reader>,
        w: transport::Writer,
        hello: HelloResult,
        events: Events,
        remote: Option<RemoteSetup>,
        origin: Origin,
    ) -> Self {
        let pending: Pending = Arc::default();
        let writer: SharedWriter = Arc::new(Mutex::new(w));
        let connected = Arc::new(watch::channel(true).0);
        let reconnects = Arc::new(watch::channel(0).0);
        let failure: FailureSlot = Arc::new(watch::channel(None).0);
        let subs = Subscriptions::default();
        let ssh = remote
            .as_ref()
            .map_or_else(SshSlot::default, |s| s.dialer.slot());
        let host = remote.as_ref().map(|s| s.name.clone());
        let wait = remote
            .as_ref()
            .map_or_else(Duration::default, |s| s.dialer.opts().wait());
        let remote = remote.map(|s| Remote {
            paths: s.paths,
            name: s.name,
            client: s.client,
            dialer: s.dialer,
            subs: subs.clone(),
            writer: writer.clone(),
            connected: connected.clone(),
            reconnects: reconnects.clone(),
            failure: failure.clone(),
        });
        let reader = tokio::spawn(read_loop(
            r,
            pending.clone(),
            events.clone(),
            connected.clone(),
            remote,
        ));
        Self {
            writer,
            pending,
            events,
            next: AtomicU64::new(2),
            reader,
            hello,
            ssh,
            host,
            connected,
            reconnects,
            failure,
            wait,
            subs,
            files: files::FileState::default(),
            origin,
        }
    }

    /// Opens a stream (`stream.open`, D53) on a new connection to the daemon
    /// this client talks to: the same endpoint, or for a remote host one more
    /// `ssh ... jidr daemon dial` (a channel of the shared `ControlMaster`)
    /// or one more TLS connection with the same key (D57).
    /// The stream never reconnects; this client's own connection is not used
    /// and keeps answering calls. A refused `stream.open` comes back typed
    /// (`not_found` for a stopped device, `usage` for bad params).
    pub async fn open_stream(&self, params: StreamOpenParams) -> JidrResult<stream::Stream> {
        self.open_frames(params, false).await
    }

    /// Opens a device's screen (`stream.open` with `kind: "screen"`, #140)
    /// on a new connection, as [`open_stream`](Self::open_stream) does,
    /// asking for JPEG frames (`codecs: ["jpeg"]`). Read frames with the
    /// [`ScreenReader`](stream::ScreenReader) and ack each one once it is
    /// used; send input with the [`ScreenWriter`](stream::ScreenWriter). A
    /// refusal comes back typed, except from a remote server whose release
    /// predates screen streams and refuses the way such a server does (no
    /// `stream.open`, or `codecs` an unknown field): that is `daemon_stale`
    /// with `details {remote, server_too_old, command: "stream.open.screen",
    /// server_version, needs_version}`. Any other refusal stays typed, from
    /// a server built from a checkout that still says an older version too.
    pub async fn open_screen(&self, open: stream::ScreenOpen) -> JidrResult<stream::Screen> {
        stream::Screen::new(self.open_frames(open.params(), true).await?)
    }

    /// `stream.open` on a new connection. `screen` maps a remote server's
    /// refusal to `daemon_stale` when it is an older server's
    /// ([`refuses_screens`]).
    async fn open_frames(
        &self,
        params: StreamOpenParams,
        screen: bool,
    ) -> JidrResult<stream::Stream> {
        let events = Events::new(1);
        let params = serde_json::to_value(params).ctx(ErrorCode::Unexpected, "encoding params")?;
        let (hold, host, server, (mut r, mut w)) = match &self.origin {
            Origin::Local { endpoint, client } => {
                let (r, w) = transport::connect(endpoint).await.map_err(|e| {
                    JidrError::unexpected(format!("no Jidr daemon at {endpoint}: {e}"))
                })?;
                let (r, w, _) = Self::hello(r, w, client, false, &events).await?;
                (None, None, None, (r, w))
            }
            Origin::Remote {
                paths,
                name,
                client,
                dialer,
            } => {
                let Dialed { r, w, hello, ssh } =
                    dialer.open(paths, name, client, true, &events).await?;
                (ssh, Some(name.clone()), Some(hello), (r, w))
            }
        };
        let opened = exchange(&mut r, &mut w, 2, "stream.open", params, &events)
            .await
            .map_err(|e| match &server {
                Some(hello)
                    if screen
                        && refuses_screens(&e)
                        && older_than(&hello.version, SCREEN_RELEASE) =>
                {
                    screen_missing(&hello.version, &e)
                }
                // A server older than D53's streams doesn't know the method.
                Some(hello) if is_unknown_method(&e) => {
                    command_missing(&hello.version, "stream.open")
                }
                _ => e,
            })?;
        let info = serde_json::from_value(opened).ctx(ErrorCode::Unexpected, "bad stream.open")?;
        Ok(stream::Stream::new(info, r, w, host, hold))
    }

    /// Whether this is a connection to a remote host (`connect_host`), whose
    /// paths are on another machine: see [`run_with_files`](Self::run_with_files).
    pub fn is_remote(&self) -> bool {
        self.host.is_some()
    }

    /// Whether the connection is up now (always true for a local one).
    pub fn is_connected(&self) -> bool {
        *self.connected.borrow()
    }

    /// The error of a call that met a lost connection.
    fn lost(&self, local: String) -> JidrError {
        match &self.host {
            Some(host) => JidrError::unexpected(format!("connection to {host} was lost"))
                .with_data(json!({ "lost": true, "host": host })),
            None => JidrError::unexpected(local),
        }
    }

    /// Counts the times a remote connection was re-established after it broke
    /// (`ssh` re-run, `hello` sent again, events re-subscribed). Always 0 for a
    /// local connection, which never reconnects. Leases and other per-connection
    /// state are renewed by callers when it changes.
    pub fn subscribe_reconnects(&self) -> watch::Receiver<u64> {
        self.reconnects.subscribe()
    }

    /// The error of a call made while the connection is down: what ended the
    /// reconnecting when a retry can't fix it, else the lost connection.
    fn down(&self) -> JidrError {
        match &*self.failure.borrow() {
            Some(f) if f.permanent => f.error.clone(),
            _ => self.lost(String::new()),
        }
    }

    /// Waits until the connection is up (at once for a local one). Fails with
    /// the last reconnect error when a retry can't fix it, or when the
    /// connection is still down after the wait (default 2 minutes).
    pub async fn wait_connected(&self) -> JidrResult<()> {
        let mut up = self.connected.subscribe();
        let mut failed = self.failure.subscribe();
        let waiting = async {
            loop {
                if *up.borrow_and_update() {
                    return Ok(());
                }
                if let Some(f) = failed.borrow_and_update().as_ref().filter(|f| f.permanent) {
                    return Err(f.error.clone());
                }
                tokio::select! {
                    r = up.changed() => if r.is_err() { return Err(self.lost(String::new())) },
                    r = failed.changed() => if r.is_err() { return Err(self.lost(String::new())) },
                }
            }
        };
        if *self.connected.borrow() {
            return Ok(());
        }
        match tokio::time::timeout(self.wait, waiting).await {
            Ok(done) => done,
            Err(_) => Err(self
                .failure
                .borrow()
                .as_ref()
                .map_or_else(|| self.lost(String::new()), |f| f.error.clone())),
        }
    }

    /// Connects, starting the daemon first if none is running. With
    /// `restart_stale`, a daemon of another version is asked to exit and
    /// replaced (its running emulators are re-adopted by the new one).
    pub async fn connect_or_spawn(
        paths: &JidrPaths,
        client: &str,
        opts: &SpawnOptions,
    ) -> JidrResult<Self> {
        let endpoint = paths.endpoint();
        match Self::connect(&endpoint, client).await {
            Ok(c) => return Ok(c),
            Err(e) if e.code == ErrorCode::DaemonStale && opts.restart_stale => {
                shutdown_daemon(&endpoint).await?;
            }
            Err(e) if is_unavailable_err(&e) => {}
            Err(e) => return Err(e),
        }
        spawn_daemon(paths, opts)?;
        let wait = opts.timeout.unwrap_or(SPAWN_TIMEOUT);
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            match Self::connect(&endpoint, client).await {
                Ok(c) => return Ok(c),
                Err(e) if !is_unavailable_err(&e) => return Err(e),
                Err(_) if tokio::time::Instant::now() >= deadline => {
                    return Err(JidrError::unexpected(format!(
                        "the Jidr daemon did not start within {} s; see {}",
                        wait.as_secs(),
                        paths.logs.join("daemon.log").display()
                    )));
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }

    /// What the daemon said in `hello`.
    pub fn daemon(&self) -> &HelloResult {
        &self.hello
    }

    /// Calls a method; JSON-RPC errors become `JidrError`s with their code.
    pub async fn call(&self, method: &str, params: Value) -> JidrResult<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            // Checked under the lock the reader takes to fail the calls of a
            // broken connection, so no call is left waiting on a dead one.
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if !*self.connected.borrow() {
                return Err(self.down());
            }
            pending.insert(id, tx);
        }
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let mut line =
            serde_json::to_string(&req).ctx(ErrorCode::Unexpected, "encoding request")?;
        line.push('\n');
        {
            let mut w = self.writer.lock().await;
            // Flushed: a TLS stream may hold back what it couldn't send yet.
            let sent = match w.write_all(line.as_bytes()).await {
                Ok(()) => w.flush().await,
                Err(e) => Err(e),
            };
            if let Err(e) = sent {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                return Err(self.lost(format!("daemon connection lost: {e}")));
            }
        }
        let resp = rx
            .await
            .map_err(|_| self.lost("the daemon closed the connection".to_owned()))?;
        into_result(resp)
    }

    /// Checks that the daemon has `command` (from `commands.list`). A
    /// remote server may be older than this client: the error is
    /// `daemon_stale` with `details.remote` and says which release adds the
    /// command.
    pub async fn require_command(&self, command: &str) -> JidrResult<()> {
        let list = self.call("commands.list", json!({})).await?;
        let has = list
            .as_array()
            .is_some_and(|l| l.iter().any(|c| c["id"] == command));
        if has {
            return Ok(());
        }
        Err(command_missing(&self.hello.version, command))
    }

    /// Typed call.
    pub async fn call_as<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
    ) -> JidrResult<R> {
        let params = serde_json::to_value(params).ctx(ErrorCode::Usage, "encoding params")?;
        let v = self.call(method, params).await?;
        serde_json::from_value(v).ctx(ErrorCode::Unexpected, format!("decoding {method} result"))
    }

    /// Calls a method and, if it started a job, follows the job to the end,
    /// reporting each progress update. Returns the job's result.
    pub async fn run(
        &self,
        method: &str,
        params: Value,
        on_progress: impl Fn(&Job),
    ) -> JidrResult<Value> {
        let v = self.call(method, params).await?;
        let Some(job) = pending_job(&v) else {
            return Ok(v);
        };
        let mut last = None;
        loop {
            let j = self.poll_job(job).await?;
            if last.as_ref() != Some(&(j.progress, j.message.clone())) {
                on_progress(&j);
                last = Some((j.progress, j.message.clone()));
            }
            match j.state {
                JobState::Succeeded => return Ok(j.result.unwrap_or(Value::Null)),
                JobState::Failed => {
                    return Err(j
                        .error
                        .unwrap_or_else(|| JidrError::unexpected(format!("{method} failed"))));
                }
                JobState::Cancelled => return Err(jidr_core::cancel::cancelled()),
                JobState::Pending | JobState::Running => {}
            }
        }
    }

    /// Waits for a job to end, or `timeout` (then returns it as it is).
    pub async fn wait_job(&self, job: Uuid, timeout: Option<Duration>) -> JidrResult<Job> {
        let params = match timeout {
            Some(t) => json!({ "job": job, "timeout_s": t.as_secs().max(1) }),
            None => json!({ "job": job }),
        };
        self.call_as("jobs.wait", params).await
    }

    /// One step of following a job: its state once it ends, or after a
    /// second. When a remote connection breaks, the job runs on: this waits
    /// for the reconnect ([`wait_connected`](Self::wait_connected), whose
    /// error it returns) and asks again. A job the server no longer has after
    /// a reconnect is `not_found`, saying so.
    pub async fn poll_job(&self, job: Uuid) -> JidrResult<Job> {
        loop {
            match self.wait_job(job, Some(Duration::from_secs(1))).await {
                Err(e) if is_lost(&e) => self.wait_connected().await?,
                Err(mut e) if e.code == ErrorCode::NotFound && *self.reconnects.borrow() > 0 => {
                    e.message = format!(
                        "{} on {}: its daemon may have restarted while the connection was down, which ends its jobs",
                        e.message,
                        self.host.as_deref().unwrap_or("the server")
                    );
                    return Err(e);
                }
                done => return done,
            }
        }
    }

    pub async fn cancel_job(&self, job: Uuid) -> JidrResult<Job> {
        self.call_as("jobs.cancel", json!({ "job": job })).await
    }

    /// Subscribes to events whose topic starts with any of `topics` (all if
    /// empty) and returns a receiver for them.
    pub async fn subscribe(&self, topics: &[&str]) -> JidrResult<broadcast::Receiver<Event>> {
        let rx = self.events.broadcast.subscribe();
        self.call("events.subscribe", json!({ "topics": topics }))
            .await?;
        let topics: Vec<String> = topics.iter().map(|t| (*t).to_owned()).collect();
        let mut subs = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        if !subs.contains(&topics) {
            subs.push(topics);
        }
        Ok(rx)
    }

    /// A receiver for events on this connection (after `subscribe` or
    /// `logcat.follow`).
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.broadcast.subscribe()
    }

    /// The events on this connection whose topic starts with `topic`, from now
    /// on. Unlike [`events`](Self::events) it never drops one: those not read
    /// yet are kept in memory, without a limit. It ends when the connection is
    /// lost for good (a remote one reconnects first).
    pub fn queued_events(&self, topic: &str) -> mpsc::UnboundedReceiver<Event> {
        self.events.queue(topic)
    }
}

/// The `client` this install names itself in the `hello` of a pairing.
const PAIR_CLIENT: &str = "pair";

/// Pairs this install with a server's TLS listener (D57) and saves the
/// server as the host `name`, with the pin from `token` (as `jidr server
/// pair` printed it). `name` must be a free host name; it is this machine's
/// alias for the server and is never sent. The server names this client
/// `client_name` if given (else its own choice, e.g. `client-<8 hex>`).
///
/// It connects to `url` (`jidr://host[:port]`) trusting only the token's pin,
/// sends `pair` with the token's secret, says `hello`, and only then saves
/// the host. Nothing is saved on any failure. A wrong, used or expired token
/// is `usage` with `details.reason: "pair_refused"`; TLS failures are as in
/// [`Client::connect_host`]. Never puts the token's secret in an error.
///
/// When the server already trusts this install's key (`pair` answers
/// `details.reason: "already_paired"`), that is success: the handshake has
/// checked the server's key against the token's pin, so it goes on to
/// `hello` and saves the host. The server spends the token all the same
/// (TL-26). A pairing whose `hello` or save failed can just be run again,
/// even with the same token: the server trusts the key already.
pub async fn pair_host(
    paths: &JidrPaths,
    name: &str,
    url: &str,
    token: &str,
    client_name: Option<&str>,
) -> JidrResult<HelloResult> {
    hosts::check_host_name(name)?;
    hosts::check_new_host_name(name)?;
    if hosts::Hosts::load(paths)?.get(name).is_some() {
        return Err(hosts::name_taken(name));
    }
    let hosts::Target::Tls { host, port } = hosts::Target::parse(url)? else {
        return Err(JidrError::usage(format!(
            "'{url}' is an ssh:// URL; pairing needs the server's jidr://host:port URL"
        )));
    };
    let token = jidr_tls::PairToken::parse(token)?;
    let target = tls::TlsTarget::new(paths, &host, port, token.pin)?;
    let (r, mut w) = target.connect(name, false).await?;
    let mut r = BufReader::new(r);
    let events = Events::new(1);
    let mut params = json!({ "secret": hex::encode(token.secret) });
    if let Some(client_name) = client_name {
        params["name"] = json!(client_name);
    }
    match exchange(&mut r, &mut w, 1, PAIR_METHOD, params, &events).await {
        Ok(_) => {}
        // Paired before: the server trusts this key and keeps its name.
        Err(e) if tls::reason(&e) == Some("already_paired") => {}
        Err(e) if tls::reason(&e) == Some("pair_refused") => {
            return Err(JidrError::usage(
                "the token was wrong, used or expired; get a new one with `jidr server pair` on the server",
            )
            .with_data(json!({ "reason": "pair_refused" })));
        }
        Err(e) => return Err(e),
    }
    let params = hello_params(PAIR_CLIENT, true);
    let hello = exchange(&mut r, &mut w, 2, "hello", params, &events).await?;
    let hello: HelloResult =
        serde_json::from_value(hello).ctx(ErrorCode::Unexpected, "bad hello reply")?;
    // Read again: another `jidr remote add` may have saved hosts meanwhile.
    let mut hosts = hosts::Hosts::load(paths)?;
    hosts.add_paired(name, url, &token.pin)?;
    hosts.save(paths)?;
    Ok(hello)
}

/// The job id of a `{job, pending: true}` answer.
pub fn pending_job(v: &Value) -> Option<Uuid> {
    if v.get("pending") != Some(&Value::Bool(true)) {
        return None;
    }
    v.get("job")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
}

fn is_unavailable_err(e: &JidrError) -> bool {
    e.data.as_ref().and_then(|d| d.get("unavailable")) == Some(&Value::Bool(true))
}

/// What `connect_host_with` hands to [`Client::start`] for a remote connection.
struct RemoteSetup {
    paths: JidrPaths,
    name: String,
    client: String,
    /// Holds the connection's `ssh` already.
    dialer: Dialer,
}

/// Reads the daemon's lines until the connection ends. A remote connection
/// that breaks fails the calls in flight, then runs `ssh` again (the reader and
/// writer are swapped here, so the `Client` and its holders stay the same); a
/// local one ends the task.
async fn read_loop(
    mut r: BufReader<transport::Reader>,
    pending: Pending,
    events: Events,
    connected: Arc<watch::Sender<bool>>,
    remote: Option<Remote>,
) {
    loop {
        pump(&mut r, &pending, &events).await;
        {
            // Wake every waiter: their senders drop here.
            let mut p = pending.lock().unwrap_or_else(|e| e.into_inner());
            if remote.is_some() {
                connected.send_replace(false);
            }
            p.clear();
        }
        let Some(remote) = &remote else {
            events.close();
            return;
        };
        // `None`: a retry can't fix it; later calls get the error.
        let Some(next) = remote.redial(&events).await else {
            events.close();
            return;
        };
        r = next;
    }
}

/// Routes the lines of one connection until it ends.
async fn pump(r: &mut BufReader<transport::Reader>, pending: &Pending, events: &Events) {
    let mut line = String::new();
    loop {
        line.clear();
        match r.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if forward_event(&v, events) {
            continue;
        }
        let Ok(resp) = serde_json::from_value::<Response>(v) else {
            continue;
        };
        let Some(id) = resp.id.as_u64() else {
            // A protocol error without an id (e.g. parse error): nothing to route.
            continue;
        };
        if let Some(tx) = pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
        {
            let _ = tx.send(resp);
        }
    }
}

/// Asks the daemon at `endpoint` to exit (allowed before `hello`) and waits
/// for its endpoint to disappear.
pub async fn shutdown_daemon(endpoint: &Endpoint) -> JidrResult<()> {
    let _conn = request_shutdown(endpoint).await?;
    for _ in 0..100 {
        if !endpoint.exists() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(JidrError::unexpected("the old daemon did not exit"))
}

/// Asks the daemon at `endpoint` to exit (allowed before `hello`) without
/// waiting, for a caller that waits on the daemon's process instead. Hold
/// the returned connection while waiting, so the request isn't dropped
/// unread.
pub async fn request_shutdown(
    endpoint: &Endpoint,
) -> JidrResult<(transport::Reader, transport::Writer)> {
    let (r, mut w) = transport::connect(endpoint)
        .await
        .ctx(ErrorCode::Unexpected, format!("connecting to {endpoint}"))?;
    w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"daemon.shutdown\"}\n")
        .await
        .ctx(ErrorCode::Unexpected, "asking the daemon to exit")?;
    w.flush()
        .await
        .ctx(ErrorCode::Unexpected, "asking the daemon to exit")?;
    Ok((r, w))
}

/// Opens the raw byte stream to the local daemon without saying `hello`
/// (`jidr daemon dial`, D53). When none answers, `start` starts one, then
/// this waits for it (default 15 s).
pub async fn connect_raw(
    paths: &JidrPaths,
    start: impl FnOnce() -> JidrResult<()>,
    timeout: Option<Duration>,
) -> JidrResult<(transport::Reader, transport::Writer)> {
    let endpoint = paths.endpoint();
    let unavailable = |e: std::io::Error| {
        JidrError::new(
            ErrorCode::Unexpected,
            format!("no Jidr daemon at {endpoint}: {e}"),
        )
        .with_data(json!({ "unavailable": is_unavailable(&e) }))
    };
    match transport::connect(&endpoint).await {
        Ok(rw) => return Ok(rw),
        Err(e) if is_unavailable(&e) => {}
        Err(e) => return Err(unavailable(e)),
    }
    start()?;
    let wait = timeout.unwrap_or(SPAWN_TIMEOUT);
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match transport::connect(&endpoint).await {
            Ok(rw) => return Ok(rw),
            Err(e) if !is_unavailable(&e) => return Err(unavailable(e)),
            Err(_) if tokio::time::Instant::now() >= deadline => {
                return Err(JidrError::unexpected(format!(
                    "the Jidr daemon did not start within {} s; see {}",
                    wait.as_secs(),
                    paths.logs.join("daemon.log").display()
                )));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

/// Starts `jidr daemon` detached from this process and its terminal.
pub fn spawn_daemon(paths: &JidrPaths, opts: &SpawnOptions) -> JidrResult<()> {
    std::fs::create_dir_all(&paths.logs).ctx(
        ErrorCode::Unexpected,
        format!("creating {}", paths.logs.display()),
    )?;
    let log_path = paths.logs.join("daemon.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ctx(
            ErrorCode::Unexpected,
            format!("opening {}", log_path.display()),
        )?;
    let log_err = log
        .try_clone()
        .ctx(ErrorCode::Unexpected, "duplicating log handle")?;
    let program = opts.program();
    let mut cmd = std::process::Command::new(&program);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        // `jidr daemon` refuses to run with a host (`--host`, `JIDR_HOST`).
        .env_remove("JIDR_HOST");
    if opts.ssh_session {
        for name in untrusted_overrides(std::env::vars_os().map(|(k, _)| k)) {
            cmd.env_remove(name);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group: Ctrl-C in the user's terminal doesn't reach it.
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console of its own, and Ctrl-C in the user's console doesn't
        // reach it: the daemon outlives the CLI that started it (D4).
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn().map_err(|e| {
        JidrError::unexpected(format!(
            "cannot start the daemon ({}): {e}",
            program.display()
        ))
    })?;
    Ok(())
}

/// The variables a daemon started from an `ssh` session doesn't get: every
/// `JIDR_*` but `JIDR_HOME` (the data folder `dial` itself connects to).
/// Many name a program or a folder of programs the daemon runs
/// (`JIDR_LAUNCHCTL`, `JIDR_SIMCTL`, `JIDR_HELPER_DIR`, `JIDR_SDK_REPO`…);
/// dropping them all keeps a later one from being missed (RF29).
fn untrusted_overrides(names: impl Iterator<Item = std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    names
        .filter(|n| {
            n.to_str()
                .is_some_and(|n| n.starts_with("JIDR_") && n != jidr_core::paths::JIDR_HOME_ENV)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Events, bundled_jidr, first_release, older_than, untrusted_overrides};
    use std::path::Path;

    #[test]
    fn a_queue_loses_no_event_and_goes_with_its_receiver() {
        let events = Events::new(1);
        let send = |topic: &str, n: usize| {
            events.send(jidr_core::rpc::Event {
                topic: topic.into(),
                data: serde_json::json!(n),
            });
        };
        let mut log = events.queue("logcat");
        for n in 0..5000 {
            send("job.progress", n);
            send("logcat", n);
        }
        for n in 0..5000 {
            let ev = log.try_recv().unwrap();
            assert_eq!((ev.topic.as_str(), ev.data), ("logcat", n.into()));
        }
        assert!(log.try_recv().is_err());
        drop(log);
        send("job.progress", 0);
        assert!(events.queues.lock().unwrap().is_empty());
    }

    #[test]
    fn screen_streams_name_their_release_and_versions_compare_by_number() {
        assert_eq!(first_release("stream.open.screen"), Some("0.12.0"));
        assert!(older_than("0.11.0", "0.12.0"));
        assert!(older_than("0.9.9", "0.12.0"));
        assert!(older_than("0.11.0-dev", "0.12.0"));
        assert!(!older_than("0.12.0", "0.12.0"));
        assert!(!older_than("0.12.1+abc", "0.12.0"));
        assert!(!older_than("1.0.0", "0.12.0"));
        // A version that doesn't parse is never older.
        assert!(!older_than("dev", "0.12.0"));
        assert!(!older_than("0.11", "0.12.0"));
    }

    /// RF29: a daemon started from an ssh session keeps only `JIDR_HOME` of
    /// the `JIDR_*` variables.
    #[test]
    fn only_jidr_home_reaches_a_daemon_started_over_ssh() {
        let names = [
            "JIDR_HOME",
            "JIDR_LAUNCHCTL",
            "JIDR_SIMCTL",
            "JIDR_HELPER_DIR",
            "JIDR_SDK_REPO",
            "JIDR_SOMETHING_NEW",
            "PATH",
            "HOME",
            "SSH_CLIENT",
            "XJIDR_LAUNCHCTL",
        ];
        let dropped = untrusted_overrides(names.iter().map(Into::into));
        assert_eq!(
            dropped,
            [
                "JIDR_LAUNCHCTL",
                "JIDR_SIMCTL",
                "JIDR_HELPER_DIR",
                "JIDR_SDK_REPO",
                "JIDR_SOMETHING_NEW",
            ]
        );
    }

    fn touch(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"bin").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_app_bundle_uses_its_helper() {
        let tmp = tempfile::tempdir().unwrap();
        let contents = tmp.path().join("Jidr.app/Contents");
        touch(&contents.join("MacOS/Jidr"));
        touch(&contents.join("Helpers/jidr"));
        let found = bundled_jidr(&contents.join("MacOS/Jidr")).unwrap();
        assert_eq!(
            found.canonicalize().unwrap(),
            contents.join("Helpers/jidr").canonicalize().unwrap()
        );
    }

    /// Regression: launching Jidr.app made the GUI spawn itself as the daemon
    /// (`MacOS/jidr` is `MacOS/Jidr` on case-insensitive APFS), and every copy
    /// spawned another.
    #[test]
    fn never_the_executable_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let gui = tmp.path().join("Jidr.app/Contents/MacOS/Jidr");
        touch(&gui);
        assert_eq!(bundled_jidr(&gui), None);
    }

    /// Also the Windows layout: `jidr-gui.exe` next to `jidr.exe` (D54).
    #[test]
    fn a_sibling_jidr_outside_a_bundle() {
        let exe = |name: &str| format!("bin/{name}{}", std::env::consts::EXE_SUFFIX);
        let tmp = tempfile::tempdir().unwrap();
        let gui = tmp.path().join(exe("jidr-gui"));
        touch(&gui);
        touch(&tmp.path().join(exe("jidr")));
        assert_eq!(bundled_jidr(&gui), Some(tmp.path().join(exe("jidr"))));
    }
}
