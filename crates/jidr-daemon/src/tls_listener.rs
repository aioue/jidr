//! The TLS listener of a server daemon (D57): remote connections over TLS 1.3
//! with raw public keys, for hosts without SSH.
//!
//! It runs only on a `--server` daemon, at the address in
//! `<data>/tls/listen.json`. Each accepted connection goes through
//! [`crate::server::handle_connection`] as a remote connection, exactly like a
//! `dial` one. A key that isn't in `<data>/tls/clients.json` is unpaired: it
//! takes one of a few unpaired slots (closed at once when none is free), has
//! a short time to pair and small lines, may only call `pair`
//! ([`crate::pairing`]), and any other first request is answered with
//! `not_paired` and closes the connection. Handshakes have their own slots,
//! given back once the handshake ends, so unpaired connections never keep a
//! paired client from connecting.
//!
//! `server.listen` (in [`crate::server_provider`]) moves, starts or stops it
//! while the daemon runs; open connections stay when it stops.
//! `server.revoke` unpairs a key and closes its open connections.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use jidr_core::{ErrorCode, JidrError, JidrPaths, JidrResult, ResultExt};
use jidr_tls::{KeyPair, Pin};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

use crate::Daemon;
use crate::audit::Origin;
use crate::pairing::{Pairing, free_name};

/// Longest request line of an unpaired connection.
pub const UNPAIRED_MAX_LINE: usize = 4 * 1024;

/// The listener's limits on connections that haven't proved who they are.
/// [`Default`] is what a daemon uses; tests shorten the times.
#[derive(Debug, Clone)]
pub struct TlsLimits {
    /// TLS handshakes at once; past it, new connections wait in the kernel's
    /// backlog (each handshake ends within `handshake_timeout`).
    pub handshakes: usize,
    /// Unpaired connections open at once, after their handshake; past it, a
    /// new unpaired connection is closed at once.
    pub unpaired: usize,
    /// How long a TLS handshake may take.
    pub handshake_timeout: Duration,
    /// How long an unpaired connection stays open.
    pub pair_timeout: Duration,
    /// How long to wait before trying again to set up a listener that failed
    /// to start (a VPN address may come up after login).
    pub retry: Duration,
    /// How long data sent to a client may stay unacknowledged
    /// ([`jidr_tls::PendingLimit`]).
    pub pending: Duration,
}

impl Default for TlsLimits {
    fn default() -> Self {
        Self {
            handshakes: 8,
            unpaired: 8,
            handshake_timeout: Duration::from_secs(10),
            pair_timeout: Duration::from_secs(10),
            retry: Duration::from_secs(30),
            pending: jidr_tls::PENDING,
        }
    }
}

/// The bound address and the server key's pin, while the listener accepts.
type Bound = Arc<Mutex<Option<(SocketAddr, Pin)>>>;

/// The daemon's TLS listener: started by [`Daemon::serve`] on a server
/// daemon whose `listen.json` holds an address, moved or stopped by
/// `server.listen`, stopped when serving ends.
#[derive(Debug)]
pub struct TlsListener {
    listen_file: PathBuf,
    key_file: PathBuf,
    pub(crate) limits: TlsLimits,
    pub(crate) paired: PairedClients,
    /// The pending pairing tokens (`server.pair`), in memory only.
    pub(crate) pairing: Pairing,
    task: Mutex<Option<JoinHandle<()>>>,
    bound: Bound,
    /// The serving daemon, set by [`start`](Self::start): accepted
    /// connections are handed to it.
    daemon: Mutex<Weak<Daemon>>,
    /// One `server.listen` change at a time.
    changes: tokio::sync::Mutex<()>,
}

impl TlsListener {
    pub(crate) fn new(paths: &JidrPaths, limits: TlsLimits) -> Self {
        Self {
            listen_file: paths.listen_file(),
            key_file: paths.server_key_file(),
            limits,
            paired: PairedClients::load(&paths.paired_clients_file()),
            pairing: Pairing::default(),
            task: Mutex::new(None),
            bound: Arc::new(Mutex::new(None)),
            daemon: Mutex::new(Weak::new()),
            changes: tokio::sync::Mutex::new(()),
        }
    }

    /// Remembers the serving daemon, then starts listening at the address in
    /// `listen.json`, if it holds one. Errors are logged and retried, never
    /// returned: the daemon serves its socket either way.
    pub(crate) fn start(&self, daemon: &Arc<Daemon>) {
        *self.daemon.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(daemon);
        self.start_from_file(daemon);
    }

    fn start_from_file(&self, daemon: &Arc<Daemon>) {
        let Some(addr) = read_listen_file(&self.listen_file) else {
            return;
        };
        if cfg!(windows) {
            tracing::warn!(
                "{}: the TLS listener runs on Linux and macOS servers only (D53); not listening on {addr}",
                self.listen_file.display()
            );
            return;
        }
        self.set_task(tokio::spawn(run(
            Arc::downgrade(daemon),
            addr,
            self.key_file.clone(),
            self.limits.clone(),
            daemon.closing.subscribe(),
            self.bound.clone(),
        )));
    }

    fn set_task(&self, task: JoinHandle<()>) {
        if let Some(old) = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(task)
        {
            old.abort();
        }
    }

    /// Stops accepting and frees the address. Accepted connections stay;
    /// they end with the daemon's `closing`.
    pub(crate) async fn stop(&self) {
        let task = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The bound address and the server key's pin, while accepting.
    pub(crate) fn listening(&self) -> Option<(SocketAddr, Pin)> {
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The address in `listen.json`: the one the daemon keeps trying while
    /// it can't bind it.
    pub(crate) fn requested(&self) -> Option<SocketAddr> {
        read_listen_file(&self.listen_file)
    }

    /// `server.listen {addr}`: stops the current listener, binds `addr` now
    /// and saves it in `listen.json` (for port 0, the bound address, so a
    /// restart keeps the port paired clients dial). On an error (`usage`
    /// with the OS message for a bind error) `listen.json` is unchanged and
    /// the listener it names starts again.
    pub(crate) async fn listen(&self, addr: SocketAddr) -> JidrResult<(SocketAddr, Pin)> {
        let _change = self.changes.lock().await;
        let daemon = self
            .daemon
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .upgrade()
            .ok_or_else(|| JidrError::unexpected("the daemon isn't serving"))?;
        self.stop().await;
        let bound = async {
            let (listener, acceptor, pin) = bind(&self.key_file, addr).await?;
            let local = listener
                .local_addr()
                .map_err(|e| JidrError::unexpected(format!("TLS listener on {addr}: {e}")))?;
            let saved = if addr.port() == 0 { local } else { addr };
            write_listen_file(&self.listen_file, Some(saved))?;
            Ok::<_, JidrError>((listener, acceptor, local, pin))
        }
        .await;
        let (listener, acceptor, local, pin) = match bound {
            Ok(b) => b,
            Err(e) => {
                self.start_from_file(&daemon);
                return Err(e);
            }
        };
        tracing::info!(addr = %local, "TLS listener on");
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner) = Some((local, pin));
        self.set_task(tokio::spawn(accept_loop(
            Arc::downgrade(&daemon),
            listener,
            acceptor,
            self.limits.clone(),
            daemon.closing.subscribe(),
        )));
        Ok((local, pin))
    }

    /// `server.listen {off: true}`: stops accepting (open connections stay)
    /// and clears `listen.json`, so the listener stays off after a restart.
    pub(crate) async fn off(&self) -> JidrResult<()> {
        let _change = self.changes.lock().await;
        self.stop().await;
        write_listen_file(&self.listen_file, None)?;
        tracing::info!("TLS listener off");
        Ok(())
    }
}

/// `listen.json`: `{"addr": "ip:port"}`.
#[derive(Debug, Serialize, Deserialize)]
struct ListenFile {
    addr: Option<SocketAddr>,
}

/// Saves `addr` (`null` for none) in `listen.json`, through a temp file. The
/// folder is created mode 0700 on Unix, like the key's.
fn write_listen_file(path: &Path, addr: Option<SocketAddr>) -> JidrResult<()> {
    let text = serde_json::to_string(&ListenFile { addr })
        .ctx(ErrorCode::Unexpected, "writing listen.json")?;
    if let Some(dir) = path.parent() {
        jidr_tls::create_private_dir(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| JidrError::unexpected(format!("writing {}: {e}", path.display())))
}

/// The address in `listen.json`: `None` when the file is missing, says
/// `null`, or can't be read (logged).
fn read_listen_file(path: &Path) -> Option<SocketAddr> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("{}: {e}; not listening over TLS", path.display());
            return None;
        }
    };
    match serde_json::from_str::<ListenFile>(&text) {
        Ok(f) => f.addr,
        Err(e) => {
            tracing::warn!("{}: {e}; not listening over TLS", path.display());
            None
        }
    }
}

/// Sets up the listener (retrying every `limits.retry`), then accepts
/// connections until the daemon closes.
async fn run(
    daemon: Weak<Daemon>,
    addr: SocketAddr,
    key_file: PathBuf,
    limits: TlsLimits,
    mut closing: watch::Receiver<bool>,
    bound: Bound,
) {
    let (listener, acceptor, pin) = loop {
        match bind(&key_file, addr).await {
            Ok(bound) => break bound,
            Err(e) => {
                tracing::warn!(
                    "TLS listener on {addr}: {}; trying again in {} s",
                    e.message,
                    limits.retry.as_secs()
                );
                tokio::select! {
                    _ = tokio::time::sleep(limits.retry) => {}
                    _ = closing.wait_for(|c| *c) => return,
                }
            }
        }
    };
    let local = listener.local_addr().unwrap_or(addr);
    tracing::info!(addr = %local, "TLS listener on");
    *bound.lock().unwrap_or_else(PoisonError::into_inner) = Some((local, pin));
    accept_loop(daemon, listener, acceptor, limits, closing).await;
}

/// How long to wait after a failed `accept()` (out of file descriptors, for
/// one), so a lasting error doesn't spin.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// A failed `accept()` is logged at most this often.
const ACCEPT_WARN_EVERY: Duration = Duration::from_secs(1);

/// What [`accept_loop`] accepts from: a listener, or a test's failing one.
trait Accept {
    fn accept(&self) -> impl Future<Output = std::io::Result<(TcpStream, SocketAddr)>> + Send;
}

impl Accept for TcpListener {
    fn accept(&self) -> impl Future<Output = std::io::Result<(TcpStream, SocketAddr)>> + Send {
        TcpListener::accept(self)
    }
}

/// Accepts connections until the daemon closes or the task is aborted.
async fn accept_loop(
    daemon: Weak<Daemon>,
    listener: impl Accept,
    acceptor: TlsAcceptor,
    limits: TlsLimits,
    mut closing: watch::Receiver<bool>,
) {
    let handshakes = Arc::new(Semaphore::new(limits.handshakes));
    let unpaired = Arc::new(Semaphore::new(limits.unpaired));
    let mut warned: Option<tokio::time::Instant> = None;
    loop {
        // A handshake slot first: past the limit, new connections wait in
        // the kernel's backlog, not in the daemon.
        let permit = tokio::select! {
            p = handshakes.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => return,
            },
            _ = closing.wait_for(|c| *c) => return,
        };
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            _ = closing.wait_for(|c| *c) => return,
        };
        let (tcp, peer) = match accepted {
            Ok(a) => a,
            Err(e) => {
                if warned.is_none_or(|t| t.elapsed() >= ACCEPT_WARN_EVERY) {
                    tracing::warn!("TLS accept failed: {e}");
                    warned = Some(tokio::time::Instant::now());
                }
                drop(permit);
                tokio::select! {
                    () = tokio::time::sleep(ACCEPT_RETRY) => {}
                    _ = closing.wait_for(|c| *c) => return,
                }
                continue;
            }
        };
        let Some(daemon) = daemon.upgrade() else {
            return;
        };
        tokio::spawn(accept(
            daemon,
            acceptor.clone(),
            tcp,
            peer,
            permit,
            unpaired.clone(),
        ));
    }
}

/// Loads or creates the server key and binds `addr`.
async fn bind(key_file: &Path, addr: SocketAddr) -> JidrResult<(TcpListener, TlsAcceptor, Pin)> {
    let path = key_file.to_path_buf();
    let key = tokio::task::spawn_blocking(move || KeyPair::load_or_create(&path))
        .await
        .map_err(|e| JidrError::unexpected(format!("loading the TLS key: {e}")))??;
    let config = jidr_tls::server_config(&key)?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| JidrError::usage(format!("cannot listen on {addr}: {e}")))?;
    Ok((listener, TlsAcceptor::from(config), key.pin()))
}

/// One connection: the handshake under its timeout (holding `handshake`, a
/// handshake slot), then the protocol. An unpaired key also needs one of the
/// `unpaired` slots, and is closed at once when none is free.
async fn accept(
    daemon: Arc<Daemon>,
    acceptor: TlsAcceptor,
    tcp: TcpStream,
    peer: SocketAddr,
    handshake: OwnedSemaphorePermit,
    unpaired: Arc<Semaphore>,
) {
    // A client that vanished without closing is noticed, so that what its
    // connection holds (leases) starts to run out.
    if let Err(e) = jidr_tls::keep_alive(&tcp) {
        tracing::warn!(%peer, "no TCP keepalive on a TLS connection: {e}");
    }
    let pending = jidr_tls::PendingLimit::set(&tcp, daemon.tls.limits.pending)
        .inspect_err(|e| tracing::warn!(%peer, "no limit on unacknowledged data: {e}"))
        .ok();
    let timeout = daemon.tls.limits.handshake_timeout;
    let tls = tokio::time::timeout(timeout, acceptor.accept(tcp)).await;
    drop(handshake);
    let tls = match tls {
        Ok(Ok(tls)) => tls,
        Ok(Err(e)) => {
            tracing::debug!(%peer, "TLS handshake failed: {e}");
            return;
        }
        Err(_) => {
            tracing::debug!(%peer, "TLS handshake timed out");
            return;
        }
    };
    let Some(pin) = jidr_tls::peer_pin(tls.get_ref().1) else {
        return;
    };
    let client = daemon.tls.paired.lookup(&pin);
    // An unpaired connection keeps its slot until it pairs or closes, so
    // there are at most `limits.unpaired` of them.
    let slot = match client {
        Some(_) => None,
        None => match unpaired.try_acquire_owned() {
            Ok(slot) => Some(slot),
            Err(_) => {
                tracing::debug!(%peer, "too many unpaired TLS connections; closed");
                return;
            }
        },
    };
    let origin = Origin::Tls { peer, pin, client };
    let (r, w) = tokio::io::split(tls);
    let (r, w) = (Box::new(r), Box::new(w));
    crate::server::handle_connection(daemon, r, w, Some(origin), slot, pending).await;
}

/// One entry of `clients.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PairedClient {
    pub(crate) name: String,
    /// `sha256:<64 hex>` of the client's key.
    pub(crate) pin: String,
    pub(crate) paired_at: DateTime<Utc>,
    #[serde(default)]
    pub(crate) last_seen: Option<DateTime<Utc>>,
}

/// `clients.json`: `{"clients": [...]}`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct ClientsFile {
    pub(crate) clients: Vec<PairedClient>,
}

impl ClientsFile {
    /// Reads `path`; a missing file is an empty list.
    pub(crate) fn read(path: &Path) -> JidrResult<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text)
                .ctx(ErrorCode::Unexpected, format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(JidrError::unexpected(format!(
                "reading {}: {e}",
                path.display()
            ))),
        }
    }

    /// Writes `path` through a temp file and a rename, mode 0600 on Unix (its
    /// folder 0700).
    fn write(&self, path: &Path) -> JidrResult<()> {
        let text = serde_json::to_string_pretty(self)
            .ctx(ErrorCode::Unexpected, "encoding clients.json")?;
        let fail = |e: std::io::Error| JidrError::unexpected(format!("{}: {e}", path.display()));
        if let Some(dir) = path.parent() {
            jidr_tls::create_private_dir(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        // A leftover temp file may have other permissions: start afresh.
        let _ = std::fs::remove_file(&tmp);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(&tmp)
            .and_then(|mut f| {
                std::io::Write::write_all(&mut f, text.as_bytes())?;
                f.sync_all()
            })
            .and_then(|()| std::fs::rename(&tmp, path))
            .map_err(fail)
    }
}

/// How often a client's `last_seen` is written to `clients.json`, at most
/// (TL-6): a `hello` in between only updates it in memory.
const SEEN_WRITE_EVERY_S: i64 = 60;

/// A paired client in memory: its `clients.json` entry, and the `last_seen`
/// last written there.
#[derive(Debug)]
struct Client {
    pin: Pin,
    entry: PairedClient,
    saved_seen: Option<DateTime<Utc>>,
}

impl Client {
    fn new(pin: Pin, entry: PairedClient) -> Self {
        Self {
            pin,
            saved_seen: entry.last_seen,
            entry,
        }
    }
}

/// One row of `server.clients`.
#[derive(Debug, Serialize)]
pub(crate) struct ClientRow {
    #[serde(flatten)]
    client: PairedClient,
    /// A TLS connection with the client's key is open.
    connected: bool,
}

/// What [`PairedClients`] guards with its one lock.
#[derive(Debug, Default)]
struct Paired {
    clients: Vec<Client>,
    /// Open paired TLS connections: their key and the signal that closes
    /// them (`server.revoke`).
    conns: HashMap<u64, (Pin, watch::Sender<bool>)>,
}

/// The paired clients, loaded from `clients.json` when the daemon starts,
/// and their open connections. Pairing, revoking, registering a connection
/// and the paired check of each request take the same lock, so a revoke
/// can't race a connection.
#[derive(Debug)]
pub(crate) struct PairedClients {
    path: PathBuf,
    state: Mutex<Paired>,
}

impl PairedClients {
    /// Loads `path`. A file that can't be read is logged and trusts no key.
    fn load(path: &Path) -> Self {
        let file = ClientsFile::read(path).unwrap_or_else(|e| {
            tracing::warn!("{}; no TLS client is paired", e.message);
            ClientsFile::default()
        });
        let clients = file
            .clients
            .into_iter()
            .filter_map(|c| match Pin::parse(&c.pin) {
                Ok(pin) => Some(Client::new(pin, c)),
                Err(e) => {
                    tracing::warn!("{}: {}", path.display(), e.message);
                    None
                }
            })
            .collect();
        Self {
            path: path.to_path_buf(),
            state: Mutex::new(Paired {
                clients,
                conns: HashMap::new(),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Paired> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Pairs the key `pin` as `wanted`, or `wanted-2`, `wanted-3`… when the
    /// name is taken, and saves `clients.json`. A key that is already paired
    /// keeps its name. A `clients.json` that can't be read is an error, never
    /// overwritten.
    pub(crate) fn add(&self, pin: &Pin, wanted: &str, now: DateTime<Utc>) -> JidrResult<String> {
        let mut s = self.lock();
        if let Some(c) = s.clients.iter().find(|c| c.pin == *pin) {
            return Ok(c.entry.name.clone());
        }
        let mut file = ClientsFile::read(&self.path)?;
        let key = pin.to_string();
        if let Some(c) = file.clients.iter().find(|c| c.pin == key) {
            s.clients.push(Client::new(*pin, c.clone()));
            return Ok(c.name.clone());
        }
        let name = free_name(wanted, |n| {
            s.clients.iter().any(|c| c.entry.name == n) || file.clients.iter().any(|c| c.name == n)
        });
        let entry = PairedClient {
            name: name.clone(),
            pin: key,
            paired_at: now,
            last_seen: None,
        };
        file.clients.push(entry.clone());
        file.write(&self.path)?;
        s.clients.push(Client::new(*pin, entry));
        Ok(name)
    }

    /// The name of the client paired with the key `pin`.
    pub(crate) fn lookup(&self, pin: &Pin) -> Option<String> {
        self.lock()
            .clients
            .iter()
            .find(|c| c.pin == *pin)
            .map(|c| c.entry.name.clone())
    }

    /// Registers the open connection `conn` of the key `pin` and returns the
    /// signal [`revoke`](Self::revoke) sets to close it. Checked under the
    /// lock `revoke` takes: for a key that isn't paired (any more) the signal
    /// is already set.
    pub(crate) fn connect(&self, conn: u64, pin: Pin) -> watch::Receiver<bool> {
        let mut s = self.lock();
        let paired = s.clients.iter().any(|c| c.pin == pin);
        let (tx, rx) = watch::channel(!paired);
        if paired {
            s.conns.insert(conn, (pin, tx));
        }
        rx
    }

    /// The connection `conn` has closed.
    pub(crate) fn disconnect(&self, conn: u64) {
        self.lock().conns.remove(&conn);
    }

    /// The key `pin` said `hello`: its `last_seen` is `now`, written to
    /// `clients.json` at most once a minute (TL-6). A failed write is
    /// logged.
    pub(crate) fn seen(&self, pin: &Pin, now: DateTime<Utc>) {
        let mut s = self.lock();
        let Some(c) = s.clients.iter_mut().find(|c| c.pin == *pin) else {
            return;
        };
        c.entry.last_seen = Some(now);
        if c.saved_seen
            .is_some_and(|t| now - t < chrono::Duration::seconds(SEEN_WRITE_EVERY_S))
        {
            return;
        }
        let written = ClientsFile::read(&self.path).and_then(|mut file| {
            match file.clients.iter_mut().find(|e| e.pin == c.entry.pin) {
                Some(e) => {
                    e.last_seen = Some(now);
                    file.write(&self.path)
                }
                None => Ok(()),
            }
        });
        match written {
            Ok(()) => c.saved_seen = Some(now),
            Err(e) => tracing::warn!("{}; last_seen not saved", e.message),
        }
    }

    /// `server.clients`: every paired client and whether it is connected.
    pub(crate) fn list(&self) -> Vec<ClientRow> {
        let s = self.lock();
        s.clients
            .iter()
            .map(|c| ClientRow {
                client: c.entry.clone(),
                connected: s.conns.values().any(|(p, _)| *p == c.pin),
            })
            .collect()
    }

    /// `server.revoke`: unpairs the client `name`, saves `clients.json` and
    /// closes the open connections of its key. Returns its pin and how many
    /// connections were closed. `not_found` for a name that isn't paired; a
    /// `clients.json` that can't be read or written is an error and changes
    /// nothing.
    pub(crate) fn revoke(&self, name: &str) -> JidrResult<(String, usize)> {
        let mut s = self.lock();
        let mut file = ClientsFile::read(&self.path)?;
        let in_memory = s.clients.iter().position(|c| c.entry.name == name);
        let pin = in_memory
            .map(|i| s.clients[i].entry.pin.clone())
            .or_else(|| {
                file.clients
                    .iter()
                    .find(|c| c.name == name)
                    .map(|c| c.pin.clone())
            })
            .ok_or_else(|| {
                JidrError::not_found(format!(
                    "no paired client is named {name}; server.clients lists them"
                ))
            })?;
        let before = file.clients.len();
        file.clients.retain(|c| c.name != name);
        if file.clients.len() != before {
            file.write(&self.path)?;
        }
        let mut closed = 0;
        if let Some(i) = in_memory {
            let gone = s.clients.remove(i).pin;
            s.conns.retain(|_, (p, close)| {
                if *p != gone {
                    return true;
                }
                // The connection may already be closing on its own.
                let _ = close.send(true);
                closed += 1;
                false
            });
        }
        Ok((pin, closed))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn at(s: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + s, 0).unwrap_or_default()
    }

    fn saved_seen(path: &Path) -> Option<DateTime<Utc>> {
        ClientsFile::read(path).unwrap().clients[0].last_seen
    }

    /// Out of file descriptors: every `accept()` fails at once.
    struct Failing(Arc<AtomicUsize>);

    impl Accept for Failing {
        async fn accept(&self) -> std::io::Result<(TcpStream, SocketAddr)> {
            if self.0.fetch_add(1, Ordering::Relaxed) > 1000 {
                std::future::pending::<()>().await;
            }
            Err(std::io::Error::other("too many open files"))
        }
    }

    /// CR-6: a lasting `accept()` error neither spins nor floods the log.
    #[tokio::test(start_paused = true)]
    async fn a_failing_accept_is_retried_after_a_pause_and_logged_once_a_second() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("log");
        let file = std::fs::File::create(&log).unwrap();
        let _logging = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(Arc::new(file))
                .finish(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let key = KeyPair::generate().unwrap();
        let (_open, closing) = watch::channel(false);
        let accepting = accept_loop(
            Weak::new(),
            Failing(calls.clone()),
            TlsAcceptor::from(jidr_tls::server_config(&key).unwrap()),
            TlsLimits::default(),
            closing,
        );
        tokio::time::timeout(Duration::from_millis(2450), accepting)
            .await
            .unwrap_err();
        assert_eq!(calls.load(Ordering::Relaxed), 25);
        let logged = std::fs::read_to_string(&log).unwrap();
        assert_eq!(logged.matches("TLS accept failed").count(), 3, "{logged}");
    }

    #[test]
    fn last_seen_is_written_at_most_once_a_minute() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("clients.json");
        let paired = PairedClients::load(&path);
        let pin = Pin::of(b"key");
        paired.add(&pin, "laptop", at(0)).unwrap();
        assert_eq!(saved_seen(&path), None);

        paired.seen(&pin, at(10));
        assert_eq!(saved_seen(&path), Some(at(10)));
        paired.seen(&pin, at(40));
        assert_eq!(saved_seen(&path), Some(at(10)), "written again too soon");
        assert_eq!(paired.list()[0].client.last_seen, Some(at(40)));
        paired.seen(&pin, at(70));
        assert_eq!(saved_seen(&path), Some(at(70)));
    }

    #[test]
    fn revoke_closes_the_keys_connections_and_refuses_new_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("clients.json");
        let paired = PairedClients::load(&path);
        let (a, b) = (Pin::of(b"a"), Pin::of(b"b"));
        paired.add(&a, "a", at(0)).unwrap();
        paired.add(&b, "b", at(0)).unwrap();
        let a1 = paired.connect(1, a);
        let a2 = paired.connect(2, a);
        let b1 = paired.connect(3, b);
        assert!(!*a1.borrow());
        let connected: Vec<bool> = paired.list().iter().map(|r| r.connected).collect();
        assert_eq!(connected, [true, true]);

        assert_eq!(paired.revoke("a").unwrap(), (a.to_string(), 2));
        assert!(*a1.borrow() && *a2.borrow() && !*b1.borrow());
        assert_eq!(paired.lookup(&a), None);
        assert!(*paired.connect(4, a).borrow(), "a revoked key connected");
        let file = ClientsFile::read(&path).unwrap();
        assert_eq!(file.clients.len(), 1);
        assert_eq!(file.clients[0].name, "b");

        let e = paired.revoke("a").unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        paired.disconnect(3);
        assert!(!paired.list()[0].connected);
    }
}
