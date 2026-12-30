//! Widget panels → `jidr-widgets` commands. Controls update the view model
//! at once, then call the daemon; a failure shows a toast and reloads.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{Value, json};
use slint::{ComponentHandle, Image, SharedString};
use uuid::Uuid;

use crate::app::{Ctx, toast};
use crate::bridge::HostKey;
use crate::i18n::tr;
use crate::player::active_id;
use crate::{AppWindow, PanelDevice, WidgetsVm};

pub mod gps;
pub mod identity;
pub mod sync;

pub const PROFILES: [&str; 7] = ["full", "lte", "hsdpa", "umts", "edge", "gprs", "gsm"];
pub const SCALES: [f32; 7] = [0.0, 0.5, 1.0, 1.5, 2.0, 5.0, 10.0];
pub const CAMERAS: [&str; 4] = ["emulated", "webcam0", "virtualscene", "none"];
/// The proxy host when the field is empty: this Mac, as the emulator sees it.
pub const PROXY_HOST: &str = "10.0.2.2";

/// Defaults before the device answers.
pub fn default_vm() -> WidgetsVm {
    WidgetsVm {
        battery_level: 100,
        animation: 2,
        light: "400".into(),
        temperature: "25".into(),
        pressure: "1013".into(),
        humidity: "40".into(),
        ..Default::default()
    }
}

/// A panel action → (method, params); `None` for view-only changes, which
/// are applied to `vm` directly.
pub fn command(vm: &mut WidgetsVm, action: &str, value: &str) -> Option<(&'static str, Value)> {
    let on = value == "true";
    let num = || value.trim().parse::<f64>().ok();
    let idx = || value.trim().parse::<usize>().ok();
    Some(match action {
        "battery.level" => {
            let l = num()?.clamp(0.0, 100.0).round() as i32;
            vm.battery_level = l;
            ("battery.set", json!({ "level": l }))
        }
        "battery.charging" => {
            vm.charging = on;
            ("battery.set", json!({ "charging": on }))
        }
        "network.wifi" => {
            vm.wifi = on;
            ("network.set", json!({ "wifi": on }))
        }
        "network.mobile" => {
            vm.mobile = on;
            ("network.set", json!({ "mobile": on }))
        }
        "network.profile" => {
            let i = idx()?;
            vm.profile = i as i32;
            ("network.set", json!({ "profile": PROFILES.get(i)? }))
        }
        "network.proxy-host" => {
            vm.proxy_host = value.into();
            return None;
        }
        "network.proxy-port" => {
            vm.proxy_port = value.into();
            return None;
        }
        "network.proxy.set" => {
            let port = vm.proxy_port.trim().parse::<u16>().ok()?;
            let host = match vm.proxy_host.trim() {
                "" => PROXY_HOST,
                h => h,
            };
            ("network.proxy.set", json!({ "host": host, "port": port }))
        }
        "network.proxy.clear" => ("network.proxy.clear", json!({})),
        "phone.signal" => {
            let i = idx()?.min(4);
            vm.signal = i as i32;
            ("phone.gsm", json!({ "signal": i }))
        }
        "sensor.rotate" => {
            let a = num()? as u16;
            vm.rotation = i32::from(a / 90);
            ("sensor.rotate", json!({ "angle": a }))
        }
        "sensor.motion" => {
            let g = 9.80665;
            let v = match value {
                "upright" => [0.0, g, 0.0],
                "flat" => [0.0, 0.0, g],
                "upside-down" => [0.0, -g, 0.0],
                _ => return None,
            };
            (
                "sensor.set",
                json!({ "sensor": "acceleration", "values": v }),
            )
        }
        "sensor.light" | "sensor.temperature" | "sensor.pressure" | "sensor.humidity" => {
            let v = num()?;
            let s = action.trim_start_matches("sensor.");
            match s {
                "light" => vm.light = value.into(),
                "temperature" => vm.temperature = value.into(),
                "pressure" => vm.pressure = value.into(),
                _ => vm.humidity = value.into(),
            }
            ("sensor.set", json!({ "sensor": s, "values": [v] }))
        }
        "sensor.proximity" => {
            vm.proximity_near = value == "near";
            let cm = if vm.proximity_near { 0.0 } else { 5.0 };
            (
                "sensor.set",
                json!({ "sensor": "proximity", "values": [cm] }),
            )
        }
        "phone.number" => {
            vm.phone_number = value.into();
            return None;
        }
        "phone.sms-text" => {
            vm.sms_text = value.into();
            return None;
        }
        "phone.call" => (
            "phone.call",
            json!({ "number": vm.phone_number.as_str(), "action": value }),
        ),
        "phone.sms" => (
            "phone.sms",
            json!({ "from": vm.phone_number.as_str(), "text": vm.sms_text.as_str() }),
        ),
        "key.press" => ("key.press", json!({ "key": value })),
        "dev.show_taps" => {
            vm.show_taps = on;
            ("dev.set", json!({ "show_taps": on }))
        }
        "dev.pointer_location" => {
            vm.pointer_location = on;
            ("dev.set", json!({ "pointer_location": on }))
        }
        "dev.layout_bounds" => {
            vm.layout_bounds = on;
            ("dev.set", json!({ "layout_bounds": on }))
        }
        "dev.animation" => {
            let i = idx()?;
            vm.animation = i as i32;
            ("dev.set", json!({ "animation_scale": SCALES.get(i)? }))
        }
        "clipboard.text" => {
            vm.clipboard = value.into();
            return None;
        }
        "clipboard.set" => ("clipboard.set", json!({ "text": vm.clipboard.as_str() })),
        "clipboard.get" => ("clipboard.get", json!({})),
        "fingerprint.touch" => ("fingerprint.touch", json!({ "finger": idx()? })),
        "fingerprint.remove" => ("fingerprint.remove", json!({})),
        "camera.back" => {
            let i = idx()?;
            vm.camera_back = i as i32;
            ("camera.set", json!({ "back": CAMERAS.get(i)? }))
        }
        _ => return None,
    })
}

/// Merges `*.get` answers into the view model.
pub fn merge(vm: &mut WidgetsVm, method: &str, v: &Value) {
    match method {
        "battery.get" => {
            if let Some(l) = v.get("level").and_then(Value::as_i64) {
                vm.battery_level = l as i32;
            }
            vm.charging = v.get("charging").and_then(Value::as_bool).unwrap_or(false);
            vm.battery_health = v
                .get("health")
                .and_then(Value::as_str)
                .unwrap_or("good")
                .into();
        }
        "network.get" => {
            vm.wifi = v.get("wifi").and_then(Value::as_bool).unwrap_or(true);
            vm.mobile = v.get("mobile").and_then(Value::as_bool).unwrap_or(true);
        }
        "network.proxy.get" | "network.proxy.set" | "network.proxy.clear" => {
            vm.proxy = v
                .get("proxy")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into();
            // Fill an untouched form with the device's proxy.
            if vm.proxy_host.is_empty() && vm.proxy_port.is_empty() {
                vm.proxy_host = v
                    .get("host")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into();
                vm.proxy_port = v
                    .get("port")
                    .and_then(Value::as_u64)
                    .map(|p| p.to_string())
                    .unwrap_or_default()
                    .into();
            }
        }
        "dev.get" => {
            vm.show_taps = v.get("show_taps").and_then(Value::as_bool).unwrap_or(false);
            vm.pointer_location = v
                .get("pointer_location")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            vm.layout_bounds = v
                .get("layout_bounds")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(s) = v.get("animation_scale").and_then(Value::as_f64) {
                vm.animation = SCALES
                    .iter()
                    .position(|x| (f64::from(*x) - s).abs() < 0.01)
                    .unwrap_or(2) as i32;
            }
        }
        "camera.get" => {
            let back = v.get("back").and_then(Value::as_str).unwrap_or("default");
            vm.camera_back = CAMERAS.iter().position(|c| *c == back).unwrap_or(0) as i32;
        }
        "identity.get" => identity::merge(vm, v),
        "input.gamepad.get" => {
            vm.gamepad = v.get("connected").and_then(Value::as_bool).unwrap_or(false);
        }
        "clipboard.get" => {
            vm.clipboard = v
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into();
        }
        _ => {}
    }
}

/// One device's panel values: the view model and the GPS map's parts.
struct Panel {
    vm: WidgetsVm,
    map: Image,
    has_map: bool,
    route_path: SharedString,
}

#[derive(Default)]
struct Panels {
    /// The device whose values the window holds.
    shown: Option<Uuid>,
    /// Every other device's, kept until its tab is shown again.
    others: HashMap<Uuid, Panel>,
}

thread_local! {
    static PANELS: RefCell<Panels> = RefCell::default();
}

fn take(app: &AppWindow) -> Panel {
    Panel {
        vm: app.get_widgets(),
        map: app.get_gps_map(),
        has_map: app.get_gps_has_map(),
        route_path: app.get_gps_route_path(),
    }
}

fn put(app: &AppWindow, p: Panel) {
    app.set_widgets(p.vm);
    app.set_gps_map(p.map);
    app.set_gps_has_map(p.has_map);
    app.set_gps_route_path(p.route_path);
}

/// Gives the window the active tab's device's panel values, keeping the
/// previous device's aside. The Library keeps the last tab's.
pub fn follow_tab(ctx: &Ctx) {
    let Some((_, id)) = active_id(ctx) else {
        return;
    };
    PANELS.with(|p| {
        let mut p = p.borrow_mut();
        // The first device takes the defaults the window starts with.
        let Some(old) = p.shown.replace(id) else {
            return;
        };
        if old == id {
            return;
        }
        p.others.insert(old, take(&ctx.app));
        let next = p.others.remove(&id).unwrap_or_else(|| Panel {
            vm: default_vm(),
            map: Image::default(),
            has_map: false,
            route_path: SharedString::default(),
        });
        put(&ctx.app, next);
        // What was typed or chosen for the old device goes.
        let shown = ctx.app.global::<PanelDevice>();
        shown.set_switches(shown.get_switches().wrapping_add(1));
    });
}

/// Changes `device`'s panel values: in the window when it shows them, else
/// aside, so a late answer never lands in another device's panel.
fn edit(app: &AppWindow, device: Uuid, f: impl FnOnce(&mut Panel)) {
    PANELS.with(|p| {
        let mut p = p.borrow_mut();
        if p.shown.is_none_or(|s| s == device) {
            let mut panel = take(app);
            f(&mut panel);
            put(app, panel);
        } else if let Some(panel) = p.others.get_mut(&device) {
            f(panel);
        }
    });
}

fn call_and_merge(ctx: &Rc<Ctx>, device: Uuid, method: &'static str, mut params: Value) {
    let Some(b) = ctx.bridge_of(device) else {
        return;
    };
    params["device"] = json!(device);
    let token = crate::app::defer(move |r: jidr_core::JidrResult<Value>| {
        let Some(c) = crate::app::ctx() else { return };
        match r {
            Ok(v) => {
                edit(&c.app, device, |p| merge(&mut p.vm, method, &v));
                if method == "gps.get" {
                    gps::refresh_map(&c, device);
                }
            }
            Err(e) if method.ends_with(".get") => tracing::debug!("{method}: {}", e.message),
            Err(e) => {
                toast(&c.app.as_weak(), e.message);
                load(&c);
            }
        }
    });
    b.call(method, params, move |r| crate::app::fire(token, r));
}

/// Loads the panels' values for the active device.
pub fn load(ctx: &Rc<Ctx>) {
    let Some((_, id)) = active_id(ctx) else {
        return;
    };
    for m in [
        "battery.get",
        "network.get",
        "network.proxy.get",
        "dev.get",
        "camera.get",
        "gps.get",
        "identity.get",
        "input.gamepad.get",
    ] {
        call_and_merge(ctx, id, m, json!({}));
    }
    sync::load(ctx, id);
}

/// A daemon event the panels follow (UI thread): `file.sync.*` for the
/// active device's synced folders, from that device's `host`.
pub fn on_event(ctx: &Rc<Ctx>, host: &HostKey, ev: &jidr_core::rpc::Event) {
    if let Some((on, id)) = active_id(ctx)
        && on == *host
        && ev.topic.starts_with("file.sync.")
    {
        sync::on_event(ctx, id, &ev.topic, &ev.data);
    }
}

pub fn wire(ctx: &Rc<Ctx>) {
    ctx.app.set_widgets(default_vm());
    let c = ctx.clone();
    ctx.app.on_widget_action(move |action, value| {
        let Some((_, id)) = active_id(&c) else { return };
        if gps_action(&c, id, &action, &value)
            || identity::action(&c, id, &action, &value)
            || gamepad_action(&c, id, &action, &value)
            || fingerprint_action(&c, id, &action, &value)
            || sync::action(&c, id, &action, &value)
        {
            return;
        }
        let mut vm = c.app.get_widgets();
        let cmd = command(&mut vm, &action, &value);
        c.app.set_widgets(vm);
        if let Some((method, params)) = cmd {
            call_and_merge(&c, id, method, params);
        }
    });
    let c = ctx.clone();
    ctx.app.on_widget_tab(move |_| load(&c));
    let c = ctx.clone();
    ctx.app.on_gps_map_click(move |x, y| {
        if let Some((_, id)) = active_id(&c) {
            gps::map_click(&c, id, x, y);
        }
    });
}

/// The game controller toggle (#23): on runs `input.gamepad.connect`, a
/// job that lasts until the toggle goes off, the controller goes away or it
/// fails; then the panel reloads. True when handled.
fn gamepad_action(ctx: &Rc<Ctx>, id: Uuid, action: &str, value: &str) -> bool {
    if action != "input.gamepad" {
        return false;
    }
    let on = value == "true";
    let mut vm = ctx.app.get_widgets();
    vm.gamepad = on;
    ctx.app.set_widgets(vm);
    let Some(b) = ctx.bridge_of(id) else {
        return true;
    };
    if !on {
        b.call("input.gamepad.disconnect", json!({ "device": id }), |_| {});
        return true;
    }
    let token = crate::app::defer(move |r: jidr_core::JidrResult<Value>| {
        let Some(c) = crate::app::ctx() else { return };
        match r {
            Ok(v) if v["ended"] == "unplugged" => toast(
                &c.app.as_weak(),
                if cfg!(target_os = "macos") {
                    tr!("The game controller was disconnected from this Mac.")
                } else {
                    tr!("The game controller was disconnected from this computer.")
                },
            ),
            Err(e) if !jidr_core::cancel::is_cancelled(&e) => toast(&c.app.as_weak(), e.message),
            _ => {}
        }
        load(&c);
    });
    b.run(
        "input.gamepad.connect",
        json!({ "device": id }),
        |_| {},
        move |r| crate::app::fire(token, r),
    );
    true
}

/// A fingerprint scenario button (D52): plays it to whatever is
/// authenticating, and says so when nothing was. True when handled.
fn fingerprint_action(ctx: &Rc<Ctx>, id: Uuid, action: &str, value: &str) -> bool {
    if action != "fingerprint.scenario" {
        return false;
    }
    let Some(b) = ctx.bridge_of(id) else {
        return true;
    };
    let token = crate::app::defer(move |r: jidr_core::JidrResult<Value>| {
        let Some(c) = crate::app::ctx() else { return };
        if let Some(text) = scenario_toast(&r) {
            toast(&c.app.as_weak(), text);
        }
    });
    b.call(
        "fingerprint.scenario",
        json!({ "device": id, "scenario": value }),
        move |r| crate::app::fire(token, r),
    );
    true
}

/// The toast after a fingerprint scenario: the error, or a nudge when
/// Android showed nothing authenticating; nothing when it reached an app.
fn scenario_toast(r: &jidr_core::JidrResult<Value>) -> Option<String> {
    match r {
        Err(e) => Some(e.message.clone()),
        Ok(v) if v["delivered"] == json!(false) => Some(tr!(
            "Nothing was asking for a fingerprint. Open the lock screen or the app's fingerprint prompt first."
        )),
        Ok(_) => None,
    }
}

/// GPS panel actions; true when handled.
fn gps_action(ctx: &Rc<Ctx>, id: Uuid, action: &str, value: &str) -> bool {
    let mut vm = ctx.app.get_widgets();
    match action {
        "gps.lat" => vm.gps_lat = value.into(),
        "gps.lon" => vm.gps_lon = value.into(),
        "gps.alt" => vm.gps_alt = value.into(),
        "gps.bearing" => vm.gps_bearing = value.into(),
        "gps.set" => {
            gps::set_location(ctx, id);
            return true;
        }
        "gps.route.choose" => {
            let token = crate::app::defer(move |path: Option<std::path::PathBuf>| {
                if let (Some(p), Some(c)) = (path, crate::app::ctx()) {
                    gps::start_route(&c, id, p);
                }
            });
            std::thread::spawn(move || crate::app::fire(token, gps::choose_file()));
            return true;
        }
        "gps.route.toggle" => {
            if vm.route_active {
                vm.route_paused = !vm.route_paused;
                let paused = vm.route_paused;
                ctx.app.set_widgets(vm);
                route_control(ctx, id, json!({ "paused": paused }));
            } else if let Some(p) = gps::ROUTE_FILE.with(|f| f.borrow().get(&id).cloned()) {
                gps::start_route(ctx, id, p);
            }
            return true;
        }
        "gps.route.speed" => {
            let i = value.parse::<usize>().unwrap_or(0).min(2);
            vm.route_speed = i as i32;
            if vm.route_active {
                route_control(ctx, id, json!({ "speed": gps::SPEEDS[i] }));
            }
        }
        "gps.route.loop" => {
            vm.route_loop = value == "true";
            if vm.route_active {
                route_control(ctx, id, json!({ "loop": vm.route_loop }));
            }
        }
        _ => return false,
    }
    ctx.app.set_widgets(vm);
    true
}

/// `gps.route_control` for the route `device` replays.
fn route_control(ctx: &Ctx, device: Uuid, mut params: Value) {
    if let Some(b) = ctx.bridge_of(device) {
        params["device"] = json!(device);
        b.call("gps.route_control", params, |_| {});
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: the panels kept one set of values for every tab, so text
    /// typed for A was applied to B, and A's late answer filled B's form.
    #[test]
    fn each_device_keeps_its_own_panel_values() {
        crate::offscreen::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let app = AppWindow::new().unwrap();
        let ctx = crate::app::tests::test_ctx(&app, tmp.path());
        app.set_widgets(default_vm());
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let open = |i| {
            {
                let mut st = ctx.state.borrow_mut();
                st.tabs = vec![(HostKey::Local, a), (HostKey::Local, b)];
                st.active = Some(i);
            }
            follow_tab(&ctx);
        };
        open(0);
        let mut vm = app.get_widgets();
        vm.proxy_port = "8080".into();
        app.set_widgets(vm);
        open(1);
        assert_eq!(app.get_widgets().proxy_port, "", "B starts clean");
        // A's answer arrives while B's tab is shown.
        let answer = json!({ "level": 7 });
        edit(&app, a, |p| merge(&mut p.vm, "battery.get", &answer));
        assert_eq!(app.get_widgets().battery_level, 100);
        open(0);
        let vm = app.get_widgets();
        assert_eq!((vm.proxy_port.as_str(), vm.battery_level), ("8080", 7));
    }

    /// Regression: a field, toggle or segmented control that had been used
    /// went on showing the previous device's value after a tab switch.
    #[test]
    fn used_controls_show_the_new_tabs_values() {
        use slint::platform::{PointerEventButton, WindowEvent};
        crate::offscreen::init().unwrap();
        let app = crate::goldens::device_tab(crate::goldens::Variant::Dark, 0).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let ctx = crate::app::tests::test_ctx(&app, tmp.path());
        app.set_widgets(default_vm());
        // Only the port is stored; for the rest both devices keep the same
        // values, so nothing but the switch itself can reset a control.
        let used = Rc::new(RefCell::new(Vec::new()));
        let (u, weak) = (used.clone(), app.as_weak());
        app.on_widget_action(move |action, value| {
            u.borrow_mut().push(action.to_string());
            if action == "network.proxy-port" {
                let app = weak.unwrap();
                let mut vm = app.get_widgets();
                vm.proxy_port = value;
                app.set_widgets(vm);
            }
        });
        let open = |i| {
            {
                let mut st = ctx.state.borrow_mut();
                st.tabs = [1, 2]
                    .map(|n| (HostKey::Local, Uuid::from_u128(n)))
                    .to_vec();
                st.active = Some(i);
            }
            follow_tab(&ctx);
        };
        let click = |x, y| {
            let position = slint::LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            let w = app.window();
            w.dispatch_event(WindowEvent::PointerMoved { position });
            w.dispatch_event(WindowEvent::PointerPressed { position, button });
            w.dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        let frame = || {
            // The focus goes to the device's screen, and animations end.
            click(500.0, 400.0);
            crate::offscreen::render(app.window(), 1440, 900).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(400));
            crate::offscreen::render(app.window(), 1440, 900).unwrap()
        };
        app.show().unwrap();
        // A route on both: without one the card with Loop isn't there.
        open(0);
        for i in [1, 0] {
            open(i);
            let mut vm = app.get_widgets();
            vm.route_name = "walk.gpx".into();
            app.set_widgets(vm);
        }
        for (panel, action) in [
            (0, "battery.charging"),
            (1, "gps.route.loop"),
            (2, "network.proxy-port"),
            (2, "phone.signal"),
            (3, "sensor.rotate"),
            (4, "dev.show_taps"),
        ] {
            app.set_player_panel_tab(panel);
            open(1);
            let clean = frame();
            open(0);
            frame();
            // Use every control in the panel: a click each few pixels, and
            // a key for the field that took the focus.
            used.borrow_mut().clear();
            let mut at = None;
            for x in [1200.0, 1290.0, 1400.0, 1420.0] {
                for y in (110..880).step_by(10) {
                    let before = used.borrow().len();
                    click(x, y as f32);
                    let w = app.window();
                    w.dispatch_event(WindowEvent::KeyPressed { text: "7".into() });
                    w.dispatch_event(WindowEvent::KeyReleased { text: "7".into() });
                    if used.borrow()[before..].iter().any(|a| a == action) {
                        at = Some((x, y as f32));
                    }
                }
            }
            let times = used.borrow().iter().filter(|a| *a == action).count();
            let (x, y) = at.unwrap_or_else(|| panic!("{action}: {:?}", used.borrow()));
            if times % 2 == 0 {
                // An even number of clicks leaves a toggle as it was.
                click(x, y);
            }
            assert!(frame().as_bytes() != clean.as_bytes(), "panel {panel}");
            open(1);
            let shown = frame();
            if shown.as_bytes() != clean.as_bytes() {
                let to = std::env::temp_dir();
                crate::offscreen::write_png(&to.join("clean.png"), &clean).unwrap();
                crate::offscreen::write_png(&to.join("shown.png"), &shown).unwrap();
                panic!("panel {panel} shows the other device's values, see {to:?}");
            }
            open(0);
        }
    }

    #[test]
    fn actions_become_commands() {
        let mut vm = default_vm();
        let (m, p) = command(&mut vm, "battery.level", "64").unwrap();
        assert_eq!((m, p["level"].as_i64()), ("battery.set", Some(64)));
        assert_eq!(vm.battery_level, 64);
        let (_, p) = command(&mut vm, "network.profile", "4").unwrap();
        assert_eq!(p["profile"], "edge");
        let (_, p) = command(&mut vm, "dev.animation", "1").unwrap();
        assert_eq!(p["animation_scale"], 0.5);
        assert!(command(&mut vm, "phone.number", "+218 91").is_none());
        let (m, p) = command(&mut vm, "phone.call", "incoming").unwrap();
        assert_eq!((m, p["number"].as_str()), ("phone.call", Some("+218 91")));
        assert!(command(&mut vm, "battery.level", "x").is_none());
        let (_, p) = command(&mut vm, "camera.back", "1").unwrap();
        assert_eq!(p["back"], "webcam0");
    }

    #[test]
    fn scenario_toasts_only_when_no_app_saw_it() {
        let seen: jidr_core::JidrResult<Value> = Ok(json!({ "delivered": true }));
        assert_eq!(scenario_toast(&seen), None);
        // API 29–30 can't tell; no nudge then.
        let unknown: jidr_core::JidrResult<Value> = Ok(json!({ "delivered": null }));
        assert_eq!(scenario_toast(&unknown), None);
        let missed: jidr_core::JidrResult<Value> = Ok(json!({ "delivered": false }));
        assert!(scenario_toast(&missed).is_some_and(|t| t.contains("Nothing was asking")));
        let failed = Err(jidr_core::JidrError::usage("no fingerprint is enrolled"));
        assert_eq!(
            scenario_toast(&failed).as_deref(),
            Some("no fingerprint is enrolled")
        );
    }

    #[test]
    fn proxy_form_sets_and_clears() {
        let mut vm = default_vm();
        assert!(command(&mut vm, "network.proxy-port", "8080").is_none());
        let (m, p) = command(&mut vm, "network.proxy.set", "").unwrap();
        assert_eq!(m, "network.proxy.set");
        assert_eq!(
            p,
            json!({ "host": "10.0.2.2", "port": 8080 }),
            "empty host = this Mac"
        );
        command(&mut vm, "network.proxy-host", " 192.168.1.5 ");
        let (_, p) = command(&mut vm, "network.proxy.set", "").unwrap();
        assert_eq!(p["host"], "192.168.1.5");
        command(&mut vm, "network.proxy-port", "x");
        assert!(
            command(&mut vm, "network.proxy.set", "").is_none(),
            "bad port"
        );
        let (m, _) = command(&mut vm, "network.proxy.clear", "").unwrap();
        assert_eq!(m, "network.proxy.clear");
    }

    #[test]
    fn proxy_answers_merge() {
        let mut vm = default_vm();
        let set = json!({ "proxy": "10.0.2.2:8080", "host": "10.0.2.2", "port": 8080 });
        merge(&mut vm, "network.proxy.get", &set);
        assert_eq!(
            (
                vm.proxy.as_str(),
                vm.proxy_host.as_str(),
                vm.proxy_port.as_str()
            ),
            ("10.0.2.2:8080", "10.0.2.2", "8080")
        );
        merge(
            &mut vm,
            "network.proxy.clear",
            &json!({ "proxy": null, "host": null, "port": null }),
        );
        assert_eq!(vm.proxy, "");
        assert_eq!(vm.proxy_port, "8080", "the form keeps what was typed");

        let mut vm = default_vm();
        vm.proxy_host = "192.168.1.5".into();
        merge(&mut vm, "network.proxy.get", &set);
        assert_eq!(vm.proxy_host, "192.168.1.5", "also before the port is");
        assert_eq!(vm.proxy_port, "");
    }

    #[test]
    fn get_answers_merge() {
        let mut vm = default_vm();
        merge(
            &mut vm,
            "battery.get",
            &json!({"level": 42, "charging": true, "health": "good"}),
        );
        merge(
            &mut vm,
            "dev.get",
            &json!({"show_taps": true, "animation_scale": 0.5}),
        );
        assert_eq!(
            (vm.battery_level, vm.charging, vm.show_taps, vm.animation),
            (42, true, true, 1)
        );
        merge(&mut vm, "input.gamepad.get", &json!({"connected": true}));
        assert!(vm.gamepad);
        merge(&mut vm, "input.gamepad.get", &json!({}));
        assert!(!vm.gamepad);
    }
}
