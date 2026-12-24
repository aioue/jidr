//! The GUI's only links to the daemons: one `jidr-client` connection per
//! host (this machine's daemon, and each saved remote host, D53), all on one
//! shared tokio runtime, with events, health checks and reconnects. The UI
//! thread never blocks on them; results come back through callbacks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jidr_client::hosts::Hosts;
use jidr_client::{Client, SpawnOptions};
use jidr_core::{Device, ErrorCode, HardwareProfile, JidrError, JidrPaths, JidrResult, Job};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::i18n::tr;
use crate::model::{DeviceInfo, HostBudget, Lease};

/// How often to check that the local daemon is still there.
const HEALTH_EVERY: Duration = Duration::from_secs(3);
/// How often a remote bridge looks whether its connection broke (no call:
/// the client knows, and reconnects by itself).
const WATCH_EVERY: Duration = Duration::from_secs(1);
/// Wait between reconnect attempts to the local daemon, and the first wait
/// before a remote host's next connect.
const RETRY_EVERY: Duration = Duration::from_secs(2);
/// The longest wait between a remote host's connect attempts.
const RETRY_MAX: Duration = Duration::from_secs(30);
/// How often to refresh connected phones (battery); plugging and
/// unplugging arrive as events.
const PHONES_EVERY: Duration = Duration::from_secs(30);
/// The events every bridge follows.
const TOPICS: [&str; 6] = [
    "device.",
    "job.",
    "pool.",
    "physical.",
    "file.sync.",
    "simulator.",
];

/// The daemon a bridge talks to: this machine's, or a saved host's by its
/// name in `hosts.json` (D53). Local sorts first.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostKey {
    Local,
    Remote(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conn {
    Connecting,
    Online,
    Reconnecting(String),
    /// A remote host refused in a way retrying can't fix (see
    /// [`needs_attention`]); the bridge waits for [`Bridge::retry`].
    NeedsAttention(String),
}

/// Daemon data the launcher shows, gathered after each change.
#[derive(Debug, Clone, Default)]
pub struct Data {
    /// People's devices, then pool clones, then bases (the sidebar's groups).
    pub devices: Vec<DeviceInfo>,
    pub jobs: Vec<Job>,
    pub sdk_ready: bool,
    /// `host.budget`; `None` from an older daemon.
    pub budget: Option<HostBudget>,
    /// USB phones adb sees (`physical.list`, #92); empty from an older daemon.
    pub phones: Vec<jidr_core::PhysicalDevice>,
    /// iOS simulators the sidebar shows (D50); empty without Xcode.
    pub sims: Vec<jidr_core::Simulator>,
}

/// What a bridge reports, with the host it comes from.
pub enum Update {
    Conn(HostKey, Conn),
    Data(HostKey, Data),
    /// A raw event, for views that follow one device (player, logcat).
    Event(HostKey, jidr_core::rpc::Event),
}

impl Update {
    /// The host this update comes from.
    pub fn host(&self) -> &HostKey {
        match self {
            Self::Conn(h, _) | Self::Data(h, _) | Self::Event(h, _) => h,
        }
    }
}

type Sink = Arc<dyn Fn(Update) + Send + Sync>;

#[derive(Default)]
struct Cache {
    details: HashMap<Uuid, Value>,
    profiles: BTreeMap<String, HardwareProfile>,
    boot: HashMap<Uuid, f32>,
    /// `physical.details` screens by serial, until the phone changes.
    screens: HashMap<String, Option<jidr_core::PhoneScreen>>,
    /// `simulator.list`, until a `simulator.*` event (listing runs simctl
    /// three times).
    sims: Option<Vec<jidr_core::Simulator>>,
}

/// One host's connection. Built and started by [`Bridges`].
pub struct Bridge {
    host: HostKey,
    rt: tokio::runtime::Handle,
    client: Arc<tokio::sync::RwLock<Option<Arc<Client>>>>,
    /// Jobs this window started (others holding a device mean Busy).
    mine: Arc<Mutex<HashSet<Uuid>>>,
    /// Wakes a remote bridge that stopped on [`Conn::NeedsAttention`].
    retry: Arc<tokio::sync::Notify>,
    /// The connect loop, aborted by [`Bridges::stop`].
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl std::fmt::Debug for Bridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bridge")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl Bridge {
    fn new(host: HostKey, rt: tokio::runtime::Handle) -> Arc<Self> {
        Arc::new(Self {
            host,
            rt,
            client: Arc::default(),
            mine: Arc::default(),
            retry: Arc::default(),
            task: Mutex::default(),
        })
    }

    /// The host this bridge talks to.
    pub fn host(&self) -> &HostKey {
        &self.host
    }

    pub fn handle(&self) -> tokio::runtime::Handle {
        self.rt.clone()
    }

    /// Tries a remote host again now: after [`Conn::NeedsAttention`] (the
    /// person fixed the key, the host key or the pairing), or while it waits
    /// to connect again to a host it couldn't reach (the sidebar's "Try
    /// again"). Nothing for this machine, which retries every 2 s.
    pub fn retry(&self) {
        self.retry.notify_one();
    }

    fn send(&self, sink: &Sink, conn: Conn) {
        sink(Update::Conn(self.host.clone(), conn));
    }

    fn reconnecting(&self, sink: &Sink) {
        self.send(sink, Conn::Reconnecting(tr!("Reconnecting to the daemon…")));
    }

    fn data(&self, sink: &Sink, data: Data) {
        sink(Update::Data(self.host.clone(), data));
    }

    fn event(&self, sink: &Sink, ev: jidr_core::rpc::Event) {
        sink(Update::Event(self.host.clone(), ev));
    }

    /// Keeps the connect loop so [`stop`](Self::stop) can end it.
    fn keep(&self, task: tokio::task::JoinHandle<()>) {
        *self.task.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
    }

    /// Ends the connect loop and drops the connection (for a remote host,
    /// its `ssh` too). The slot is cleared once the loop has ended, so a
    /// loop stopped in the middle of a connect can't store its client after.
    fn stop(&self) {
        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(t) = &task {
            t.abort();
        }
        let slot = self.client.clone();
        self.rt.spawn(async move {
            if let Some(t) = task {
                let _ = t.await;
            }
            *slot.write().await = None;
        });
    }

    /// Connects to the local daemon (starting it if needed, D4) and keeps
    /// reconnecting for the life of the app.
    fn connect_local(self: &Arc<Self>, paths: JidrPaths, opts: SpawnOptions, sink: Sink) {
        let me = self.clone();
        let task = self.rt.spawn(async move {
            let mut cache = Cache::default();
            let mut first = true;
            loop {
                if first {
                    me.send(&sink, Conn::Connecting);
                } else {
                    me.reconnecting(&sink);
                }
                first = false;
                match Client::connect_or_spawn(&paths, "gui", &opts).await {
                    Ok(c) => {
                        let c = Arc::new(c);
                        *me.client.write().await = Some(c.clone());
                        me.send(&sink, Conn::Online);
                        if let Err(e) = me.session(&c, &sink, &mut cache).await {
                            tracing::warn!("daemon session ended: {e}");
                        }
                        *me.client.write().await = None;
                    }
                    Err(e) => tracing::warn!("cannot reach the daemon: {e}"),
                }
                tokio::time::sleep(RETRY_EVERY).await;
            }
        });
        self.keep(task);
    }

    /// Connects to the saved host `name` (`ssh` or TLS, D53, D57). The
    /// client reconnects a broken connection by itself; this loop only
    /// connects again when that gave up, waiting longer each time (2 s up
    /// to 30 s). An error retrying can't fix stops it until [`retry`](Self::retry).
    fn connect_remote(self: &Arc<Self>, paths: JidrPaths, name: String, sink: Sink) {
        let me = self.clone();
        let task = self.rt.spawn(async move {
            let mut cache = Cache::default();
            let mut first = true;
            let mut delay = RETRY_EVERY;
            loop {
                if first {
                    me.send(&sink, Conn::Connecting);
                } else {
                    me.reconnecting(&sink);
                }
                first = false;
                let error = match Client::connect_host(&paths, &name, "gui").await {
                    Ok(c) => {
                        let c = Arc::new(c);
                        *me.client.write().await = Some(c.clone());
                        me.send(&sink, Conn::Online);
                        delay = RETRY_EVERY;
                        let ended = me.session(&c, &sink, &mut cache).await;
                        *me.client.write().await = None;
                        ended
                            .err()
                            .unwrap_or_else(|| JidrError::unexpected("the session ended"))
                    }
                    Err(e) => e,
                };
                if needs_attention(&error) {
                    tracing::warn!("host {name} needs attention: {}", error.message);
                    me.send(&sink, Conn::NeedsAttention(error.message));
                    me.retry.notified().await;
                    first = true;
                    delay = RETRY_EVERY;
                    continue;
                }
                tracing::warn!("cannot reach host {name}: {}", error.message);
                tokio::select! {
                    _ = tokio::time::sleep(delay) => delay = (delay * 2).min(RETRY_MAX),
                    // "Try again": connect now, from the first wait.
                    _ = me.retry.notified() => {
                        first = true;
                        delay = RETRY_EVERY;
                    }
                }
            }
        });
        self.keep(task);
    }

    /// One connected session: subscribe, load, then follow events. A local
    /// session ends when the health check fails. A remote one says
    /// `Reconnecting` while its client redials and reloads once it is back;
    /// it ends when the client gives up.
    async fn session(&self, c: &Arc<Client>, sink: &Sink, cache: &mut Cache) -> JidrResult<()> {
        let remote = c.is_remote();
        let mut events = c.subscribe(&TOPICS).await?;
        let mut reconnects = c.subscribe_reconnects();
        reconnects.borrow_and_update();
        cache.details.clear();
        cache.sims = None;
        if let Ok(p) = c
            .call_as::<_, Vec<HardwareProfile>>("profile.list", json!({}))
            .await
        {
            cache.profiles = p.into_iter().map(|p| (p.id.clone(), p)).collect();
        }
        let data = self.load_through(c, sink, cache).await?;
        let mut has_phones = !data.phones.is_empty();
        self.data(sink, data);
        let mut health = tokio::time::interval(if remote { WATCH_EVERY } else { HEALTH_EVERY });
        let mut phones = tokio::time::interval(PHONES_EVERY);
        phones.tick().await;
        loop {
            tokio::select! {
                ev = events.recv() => match ev {
                    Ok(ev) => {
                        let reload = self.note(&ev, cache);
                        self.event(sink, ev);
                        if reload {
                            // Coalesce bursts (boot progress, job progress).
                            tokio::time::sleep(Duration::from_millis(80)).await;
                            while let Ok(ev) = events.try_recv() {
                                self.note(&ev, cache);
                                self.event(sink, ev);
                            }
                            let data = self.load_through(c, sink, cache).await?;
                            has_phones = !data.phones.is_empty();
                            self.data(sink, data);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        self.data(sink, self.load_through(c, sink, cache).await?);
                    }
                    Err(e) => return Err(JidrError::unexpected(format!("events: {e}"))),
                },
                _ = health.tick() => {
                    if !remote {
                        c.call("daemon.status", json!({})).await?;
                    } else if !c.is_connected() {
                        self.reconnecting(sink);
                        c.wait_connected().await?;
                        reconnects.borrow_and_update();
                        self.send(sink, Conn::Online);
                        has_phones = self.reload(c, sink, cache).await?;
                    }
                }
                // Reconnected between two looks: the daemon may have changed.
                changed = reconnects.changed(), if remote => {
                    if changed.is_ok() {
                        has_phones = self.reload(c, sink, cache).await?;
                    }
                }
                _ = phones.tick(), if has_phones => {
                    let data = self.load_through(c, sink, cache).await?;
                    has_phones = !data.phones.is_empty();
                    self.data(sink, data);
                }
            }
        }
    }

    /// Loads afresh after a remote reconnect (the details may be stale);
    /// says whether phones are connected.
    async fn reload(&self, c: &Client, sink: &Sink, cache: &mut Cache) -> JidrResult<bool> {
        cache.details.clear();
        cache.sims = None;
        let data = self.load_through(c, sink, cache).await?;
        let has_phones = !data.phones.is_empty();
        self.data(sink, data);
        Ok(has_phones)
    }

    /// [`load`](Self::load); on a saved host, a call lost with the link
    /// waits for the client's own redial and loads again, so the session
    /// ends only when the client gives up, not on a reload that fell in the
    /// gap.
    async fn load_through(&self, c: &Client, sink: &Sink, cache: &mut Cache) -> JidrResult<Data> {
        loop {
            match self.load(c, cache).await {
                Err(e) if c.is_remote() && jidr_client::is_lost(&e) => {
                    self.reconnecting(sink);
                    c.wait_connected().await?;
                    self.send(sink, Conn::Online);
                    cache.details.clear();
                    cache.sims = None;
                }
                r => return r,
            }
        }
    }

    /// Updates the cache from an event; true when the launcher should reload.
    fn note(&self, ev: &jidr_core::rpc::Event, cache: &mut Cache) -> bool {
        let device = ev
            .data
            .get("device")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok());
        match ev.topic.as_str() {
            "device.boot" => {
                if let (Some(d), Some(p)) =
                    (device, ev.data.get("progress").and_then(Value::as_f64))
                {
                    cache.boot.insert(d, p as f32);
                }
                true
            }
            t if t.starts_with("simulator.") => {
                cache.sims = None;
                true
            }
            t if t.starts_with("physical.") => {
                if let Some(serial) = ev.data.get("serial").and_then(Value::as_str) {
                    cache.screens.remove(serial);
                }
                true
            }
            "device.created" | "device.updated" | "device.deleted" => {
                if let Some(d) = device {
                    cache.details.remove(&d);
                }
                true
            }
            // It updates its job's row (`app::job_progress`): a reload a
            // tick would ask the daemon, and adb, for everything again.
            "job.progress" => false,
            t => {
                t.starts_with("device.")
                    || t.starts_with("job.")
                    || t.starts_with("pool.")
                    || t.starts_with("physical.")
            }
        }
    }

    async fn load(&self, c: &Client, cache: &mut Cache) -> JidrResult<Data> {
        let devices: Vec<Device> = c.call_as("device.list", json!({})).await?;
        let jobs: Vec<Job> = c.call_as("jobs.list", json!({})).await.unwrap_or_default();
        let sdk_ready = c
            .call("sdk.status", json!({}))
            .await
            .map(|v| sdk_has_tools(&v))
            .unwrap_or(false);
        let budget: Option<HostBudget> = c.call_as("host.budget", json!({})).await.ok();
        let mut phones: Vec<jidr_core::PhysicalDevice> = c
            .call_as("physical.list", json!({}))
            .await
            .unwrap_or_default();
        for p in phones
            .iter_mut()
            .filter(|p| p.state == jidr_core::PhoneState::Ready)
        {
            if !cache.screens.contains_key(&p.serial) {
                let screen = c
                    .call_as::<_, jidr_core::PhysicalDevice>(
                        "physical.details",
                        json!({ "device": p.serial }),
                    )
                    .await
                    .ok()
                    .and_then(|d| d.screen);
                cache.screens.insert(p.serial.clone(), screen);
            }
            p.screen = cache.screens.get(&p.serial).copied().flatten();
        }
        // iOS simulators are macOS-only (D50): off a Mac this machine's
        // section stays hidden without asking the daemon. A saved host is
        // always asked (a Mac host lists them, another answers `sdk`).
        if cache.sims.is_none() && !lists_simulators(&self.host, cfg!(target_os = "macos")) {
            cache.sims = Some(Vec::new());
        }
        if cache.sims.is_none() {
            let all: Vec<jidr_core::Simulator> = c
                .call_as("simulator.list", json!({}))
                .await
                .unwrap_or_default();
            cache.sims = Some(crate::model::sidebar_sims(&all));
        }
        let sims = cache.sims.clone().unwrap_or_default();
        let leases = c
            .call("pool.list", json!({}))
            .await
            .map(|v| pool_leases(&v))
            .unwrap_or_default();
        let base_leases = c
            .call("base.list", json!({}))
            .await
            .map(|v| base_leases(&v))
            .unwrap_or_default();
        let names: HashMap<Uuid, String> = devices.iter().map(|d| (d.id, d.name.clone())).collect();
        let mine = self.mine.lock().map(|m| m.clone()).unwrap_or_default();
        let mut infos = Vec::with_capacity(devices.len());
        for d in devices {
            if !cache.details.contains_key(&d.id)
                && let Ok(v) = c.call("device.details", json!({ "device": d.id })).await
            {
                cache.details.insert(d.id, v);
            }
            let mut info = DeviceInfo::new(d.clone());
            if let Some(det) = cache.details.get(&d.id) {
                apply_details(&mut info, det);
            }
            if let Some(p) = cache.profiles.get(&d.profile) {
                info.profile_name = Some(p.name.clone());
                if info.width == 0 {
                    (info.width, info.height, info.density) = (p.width, p.height, p.density);
                }
                if info.ram_mb == 0 {
                    (info.ram_mb, info.cpus) = (p.ram_mb, p.cpus);
                }
            }
            if matches!(
                d.status,
                jidr_core::DeviceStatus::Booting | jidr_core::DeviceStatus::Starting
            ) {
                info.boot_progress = cache.boot.get(&d.id).copied();
            } else {
                cache.boot.remove(&d.id);
            }
            let holding: Vec<&Job> = jobs
                .iter()
                .filter(|j| j.device == Some(d.id) && !j.state.is_terminal())
                .collect();
            info.root_job = holding.iter().any(|j| j.kind.starts_with("root."));
            if holding
                .iter()
                .any(|j| !mine.contains(&j.id) && j.kind != "device.start")
            {
                info.busy_holder = Some("another client".into());
            }
            info.lease = leases.get(&d.id).cloned();
            info.base_name = d.pool_base.and_then(|b| names.get(&b).cloned());
            info.base_leases = base_leases.get(&d.id).copied().unwrap_or(0);
            infos.push(info);
        }
        infos.sort_by_key(crate::model::group_rank);
        Ok(Data {
            devices: infos,
            jobs,
            sdk_ready,
            budget,
            phones,
            sims,
        })
    }

    /// Runs a call off the UI thread; `done` gets the result (on the IO
    /// thread). Locally a command that starts a job answers with the job at
    /// once. On a saved host it goes as [`run`](Self::run) does, so the
    /// files it names can be moved (D53).
    pub fn call(
        &self,
        method: &str,
        params: Value,
        done: impl FnOnce(JidrResult<Value>) + Send + 'static,
    ) {
        if self.is_remote() {
            self.run(method, params, |_| {}, done);
            return;
        }
        let client = self.client.clone();
        let method = method.to_string();
        self.rt.spawn(async move {
            let c = client.read().await.clone();
            let r = match c {
                Some(c) => c.call(&method, params).await,
                None => Err(not_connected()),
            };
            done(r);
        });
    }

    /// Calls a long-running command and follows its job to the end. On a
    /// saved host the files the command names are uploaded first, and those
    /// it writes downloaded after (`commands.list`'s `paths`, D53); the
    /// server's copies are removed once the job has ended, or failed.
    pub fn run(
        &self,
        method: &str,
        params: Value,
        progress: impl Fn(&Job) + Send + Sync + 'static,
        done: impl FnOnce(JidrResult<Value>) + Send + 'static,
    ) {
        let client = self.client.clone();
        let mine = self.mine.clone();
        let remote = self.is_remote();
        let method = method.to_string();
        self.rt.spawn(async move {
            let Some(c) = client.read().await.clone() else {
                done(Err(not_connected()));
                return;
            };
            let r = if remote {
                with_files(&c, &mine, &method, params, &progress).await
            } else {
                match c.call(&method, params).await {
                    Ok(first) => follow(&c, &mine, &method, first, &progress).await,
                    Err(e) => Err(e),
                }
            };
            done(r);
        });
    }

    /// Whether this bridge talks to a saved host (D53).
    pub fn is_remote(&self) -> bool {
        matches!(self.host, HostKey::Remote(_))
    }

    /// Moves the files `method`'s `params` name to the host once (on a
    /// saved host; params are unchanged on this machine), for several
    /// commands that use the same files: send them with
    /// [`Uploaded::call`], then [`Uploaded::done`] removes the server's
    /// copies.
    pub async fn upload(&self, method: &str, params: Value) -> JidrResult<Uploaded> {
        let client = self.client.read().await.clone().ok_or_else(not_connected)?;
        let prepared = client.prepare_files(method, params).await?;
        Ok(Uploaded {
            client,
            mine: self.mine.clone(),
            prepared,
        })
    }

    /// The current client, for views that stream (logcat).
    pub fn client(&self) -> Option<Arc<Client>> {
        self.rt.block_on(async { self.client.read().await.clone() })
    }
}

/// Files [`Bridge::upload`] put on a host, and the client that holds them.
pub struct Uploaded {
    client: Arc<Client>,
    mine: Arc<Mutex<HashSet<Uuid>>>,
    prepared: jidr_client::files::Prepared,
}

impl Uploaded {
    /// The params given to [`Bridge::upload`], with the server's paths.
    pub fn params(&self) -> &Value {
        self.prepared.params()
    }

    /// Calls `method` as is (its paths already the server's), following a
    /// job it starts to the end.
    pub async fn call(&self, method: &str, params: Value) -> JidrResult<Value> {
        let first = self.client.call(method, params).await?;
        follow(&self.client, &self.mine, method, first, &|_: &Job| {}).await
    }

    /// Removes the server's copies.
    pub async fn done(self) {
        self.prepared.discard(&self.client).await;
    }
}

/// Every host's bridge: this machine's daemon and one per saved host (D53),
/// on one 2-worker runtime they share.
pub struct Bridges {
    rt: tokio::runtime::Runtime,
    paths: JidrPaths,
    sink: Sink,
    local: Arc<Bridge>,
    /// By host name.
    remote: Mutex<BTreeMap<String, Arc<Bridge>>>,
}

impl std::fmt::Debug for Bridges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bridges")
            .field("remote", &self.lock().keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl Bridges {
    /// The runtime and the local bridge, not connected yet. Every bridge
    /// reports to `sink` (on an IO thread).
    pub fn new(
        paths: JidrPaths,
        sink: impl Fn(Update) + Send + Sync + 'static,
    ) -> JidrResult<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("jidr-ui-io")
            .build()
            .map_err(|e| JidrError::unexpected(format!("tokio runtime: {e}")))?;
        let local = Bridge::new(HostKey::Local, rt.handle().clone());
        Ok(Self {
            rt,
            paths,
            sink: Arc::new(sink),
            local,
            remote: Mutex::default(),
        })
    }

    /// Connects to the local daemon (restarting one of another version)
    /// and to every saved host.
    pub fn connect(&self) {
        self.connect_with(SpawnOptions {
            restart_stale: true,
            ..Default::default()
        });
    }

    /// [`connect`](Self::connect) with explicit spawn options for the local
    /// daemon (tests point `program` at a binary that doesn't exist so
    /// nothing is spawned). Hosts that can't be read leave this machine
    /// only.
    pub fn connect_with(&self, opts: SpawnOptions) {
        self.local
            .connect_local(self.paths.clone(), opts, self.sink.clone());
        match Hosts::load(&self.paths) {
            Ok(hosts) => {
                for h in hosts.list() {
                    self.start_remote(&h.name);
                }
            }
            Err(e) => tracing::warn!("cannot read the saved hosts, local only: {e}"),
        }
    }

    /// This machine's bridge.
    pub fn local(&self) -> &Arc<Bridge> {
        &self.local
    }

    /// The runtime every bridge shares, for work that talks to no daemon
    /// (map tiles, update checks) or that already holds its connection.
    pub fn handle(&self) -> tokio::runtime::Handle {
        self.rt.handle().clone()
    }

    /// The bridge of `host`, if it runs.
    pub fn get(&self, host: &HostKey) -> Option<Arc<Bridge>> {
        match host {
            HostKey::Local => Some(self.local.clone()),
            HostKey::Remote(name) => self.lock().get(name).cloned(),
        }
    }

    /// Starts the bridge of the saved host `name`, or returns the one
    /// already running.
    pub fn start_remote(&self, name: &str) -> Arc<Bridge> {
        let mut remote = self.lock();
        if let Some(b) = remote.get(name) {
            return b.clone();
        }
        let b = Bridge::new(HostKey::Remote(name.to_owned()), self.rt.handle().clone());
        b.connect_remote(self.paths.clone(), name.to_owned(), self.sink.clone());
        remote.insert(name.to_owned(), b.clone());
        b
    }

    /// Stops a remote host's bridge and drops its connection. The local
    /// bridge runs for the life of the app: stopping it does nothing.
    pub fn stop(&self, host: &HostKey) {
        if let HostKey::Remote(name) = host
            && let Some(b) = self.lock().remove(name)
        {
            b.stop();
        }
    }

    /// Every bridge, local first, then remote hosts by name.
    pub fn all(&self) -> Vec<Arc<Bridge>> {
        let mut all = vec![self.local.clone()];
        all.extend(self.lock().values().cloned());
        all
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<Bridge>>> {
        self.remote.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn not_connected() -> JidrError {
    JidrError::unexpected("not connected to the daemon")
}

/// Follows the job `first` names to its end (any other answer is the
/// result), counting it as this window's meanwhile.
async fn follow(
    c: &Client,
    mine: &Mutex<HashSet<Uuid>>,
    method: &str,
    first: Value,
    progress: &(impl Fn(&Job) + Sync),
) -> JidrResult<Value> {
    let Some(job) = jidr_client::pending_job(&first) else {
        return Ok(first);
    };
    if let Ok(mut m) = mine.lock() {
        m.insert(job);
    }
    let r = loop {
        match c.wait_job(job, Some(Duration::from_secs(1))).await {
            Ok(j) => {
                progress(&j);
                match j.state {
                    jidr_core::JobState::Succeeded => {
                        break Ok(j.result.unwrap_or(Value::Null));
                    }
                    jidr_core::JobState::Failed => {
                        break Err(j
                            .error
                            .unwrap_or_else(|| JidrError::unexpected(format!("{method} failed"))));
                    }
                    jidr_core::JobState::Cancelled => {
                        break Err(jidr_core::cancel::cancelled());
                    }
                    _ => {}
                }
            }
            Err(e) => break Err(e),
        }
    };
    if let Ok(mut m) = mine.lock() {
        m.remove(&job);
    }
    r
}

/// A command on a saved host: its `in` files are uploaded first, it runs
/// (its job followed to the end), then its `out` files are fetched and the
/// server's copies removed; on an error they are only removed.
async fn with_files(
    c: &Client,
    mine: &Mutex<HashSet<Uuid>>,
    method: &str,
    params: Value,
    progress: &(impl Fn(&Job) + Sync),
) -> JidrResult<Value> {
    let prepared = c.prepare_files(method, params).await?;
    let r = match c.call(method, prepared.params().clone()).await {
        Ok(first) => follow(c, mine, method, first, progress).await,
        Err(e) => Err(e),
    };
    match r {
        Ok(v) => prepared.finish(c, v).await,
        Err(e) => {
            prepared.discard(c).await;
            Err(e)
        }
    }
}

/// Whether a bridge asks its daemon for iOS simulators: always on a saved
/// host (it may be a Mac whatever this machine is), and for this machine
/// only when it is a Mac (`mac`, D50).
fn lists_simulators(host: &HostKey, mac: bool) -> bool {
    mac || *host != HostKey::Local
}

/// Whether reconnecting to a remote host can't fix `e`, so its bridge waits
/// for [`Bridge::retry`]: the errors on which `jidr-client` stops redialling
/// (a refused `ssh` key, an untrusted host key, no `jidr` on the host, a
/// server of another protocol, a changed TLS key, a revoked pairing).
pub fn needs_attention(e: &JidrError) -> bool {
    let detail = |k: &str| {
        e.data
            .as_ref()
            .and_then(|d| d.get(k))
            .and_then(Value::as_str)
    };
    e.code == ErrorCode::DaemonStale
        || matches!(detail("ssh"), Some("auth" | "host_key" | "no_jidr"))
        || detail("tls") == Some("pin_mismatch")
        || (e.code == ErrorCode::Usage && detail("reason") == Some("not_paired"))
}

/// `sdk.status` names the SDK whose emulator it would use; without one
/// (and without an image) Jidr still needs setting up (first run).
pub fn sdk_has_tools(v: &Value) -> bool {
    v.get("tools_sdk").is_some_and(|e| !e.is_null())
        && v.get("installed_images")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
}

/// Leases by pool device, from `pool.list` rows (`{lease: {device, holder,
/// expires_at}, …}`).
pub fn pool_leases(v: &Value) -> HashMap<Uuid, Lease> {
    let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
    rows.iter()
        .filter_map(|r| {
            let l = r.get("lease")?;
            let device = Uuid::parse_str(l.get("device")?.as_str()?).ok()?;
            let ttl = l.pointer("/holder/kind").and_then(Value::as_str) == Some("ttl");
            let expires_at = l
                .get("expires_at")
                .and_then(Value::as_str)
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.with_timezone(&chrono::Utc));
            Some((device, Lease { ttl, expires_at }))
        })
        .collect()
}

/// Leased clones per base, from `base.list` rows (`{id, leases, …}`).
pub fn base_leases(v: &Value) -> HashMap<Uuid, usize> {
    let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
    rows.iter()
        .filter_map(|r| {
            let id = Uuid::parse_str(r.get("id")?.as_str()?).ok()?;
            let n = r.get("leases").and_then(Value::as_u64).unwrap_or(0);
            Some((id, usize::try_from(n).unwrap_or(0)))
        })
        .collect()
}

/// Screen and hardware from `device.details` (config.ini) and disk usage.
fn apply_details(info: &mut DeviceInfo, det: &Value) {
    let cfg = det.get("config");
    let num = |k: &str| -> u32 {
        cfg.and_then(|c| c.get(k))
            .and_then(Value::as_str)
            .and_then(|s| s.trim_end_matches(['M', 'B']).parse().ok())
            .unwrap_or(0)
    };
    info.width = num("hw.lcd.width");
    info.height = num("hw.lcd.height");
    info.density = num("hw.lcd.density");
    info.ram_mb = num("hw.ramSize");
    info.cpus = num("hw.cpu.ncore");
    info.disk_bytes = det.get("disk_usage").and_then(Value::as_u64);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_progress_does_not_reload() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let bridge = Bridge::new(HostKey::Local, rt.handle().clone());
        let mut cache = Cache::default();
        let mut reloads = |topic: &str| {
            let ev = jidr_core::rpc::Event {
                topic: topic.into(),
                data: json!({}),
            };
            bridge.note(&ev, &mut cache)
        };
        assert!(!reloads("job.progress"));
        assert!(reloads("job.started"));
        assert!(reloads("job.finished"));
    }

    #[test]
    fn details_fill_screen_and_hardware() {
        let det = json!({
            "config": {"hw.lcd.width": "1080", "hw.lcd.height": "2400", "hw.lcd.density": "420",
                       "hw.ramSize": "4096M", "hw.cpu.ncore": "4"},
            "disk_usage": 6_800_000_000u64
        });
        let d: Device = serde_json::from_value(json!({
            "id": Uuid::nil(), "name": "p", "avd": "p", "profile": "phone-6.1-fhd",
            "image": {"api": 35, "tag": "google_apis", "abi": "arm64-v8a"},
            "sdk_root": "/sdk", "created_at": "2026-10-13T00:00:00Z"
        }))
        .unwrap();
        let mut info = DeviceInfo::new(d);
        apply_details(&mut info, &det);
        assert_eq!((info.width, info.height, info.density), (1080, 2400, 420));
        assert_eq!((info.ram_mb, info.cpus), (4096, 4));
        assert_eq!(info.disk_bytes, Some(6_800_000_000));
    }

    #[test]
    fn only_errors_a_retry_cannot_fix_need_attention() {
        let ssh = |k: &str| JidrError::unexpected("ssh").with_data(json!({ "ssh": k }));
        let tls = |k: &str| JidrError::unexpected("tls").with_data(json!({ "tls": k }));
        assert!(needs_attention(&ssh("auth")));
        assert!(needs_attention(&ssh("host_key")));
        assert!(needs_attention(&ssh("no_jidr")));
        assert!(!needs_attention(&ssh("unreachable")));
        assert!(needs_attention(&tls("pin_mismatch")));
        assert!(!needs_attention(&tls("unreachable")));
        let revoked = JidrError::usage("not paired").with_data(json!({ "reason": "not_paired" }));
        assert!(needs_attention(&revoked));
        let stale = JidrError::new(ErrorCode::DaemonStale, "the server speaks protocol 0.2");
        assert!(needs_attention(&stale));
        assert!(!needs_attention(&JidrError::unexpected(
            "connection to mini was lost"
        )));
    }

    #[test]
    fn lists_simulators_of_a_saved_host_whatever_this_machine_is() {
        let mini = HostKey::Remote("mini".into());
        assert!(!lists_simulators(&HostKey::Local, false));
        assert!(lists_simulators(&mini, false));
        assert!(lists_simulators(&HostKey::Local, true));
        assert!(lists_simulators(&mini, true));
    }

    #[test]
    fn pool_and_base_lists_parse() {
        let dev = Uuid::from_u128(7);
        let base = Uuid::from_u128(8);
        let leases = pool_leases(&json!([
            {"lease": {"id": Uuid::from_u128(9), "base": base, "device": dev,
                       "holder": {"kind": "ttl"}, "expires_at": "2026-10-13T15:44:00Z",
                       "created_at": "2026-10-13T13:44:00Z"},
             "device": "Shop base 1", "base": "Shop base", "status": {"state": "running"}},
            {"lease": {"id": Uuid::from_u128(10), "base": base, "device": Uuid::from_u128(11),
                       "holder": {"kind": "connection", "id": 3}, "expires_at": null,
                       "created_at": "2026-10-13T14:00:00Z"}}
        ]));
        assert!(leases[&dev].ttl);
        assert!(leases[&dev].expires_at.is_some());
        assert!(!leases[&Uuid::from_u128(11)].ttl);
        assert!(leases[&Uuid::from_u128(11)].expires_at.is_none());
        let bases = base_leases(&json!([{"id": base, "name": "Shop base", "leases": 2}]));
        assert_eq!(bases[&base], 2);
        assert!(pool_leases(&json!({"not": "a list"})).is_empty());
    }
}
