//! The device window (Phase 7c): a session per active device tab, input,
//! toolbar, drag-drop, shared clipboard, logcat and the debug overlay.

pub mod bench;
pub mod drop;
pub mod fullscreen;
pub mod input;
pub mod logcat;
pub mod session;

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use jidr_core::{ConnectInfo, DeviceStatus, RootMode};
use jidr_proto::control as pb;
use serde_json::json;
use slint::{ComponentHandle, ModelRc, VecModel};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::LogLine;
use crate::app::{Ctx, report, toast};
use crate::bridge::{Bridge, HostKey};
use input::{Gesture, Screen};
use session::{Session, lock, oriented, request_size};

#[derive(Default)]
pub struct Player {
    pub session: Option<Session>,
    opening: Option<Uuid>,
    gesture: Gesture,
    logical: (f32, f32),
    overlay: Option<slint::Timer>,
    /// The device whose log is followed, and its host.
    log_device: Option<(HostKey, Uuid)>,
    log_task: Option<JoinHandle<()>>,
    pub log_lines: Vec<LogLine>,
    log_dirty: bool,
    log_timer: Option<slint::Timer>,
    bench_started: bool,
    pub fullscreen: fullscreen::Fullscreen,
}

impl Player {
    /// A screen session runs or is opening (tests).
    #[cfg(test)]
    pub(crate) fn screen_live(&self) -> bool {
        self.session.is_some() || self.opening.is_some()
    }

    /// The host whose connection the log follower reads, if one runs (tests).
    #[cfg(test)]
    pub(crate) fn log_host(&self) -> Option<&HostKey> {
        self.log_task
            .as_ref()
            .and(self.log_device.as_ref().map(|k| &k.0))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if let Some(t) = self.log_task.take() {
            t.abort();
        }
    }
}

/// The active tab's host and device.
pub fn active_id(ctx: &Ctx) -> Option<(HostKey, Uuid)> {
    ctx.state.borrow().active_tab().cloned()
}

/// The bridge of the active tab's host (D53): the device window's actions
/// go through it.
fn bridge(ctx: &Ctx) -> Option<Arc<Bridge>> {
    let (host, _) = active_id(ctx)?;
    ctx.bridges.get(&host)
}

/// The active tab's device id and whether it is running.
fn active_device(ctx: &Ctx) -> Option<(Uuid, bool, Screen, RootMode)> {
    let st = ctx.state.borrow();
    let (host, id) = st.active_tab()?;
    let id = *id;
    let info = st.device(host, id)?;
    let running = matches!(info.device.status, DeviceStatus::Running);
    let screen = Screen {
        width: info.width.max(1),
        height: info.height.max(1),
    };
    Some((id, running, screen, info.device.root.mode))
}

/// Makes the session match the active tab: open for a running device of
/// this machine, close otherwise. A saved host's device gets no screen here
/// ([`crate::app::screen_here`]); its log follows on a connection to its
/// host, and its panels load at once (a local device's load once its screen
/// opens). Called after every tab or data change.
pub fn sync(ctx: &Rc<Ctx>) {
    let active = active_device(ctx);
    let host = active_id(ctx).map(|(h, _)| h);
    let here = host.as_ref().is_some_and(crate::app::screen_here);
    let running = active.filter(|a| a.1);
    let live = running.filter(|_| here);
    crate::recording::show(ctx, active.as_ref().map(|a| a.0));
    crate::widgets::follow_tab(ctx);
    // Only a device tab is fullscreen: the Library leaves it.
    if active.is_none() && ctx.player.borrow().fullscreen.on {
        fullscreen::set(ctx, false);
    }
    let mut p = ctx.player.borrow_mut();
    let want = live.as_ref().map(|a| a.0);
    if p.session.as_ref().map(|s| s.device) != want {
        p.session = None;
        ctx.app.set_player_has_frame(false);
        ctx.app.set_player_clipboard(false);
    }
    // The log follows a running device on any host.
    let want_log = running.as_ref().zip(host).map(|(a, h)| (h, a.0));
    if p.log_device != want_log {
        if let Some(t) = p.log_task.take() {
            t.abort();
        }
        p.log_lines.clear();
        p.log_dirty = true;
        p.log_device = None;
    }
    let mut load_panels = false;
    if p.log_device.is_none()
        && let Some(key) = want_log
    {
        p.log_task = Some(follow_logcat(ctx, key.clone()));
        p.log_device = Some(key);
        load_panels = !here;
    }
    let Some((id, _, screen, _)) = live else {
        drop(p);
        if load_panels {
            crate::widgets::load(ctx);
        }
        return;
    };
    if p.session.is_some() || p.opening == Some(id) {
        return;
    }
    let Some(b) = bridge(ctx) else { return };
    p.opening = Some(id);
    let scale = ctx.app.window().scale_factor();
    ctx.app.set_player_scale(scale);
    let want_px = request_size(p.logical, scale, screen);
    drop(p);
    let weak = ctx.app.as_weak();
    let handle = ctx.bridges.handle();
    let c = ctx.clone();
    let token = crate::app::defer(move |r: jidr_core::JidrResult<Session>| {
        let still_active = |id| active_device(&c).filter(|a| a.1).map(|a| a.0) == Some(id);
        match r {
            Ok(s) => {
                let keep = still_active(s.device);
                let mut p = c.player.borrow_mut();
                p.opening = None;
                if keep {
                    p.session = Some(s);
                }
                drop(p);
                if keep {
                    crate::widgets::load(&c);
                }
            }
            Err(e) => {
                c.player.borrow_mut().opening = None;
                toast(
                    &c.app.as_weak(),
                    tr!("Can't show the screen: {}", e.message),
                );
            }
        }
        drop_bench_hooks(&c);
    });
    b.call("device.connect_info", json!({ "device": id }), move |r| {
        let r = r.and_then(|v| {
            serde_json::from_value::<ConnectInfo>(v)
                .map_err(|e| jidr_core::JidrError::unexpected(e.to_string()))
        });
        handle.spawn(async move {
            let s = match r {
                Ok(info) => Session::open(id, info, screen, want_px, weak).await,
                Err(e) => Err(e),
            };
            crate::app::fire(token, s);
        });
    });
}

fn with_session(ctx: &Ctx, f: impl FnOnce(&Session)) {
    if let Some(s) = ctx.player.borrow().session.as_ref() {
        f(s);
    }
}

fn current_screen(s: &Session) -> Screen {
    let frame = *lock(&s.stats.frame);
    if frame.0 == 0 {
        s.native
    } else {
        oriented(s.native, frame)
    }
}

fn spawn_key(ctx: &Ctx, ev: pb::KeyboardEvent) {
    with_session(ctx, |s| {
        let mut c = s.ctl.clone();
        ctx.bridges.handle().spawn(async move {
            let _ = c.send_key(ev).await;
        });
    });
}

pub fn wire(ctx: &Rc<Ctx>) {
    let app = &ctx.app;

    let c = ctx.clone();
    app.on_player_pointer(move |kind, nx, ny, alt, shift| {
        let mut p = c.player.borrow_mut();
        if kind == 0 {
            p.gesture = Gesture::from_mods(alt, shift);
        }
        let g = p.gesture;
        let Some(s) = p.session.as_ref() else { return };
        let quarter = s.stats.quarter.load(Ordering::Relaxed);
        let pts = input::panel_touches(g, s.native, current_screen(s), quarter, (nx, ny));
        s.send(input::touch_event(&pts, kind != 2), kind != 2);
    });

    let c = ctx.clone();
    app.on_player_wheel(move |dx, dy| {
        with_session(&c, |s| {
            let mut ctl = s.ctl.clone();
            let ev = input::wheel(dx, dy);
            c.bridges.handle().spawn(async move {
                let _ = ctl.inject_wheel(tokio_stream::iter(vec![ev])).await;
            });
        });
    });

    let c = ctx.clone();
    app.on_player_key(move |text, down| {
        if let Some(ev) = input::key_event(&text, down) {
            spawn_key(&c, ev);
        }
    });

    let c = ctx.clone();
    app.on_player_tool(move |tool| tool_action(&c, &tool));

    let c = ctx.clone();
    app.on_player_start(move || {
        if let Some((id, ..)) = active_device(&c) {
            crate::launcher::start(&c, id);
        }
    });

    let c = ctx.clone();
    app.on_player_resized(move |w, h| {
        tracing::info!(w, h, "player screen resized");
        let Ok(mut p) = c.player.try_borrow_mut() else {
            return;
        };
        p.logical = (w, h);
        let scale = c.app.window().scale_factor();
        if let Some(s) = p.session.as_ref() {
            s.resize(request_size((w, h), scale, current_screen(s)));
        }
    });

    // Logcat panel.
    let c = ctx.clone();
    app.on_log_level_changed(move |_| refresh_log(&c));
    let c = ctx.clone();
    app.on_log_filter_changed(move |_| refresh_log(&c));
    let c = ctx.clone();
    app.on_log_clear(move || {
        c.player.borrow_mut().log_lines.clear();
        refresh_log(&c);
        if let (Some((id, ..)), Some(b)) = (active_device(&c), bridge(&c)) {
            b.call("logcat.clear", json!({ "device": id }), |_| {});
        }
    });
    let c = ctx.clone();
    app.on_log_toggle_follow(move || {
        let f = !c.app.get_log_following();
        c.app.set_log_following(f);
    });

    // Refresh the logcat model at most 5× a second.
    let c = ctx.clone();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(200),
        move || {
            let dirty = std::mem::take(&mut c.player.borrow_mut().log_dirty);
            if dirty {
                refresh_log(&c);
            }
        },
    );
    ctx.player.borrow_mut().log_timer = Some(timer);

    // Drag and drop from Finder (winit window events).
    let c = ctx.clone();
    {
        use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
        app.window().on_winit_window_event(move |_, ev| {
            crate::preview::window_event(&c, ev);
            match ev {
                // An open USB phone screen takes the file instead (#92).
                WindowEvent::HoveredFile(p) if crate::phones::takes_drop(&c) => {
                    crate::phones::hover(&c, Some(p));
                }
                WindowEvent::DroppedFile(p) if crate::phones::takes_drop(&c) => {
                    crate::phones::drop_file(&c, p);
                }
                WindowEvent::HoveredFile(p) => hover(&c, Some(p.clone())),
                WindowEvent::HoveredFileCancelled => hover(&c, None),
                WindowEvent::DroppedFile(p) => {
                    hover(&c, None);
                    handle_drop(&c, p);
                }
                WindowEvent::Resized(_) => fullscreen::after_resize(&c),
                _ => {}
            }
            EventResult::Propagate
        });
    }
}

/// Meta shortcuts that belong to the device tab.
pub fn shortcut(ctx: &Rc<Ctx>, s: &str) -> bool {
    match s {
        "overlay" => toggle_overlay(ctx),
        "pixel-perfect" => {
            let v = !ctx.app.get_player_pixel_perfect();
            ctx.app.set_player_pixel_perfect(v);
        }
        "logcat" => {
            let v = !ctx.app.get_logcat_open();
            ctx.app.set_logcat_open(v);
        }
        "panel" => {
            let v = !ctx.app.get_player_panel_open();
            ctx.app.set_player_panel_open(v);
        }
        "screenshot" => tool_action(ctx, "screenshot"),
        "fullscreen" => fullscreen::toggle(ctx),
        "exit-fullscreen" => fullscreen::set(ctx, false),
        _ => return false,
    }
    true
}

fn tool_action(ctx: &Rc<Ctx>, tool: &str) {
    // View state first: these never reach the device.
    match tool {
        "fullscreen" => return fullscreen::toggle(ctx),
        "exit-fullscreen" => return fullscreen::set(ctx, false),
        _ => {}
    }
    let (Some((id, ..)), Some(b)) = (active_device(ctx), bridge(ctx)) else {
        return;
    };
    let w = ctx.app.as_weak();
    if let Some(key) = input::tool_key(tool) {
        // Same path as the CLI and MCP (`key.press`): hardware buttons go
        // in as evdev codes there.
        b.call(
            "key.press",
            json!({ "device": id, "key": key }),
            report(&w, ""),
        );
        return;
    }
    match tool {
        "rotate-left" | "rotate-right" => {
            // The panel values are this device's (`widgets::follow_tab`).
            let mut vm = ctx.app.get_widgets();
            let q = (vm.rotation + if tool == "rotate-left" { 1 } else { 3 }) % 4;
            vm.rotation = q;
            ctx.app.set_widgets(vm);
            b.call(
                "sensor.rotate",
                json!({ "device": id, "angle": 90 * q }),
                report(&w, ""),
            );
        }
        "screenshot" => crate::recording::screenshot(ctx, id),
        "record" => crate::recording::toggle(ctx, id),
        "clipboard" => {
            let on = {
                let mut p = ctx.player.borrow_mut();
                match p.session.as_mut() {
                    Some(s) => {
                        let on = !s.clipboard_sharing();
                        // The tasks run on the IO runtime.
                        let _guard = ctx.bridges.handle().enter();
                        s.set_clipboard_sharing(on);
                        on
                    }
                    None => false,
                }
            };
            ctx.app.set_player_clipboard(on);
            toast(
                &w,
                if on {
                    tr!("Sharing the clipboard with the device")
                } else {
                    tr!("Stopped sharing the clipboard")
                },
            );
        }
        _ => {}
    }
}

use crate::i18n::{tr, trn};
use crate::recording::file_name;

fn toggle_overlay(ctx: &Rc<Ctx>) {
    let on = !ctx.app.get_player_overlay();
    ctx.app.set_player_overlay(on);
    let mut p = ctx.player.borrow_mut();
    if !on {
        p.overlay = None;
        return;
    }
    let c = ctx.clone();
    let mut last = (std::time::Instant::now(), 0u64, 0u64);
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        let text = {
            let p = c.player.borrow();
            match p.session.as_ref() {
                Some(s) => {
                    let st = &s.stats;
                    let (r, sh) = (st.received.load(Ordering::Relaxed), st.shown.load(Ordering::Relaxed));
                    let dt = last.0.elapsed().as_secs_f32().max(0.001);
                    let line = format!(
                        "recv {:.0} fps · shown {:.0} fps · active {:.0} fps\nframe {}×{} · age {} · touch→frame {}",
                        (r - last.1) as f32 / dt,
                        (sh - last.2) as f32 / dt,
                        st.active_fps(),
                        lock(&st.frame).0,
                        lock(&st.frame).1,
                        st.median_age().map(|a| format!("{a:.1} ms")).unwrap_or_else(|| "—".into()),
                        st.median_latency().map(|a| format!("{a:.1} ms")).unwrap_or_else(|| "—".into()),
                    );
                    last = (std::time::Instant::now(), r, sh);
                    line
                }
                None => "no frames yet".into(),
            }
        };
        c.app.set_player_overlay_text(text.into());
    });
    p.overlay = Some(timer);
}

fn refresh_log(ctx: &Rc<Ctx>) {
    let p = ctx.player.borrow();
    let level = usize::try_from(ctx.app.get_log_level()).unwrap_or(1);
    let filter = ctx.app.get_log_filter().to_string();
    let vis = logcat::visible(&p.log_lines, level, &filter);
    let errors: Vec<&LogLine> = p
        .log_lines
        .iter()
        .filter(|l| logcat::level_rank(&l.level) >= 4)
        .collect();
    ctx.app.set_log_errors(errors.len() as i32);
    ctx.app.set_log_last_error(
        errors
            .last()
            .map(|l| logcat::short(l))
            .unwrap_or_default()
            .into(),
    );
    ctx.app.set_log_summary(
        trn!(
            "{} of {} lines · {n} error",
            "{} of {} lines · {n} errors",
            errors.len(),
            vis.len(),
            p.log_lines.len()
        )
        .into(),
    );
    let shown: Vec<LogLine> = vis.into_iter().rev().take(500).rev().collect();
    ctx.app.set_log_lines(ModelRc::new(VecModel::from(shown)));
}

/// What the log follower sends the window.
enum LogMsg {
    /// A follow started. It replays the device's log, so what is shown goes.
    Following,
    Lines(Vec<LogLine>),
}

/// The first wait before following again, doubled up to [`REFOLLOW_MAX`]
/// while it keeps failing (each try on a lost saved host runs `ssh`).
const REFOLLOW_FIRST: Duration = Duration::from_secs(1);
const REFOLLOW_MAX: Duration = Duration::from_secs(30);
/// How often this machine's daemon is asked whether it is still there: a
/// local client's events don't end with its connection.
const LOG_HEALTH: Duration = Duration::from_secs(2);

/// Follows the device log on a connection of its own to the device's host
/// (`logcat.follow` pushes until the connection closes): this machine's
/// daemon, or a saved host's (D53).
fn follow_logcat(ctx: &Rc<Ctx>, key: (HostKey, Uuid)) -> JoinHandle<()> {
    let endpoint = ctx.paths.endpoint();
    let paths = ctx.paths.clone();
    let (host, device) = key.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<LogMsg>();
    // UI side: drain batches on the event loop.
    let weak = ctx.app.as_weak();
    let ui = ctx.bridges.handle().spawn(async move {
        while let Some(msg) = rx.recv().await {
            let weak = weak.clone();
            let key = key.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if weak.upgrade().is_none() {
                    return;
                }
                if let Some(ctx) = crate::app::ctx() {
                    let mut p = ctx.player.borrow_mut();
                    if p.log_device.as_ref() != Some(&key) {
                        return;
                    }
                    match msg {
                        LogMsg::Following => p.log_lines.clear(),
                        LogMsg::Lines(batch) => p.log_lines.extend(batch),
                    }
                    let n = p.log_lines.len();
                    if n > logcat::KEEP {
                        p.log_lines.drain(..n - logcat::KEEP);
                    }
                    p.log_dirty = true;
                }
            });
        }
    });
    ctx.bridges.handle().spawn(async move {
        let _ui = AbortOnDrop(ui);
        follow_log(endpoint, paths, host, device, tx).await;
    })
}

/// Whether `ev` says the followed log of `device` ended.
fn ends_log(ev: &jidr_core::rpc::Event, device: Uuid) -> bool {
    ev.topic == "logcat.end"
        && ev.data.get("device").and_then(|d| d.as_str()) == Some(device.to_string().as_str())
}

/// Follows `device`'s log until the window stops listening, again whenever
/// it ends: the daemon restarted, or `logcat.end`.
async fn follow_log(
    endpoint: jidr_core::Endpoint,
    paths: jidr_core::JidrPaths,
    host: HostKey,
    device: Uuid,
    tx: tokio::sync::mpsc::UnboundedSender<LogMsg>,
) {
    let mut delay = REFOLLOW_FIRST;
    while !tx.is_closed() {
        let client = match &host {
            HostKey::Local => jidr_client::Client::connect(&endpoint, "gui-logcat").await,
            HostKey::Remote(name) => {
                jidr_client::Client::connect_host(&paths, name, "gui-logcat").await
            }
        };
        if let Ok(client) = client {
            stream_log(&client, device, &tx, &mut delay).await;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(REFOLLOW_MAX);
    }
}

/// Follows on one connection. Returns when the connection is no use any
/// more; `delay` starts over once a follow is up.
async fn stream_log(
    client: &jidr_client::Client,
    device: Uuid,
    tx: &tokio::sync::mpsc::UnboundedSender<LogMsg>,
    delay: &mut Duration,
) {
    let remote = client.is_remote();
    let mut reconnects = client.subscribe_reconnects();
    reconnects.borrow_and_update();
    let mut events = client.events();
    let follow = json!({ "device": device });
    let mut batch = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_millis(150));
    // On its own, so waiting for the answer doesn't hold up the log's lines.
    let gone = async {
        let mut every = tokio::time::interval(LOG_HEALTH);
        loop {
            every.tick().await;
            if client.call("daemon.status", json!({})).await.is_err() {
                return;
            }
        }
    };
    tokio::pin!(gone);
    // When to ask for the log; `None` while it is followed.
    let mut due = Some(tokio::time::Instant::now());
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                if client.call("logcat.follow", follow.clone()).await.is_ok() {
                    due = None;
                    *delay = REFOLLOW_FIRST;
                    if tx.send(LogMsg::Following).is_err() {
                        return;
                    }
                } else {
                    due = Some(tokio::time::Instant::now() + *delay);
                    *delay = (*delay * 2).min(REFOLLOW_MAX);
                }
            }
            // A saved host's client redialled: the old connection's
            // follow ended with it.
            changed = reconnects.changed(), if remote => {
                if changed.is_err() {
                    return;
                }
                due = Some(tokio::time::Instant::now());
            }
            () = &mut gone, if !remote => return,
            ev = events.recv() => match ev {
                Ok(ev) if ev.topic == "logcat" => {
                    if let Some(l) = ev.data.get("line").and_then(|l| l.as_str()).and_then(logcat::parse) {
                        batch.push(l);
                    }
                }
                Ok(ev) if ends_log(&ev, device) => {
                    due = Some(tokio::time::Instant::now() + *delay);
                    *delay = (*delay * 2).min(REFOLLOW_MAX);
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            },
            _ = tick.tick() => {
                if !batch.is_empty() && tx.send(LogMsg::Lines(std::mem::take(&mut batch))).is_err() {
                    return;
                }
            }
        }
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn hover(ctx: &Rc<Ctx>, path: Option<PathBuf>) {
    let Some(path) = path else {
        ctx.app.set_drop_hover(false);
        return;
    };
    let Some((id, running, _, mode)) = active_device(ctx) else {
        return;
    };
    if !running {
        return;
    }
    let name = ctx.info(id).map(|d| d.device.name).unwrap_or_default();
    let (t, b) = drop::hover_text(&drop::classify(&path, mode == RootMode::Magisk), &name);
    ctx.app.set_drop_title(t.into());
    ctx.app.set_drop_body(b.into());
    ctx.app.set_drop_hover(true);
}

/// Installs, flashes or copies a dropped file (D35).
pub fn handle_drop(ctx: &Rc<Ctx>, path: &Path) {
    let (Some((id, running, _, mode)), Some(b)) = (active_device(ctx), bridge(ctx)) else {
        return;
    };
    let w = ctx.app.as_weak();
    if !running {
        toast(&w, tr!("Start the device first, then drop the file again"));
        return;
    }
    let name = file_name(&path.to_string_lossy());
    match drop::classify(path, mode == RootMode::Magisk) {
        drop::DropAction::InstallApk(apk) => install_apk(ctx, id, apk, false),
        drop::DropAction::FlashZip { path, .. } => {
            let w2 = w.clone();
            toast(&w, tr!("Flashing {}…", name));
            b.run(
                "file.flash",
                json!({ "device": id, "path": path }),
                |_| {},
                move |r| match r {
                    Ok(v) => toast(&w2, flash_message(&v, &name)),
                    Err(e) => toast(&w2, e.message),
                },
            );
        }
        drop::DropAction::Push { path, note } => {
            let msg = match note {
                Some(n) => tr!("Copied {} to Download. {}", name, n),
                None => tr!("Copied {} to /sdcard/Download", name),
            };
            b.call(
                "file.push",
                json!({ "device": id, "local": path }),
                report(&w, &msg),
            );
        }
    }
}

/// The toast for a finished `file.flash` (ADR-0004).
fn flash_message(v: &serde_json::Value, name: &str) -> String {
    let done = if v["action"] == "module_installed" {
        let id = v["module"]["id"].as_str().unwrap_or(name);
        tr!("Installed the Magisk module {}; the device rebooted", id)
    } else {
        tr!("Copied {} to Download", name)
    };
    match v["note"].as_str() {
        Some(note) => format!("{done}. {note}"),
        None => done,
    }
}

fn install_apk(ctx: &Rc<Ctx>, id: Uuid, apk: PathBuf, reinstall: bool) {
    let Some(b) = ctx.bridge_of(id) else { return };
    let w = ctx.app.as_weak();
    let name = file_name(&apk.to_string_lossy());
    toast(&w, tr!("Installing {}…", name));
    let apk2 = apk.clone();
    let token = crate::app::defer(move |r: jidr_core::JidrResult<()>| {
        let Some(c) = crate::app::ctx() else { return };
        match r {
            Ok(()) => {}
            Err(e) if !reinstall && drop::is_signature_mismatch(&e.message) => {
                let c2 = c.clone();
                let apk3 = apk2.clone();
                crate::launcher::confirm(
                    &c,
                    &tr!("Reinstall {}?", file_name(&apk2.to_string_lossy())),
                    &tr!(
                        "The installed app was signed with a different key. Reinstalling uninstalls it first, which deletes its data."
                    ),
                    &tr!("Reinstall"),
                    move || install_apk(&c2, id, apk3.clone(), true),
                );
            }
            Err(e) => toast(&c.app.as_weak(), e.message),
        }
    });
    let w2 = w.clone();
    ctx.bridges.handle().spawn(async move {
        let r = if b.is_remote() {
            // A saved host gets the APK once, for every step (D53).
            let params = json!({ "device": id, "apk": apk, "replace": true });
            match b.upload("file.install", params).await {
                Ok(up) => {
                    let apk = up.params()["apk"].clone();
                    let up_ref = &up;
                    let r = install_steps(|m, p| up_ref.call(m, p), id, apk, reinstall).await;
                    up.done().await;
                    r
                }
                Err(e) => Err(e),
            }
        } else {
            let call = |method: &'static str, params: serde_json::Value| {
                let b = b.clone();
                async move {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    b.call(method, params, move |r| {
                        let _ = tx.send(r);
                    });
                    rx.await
                        .unwrap_or_else(|_| Err(jidr_core::JidrError::unexpected("cancelled")))
                }
            };
            install_steps(call, id, json!(apk), reinstall).await
        };
        let r = r.map(|opened| {
            toast(
                &w2,
                if opened {
                    tr!("Installed and opened {}", name)
                } else {
                    tr!("Installed {}", name)
                },
            );
        });
        crate::app::fire(token, r);
    });
}

/// Installs `apk` on the device `id` through `call` (uninstalling the app
/// first on a `reinstall`), then opens it; `Ok(false)` when it installed but
/// didn't open.
async fn install_steps<F, Fut>(
    call: F,
    id: Uuid,
    apk: serde_json::Value,
    reinstall: bool,
) -> jidr_core::JidrResult<bool>
where
    F: Fn(&'static str, serde_json::Value) -> Fut,
    Fut: std::future::Future<Output = jidr_core::JidrResult<serde_json::Value>>,
{
    if reinstall {
        let pkg = call("app.inspect", json!({ "apk": apk })).await;
        if let Ok(v) = pkg
            && let Some(p) = v.get("package").and_then(|p| p.as_str())
        {
            let _ = call("app.uninstall", json!({ "device": id, "package": p })).await;
        }
    }
    call(
        "file.install",
        json!({ "device": id, "apk": apk, "replace": true }),
    )
    .await?;
    Ok(call("app.launch", json!({ "device": id, "apk": apk }))
        .await
        .is_ok())
}

/// Dev hooks for the Phase 7c check (`JIDR_PLAYER_BENCH`, `JIDR_PLAYER_DROP`).
fn drop_bench_hooks(ctx: &Rc<Ctx>) {
    if ctx.player.borrow().bench_started {
        return;
    }
    if std::env::var_os("JIDR_PLAYER_BENCH").is_none()
        && std::env::var_os("JIDR_PLAYER_DROP").is_none()
    {
        return;
    }
    ctx.player.borrow_mut().bench_started = true;
    bench::start(ctx);
}

#[cfg(test)]
mod toolbar_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{State, render};
    use crate::bridge::Data;
    use slint::Model;

    /// The window's pixels right of `x0` and below the title bar (the
    /// sidebar is left out: a saved host adds its sections there).
    fn content(app: &crate::AppWindow, x0: usize) -> Vec<u8> {
        let buf = crate::offscreen::render(app.window(), 1440, 900).unwrap();
        let w = buf.width() as usize;
        buf.as_bytes()
            .chunks(w * 4)
            .skip(48)
            .flat_map(|row| row[x0 * 4..].iter().copied())
            .collect()
    }

    #[derive(Clone, Copy)]
    enum View {
        Tab,
        Phone,
        Sim,
    }

    /// Only `host` has `data` (this machine an empty list beside a saved
    /// host), and its device's tab, its phone or its simulator is open.
    fn open(ctx: &Ctx, host: &HostKey, data: &Data, view: View) {
        let mut st = ctx.state.borrow_mut();
        *st = State::default();
        st.data.insert(HostKey::Local, Data::default());
        st.data.insert(host.clone(), data.clone());
        match view {
            View::Tab => {
                st.tabs = vec![(host.clone(), data.devices[0].device.id)];
                st.active = Some(0);
            }
            View::Phone => {
                st.selected_phone = Some((host.clone(), data.phones[0].serial.clone()));
                st.phone_open = true;
            }
            View::Sim => {
                st.selected_sim = Some((host.clone(), data.sims[0].udid.clone()));
                st.sim_open = true;
            }
        }
        render(&ctx.app, &st);
    }

    /// Regression: after a daemon restart the follower stayed on the dead
    /// connection, and the panel stayed silent.
    #[test]
    fn the_log_is_followed_again_after_the_daemon_restarts() {
        use jidr_daemon::testing::TestDaemon;
        let tmp = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let running = |paths: jidr_core::JidrPaths| async move {
                let c = jidr_client::Client::connect(&paths.endpoint(), "test")
                    .await
                    .unwrap();
                let job = c
                    .call("device.start", json!({"device": "P"}))
                    .await
                    .unwrap();
                let job = jidr_client::pending_job(&job).unwrap();
                c.wait_job(job, Some(Duration::from_secs(20)))
                    .await
                    .unwrap();
            };
            let td = TestDaemon::start(tmp.path()).await.unwrap();
            let c = jidr_client::Client::connect(&td.paths.endpoint(), "test")
                .await
                .unwrap();
            let dev = c
                .call("device.create", json!({"name": "P", "image": "35"}))
                .await
                .unwrap();
            drop(c);
            let device: Uuid = dev["id"].as_str().unwrap().parse().unwrap();
            running(td.paths.clone()).await;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(follow_log(
                td.paths.endpoint(),
                td.paths.clone(),
                HostKey::Local,
                device,
                tx,
            ));
            let mut following = async || {
                let wait = async {
                    while let Some(msg) = rx.recv().await {
                        if matches!(msg, LogMsg::Following) {
                            return true;
                        }
                    }
                    false
                };
                tokio::time::timeout(Duration::from_secs(60), wait).await
            };
            assert_eq!(following().await, Ok(true));
            td.stop().await;
            let td = TestDaemon::start(tmp.path()).await.unwrap();
            running(td.paths.clone()).await;
            assert_eq!(following().await, Ok(true), "followed again");
            task.abort();
            td.stop().await;
        });
    }

    #[test]
    fn logcat_end_ends_this_devices_log_only() {
        let device = Uuid::from_u128(1);
        let ev = |topic: &str, of: Uuid| jidr_core::rpc::Event {
            topic: topic.into(),
            data: json!({ "device": of }),
        };
        assert!(ends_log(&ev("logcat.end", device), device));
        assert!(!ends_log(&ev("logcat.end", Uuid::from_u128(2)), device));
        assert!(!ends_log(&ev("logcat", device), device));
    }

    /// Regression: one rotation was kept for all tabs, so the first press on
    /// B turned it from A's angle.
    #[test]
    fn rotate_counts_from_the_device_on_screen() {
        crate::offscreen::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let app = crate::AppWindow::new().unwrap();
        let ctx = crate::app::tests::test_ctx(&app, tmp.path());
        app.set_widgets(crate::widgets::default_vm());
        let mut devices = crate::fixtures::device_infos();
        devices.truncate(2);
        for d in &mut devices {
            d.device.status = DeviceStatus::Running;
        }
        {
            let mut st = ctx.state.borrow_mut();
            st.tabs = devices
                .iter()
                .map(|d| (HostKey::Local, d.device.id))
                .collect();
            st.data.insert(
                HostKey::Local,
                Data {
                    devices,
                    ..Data::default()
                },
            );
        }
        let open = |i| {
            ctx.state.borrow_mut().active = Some(i);
            sync(&ctx);
        };
        open(0);
        tool_action(&ctx, "rotate-left");
        assert_eq!(app.get_widgets().rotation, 1);
        open(1);
        tool_action(&ctx, "rotate-left");
        assert_eq!(app.get_widgets().rotation, 1, "B was upright");
        open(0);
        tool_action(&ctx, "rotate-left");
        assert_eq!(app.get_widgets().rotation, 2);
    }

    /// RB6 (#140): a saved host's running device opens its tab with the
    /// panels and a placeholder in place of the screen, its phone and its
    /// simulator show the same placeholder in place of their preview, and
    /// none of them starts a screen, `adb` or `simctl` loop here (the log
    /// follows on a connection to the host). The host's section offers no
    /// "New device".
    #[test]
    fn a_saved_hosts_device_phone_and_simulator_show_a_placeholder_and_run_nothing_here() {
        crate::offscreen::init().unwrap();
        crate::i18n::set(crate::i18n::Lang::En);
        let tmp = tempfile::tempdir().unwrap();
        let app = crate::AppWindow::new().unwrap();
        let ctx = crate::app::tests::test_ctx(&app, tmp.path());
        let mini = HostKey::Remote("mini".into());
        let mut running = crate::fixtures::device_infos()[0].clone();
        assert_eq!(running.device.status, DeviceStatus::Running);
        running.device.id = Uuid::from_u128(900);
        let data = Data {
            devices: vec![running],
            phones: vec![crate::fixtures::phones()[0].clone()],
            sims: vec![crate::fixtures::sims()[0].clone()],
            ..Data::default()
        };

        // The device's tab, beside the mini sidebar.
        open(&ctx, &HostKey::Local, &data, View::Tab);
        assert_eq!(app.get_player_host(), "", "this machine's: no placeholder");
        let here = content(&app, 60);
        open(&ctx, &mini, &data, View::Tab);
        sync(&ctx);
        assert_eq!(app.get_player_host(), "mini");
        assert!(content(&app, 60) != here, "the placeholder is drawn");
        assert!(!ctx.player.borrow().screen_live(), "no gRPC session here");
        assert_eq!(ctx.player.borrow().log_host(), Some(&mini));

        // The phone and the simulator, beside the sidebar.
        let sidebar = 260;
        open(&ctx, &HostKey::Local, &data, View::Phone);
        assert_eq!(app.get_phone_host(), "");
        let here = content(&app, sidebar);
        open(&ctx, &mini, &data, View::Phone);
        crate::phones::sync(&ctx);
        assert_eq!(app.get_phone_host(), "mini");
        assert!(content(&app, sidebar) != here, "the placeholder is drawn");
        assert_eq!(crate::phones::following(), None, "no adb loop here");

        open(&ctx, &HostKey::Local, &data, View::Sim);
        assert_eq!(app.get_sim_host(), "");
        let here = content(&app, sidebar);
        open(&ctx, &mini, &data, View::Sim);
        crate::simulators::sync(&ctx);
        assert_eq!(app.get_sim_host(), "mini");
        assert!(content(&app, sidebar) != here, "the placeholder is drawn");
        assert_eq!(crate::simulators::following(), None, "no simctl loop here");

        // A section per host; only this machine's offers "New device" (the
        // "+" of `HostSection` is drawn for `local` only).
        let hosts = app.get_hosts();
        assert_eq!(hosts.row_count(), 2);
        assert!(hosts.row_data(0).unwrap().local);
        let saved = hosts.row_data(1).unwrap();
        assert_eq!((saved.name.as_str(), saved.local), ("mini", false));
    }
}
