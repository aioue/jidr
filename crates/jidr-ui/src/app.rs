//! The running app: wires `AppWindow` callbacks to daemon calls and pushes
//! daemon data back into the view models. View state (selection, tabs,
//! theme) stays here (plan: UI-only state is not a protocol command).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use jidr_core::{JidrPaths, JidrResult};
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};
use uuid::Uuid;

use crate::bridge::{Bridge, Bridges, Conn, Data, HostKey, Update};
use crate::i18n::tr;
use crate::model::{self, Clock, DeviceInfo};
use crate::{AppWindow, ConnState, DeviceVm, HostVm, JobVm, PhoneVm, SimVm, Theme};

/// UI-thread state. Devices, phones and simulators are keyed by their host
/// and their id (D53): ids are only unique on one host.
#[derive(Default)]
pub struct State {
    /// Each host's latest data, this machine first, then saved hosts by
    /// name; the sidebar shows them in this order (#140).
    pub data: BTreeMap<HostKey, Data>,
    /// Each host's connection (this machine's is also the title bar's pill).
    pub conn: BTreeMap<HostKey, Conn>,
    pub selected: Option<(HostKey, Uuid)>,
    pub tabs: Vec<(HostKey, Uuid)>,
    pub active: Option<usize>,
    /// The selected USB phone's host and serial (#92); it wins over `selected`.
    pub selected_phone: Option<(HostKey, String)>,
    /// The selected phone's screen view is open.
    pub phone_open: bool,
    /// The selected iOS simulator's host and UDID (D50); it wins over the others.
    pub selected_sim: Option<(HostKey, String)>,
    /// The selected simulator's preview is open.
    pub sim_open: bool,
    /// Hosts whose sidebar section is folded (view state).
    pub collapsed: BTreeSet<HostKey>,
}

/// A host's data before its first load.
static EMPTY: Data = Data {
    devices: Vec::new(),
    jobs: Vec::new(),
    sdk_ready: false,
    budget: None,
    phones: Vec::new(),
    sims: Vec::new(),
};

impl State {
    /// This machine's data (empty until the local daemon answers).
    pub fn local(&self) -> &Data {
        self.data.get(&HostKey::Local).unwrap_or(&EMPTY)
    }

    /// Every host's devices in the order the sidebar lists them: this
    /// machine first, then saved hosts by name, each in its own order.
    pub fn devices(&self) -> impl Iterator<Item = (&HostKey, &DeviceInfo)> {
        self.data
            .iter()
            .flat_map(|(h, d)| d.devices.iter().map(move |i| (h, i)))
    }

    /// The `index`th item of every host's `list`, in [`devices`](Self::devices)' order.
    fn nth<'a, T>(
        &'a self,
        index: i32,
        list: impl Fn(&'a Data) -> &'a [T],
    ) -> Option<(&'a HostKey, &'a T)> {
        let i = usize::try_from(index).ok()?;
        self.data
            .iter()
            .flat_map(|(h, d)| list(d).iter().map(move |x| (h, x)))
            .nth(i)
    }

    /// The device at a flat sidebar `index`, with its host.
    pub fn device_at(&self, index: i32) -> Option<(HostKey, Uuid)> {
        self.nth(index, |d| &d.devices)
            .map(|(h, i)| (h.clone(), i.device.id))
    }

    /// The USB phone at a flat sidebar `index`, with its host.
    pub fn phone_at(&self, index: i32) -> Option<(HostKey, String)> {
        self.nth(index, |d| &d.phones)
            .map(|(h, p)| (h.clone(), p.serial.clone()))
    }

    /// The iOS simulator at a flat sidebar `index`, with its host.
    pub fn sim_at(&self, index: i32) -> Option<(HostKey, String)> {
        self.nth(index, |d| &d.sims)
            .map(|(h, s)| (h.clone(), s.udid.clone()))
    }

    /// The device `id` of `host`.
    pub fn device(&self, host: &HostKey, id: Uuid) -> Option<&DeviceInfo> {
        self.data
            .get(host)?
            .devices
            .iter()
            .find(|d| d.device.id == id)
    }

    /// The host that has the device `id` (ids are UUIDs, so one host has it).
    pub fn host_of(&self, id: Uuid) -> Option<HostKey> {
        self.devices()
            .find(|(_, d)| d.device.id == id)
            .map(|(h, _)| h.clone())
    }

    /// The active tab's host and device.
    pub fn active_tab(&self) -> Option<&(HostKey, Uuid)> {
        self.active.and_then(|i| self.tabs.get(i))
    }

    /// Keeps the tabs `keep` says yes to; the active tab stays active if it
    /// is kept (wherever it moved), else none is.
    pub fn retain_tabs(&mut self, keep: impl FnMut(&(HostKey, Uuid)) -> bool) {
        let active = self.active_tab().cloned();
        self.tabs.retain(keep);
        self.active = active.and_then(|k| self.tabs.iter().position(|t| *t == k));
    }

    /// Every host the sidebar knows, in its order: this machine, then saved
    /// hosts by name, including one that hasn't loaded yet (connecting or
    /// unreachable, so it has no devices in the flat index).
    pub fn hosts(&self) -> Vec<HostKey> {
        let mut all: BTreeSet<HostKey> =
            self.data.keys().chain(self.conn.keys()).cloned().collect();
        all.insert(HostKey::Local);
        all.into_iter().collect()
    }

    /// A remote host is saved: the sidebar gets one section per host.
    pub fn grouped(&self) -> bool {
        self.hosts().iter().any(|h| matches!(h, HostKey::Remote(_)))
    }
}

/// Whether a device of `host` gets a screen or a preview loop on this
/// machine. Only this machine's do until remote screens (#140 part 3): the
/// player's gRPC session, the phone's `adb` loop and the simulator's
/// `simctl` loop all run here and would reach this machine's emulators,
/// `adb` and `simctl`, never the host's (GAPS RA-32). A saved host's view
/// shows a placeholder instead; its log follows on a connection to the host.
pub fn screen_here(host: &HostKey) -> bool {
    *host == HostKey::Local
}

/// A tab's id in the view: the device's id on this machine (as before
/// hosts), `<id>@<host>` on a saved host. A UUID has no `@`.
pub fn tab_id(host: &HostKey, id: Uuid) -> String {
    match host {
        HostKey::Local => id.to_string(),
        HostKey::Remote(name) => format!("{id}@{name}"),
    }
}

pub type Shared = Rc<RefCell<State>>;

/// The system's dark mode.
pub fn system_dark() -> bool {
    crate::desktop::system_dark()
}

/// The system's Reduce Motion.
pub fn system_reduce_motion() -> bool {
    crate::desktop::system_reduce_motion()
}

/// Every host's devices, phones and simulators as the window lists them,
/// flat and in the sidebar's order (this machine first, then saved hosts by
/// name; [`State::device_at`] counts the same way), with the host sections
/// when a remote host is saved.
#[derive(Default)]
pub struct Lists {
    /// One per host, only when [`State::grouped`]; empty otherwise, so the
    /// sidebar looks as it did before hosts.
    pub hosts: Vec<HostVm>,
    pub devices: Vec<DeviceVm>,
    /// Each device's host and id, in `devices`' order.
    pub keys: Vec<(HostKey, Uuid)>,
    pub phones: Vec<PhoneVm>,
    pub phone_keys: Vec<(HostKey, String)>,
    pub sims: Vec<SimVm>,
    pub sim_keys: Vec<(HostKey, String)>,
}

/// Builds [`Lists`] from `state`. A saved host's device ids are its tab ids
/// (`<id>@<host>`), so the mini sidebar matches the active tab; this
/// machine's stay bare UUIDs.
pub fn lists(state: &State, clock: &Clock) -> Lists {
    fn rc<T: Clone + 'static>(v: &[T]) -> ModelRc<T> {
        ModelRc::new(VecModel::from(v.to_vec()))
    }
    let mut out = Lists::default();
    for (i, host) in state.hosts().iter().enumerate() {
        let index = i32::try_from(i).unwrap_or(i32::MAX);
        let data = state.data.get(host);
        let devices: Vec<DeviceVm> = data
            .map(|d| d.devices.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|info| DeviceVm {
                id: tab_id(host, info.device.id).into(),
                host: index,
                ..model::device_vm(info, clock)
            })
            .collect();
        let phones: Vec<PhoneVm> = data
            .map(|d| d.phones.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|p| PhoneVm {
                host: index,
                ..model::phone_vm(p)
            })
            .collect();
        let sims: Vec<SimVm> = data
            .map(|d| d.sims.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|s| SimVm {
                host: index,
                ..model::sim_vm(s)
            })
            .collect();
        let local = *host == HostKey::Local;
        let name = match host {
            HostKey::Local => model::local_host_name(),
            HostKey::Remote(n) => n.clone(),
        };
        let budget = data.and_then(|d| d.budget.as_ref());
        let typical = model::typical_mb(data.map(|d| d.devices.as_slice()).unwrap_or_default());
        let first = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
        out.hosts.push(HostVm {
            collapsed: state.collapsed.contains(host),
            first_device: first(out.devices.len()),
            first_phone: first(out.phones.len()),
            first_sim: first(out.sims.len()),
            devices: rc(&devices),
            phones: rc(&phones),
            sims: rc(&sims),
            ..model::host_vm(&name, local, state.conn.get(host), budget, typical)
        });
        if let Some(d) = data {
            out.keys
                .extend(d.devices.iter().map(|i| (host.clone(), i.device.id)));
            out.phone_keys
                .extend(d.phones.iter().map(|p| (host.clone(), p.serial.clone())));
            out.sim_keys
                .extend(d.sims.iter().map(|s| (host.clone(), s.udid.clone())));
        }
        out.devices.extend(devices);
        out.phones.extend(phones);
        out.sims.extend(sims);
    }
    if !state.grouped() {
        out.hosts.clear();
    }
    out
}

/// The jobs list: the downloads and setups among this machine's jobs.
fn job_rows(jobs: &[jidr_core::Job]) -> ModelRc<JobVm> {
    let rows: Vec<_> = jobs
        .iter()
        .filter(|j| {
            j.kind == "image.install"
                || j.kind == "sdk.install"
                || j.kind == "base.create"
                || j.kind.starts_with("root.")
        })
        .map(|j| {
            // B5: real bytes while the daemon reports a download.
            let bytes = j.bytes.map(|b| (b.done, b.total));
            model::job_vm(j, &job_title(j), bytes, None)
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

/// Takes a `job.progress` event of `host` into its job (UI thread), without
/// the reload other job events cause.
pub fn job_progress(app: &AppWindow, host: &HostKey, event: &serde_json::Value) {
    let state = state();
    let mut st = state.borrow_mut();
    let id = event["job"].as_str().and_then(|s| s.parse::<Uuid>().ok());
    let Some(job) = st
        .data
        .get_mut(host)
        .and_then(|d| d.jobs.iter_mut().find(|j| Some(j.id) == id))
    else {
        return;
    };
    job.progress = event["progress"]
        .as_f64()
        .map(|p| (p as f32).clamp(0.0, 1.0));
    job.message = event["message"].as_str().unwrap_or_default().to_string();
    job.bytes = serde_json::from_value(event["bytes"].clone()).ok();
    if *host == HostKey::Local {
        app.set_jobs(job_rows(&st.local().jobs));
    }
}

/// Pushes `state` into the window's models: every host's devices, phones
/// and simulators (sectioned by host once a remote host is saved), this
/// machine's jobs, SDK state and budget meter.
pub fn render(app: &AppWindow, state: &State) {
    render_at(app, state, &Clock::system());
}

/// [`render`] at `clock` (goldens use a fixed one).
pub fn render_at(app: &AppWindow, state: &State, clock: &Clock) {
    let local = state.local();
    let lists = lists(state, clock);
    let pos =
        |key: Option<&(HostKey, Uuid)>| key.and_then(|k| lists.keys.iter().position(|x| x == k));
    let selected = pos(state.selected.as_ref()).or(if lists.devices.is_empty() {
        None
    } else {
        Some(0)
    });
    let tabs: Vec<_> = state
        .tabs
        .iter()
        .filter_map(|key| {
            let vm = &lists.devices[pos(Some(key))?];
            Some(model::tab_vm(vm))
        })
        .collect();
    let jobs = job_rows(&local.jobs);
    let index = |i: Option<usize>| i.map(|i| i as i32).unwrap_or(-1);
    app.set_hosts(ModelRc::new(VecModel::from(lists.hosts)));
    app.set_devices(ModelRc::new(VecModel::from(lists.devices)));
    app.set_jobs(jobs);
    app.set_tabs(ModelRc::new(VecModel::from(tabs)));
    app.set_selected(index(selected));
    app.set_active_tab(index(state.active));
    app.set_active_device(index(pos(state.active_tab())));
    app.set_sdk_ready(local.sdk_ready);
    let phone = state
        .selected_phone
        .as_ref()
        .and_then(|k| lists.phone_keys.iter().position(|x| x == k));
    app.set_phones(ModelRc::new(VecModel::from(lists.phones)));
    app.set_selected_phone(index(phone));
    app.set_phone_open(phone.is_some() && state.phone_open);
    if phone.is_some() {
        app.set_selected(-1);
    }
    let sim = state
        .selected_sim
        .as_ref()
        .and_then(|k| lists.sim_keys.iter().position(|x| x == k));
    app.set_sims(ModelRc::new(VecModel::from(lists.sims)));
    app.set_selected_sim(index(sim));
    app.set_sim_open(sim.is_some() && state.sim_open);
    if sim.is_some() {
        app.set_selected(-1);
        app.set_selected_phone(-1);
    }
    app.set_budget(
        local
            .budget
            .as_ref()
            .map(|b| model::budget_vm(b, model::typical_mb(&local.devices)))
            .unwrap_or_default(),
    );
}

/// Brings the running devices' "Running · 2 m" and uptime up to `clock`,
/// in place: rows only change their text, so nothing is rebuilt. Nothing
/// else renders while a device just runs, and a saved host's device tab
/// shows that pill where a local one shows its screen, so it stood still
/// (#140).
pub fn tick_uptime(app: &AppWindow, state: &State, clock: &Clock) {
    if !state
        .devices()
        .any(|(_, d)| matches!(d.device.status, jidr_core::DeviceStatus::Running))
    {
        return;
    }
    let lists = lists(state, clock);
    retext(&app.get_devices(), &lists.devices);
    let hosts = app.get_hosts();
    for (i, fresh) in lists.hosts.iter().enumerate() {
        if let Some(h) = hosts.row_data(i) {
            let fresh: Vec<DeviceVm> = fresh.devices.iter().collect();
            retext(&h.devices, &fresh);
        }
    }
}

/// Copies `fresh`'s status and uptime into the rows of `model` showing the
/// same device whose text changed.
fn retext(model: &ModelRc<DeviceVm>, fresh: &[DeviceVm]) {
    for (i, vm) in fresh.iter().enumerate() {
        let Some(mut row) = model.row_data(i) else {
            continue;
        };
        if row.id == vm.id && (row.status != vm.status || row.uptime != vm.uptime) {
            row.status = vm.status.clone();
            row.uptime = vm.uptime.clone();
            model.set_row_data(i, row);
        }
    }
}

fn job_title(j: &jidr_core::Job) -> String {
    match j.kind.as_str() {
        "image.install" | "sdk.install" => {
            if j.message.is_empty() {
                tr!("Downloading")
            } else {
                j.message.clone()
            }
        }
        k if k.starts_with("root.") => tr!("Setting up root"),
        "base.create" => tr!("Saving a base"),
        k => k.to_string(),
    }
}

/// Shows a toast for a few seconds.
pub fn toast(weak: &Weak<AppWindow>, text: String) {
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = weak.upgrade() {
            app.set_toast(text.clone().into());
            let w = app.as_weak();
            slint::Timer::single_shot(std::time::Duration::from_secs(4), move || {
                if let Some(app) = w.upgrade()
                    && app.get_toast() == text.as_str()
                {
                    app.set_toast("".into());
                }
            });
        }
    });
}

/// Toast an error, or a confirmation on success.
pub fn report(
    weak: &Weak<AppWindow>,
    ok: impl Into<String>,
) -> impl FnOnce(JidrResult<Value>) + Send + 'static {
    let weak = weak.clone();
    let ok = ok.into();
    move |r| match r {
        Ok(_) if !ok.is_empty() => toast(&weak, ok),
        Ok(_) => {}
        Err(e) => toast(&weak, e.message),
    }
}

/// Everything the UI-thread controllers share.
pub struct Ctx {
    pub app: AppWindow,
    /// One bridge per host: the local daemon and each saved host (D53).
    pub bridges: Bridges,
    pub state: Shared,
    pub paths: JidrPaths,
    pub prefs: RefCell<crate::settings::Prefs>,
    /// Secondary windows (setup, settings) kept alive while shown.
    pub windows: RefCell<Vec<Box<dyn std::any::Any>>>,
    /// Catalog for the create sheet, loaded when it opens.
    pub catalog: RefCell<Catalog>,
    /// What the confirmation dialog will do.
    pub pending_confirm: RefCell<Option<Box<dyn Fn()>>>,
    /// The device window's live session.
    pub player: RefCell<crate::player::Player>,
    /// The device a refused start was for, and the daemon's details (D42).
    pub pending_exhausted: RefCell<Option<(Uuid, crate::model::Exhausted)>>,
}

#[derive(Default)]
pub struct Catalog {
    pub profiles: Vec<jidr_core::HardwareProfile>,
    pub images: Vec<jidr_core::SystemImage>,
    /// Device being edited.
    pub editing: Option<Uuid>,
    /// The edit sheet's auto-hibernate choices.
    pub hibernate: crate::device_form::HibernateChoices,
}

impl Ctx {
    /// The host and id of the device at a flat sidebar `index` (every
    /// host's devices, this machine first; see [`State::devices`]).
    pub fn device_id(&self, index: i32) -> Option<(HostKey, Uuid)> {
        self.state.borrow().device_at(index)
    }

    /// The bridge of the host that has the device `id` (D53): every action
    /// on a device goes through it. `None` when no host lists the device or
    /// its host was removed; callers then do nothing.
    pub fn bridge_of(&self, id: Uuid) -> Option<Arc<Bridge>> {
        let host = self.state.borrow().host_of(id)?;
        self.bridges.get(&host)
    }

    /// The device `id`, on whichever host has it.
    pub fn info(&self, id: Uuid) -> Option<crate::model::DeviceInfo> {
        self.state
            .borrow()
            .devices()
            .find(|(_, d)| d.device.id == id)
            .map(|(_, d)| d.clone())
    }

    pub fn rerender(self: &Rc<Self>) {
        render(&self.app, &self.state.borrow());
        crate::player::sync(self);
        crate::preview::sync(self);
        crate::root::sync(self);
    }

    /// Applies the Language pref everywhere, live: Slint re-translates its
    /// strings, the Rust-built ones are rendered again, and every window
    /// mirrors for right-to-left.
    pub fn apply_language(self: &Rc<Self>) {
        crate::i18n::set(crate::i18n::Lang::resolve(&self.prefs.borrow().language));
        crate::i18n::theme(&self.app);
        for w in self.windows.borrow().iter() {
            if let Some(w) = w.downcast_ref::<crate::SettingsWindow>() {
                crate::i18n::theme(w);
            } else if let Some(w) = w.downcast_ref::<crate::SetupWindow>() {
                crate::i18n::theme(w);
            }
        }
        self.rerender();
    }

    /// Applies the Appearance pref (System follows the OS).
    pub fn apply_appearance(&self) {
        let dark = match self.prefs.borrow().appearance {
            1 => false,
            2 => true,
            _ => system_dark(),
        };
        self.app.global::<Theme>().set_dark(dark);
    }
}

thread_local! {
    /// The UI thread's state; IO-thread updates reach it via the event loop.
    static STATE: Shared = Rc::default();
    /// The controllers' context, once the app runs.
    static CTX: RefCell<Option<Rc<Ctx>>> = const { RefCell::new(None) };
    /// Ticks the running devices' uptime ([`tick_uptime`]).
    static UPTIME: slint::Timer = slint::Timer::default();
}

/// The running app's context (UI thread only).
pub fn ctx() -> Option<Rc<Ctx>> {
    CTX.with(|c| c.borrow().clone())
}

/// The UI thread's shared state.
pub fn state() -> Shared {
    STATE.with(Rc::clone)
}

/// Feeds bridge updates into the window (called on the IO thread). Every
/// host's data and connection go into [`State`] and its sidebar section
/// (#140); the title bar's pill stays this machine's. Events reach the
/// panels, which follow only the active tab's host.
pub fn sink(weak: Weak<AppWindow>) -> impl Fn(Update) + Send + Sync + 'static {
    move |u: Update| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = weak.upgrade() else { return };
            // A host removed in Settings › Hosts: what its bridge sent
            // before it stopped must not bring its section back.
            if let (HostKey::Remote(_), Some(c)) = (u.host(), ctx())
                && c.bridges.get(u.host()).is_none()
            {
                return;
            }
            if let Update::Conn(host, conn) = &u {
                state().borrow_mut().conn.insert(host.clone(), conn.clone());
                // The host headers and Settings › Hosts show every host's state.
                render(&app, &state().borrow());
                if let Some(c) = ctx() {
                    crate::settings::hosts::refresh_open(&c);
                }
            }
            match u {
                Update::Conn(HostKey::Local, conn) => {
                    if matches!(conn, Conn::Online)
                        && let Some(c) = ctx()
                    {
                        crate::settings::sync_from_daemon(&c);
                    }
                    let (s, text) = match conn {
                        Conn::Connecting => {
                            (ConnState::Connecting, tr!("Connecting to the daemon…"))
                        }
                        Conn::Online => (ConnState::Online, String::new()),
                        Conn::Reconnecting(t) => (ConnState::Reconnecting, t),
                        Conn::NeedsAttention(t) => (ConnState::NeedsAttention, t),
                    };
                    app.set_conn(s);
                    app.set_conn_text(text.into());
                }
                Update::Data(host, data) => apply_data(&app, host, data),
                Update::Event(host, ev) => {
                    if ev.topic == "job.progress" {
                        job_progress(&app, &host, &ev.data);
                    }
                    if let Some(c) = ctx() {
                        crate::widgets::on_event(&c, &host, &ev);
                    }
                }
                Update::Conn(HostKey::Remote(_), _) => {}
            }
        });
    }
}

/// Takes a fresh device list from `host`'s daemon (UI thread). Tabs of its
/// devices that are gone close.
pub fn apply_data(app: &AppWindow, host: HostKey, data: Data) {
    let state = state();
    let mut st = state.borrow_mut();
    let ids: HashSet<Uuid> = data.devices.iter().map(|d| d.device.id).collect();
    st.retain_tabs(|(h, t)| *h != host || ids.contains(t));
    st.data.insert(host, data);
    render(app, &st);
    drop(st);
    if let Some(c) = ctx() {
        crate::player::sync(&c);
        crate::preview::sync(&c);
        crate::phones::sync(&c);
        crate::simulators::sync(&c);
        // Starts a root setup queued for a device that just arrived (a new
        // Full-root device), instead of waiting for the next selection.
        crate::root::sync(&c);
    }
}

/// Starts the GUI: native window, theme from the system, daemon connection.
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    crate::startup::use_saved_language();
    select_backend()?;
    let app = AppWindow::new()?;
    // macOS draws its own traffic lights; elsewhere the window manager
    // draws the title bar (D55).
    app.set_draw_lights(false);
    app.global::<Theme>()
        .set_reduce_motion(system_reduce_motion());

    let paths = JidrPaths::discover()?;
    let bridges = Bridges::new(paths.clone(), sink(app.as_weak()))?;
    let ctx = Rc::new(Ctx {
        app: app.clone_strong(),
        bridges,
        state: state(),
        prefs: RefCell::new(crate::settings::Prefs::load(&paths.data)),
        paths,
        windows: RefCell::default(),
        catalog: RefCell::default(),
        pending_confirm: RefCell::default(),
        player: RefCell::default(),
        pending_exhausted: RefCell::default(),
    });
    CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));
    ctx.apply_appearance();
    // After the first component exists, so Slint's bundled translations are loaded.
    ctx.apply_language();
    crate::launcher::wire(&ctx);
    crate::player::wire(&ctx);
    crate::preview::wire(&ctx);
    crate::widgets::wire(&ctx);
    crate::snapshots::wire(&ctx);
    crate::root::wire(&ctx);
    crate::phones::wire(&ctx);
    crate::simulators::wire(&ctx);
    wire_hosts(&ctx);
    UPTIME.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(1),
            || {
                if let Some(c) = crate::app::ctx() {
                    tick_uptime(&c.app, &c.state.borrow(), &Clock::system());
                }
            },
        );
    });
    auto_open(&ctx);
    ctx.bridges.connect();
    // An event, not a timer: the loop runs due timers before it creates the window.
    slint::invoke_from_event_loop(crate::startup::mark_started)?;
    app.run()?;
    Ok(())
}

/// The host headers' controls (#140): fold a section, try an unreachable
/// host again, open Settings for one that needs attention.
fn wire_hosts(ctx: &Rc<Ctx>) {
    let host = |c: &Ctx, i: i32| {
        let i = usize::try_from(i).ok()?;
        c.state.borrow().hosts().into_iter().nth(i)
    };
    let c = ctx.clone();
    ctx.app.on_toggle_host(move |i| {
        let Some(h) = host(&c, i) else { return };
        {
            let mut st = c.state.borrow_mut();
            if !st.collapsed.remove(&h) {
                st.collapsed.insert(h);
            }
        }
        render(&c.app, &c.state.borrow());
    });
    let c = ctx.clone();
    ctx.app.on_retry_host(move |i| {
        if let Some(b) = host(&c, i).and_then(|h| c.bridges.get(&h)) {
            b.retry();
        }
    });
    let c = ctx.clone();
    ctx.app.on_host_settings(move |i| {
        if let Some(h) = host(&c, i) {
            open_host_settings(&c, &h);
        }
    });
}

/// Opens Settings › Hosts for a host that needs attention, and tests it
/// there, so its error shows with the fix.
pub fn open_host_settings(ctx: &Rc<Ctx>, host: &HostKey) {
    crate::settings::open(ctx, crate::settings::hosts::TAB);
    if let HostKey::Remote(name) = host {
        crate::settings::hosts::test(ctx, name);
    }
}

/// Starts the bridge of a host just saved (Settings › Hosts, or the CLI's
/// `hosts.json`): its sidebar section appears, connecting (#140).
pub fn add_host(ctx: &Rc<Ctx>, name: &str) {
    let host = HostKey::Remote(name.to_owned());
    ctx.bridges.start_remote(name);
    ctx.state
        .borrow_mut()
        .conn
        .entry(host)
        .or_insert(Conn::Connecting);
    render(&ctx.app, &ctx.state.borrow());
}

/// Forgets a removed host: stops its bridge (and its connection), drops
/// its data, state and folding, its selections and its tabs, and renders
/// again without its section. This machine is never forgotten.
pub fn forget_host(ctx: &Rc<Ctx>, host: &HostKey) {
    if *host == HostKey::Local {
        return;
    }
    ctx.bridges.stop(host);
    {
        let mut st = ctx.state.borrow_mut();
        st.data.remove(host);
        st.conn.remove(host);
        st.collapsed.remove(host);
        st.retain_tabs(|(h, _)| h != host);
        if st.selected.as_ref().is_some_and(|(h, _)| h == host) {
            st.selected = None;
        }
        if st.selected_phone.as_ref().is_some_and(|(h, _)| h == host) {
            st.selected_phone = None;
            st.phone_open = false;
        }
        if st.selected_sim.as_ref().is_some_and(|(h, _)| h == host) {
            st.selected_sim = None;
            st.sim_open = false;
        }
    }
    ctx.rerender();
    crate::phones::sync(ctx);
    crate::simulators::sync(ctx);
}

/// Dev hook: `JIDR_PLAYER_DEVICE=<name>` opens that device's tab (starting
/// it if needed) once the daemon's device list arrives.
fn auto_open(ctx: &Rc<Ctx>) {
    let Ok(name) = std::env::var("JIDR_PLAYER_DEVICE") else {
        return;
    };
    let c = ctx.clone();
    let timer = slint::Timer::default();
    let started = std::cell::Cell::new(false);
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(500),
        move || {
            let found = c
                .state
                .borrow()
                .local()
                .devices
                .iter()
                .find(|d| d.device.name.eq_ignore_ascii_case(&name))
                .map(|d| (d.device.id, d.device.status.clone()));
            let Some((id, status)) = found else { return };
            let key = (HostKey::Local, id);
            if c.state.borrow().tabs.contains(&key) {
                return;
            }
            if matches!(status, jidr_core::DeviceStatus::Stopped) && !started.get() {
                started.set(true);
                crate::launcher::start(&c, id);
            }
            crate::launcher::open_tab(&c, key);
        },
    );
    ctx.windows.borrow_mut().push(Box::new(timer));
}

fn select_backend() -> Result<(), slint::PlatformError> {
    let selector = slint::BackendSelector::new().backend_name("winit".into());
    #[cfg(target_os = "macos")]
    let selector = selector.with_winit_window_attributes_hook(|attrs| {
        use slint::winit_030::winit::platform::macos::WindowAttributesExtMacOS;
        attrs
            .with_titlebar_transparent(true)
            .with_fullsize_content_view(true)
            .with_title_hidden(true)
    });
    // The Wayland app ID and X11 class: desktops match them to
    // `ly.jidr.Jidr.desktop` for the dock icon (D55).
    #[cfg(target_os = "linux")]
    let selector = selector.with_winit_window_attributes_hook(|attrs| {
        use slint::winit_030::winit::platform::wayland::WindowAttributesExtWayland;
        attrs.with_name("ly.jidr.Jidr", "jidr")
    });
    selector.select()
}

/// A UI-thread continuation waiting for a value from the IO thread.
pub type Token = u64;

type Continuation = Box<dyn FnOnce(Box<dyn std::any::Any + Send>)>;

thread_local! {
    static PENDING: RefCell<(Token, std::collections::HashMap<Token, Continuation>)> =
        RefCell::new((0, std::collections::HashMap::new()));
}

/// Parks `f` (which may hold UI-thread values such as `Rc<Ctx>`) and
/// returns a `Send` token; `fire(token, value)` runs it on the UI thread.
pub fn defer<T: Send + 'static>(f: impl FnOnce(T) + 'static) -> Token {
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        p.0 += 1;
        let token = p.0;
        p.1.insert(
            token,
            Box::new(move |v: Box<dyn std::any::Any + Send>| {
                if let Ok(v) = v.downcast::<T>() {
                    f(*v);
                }
            }),
        );
        token
    })
}

/// Runs a deferred continuation on the UI thread (callable from any thread).
pub fn fire<T: Send + 'static>(token: Token, value: T) {
    let _ = slint::invoke_from_event_loop(move || {
        let f = PENDING.with(|p| p.borrow_mut().1.remove(&token));
        if let Some(f) = f {
            f(Box::new(value));
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::RootUi;
    use jidr_core::RootMode;
    use slint::Model;
    use slint::platform::{Key, PointerEventButton, WindowEvent};

    /// Regression: pruning one host's closed devices kept the active index,
    /// so the active tab jumped to another host's tab (code review P3-2).
    #[test]
    fn pruning_a_hosts_tabs_keeps_the_active_tab_of_another_host() {
        let mini = HostKey::Remote("mini".into());
        let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let mut st = State {
            tabs: vec![(mini.clone(), a), (HostKey::Local, b), (HostKey::Local, c)],
            active: Some(1),
            ..State::default()
        };
        st.retain_tabs(|(h, _)| *h != mini);
        assert_eq!(st.active_tab(), Some(&(HostKey::Local, b)));
        // The active tab itself closed: none is active.
        st.retain_tabs(|(_, t)| *t != b);
        assert_eq!(st.tabs, vec![(HostKey::Local, c)]);
        assert_eq!(st.active, None);
    }

    #[test]
    fn a_new_full_root_device_starts_its_setup_when_the_list_brings_it_in() {
        // Regression: `root.set magisk` for a just-created device waited in
        // the queue until the person selected it (only a re-render drained
        // the queue), so the device stayed Stopped.
        crate::offscreen::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let app = AppWindow::new().unwrap();
        let paths = JidrPaths::under(tmp.path());
        let ctx = Rc::new(Ctx {
            app: app.clone_strong(),
            bridges: Bridges::new(paths.clone(), |_| {}).unwrap(),
            state: state(),
            prefs: RefCell::default(),
            paths,
            windows: RefCell::default(),
            catalog: RefCell::default(),
            pending_confirm: RefCell::default(),
            player: RefCell::default(),
            pending_exhausted: RefCell::default(),
        });
        CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));

        let tablet = crate::fixtures::device_infos()
            .into_iter()
            .find(|i| i.device.name == "Tablet 11")
            .unwrap();
        crate::root::start(&ctx, tablet.device.id, RootMode::Magisk);
        assert!(!app.global::<RootUi>().get_open(), "queued, not started");

        apply_data(
            &app,
            HostKey::Local,
            Data {
                devices: vec![tablet],
                ..Data::default()
            },
        );
        assert!(
            app.global::<RootUi>().get_open(),
            "the Root sheet opens and root.set runs once the device is listed"
        );
    }

    #[test]
    fn a_flat_index_names_the_host_and_the_device_local_first() {
        let infos = crate::fixtures::device_infos();
        let phones = crate::fixtures::phones();
        let id = |i: usize| infos[i].device.id;
        let mini = HostKey::Remote("mini".into());
        let attic = HostKey::Remote("attic".into());
        let mut st = State::default();
        // Hosts arrive in any order; the sidebar's is this machine, then by name.
        st.data.insert(
            mini.clone(),
            Data {
                devices: vec![infos[3].clone()],
                phones: phones.clone(),
                ..Data::default()
            },
        );
        st.data.insert(
            attic.clone(),
            Data {
                devices: vec![infos[2].clone()],
                ..Data::default()
            },
        );
        st.data.insert(
            HostKey::Local,
            Data {
                devices: infos[..2].to_vec(),
                ..Data::default()
            },
        );

        let order: Vec<_> = (0..5).map(|i| st.device_at(i)).collect();
        assert_eq!(
            order,
            [
                Some((HostKey::Local, id(0))),
                Some((HostKey::Local, id(1))),
                Some((attic.clone(), id(2))),
                Some((mini.clone(), id(3))),
                None,
            ]
        );
        assert_eq!(st.device_at(-1), None);
        // This machine has no phone: the first is mini's.
        assert_eq!(
            st.phone_at(0),
            Some((mini.clone(), phones[0].serial.clone()))
        );
        assert_eq!(st.sim_at(0), None);
        assert_eq!(st.host_of(id(3)), Some(mini.clone()));
        assert_eq!(st.device(&attic, id(3)).map(|d| d.device.id), None);
        assert_eq!(st.local().devices.len(), 2);
        // Tabs: a local device's id as before hosts, a saved host's named.
        assert_eq!(tab_id(&HostKey::Local, id(0)), id(0).to_string());
        assert_eq!(tab_id(&mini, id(3)), format!("{}@mini", id(3)));
    }

    #[test]
    fn with_no_saved_hosts_the_index_is_the_local_list() {
        let infos = crate::fixtures::device_infos();
        let mut st = State::default();
        assert_eq!(st.device_at(0), None, "nothing before the first load");
        st.data.insert(
            HostKey::Local,
            Data {
                devices: infos.clone(),
                ..Data::default()
            },
        );
        for (i, info) in infos.iter().enumerate() {
            let i = i32::try_from(i).unwrap();
            assert_eq!(st.device_at(i), Some((HostKey::Local, info.device.id)));
        }
    }

    /// A context on `app` whose bridges never connect (offscreen tests).
    pub(crate) fn test_ctx(app: &AppWindow, dir: &std::path::Path) -> Rc<Ctx> {
        let paths = JidrPaths::under(dir);
        let ctx = Rc::new(Ctx {
            app: app.clone_strong(),
            bridges: Bridges::new(paths.clone(), |_| {}).unwrap(),
            state: state(),
            prefs: RefCell::default(),
            paths,
            windows: RefCell::default(),
            catalog: RefCell::default(),
            pending_confirm: RefCell::default(),
            player: RefCell::default(),
            pending_exhausted: RefCell::default(),
        });
        CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));
        ctx
    }

    #[test]
    fn host_lists_follow_the_flat_index_this_machine_first() {
        crate::i18n::set(crate::i18n::Lang::En);
        let mut st = crate::fixtures::hosts_state();
        // A saved host that never answered has a header and no devices.
        let zed = HostKey::Remote("zed".into());
        st.conn.insert(zed.clone(), Conn::Connecting);
        let l = lists(&st, &crate::fixtures::clock());

        let names: Vec<_> = l.hosts.iter().map(|h| h.name.to_string()).collect();
        assert_eq!(
            names,
            [
                model::local_host_name(),
                "attic".into(),
                "mac-mini".into(),
                "zed".into()
            ]
        );
        assert_eq!(st.hosts().len(), 4);
        // Flat lists in the index's order, each item naming its host.
        for (i, key) in l.keys.iter().enumerate() {
            assert_eq!(st.device_at(i32::try_from(i).unwrap()).as_ref(), Some(key));
            let host = st.hosts().iter().position(|h| *h == key.0).unwrap();
            assert_eq!(l.devices[i].host, i32::try_from(host).unwrap());
            assert_eq!(l.devices[i].id, tab_id(&key.0, key.1).as_str());
        }
        assert_eq!(l.keys.len(), 5);
        assert_eq!(
            l.devices[0].id,
            st.local().devices[0].device.id.to_string().as_str()
        );
        assert!(l.devices[2].id.ends_with("@attic"));
        // Each section holds its own items and where they start.
        let firsts: Vec<_> = l
            .hosts
            .iter()
            .map(|h| (h.first_device, h.devices.row_count()))
            .collect();
        assert_eq!(firsts, [(0, 2), (2, 1), (3, 2), (5, 0)]);
        assert_eq!((l.hosts[2].first_sim, l.hosts[2].sims.row_count()), (0, 1));
        assert_eq!(l.sims[0].host, 2);
        assert_eq!(l.phones[0].host, 0);
        // States and budgets.
        let states: Vec<_> = l.hosts.iter().map(|h| h.state).collect();
        assert_eq!(
            states,
            [
                ConnState::Online,
                ConnState::Offline,
                ConnState::Online,
                ConnState::Connecting
            ]
        );
        assert_eq!(l.hosts[2].text, "mac-mini · connected · 3 of 12 GB");
        assert_eq!(l.hosts[1].text, "attic · unreachable");
        assert!(l.hosts[0].local && !l.hosts[0].budget.known);

        st.collapsed.insert(HostKey::Remote("attic".into()));
        let l = lists(&st, &crate::fixtures::clock());
        assert!(l.hosts[1].collapsed && !l.hosts[2].collapsed);
        assert_eq!(
            l.keys.len(),
            5,
            "a folded section keeps its place in the index"
        );
    }

    #[test]
    fn with_no_saved_hosts_there_are_no_sections() {
        let mut st = crate::fixtures::hosts_state();
        st.data.retain(|h, _| *h == HostKey::Local);
        st.conn.retain(|h, _| *h == HostKey::Local);
        assert!(!st.grouped());
        let l = lists(&st, &crate::fixtures::clock());
        assert!(l.hosts.is_empty());
        let ids: Vec<_> = l.devices.iter().map(|d| d.id.to_string()).collect();
        let bare: Vec<_> = st
            .local()
            .devices
            .iter()
            .map(|d| d.device.id.to_string())
            .collect();
        assert_eq!(ids, bare);
        assert!(l.devices.iter().all(|d| d.host == 0));
    }

    /// Renders the window and returns its pixels.
    fn pixels(app: &AppWindow) -> Vec<u8> {
        crate::offscreen::render(app.window(), 1440, 900)
            .unwrap()
            .as_bytes()
            .to_vec()
    }

    #[test]
    fn the_sidebar_shows_host_sections_only_once_a_host_is_saved() {
        crate::offscreen::init().unwrap();
        crate::i18n::set(crate::i18n::Lang::En);
        let clock = crate::fixtures::clock();
        let full = crate::fixtures::hosts_state();
        let mut alone = crate::fixtures::hosts_state();
        alone.data.retain(|h, _| *h == HostKey::Local);
        alone.conn.retain(|h, _| *h == HostKey::Local);

        // No saved host: no header, and the window is what the sidebar
        // showed before hosts, fed this machine's lists directly.
        let app = AppWindow::new().unwrap();
        render_at(&app, &alone, &clock);
        assert_eq!(app.get_hosts().row_count(), 0);
        let before = AppWindow::new().unwrap();
        let local = alone.local();
        before.set_devices(ModelRc::new(VecModel::from(crate::fixtures::vms(
            &local.devices,
        ))));
        before.set_phones(ModelRc::new(VecModel::from(
            local.phones.iter().map(model::phone_vm).collect::<Vec<_>>(),
        )));
        before.set_selected(0);
        before.set_budget(model::budget_vm(
            local.budget.as_ref().unwrap(),
            model::typical_mb(&local.devices),
        ));
        let alone_px = pixels(&app);
        assert!(
            alone_px == pixels(&before),
            "no host: the sidebar is unchanged"
        );

        // Two saved hosts: a section each, after this machine's.
        render_at(&app, &full, &clock);
        let hosts = app.get_hosts();
        assert_eq!(hosts.row_count(), 3);
        let mini = hosts.row_data(2).unwrap();
        assert_eq!(mini.name, "mac-mini");
        assert_eq!(mini.devices.row_count(), 2);
        assert_eq!(hosts.row_data(1).unwrap().state, ConnState::Offline);
        assert_eq!(app.get_devices().row_count(), 5);
        assert!(pixels(&app) != alone_px, "the sections are drawn");

        // The hosts gone again: back to the plain sidebar.
        render_at(&app, &alone, &clock);
        assert!(pixels(&app) == alone_px);
    }

    /// Regression (#140, hand check): a saved host's device tab showed
    /// "Running · 1 s" until something else rendered, ~30 s later.
    #[test]
    fn a_remote_device_tabs_uptime_ticks() {
        crate::offscreen::init().unwrap();
        crate::i18n::set(crate::i18n::Lang::En);
        let mut clock = crate::fixtures::clock();
        let mut st = crate::fixtures::hosts_state();
        let mini = HostKey::Remote("mac-mini".into());
        let mut running = crate::fixtures::device_infos()[0].clone();
        running.device.id = Uuid::from_u128(900);
        if let Some(rt) = running.device.runtime.as_mut() {
            rt.started_at = clock.now - chrono::Duration::seconds(1);
        }
        st.data
            .get_mut(&mini)
            .unwrap()
            .devices
            .push(running.clone());
        st.tabs = vec![(mini, running.device.id)];
        st.active = Some(0);
        let app = AppWindow::new().unwrap();
        render_at(&app, &st, &clock);
        let tab = usize::try_from(app.get_active_device()).unwrap();
        let shown = |app: &AppWindow| app.get_devices().row_data(tab).unwrap();
        // Its row in the mac-mini section of the sidebar.
        let in_section = |app: &AppWindow| {
            let id = shown(app).id;
            app.get_hosts()
                .iter()
                .find_map(|h| h.devices.iter().find(|d| d.id == id))
                .unwrap()
        };
        assert_eq!(shown(&app).status, model::status_label(&running, clock.now));

        clock.now += chrono::Duration::seconds(25);
        tick_uptime(&app, &st, &clock);
        let status = model::status_label(&running, clock.now);
        assert!(status.contains("26"), "{status}");
        assert_eq!(shown(&app).status, status);
        assert_eq!(in_section(&app).status, status);
        assert_eq!(shown(&app).uptime, in_section(&app).uptime);
        assert!(shown(&app).uptime.contains("26"));
    }

    #[test]
    fn a_remote_selection_starts_no_local_screen_log_or_preview() {
        crate::offscreen::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let app = AppWindow::new().unwrap();
        let ctx = test_ctx(&app, tmp.path());
        let mini = HostKey::Remote("mini".into());
        let mut running = crate::fixtures::device_infos()[0].clone();
        assert!(matches!(
            running.device.status,
            jidr_core::DeviceStatus::Running
        ));
        running.device.id = Uuid::from_u128(900);
        let phone = crate::fixtures::phones()[0].clone();
        let sim = crate::fixtures::sims()[0].clone();
        let data = Data {
            devices: vec![running.clone()],
            phones: vec![phone.clone()],
            sims: vec![sim.clone()],
            ..Data::default()
        };
        {
            let mut st = ctx.state.borrow_mut();
            st.data.insert(mini.clone(), data.clone());
            st.tabs = vec![(mini.clone(), running.device.id)];
            st.active = Some(0);
            st.selected_phone = Some((mini.clone(), phone.serial.clone()));
            st.phone_open = true;
            st.selected_sim = Some((mini.clone(), sim.udid.clone()));
            st.sim_open = true;
        }
        crate::player::sync(&ctx);
        crate::phones::sync(&ctx);
        crate::simulators::sync(&ctx);
        assert!(!ctx.player.borrow().screen_live(), "no gRPC session here");
        // RB6: the log follows on a connection to mini, not this machine's.
        assert_eq!(ctx.player.borrow().log_host(), Some(&mini));
        assert_eq!(crate::phones::following(), None, "no adb loop here");
        assert_eq!(crate::simulators::following(), None, "no simctl loop here");

        // The same phone and device on this machine do get them.
        {
            let mut st = ctx.state.borrow_mut();
            st.data.remove(&mini);
            st.data.insert(HostKey::Local, data);
            st.tabs = vec![(HostKey::Local, running.device.id)];
            st.selected_phone = Some((HostKey::Local, phone.serial.clone()));
            st.selected_sim = None;
        }
        crate::player::sync(&ctx);
        crate::phones::sync(&ctx);
        assert!(ctx.player.borrow().screen_live());
        assert_eq!(ctx.player.borrow().log_host(), Some(&HostKey::Local));
        assert_eq!(crate::phones::following(), Some(phone.serial));
    }

    /// Presses `text` with ⌘ held. On macOS Slint's winit backend reports ⌘
    /// as Control (it swaps ⌘ and ⌃ like Qt), so ⌘ is dispatched as
    /// `Key::Control` here, the way the real window delivers it.
    fn press_cmd(app: &AppWindow, text: &str) {
        let w = app.window();
        let ctrl: slint::SharedString = Key::Control.into();
        w.dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
        w.dispatch_event(WindowEvent::KeyPressed { text: text.into() });
        w.dispatch_event(WindowEvent::KeyReleased { text: text.into() });
        w.dispatch_event(WindowEvent::KeyReleased { text: ctrl });
    }

    fn record_shortcuts(app: &AppWindow) -> Rc<RefCell<Vec<String>>> {
        let fired = Rc::new(RefCell::new(Vec::new()));
        let f = fired.clone();
        app.on_shortcut(move |s| f.borrow_mut().push(s.to_string()));
        fired
    }

    /// Regression (#174): the Save snapshot sheet left the focus on the
    /// window, so typing went nowhere and Return opened the selected device
    /// behind the sheet.
    #[test]
    fn the_save_snapshot_sheet_takes_the_keyboard_and_return_saves() {
        crate::offscreen::init().unwrap();
        let app = crate::goldens::populated(crate::goldens::Variant::Dark).unwrap();
        app.show().unwrap();
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        let opened = Rc::new(RefCell::new(Vec::new()));
        let o = opened.clone();
        app.on_open_device(move |i| o.borrow_mut().push(i));
        let saved = Rc::new(RefCell::new(Vec::new()));
        let s = saved.clone();
        app.on_snapshot_save(move |n| s.borrow_mut().push(n.to_string()));

        app.set_save_name("Before".into());
        app.set_save_open(true);
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        let w = app.window();
        for c in ["M", "e"] {
            w.dispatch_event(WindowEvent::KeyPressed { text: c.into() });
            w.dispatch_event(WindowEvent::KeyReleased { text: c.into() });
        }
        let ret: slint::SharedString = Key::Return.into();
        w.dispatch_event(WindowEvent::KeyPressed { text: ret.clone() });
        w.dispatch_event(WindowEvent::KeyReleased { text: ret });

        assert_eq!(*saved.borrow(), ["Me"], "the name field had the focus");
        assert!(opened.borrow().is_empty(), "Return stayed in the sheet");
        assert!(!app.get_save_open());
    }

    fn type_text(app: &AppWindow, text: &str) {
        for c in text.chars() {
            let t: slint::SharedString = c.to_string().into();
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
            app.window()
                .dispatch_event(WindowEvent::KeyReleased { text: t });
        }
    }

    /// Regression (#164, diagnosed by Muhammad Aris): every keystroke in a
    /// GPS coordinate field set `widgets`, which rebuilt the fields, so the
    /// field lost the focus after one character.
    #[test]
    fn a_gps_field_keeps_the_focus_while_typing_and_follows_new_values() {
        crate::offscreen::init().unwrap();
        let app = crate::goldens::device_tab(crate::goldens::Variant::Dark, 0).unwrap();
        app.set_player_panel_tab(1);
        app.show().unwrap();
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        // Each edit is stored in `widgets`, as `widgets::gps_action` does.
        let edits = Rc::new(RefCell::new(Vec::new()));
        let (e, weak) = (edits.clone(), app.as_weak());
        app.on_widget_action(move |action, value| {
            e.borrow_mut().push((action.to_string(), value.to_string()));
            let Some(app) = weak.upgrade() else { return };
            let mut vm = app.get_widgets();
            if action == "gps.lat" {
                vm.gps_lat = value;
            }
            app.set_widgets(vm);
        });

        // Latitude, the first field under the map.
        let at = slint::LogicalPosition::new(1190.0, 316.0);
        let button = PointerEventButton::Left;
        let w = app.window();
        w.dispatch_event(WindowEvent::PointerPressed {
            position: at,
            button,
        });
        w.dispatch_event(WindowEvent::PointerReleased {
            position: at,
            button,
        });
        for c in ["3", ".", "8"] {
            type_text(&app, c);
            crate::offscreen::render(app.window(), 1440, 900).unwrap();
        }
        let lat = |v: &str| ("gps.lat".to_string(), v.to_string());
        assert_eq!(*edits.borrow(), [lat("3"), lat("3."), lat("3.8")]);

        // A map click sets the value from elsewhere: the field shows it.
        let mut vm = app.get_widgets();
        vm.gps_lat = "32.8954".into();
        app.set_widgets(vm);
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        edits.borrow_mut().clear();
        // The "1" lands wherever the cursor was, in the new value.
        type_text(&app, "1");
        let typed = edits.borrow().first().map(|e| e.1.replacen('1', "", 1));
        assert_eq!(typed.as_deref(), Some("32.8954"));
    }

    fn press(w: &slint::Window, key: impl Into<slint::SharedString>) {
        let text = key.into();
        slint::platform::update_timers_and_animations();
        w.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        w.dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    }

    fn click(w: &slint::Window, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        w.dispatch_event(WindowEvent::PointerPressed { position, button });
        w.dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    /// Regression: no shared button could be reached or pressed from the
    /// keyboard.
    #[test]
    fn tab_reaches_a_button_and_space_presses_it() {
        crate::offscreen::init().unwrap();
        let win = crate::SetupWindow::new().unwrap();
        win.set_step(1);
        win.show().unwrap();
        crate::offscreen::render(win.window(), 760, 580).unwrap();
        let fired = Rc::new(RefCell::new(Vec::new()));
        let (next, quit) = (fired.clone(), fired.clone());
        win.on_next(move || next.borrow_mut().push("next"));
        win.on_quit(move || quit.borrow_mut().push("quit"));
        let w = win.window();
        // A mouse click leaves the keyboard where it was: Space after it
        // presses nothing. "Continue", at the end of the footer.
        click(w, 700.0, 551.0);
        press(w, " ");
        assert_eq!(*fired.borrow(), ["next"]);
        fired.borrow_mut().clear();

        press(w, Key::Tab);
        press(w, Key::Return);
        assert!(fired.borrow().is_empty(), "Return isn't the button's");
        press(w, " ");
        assert_eq!(fired.borrow().len(), 1);
    }

    /// A focused button keeps only Space: Return and ⌘ shortcuts are still
    /// the page's.
    #[test]
    fn a_focused_button_hands_the_other_keys_to_the_window() {
        crate::offscreen::init().unwrap();
        let app = crate::goldens::populated(crate::goldens::Variant::Dark).unwrap();
        app.show().unwrap();
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        let fired = record_shortcuts(&app);
        let opened = Rc::new(std::cell::Cell::new(0));
        let o = opened.clone();
        app.on_open_device(move |_| o.set(o.get() + 1));
        let pressed = Rc::new(std::cell::Cell::new(false));
        let p = pressed.clone();
        app.on_stop_device(move |_| p.set(true));
        // Tab until Space presses the selected (running) device's Stop.
        let w = app.window();
        for _ in 0..60 {
            press(w, Key::Tab);
            press(w, " ");
            if pressed.get() {
                break;
            }
        }
        assert!(pressed.get(), "Tab reaches the page's buttons");
        opened.set(0);
        press_cmd(&app, "j");
        slint::platform::update_timers_and_animations();
        press(w, Key::Return);
        assert_eq!(*fired.borrow(), ["panel"]);
        assert_eq!(opened.get(), 1, "Return still opens the selected device");
    }

    /// Presses Tab and then Space until `done`; false when 60 aren't enough.
    fn tab_until(w: &slint::Window, done: impl Fn() -> bool) -> bool {
        (0..60).any(|_| {
            press(w, Key::Tab);
            press(w, " ");
            done()
        })
    }

    /// The running device's page, with the keyboard on its Stop button.
    /// Counts the presses of Stop.
    fn on_stop_button() -> (AppWindow, Rc<std::cell::Cell<u32>>) {
        crate::offscreen::init().unwrap();
        let app = crate::goldens::populated(crate::goldens::Variant::Dark).unwrap();
        app.show().unwrap();
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        let stops = Rc::new(std::cell::Cell::new(0));
        let s = stops.clone();
        app.on_stop_device(move |_| s.set(s.get() + 1));
        assert!(tab_until(app.window(), || stops.get() > 0));
        stops.set(0);
        (app, stops)
    }

    /// Lets the window notice that the focused button is gone.
    fn settle(app: &AppWindow) {
        for _ in 0..4 {
            crate::offscreen::render(app.window(), 1440, 900).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(110));
            slint::platform::update_timers_and_animations();
        }
    }

    /// Regression: Stop turns into Start when it is pressed. The focus went
    /// with it, and no key did anything until the next Tab or click.
    #[test]
    fn the_window_takes_the_keys_back_from_a_button_that_is_gone() {
        let (app, _) = on_stop_button();
        let opened = Rc::new(std::cell::Cell::new(0));
        let o = opened.clone();
        app.on_open_device(move |_| o.set(o.get() + 1));
        let w = app.window();
        settle(&app);
        press(w, Key::Return);
        assert_eq!(opened.get(), 1, "the button is still there");
        press(w, " ");

        let devices = app.get_devices();
        let i = app.get_selected() as usize;
        let mut d = devices.row_data(i).unwrap();
        d.state = crate::DevState::stopped;
        devices.set_row_data(i, d);
        settle(&app);
        press(w, Key::Return);
        assert_eq!(opened.get(), 2, "Return opens the device again");
    }

    /// Regression: a button that was switched off while it had the focus was
    /// still pressed by Space, so a request could be sent twice.
    #[test]
    fn space_does_not_press_a_button_that_was_switched_off() {
        crate::offscreen::init().unwrap();
        let app = crate::goldens::populated(crate::goldens::Variant::Dark).unwrap();
        app.show().unwrap();
        app.set_snapshots_open(true);
        app.set_snap_can_save(true);
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        let saves = Rc::new(std::cell::Cell::new(0));
        let s = saves.clone();
        app.on_snapshot_save_request(move || s.set(s.get() + 1));
        let fired = record_shortcuts(&app);
        let w = app.window();
        assert!(tab_until(w, || saves.get() > 0));
        saves.set(0);
        app.set_snap_can_save(false);
        press(w, " ");
        assert_eq!(saves.get(), 0);
        press_cmd(&app, "j");
        slint::platform::update_timers_and_animations();
        assert_eq!(*fired.borrow(), ["panel"], "the other keys still work");
        app.set_snap_can_save(true);
        press(w, " ");
        assert_eq!(saves.get(), 1, "and it kept the focus");
    }

    /// Regression: Tab and Space went on to the page behind an open sheet, so
    /// Space could stop a device while a question was open.
    #[test]
    fn the_keyboard_stays_on_an_open_sheet() {
        type Open = fn(&AppWindow, bool);
        let sheets: [(&str, Open); 8] = [
            ("new device", |a, v| a.set_sheet_open(v)),
            ("save snapshot", |a, v| a.set_save_open(v)),
            ("pull a file", |a, v| a.set_pull_open(v)),
            ("refused restore", |a, v| a.set_refuse_open(v)),
            ("question", |a, v| a.set_confirm_open(v)),
            ("license", |a, v| a.set_license_open(v)),
            ("not enough RAM", |a, v| a.set_exhausted_open(v)),
            ("full root", |a, v| a.global::<RootUi>().set_open(v)),
        ];
        let (app, stops) = on_stop_button();
        let opened = Rc::new(std::cell::Cell::new(false));
        let o = opened.clone();
        app.on_open_device(move |_| o.set(true));
        // A button of the sheet was pressed: Cancel comes first in each.
        let used = Rc::new(std::cell::Cell::new(false));
        let u = || {
            let u = used.clone();
            move || u.set(true)
        };
        app.on_cancel_form(u());
        app.on_exhausted_cancel(u());
        app.on_license_cancel(u());
        let hit = used.clone();
        app.global::<RootUi>().on_action(move |_| hit.set(true));
        let is_open = |name: &str| match name {
            "save snapshot" => app.get_save_open(),
            "pull a file" => app.get_pull_open(),
            "refused restore" => app.get_refuse_open(),
            "question" => app.get_confirm_open(),
            _ => true,
        };
        let w = app.window();
        for (name, open) in sheets {
            open(&app, true);
            crate::offscreen::render(app.window(), 1440, 900).unwrap();
            slint::platform::update_timers_and_animations();
            // The focus came along: Space isn't for the button behind.
            press(w, " ");
            used.set(false);
            assert!(tab_until(w, || used.get() || !is_open(name)), "{name}");
            assert_eq!(stops.get(), 0, "{name}");
            open(&app, true);
            crate::offscreen::render(app.window(), 1440, 900).unwrap();
            for _ in 0..60 {
                press(w, Key::Tab);
            }
            assert!(!opened.get(), "{name}");
            open(&app, false);
            settle(&app);
        }
        assert!(tab_until(w, || stops.get() > 0), "the page works again");
    }

    /// The save dialog still starts in its name field.
    #[test]
    fn a_sheet_with_a_name_starts_in_its_field() {
        let (app, stops) = on_stop_button();
        app.set_save_name("Snapshot".into());
        app.set_save_open(true);
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        let saved = Rc::new(RefCell::new(String::new()));
        let s = saved.clone();
        app.on_snapshot_save(move |n| *s.borrow_mut() = n.to_string());
        press(app.window(), "x");
        press(app.window(), Key::Return);
        assert_eq!(*saved.borrow(), "x");
        assert_eq!(stops.get(), 0);
    }

    /// Regression: with the New Device sheet or a question open, Return
    /// opened the selected device behind it.
    #[test]
    fn return_does_not_act_behind_a_sheet() {
        crate::offscreen::init().unwrap();
        let app = crate::goldens::populated(crate::goldens::Variant::Dark).unwrap();
        app.show().unwrap();
        let opened = Rc::new(RefCell::new(Vec::new()));
        let o = opened.clone();
        app.on_open_device(move |i| o.borrow_mut().push(i));
        let ret = |app: &AppWindow| {
            crate::offscreen::render(app.window(), 1440, 900).unwrap();
            let text: slint::SharedString = Key::Return.into();
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            app.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        };
        type Open = fn(&AppWindow, bool);
        let sheets: [(&str, Open); 6] = [
            ("new device", |a, v| a.set_sheet_open(v)),
            ("question", |a, v| a.set_confirm_open(v)),
            ("refused restore", |a, v| a.set_refuse_open(v)),
            ("not enough RAM", |a, v| a.set_exhausted_open(v)),
            ("license", |a, v| a.set_license_open(v)),
            ("full root", |a, v| a.global::<RootUi>().set_open(v)),
        ];
        for (name, open) in sheets {
            open(&app, true);
            ret(&app);
            assert!(opened.borrow().is_empty(), "{name}");
            open(&app, false);
        }
        ret(&app);
        assert_eq!(opened.borrow().len(), 1, "with nothing open it opens");
    }

    /// Regression: the "Save snapshot…" button and the Library showed ⌘S,
    /// which did nothing.
    #[test]
    fn cmd_s_saves_a_snapshot_where_the_button_is() {
        crate::offscreen::init().unwrap();
        let app = crate::goldens::device_tab(crate::goldens::Variant::Dark, 0).unwrap();
        app.show().unwrap();
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        let fired = record_shortcuts(&app);
        let saves = Rc::new(std::cell::Cell::new(0));
        let s = saves.clone();
        app.on_snapshot_save_request(move || s.set(s.get() + 1));
        press_cmd(&app, "s");
        assert_eq!(saves.get(), 1);
        // ⇧⌘S stays the screenshot.
        let shift: slint::SharedString = Key::Shift.into();
        app.window().dispatch_event(WindowEvent::KeyPressed {
            text: shift.clone(),
        });
        press_cmd(&app, "S");
        app.window()
            .dispatch_event(WindowEvent::KeyReleased { text: shift });
        assert_eq!(*fired.borrow(), ["screenshot"]);
        assert_eq!(saves.get(), 1);
        app.set_active_tab(-1);
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        press_cmd(&app, "s");
        assert_eq!(saves.get(), 1, "not from a device's page");

        // The Snapshots page has the same button, off for a stopped device.
        app.set_snapshots_open(true);
        app.set_snap_can_save(true);
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        press_cmd(&app, "s");
        assert_eq!(saves.get(), 2, "from the Snapshots page");
        app.set_snap_can_save(false);
        press_cmd(&app, "s");
        app.set_snap_can_save(true);
        app.set_save_open(true);
        press_cmd(&app, "s");
        assert_eq!(saves.get(), 2, "not when off, nor behind the dialog");
    }

    #[test]
    fn cmd_shortcuts_fire_from_the_window() {
        // Regression: shortcuts checked `modifiers.meta`, which is ⌃ on macOS,
        // so ⌘L, ⌘J, ⌘W… never fired.
        crate::offscreen::init().unwrap();
        let app = crate::goldens::populated(crate::goldens::Variant::Dark).unwrap();
        app.show().unwrap();
        let fired = record_shortcuts(&app);

        press_cmd(&app, "1");
        press_cmd(&app, "j");
        assert_eq!(*fired.borrow(), ["tab-1", "panel"]);
    }

    #[test]
    fn cmd_shortcuts_fire_from_the_device_screen_and_do_not_reach_the_device() {
        crate::offscreen::init().unwrap();
        let app = crate::goldens::device_tab(crate::goldens::Variant::Dark, 0).unwrap();
        app.show().unwrap();
        crate::offscreen::render(app.window(), 1440, 900).unwrap();
        let fired = record_shortcuts(&app);
        let keys = Rc::new(RefCell::new(Vec::new()));
        let k = keys.clone();
        app.on_player_key(move |t, down| k.borrow_mut().push((t.to_string(), down)));

        // A click on the screen focuses its key scope.
        let size = app.window().size();
        let at = slint::LogicalPosition::new(size.width as f32 * 0.4, size.height as f32 * 0.4);
        let w = app.window();
        let button = PointerEventButton::Left;
        w.dispatch_event(WindowEvent::PointerPressed {
            position: at,
            button,
        });
        w.dispatch_event(WindowEvent::PointerReleased {
            position: at,
            button,
        });
        w.dispatch_event(WindowEvent::KeyPressed { text: "x".into() });
        assert_eq!(
            *keys.borrow(),
            [("x".to_string(), true)],
            "the screen has focus"
        );

        press_cmd(&app, "l");
        assert_eq!(*fired.borrow(), ["logcat"]);
        assert_eq!(keys.borrow().len(), 1, "⌘L is not sent to the device");
    }

    /// Progress ticks change the job's row from the event alone.
    #[test]
    fn job_progress_updates_its_row() {
        crate::offscreen::init().unwrap();
        crate::i18n::set(crate::i18n::Lang::En);
        let app = AppWindow::new().unwrap();
        let id = Uuid::from_u128(5);
        let job: jidr_core::Job = serde_json::from_value(serde_json::json!({
            "id": id, "kind": "sdk.install", "progress": 0.0, "message": "",
            "state": "running", "created_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        state().borrow_mut().data.insert(
            HostKey::Local,
            Data {
                jobs: vec![job],
                ..Data::default()
            },
        );
        job_progress(
            &app,
            &HostKey::Local,
            &serde_json::json!({
                "job": id, "progress": 0.5, "message": "Downloading",
                "bytes": { "done": 1_500_000_000u64, "total": 3_000_000_000u64 },
            }),
        );
        let row = app.get_jobs().row_data(0).unwrap();
        assert_eq!(row.progress, 0.5);
        assert_eq!(row.detail, "1.5 / 3.0 GB");
    }
}
