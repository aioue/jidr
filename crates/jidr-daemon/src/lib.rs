//! Jidr daemon: command registry, JSON-RPC 2.0 server, jobs, events and
//! per-device locks. Registers the core provider plus any provider handed to
//! the builder (`jidr-widgets`, `jidr-root`).

pub mod audit;
pub mod budget;
pub mod bundle;
pub mod core_provider;
pub mod hibernate;
pub mod idle;
pub mod jobs;
pub mod leases;
pub mod lifecycle;
pub mod locks;
pub(crate) mod pairing;
pub mod physical;
pub mod pool;
pub mod protocol_doc;
#[cfg(unix)]
pub(crate) mod pty;
pub mod registry;
pub use jidr_core::rpc;
pub mod server;
pub mod server_provider;
pub mod sim_runner;
pub mod simulator;
pub mod state;
pub mod store;
pub(crate) mod streams;
pub mod sync;
#[cfg(feature = "testing")]
pub mod testing;
pub mod tls_listener;
pub mod transfers;
pub mod transport;
pub mod validate;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use jidr_backend::Backend;
use jidr_core::JidrResult;
use jidr_core::provider::CommandProvider;

pub use jidr_core::rpc::Event;
pub use registry::Registry;
pub use state::{DaemonConfig, State};

/// The daemon version clients must match (`hello`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Daemon {
    pub(crate) state: Arc<State>,
    pub(crate) jobs: Arc<jobs::JobManager>,
    idle_timeout: Option<std::time::Duration>,
    /// Runs as a server (`jidr daemon --server`, D53): never exits when idle.
    server: bool,
    /// Fired by `daemon.shutdown`.
    pub(crate) stop: tokio::sync::Notify,
    /// Set when serving ends; open connections close.
    pub(crate) closing: tokio::sync::watch::Sender<bool>,
    pub(crate) registry: Registry,
    pub(crate) version: String,
    clients: AtomicUsize,
    /// Open connections that sent `dial` (D53).
    remote_clients: Arc<AtomicUsize>,
    pub(crate) audit: Arc<audit::AuditLog>,
    /// Remote syncs' staging folders: which deletes the audit log groups.
    pub(crate) staging: Arc<sync::Staging>,
    pub(crate) host: jidr_core::rpc::HostInfo,
    next_conn: AtomicU64,
    /// The TLS listener of a server daemon (D57).
    pub(crate) tls: Arc<tls_listener::TlsListener>,
}

impl std::fmt::Debug for Daemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Daemon")
            .field("version", &self.version)
            .field("registry", &self.registry)
            .finish()
    }
}

pub struct DaemonBuilder {
    config: DaemonConfig,
    backend: Arc<dyn Backend>,
    providers: Vec<Arc<dyn CommandProvider>>,
    version: Option<String>,
    host_memory: Option<jidr_sdk::host::HostMemory>,
    server: bool,
    tls_limits: tls_listener::TlsLimits,
}

impl DaemonBuilder {
    /// Marks a server daemon (`jidr daemon --server`, D53): it never exits
    /// when idle.
    pub fn server(mut self, server: bool) -> Self {
        self.server = server;
        if server {
            self.config.idle_timeout = None;
        }
        self
    }

    /// Adds a provider (registered after the core one, in call order).
    pub fn provider(mut self, p: Arc<dyn CommandProvider>) -> Self {
        self.providers.push(p);
        self
    }

    /// Overrides the advertised version (tests of the stale-daemon path).
    pub fn version(mut self, v: &str) -> Self {
        self.version = Some(v.to_string());
        self
    }

    /// Pretends the host has this much RAM (budget tests).
    pub fn host_memory(mut self, m: jidr_sdk::host::HostMemory) -> Self {
        self.host_memory = Some(m);
        self
    }

    /// Overrides the TLS listener's limits (tests shorten its timeouts, D57).
    pub fn tls_limits(mut self, limits: tls_listener::TlsLimits) -> Self {
        self.tls_limits = limits;
        self
    }

    pub fn build(self) -> JidrResult<Arc<Daemon>> {
        let idle_timeout = self.config.idle_timeout;
        let state = State::new(self.config, self.backend, self.host_memory)?;
        let jobs = Arc::new(jobs::JobManager::new());
        let version = self.version.unwrap_or_else(|| VERSION.to_string());
        let host = jidr_core::rpc::HostInfo {
            id: host_id(&state.paths.host_file()),
            name: sysinfo::System::host_name()
                .ok()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "unknown".into()),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            version: version.clone(),
        };
        let audit = Arc::new(audit::AuditLog::new(state.paths.audit_log()));
        let tls = Arc::new(tls_listener::TlsListener::new(
            &state.paths,
            self.tls_limits,
        ));
        let remote_clients = Arc::new(AtomicUsize::new(0));
        let mut registry = Registry::new();
        let core: Arc<dyn CommandProvider> = Arc::new(core_provider::CoreProvider::new(
            state.clone(),
            self.server,
            remote_clients.clone(),
            tls.clone(),
        ));
        registry.register(core)?;
        registry.register(Arc::new(jobs::JobsProvider::new(jobs.clone())))?;
        registry.register(Arc::new(pool::PoolProvider::new(state.clone())))?;
        registry.register(Arc::new(physical::PhysicalProvider::new()))?;
        registry.register(Arc::new(simulator::SimulatorProvider::new(state.clone())))?;
        // Remote syncs' staging folders, shared by both providers (D53).
        let staging = Arc::new(sync::Staging::default());
        let log = audit.clone();
        staging.on_end(Box::new(move |sync| log.sync_ended(sync)));
        registry.register(Arc::new(sync::SyncProvider::new(
            state.clone(),
            staging.clone(),
        )))?;
        registry.register(Arc::new(transfers::TransfersProvider::new(
            state.clone(),
            staging.clone(),
        )))?;
        registry.register(Arc::new(server_provider::ServerProvider::new(
            tls.clone(),
            audit.clone(),
            self.server,
            &host.name,
        )))?;
        for p in self.providers {
            registry.register(p)?;
        }
        state.set_providers(registry.providers().to_vec());
        Ok(Arc::new(Daemon {
            state,
            jobs,
            idle_timeout,
            server: self.server,
            stop: tokio::sync::Notify::new(),
            closing: tokio::sync::watch::channel(false).0,
            registry,
            version,
            clients: AtomicUsize::new(0),
            remote_clients,
            audit,
            staging,
            host,
            next_conn: AtomicU64::new(0),
            tls,
        }))
    }
}

impl Daemon {
    pub fn builder(config: DaemonConfig, backend: Arc<dyn Backend>) -> DaemonBuilder {
        DaemonBuilder {
            config,
            backend,
            providers: Vec::new(),
            version: None,
            host_memory: None,
            server: false,
            tls_limits: tls_listener::TlsLimits::default(),
        }
    }

    /// Whether this daemon runs as a server (`jidr daemon --server`, D53).
    pub fn is_server(&self) -> bool {
        self.server
    }

    pub fn state(&self) -> &Arc<State> {
        &self.state
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Counts a new client connection and returns its id.
    pub(crate) fn client_connected(&self) -> u64 {
        self.clients.fetch_add(1, Ordering::Relaxed);
        self.next_conn.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// The connection's pool leases start their grace period (D42), and what
    /// providers tie to it ends (its remote syncs, D53).
    pub(crate) fn client_disconnected(&self, conn: u64) {
        self.clients.fetch_sub(1, Ordering::Relaxed);
        self.state.connection_closed(conn);
        self.audit.connection_closed(conn);
        self.registry.connection_closed(conn);
    }

    /// A connection sent `dial`; counted until it closes.
    pub(crate) fn remote_connected(&self) {
        self.remote_clients.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn remote_disconnected(&self) {
        self.remote_clients.fetch_sub(1, Ordering::Relaxed);
    }

    /// Open remote connections (after `dial`).
    pub fn remote_count(&self) -> usize {
        self.remote_clients.load(Ordering::Relaxed)
    }

    pub fn client_count(&self) -> usize {
        self.clients.load(Ordering::Relaxed)
    }

    pub fn jobs(&self) -> &Arc<jobs::JobManager> {
        &self.jobs
    }

    /// No running devices, no connected clients, no active jobs and no pool
    /// leases (D4).
    pub fn is_idle(&self) -> bool {
        self.state.running_count() == 0
            && self.client_count() == 0
            && self.jobs.active() == 0
            && self.state.lease_count() == 0
    }

    /// Starts listening, re-adopts running emulators and serves until
    /// `shutdown` resolves or the daemon has been idle for `idle_timeout`.
    /// The endpoint (socket file or pipe) is gone on exit.
    pub async fn serve(self: Arc<Self>, shutdown: impl Future<Output = ()>) -> JidrResult<()> {
        let endpoint = self.state.paths.endpoint();
        let mut listener = server::bind(&endpoint)?;
        // No sync outlives the daemon: staging folders the last one left go
        // (D53). Only once bound, so a second daemon can't touch a live one's.
        let transfers_dir = self.state.paths.transfers_dir();
        let _ =
            tokio::task::spawn_blocking(move || transfers::remove_staging(&transfers_dir)).await;
        self.state.adopt_running().await;
        tracing::info!(socket = %endpoint, version = %self.version, "daemon listening");
        if self.server {
            self.tls.start(&self);
        }
        let idle = {
            let me = self.clone();
            let timeout = self.idle_timeout;
            async move {
                match timeout {
                    Some(t) => lifecycle::idle_for(t, || me.is_idle()).await,
                    None => std::future::pending().await,
                }
            }
        };
        let sampler = {
            let state = self.state.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(budget::SAMPLE_EVERY);
                loop {
                    tick.tick().await;
                    state.sample_footprints().await;
                }
            })
        };
        let hibernator = {
            let state = self.state.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(idle::CHECK_EVERY);
                loop {
                    tick.tick().await;
                    state.auto_hibernate(std::time::Instant::now()).await;
                }
            })
        };
        let reaper = {
            let state = self.state.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(leases::REAP_EVERY);
                loop {
                    tick.tick().await;
                    let now = chrono::Utc::now();
                    state.reap(now).await;
                    state.reap_simulators(now).await;
                }
            })
        };
        let expirer = {
            let dir = self.state.paths.transfers_dir();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(transfers::EXPIRE_EVERY);
                loop {
                    tick.tick().await;
                    let dir = dir.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        transfers::expire(&dir, std::time::SystemTime::now())
                    })
                    .await;
                }
            })
        };
        tokio::pin!(shutdown);
        tokio::pin!(idle);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.stop.notified() => {
                    tracing::info!("shutdown requested");
                    break;
                }
                _ = &mut idle => {
                    tracing::info!("idle; exiting (D4)");
                    break;
                }
                accepted = listener.accept() => match accepted {
                    Ok((r, w)) => {
                        tokio::spawn(server::handle_connection(self.clone(), r, w, None, None));
                    }
                    Err(e) => tracing::warn!("accept failed: {e}"),
                },
            }
        }
        sampler.abort();
        hibernator.abort();
        reaper.abort();
        expirer.abort();
        // Closes the pipe's listening instance on Windows.
        drop(listener);
        if let jidr_core::Endpoint::Unix(path) = &endpoint {
            let _ = std::fs::remove_file(path);
        }
        self.closing.send_replace(true);
        self.tls.stop().await;
        self.audit.close();
        Ok(())
    }
}

/// This host's id: read from `path`, or generated and stored on first start.
/// An unwritable data directory only costs a new id on the next start.
fn host_id(path: &std::path::Path) -> uuid::Uuid {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct HostFile {
        id: uuid::Uuid,
    }
    if let Some(f) = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<HostFile>(&t).ok())
    {
        return f.id;
    }
    let id = uuid::Uuid::new_v4();
    let saved = serde_json::to_string_pretty(&HostFile { id })
        .map_err(|e| e.to_string())
        .and_then(|text| {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, text)
                .and_then(|()| std::fs::rename(&tmp, path))
                .map_err(|e| e.to_string())
        });
    if let Err(e) = saved {
        tracing::warn!(
            "{}: {e}; the host id will change on restart",
            path.display()
        );
    }
    id
}
