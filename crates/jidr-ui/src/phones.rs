//! USB phones in the launcher (#92): selection, the live screen, input and
//! the adb tools.
//!
//! The screen is `adb exec-out screencap -p` in a loop, about 1–3 frames a
//! second on a real phone. It's the simplest thing plain adb can do without
//! shipping a binary to the phone (scrcpy's server, for one): `screencap`
//! is on every Android, needs no root and no permission prompt. Like the
//! emulator player, which streams from the emulator itself (ADR-0001), the
//! screen comes from adb directly (`physical.connect_info`) instead of
//! through the daemon; every action (tap, key, install, record…) is a
//! `physical.*` command.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jidr_core::{PhoneConnectInfo, PhoneState, PhysicalDevice};
use serde_json::json;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Weak};
use tokio::task::JoinHandle;

use crate::AppWindow;
use crate::app::{Ctx, report, toast};
use crate::bridge::Bridge;
use crate::i18n::tr;

/// Fastest the screen refreshes; screencap itself usually takes longer.
const MIN_FRAME: Duration = Duration::from_millis(250);

#[derive(Default)]
struct Screen {
    /// The phone the frame loop follows.
    serial: Option<String>,
    task: Option<JoinHandle<()>>,
    /// Where and when the pointer went down (fractions of the screen).
    press: Option<(f32, f32, Instant)>,
    /// The phone's screen in pixels, from the last frame.
    size: (u32, u32),
    /// The phones being recorded, by serial.
    recording: HashSet<String>,
}

thread_local! {
    static SCREEN: RefCell<Screen> = RefCell::default();
}

fn selected(ctx: &Rc<Ctx>) -> Option<PhysicalDevice> {
    let st = ctx.state.borrow();
    let (host, serial) = st.selected_phone.as_ref()?;
    st.data
        .get(host)?
        .phones
        .iter()
        .find(|p| &p.serial == serial)
        .cloned()
}

/// The bridge of the selected phone's host (D53): its actions go there.
fn bridge(ctx: &Ctx) -> Option<Arc<Bridge>> {
    let host = ctx.state.borrow().selected_phone.as_ref()?.0.clone();
    ctx.bridges.get(&host)
}

pub fn wire(ctx: &Rc<Ctx>) {
    let app = &ctx.app;

    let c = ctx.clone();
    app.on_select_phone(move |i| {
        let serial = c.state.borrow().phone_at(i);
        {
            let mut st = c.state.borrow_mut();
            if st.selected_phone != serial {
                st.phone_open = false;
            }
            st.selected_phone = serial;
            st.selected_sim = None;
            st.sim_open = false;
        }
        c.rerender();
        sync(&c);
        crate::simulators::sync(&c);
    });

    let c = ctx.clone();
    app.on_phone_action(move |a| action(&c, a.as_str()));

    let c = ctx.clone();
    app.on_phone_pointer(move |kind, x, y| pointer(&c, kind, x, y));

    // The sheet stays open for a blank path.
    let c = ctx.clone();
    app.on_pull_submit(move |path| {
        if pull_target(&path).is_none() {
            return false;
        }
        let serial = c.app.get_pull_serial().to_string();
        c.app.set_pull_open(false);
        pull_from(&c, &serial, &path);
        true
    });
}

/// The phone the frame loop follows (tests).
#[cfg(test)]
pub(crate) fn following() -> Option<String> {
    SCREEN.with(|s| s.borrow().serial.clone())
}

/// Starts or stops the frame loop to match the view (UI thread). A saved
/// host's phone gets no loop here: `adb` runs on this machine
/// ([`crate::app::screen_here`]).
pub fn sync(ctx: &Rc<Ctx>) {
    let want = {
        let st = ctx.state.borrow();
        let here = st
            .selected_phone
            .as_ref()
            .is_some_and(|(h, _)| crate::app::screen_here(h));
        selected(ctx)
            .filter(|p| here && st.phone_open && p.state == PhoneState::Ready)
            // Nor while nobody can see it: it costs the phone's battery.
            .filter(|_| !crate::preview::hidden())
            .map(|p| p.serial)
    };
    let recording = SCREEN.with(|s| {
        let s = s.borrow();
        let st = ctx.state.borrow();
        st.selected_phone
            .as_ref()
            .is_some_and(|(_, serial)| s.recording.contains(serial))
    });
    ctx.app.set_phone_recording(recording);
    let same = SCREEN.with(|s| s.borrow().serial == want);
    if same {
        return;
    }
    SCREEN.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(t) = s.task.take() {
            t.abort();
        }
        s.serial = want.clone();
        s.press = None;
    });
    ctx.app.set_phone_has_frame(false);
    ctx.app.set_phone_rate("".into());
    let Some(serial) = want else { return };
    let Some(client) = bridge(ctx).and_then(|b| b.client()) else {
        return;
    };
    let weak = ctx.app.as_weak();
    let task = ctx.bridges.handle().spawn(async move {
        let info: PhoneConnectInfo = match client
            .call_as("physical.connect_info", json!({ "device": serial }))
            .await
        {
            Ok(i) => i,
            Err(e) => return show_rate(&weak, e.message),
        };
        frames(info, weak).await;
    });
    SCREEN.with(|s| s.borrow_mut().task = Some(task));
}

/// The frame loop: screencap, decode, show; until aborted.
async fn frames(info: PhoneConnectInfo, weak: Weak<AppWindow>) {
    let adb = jidr_adb::Adb::new(&info.adb_path)
        .device(&info.serial)
        .with_timeout(Duration::from_secs(10));
    let mut times: Vec<Instant> = Vec::new();
    loop {
        let start = Instant::now();
        match adb.screencap_png().await.and_then(|png| decode(&png)) {
            Ok((rgba, w, h)) => {
                times.push(Instant::now());
                times.retain(|t| t.elapsed() < Duration::from_secs(5));
                let fps =
                    times.len() as f64 / 5.0_f64.min(times[0].elapsed().as_secs_f64().max(0.5));
                let rate = tr!("Live screen over adb · {} frames/s", format!("{fps:.1}"));
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(app) = weak.upgrade() else { return };
                    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
                    app.set_phone_frame(Image::from_rgba8(buf));
                    app.set_phone_frame_w(w as i32);
                    app.set_phone_frame_h(h as i32);
                    app.set_phone_has_frame(true);
                    app.set_phone_rate(rate.into());
                    SCREEN.with(|s| s.borrow_mut().size = (w, h));
                });
            }
            Err(e) => {
                show_rate(&weak, tr!("No screen: {}", e.message));
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        if let Some(rest) = MIN_FRAME.checked_sub(start.elapsed()) {
            tokio::time::sleep(rest).await;
        }
    }
}

fn show_rate(weak: &Weak<AppWindow>, text: String) {
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = weak.upgrade() {
            app.set_phone_rate(text.into());
        }
    });
}

/// A PNG as RGBA8 pixels.
pub fn decode(png: &[u8]) -> jidr_core::JidrResult<(Vec<u8>, u32, u32)> {
    let bad =
        |e: &dyn std::fmt::Display| jidr_core::JidrError::unexpected(format!("screen PNG: {e}"));
    let mut dec = png::Decoder::new(std::io::Cursor::new(png));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(|e| bad(&e))?;
    let mut buf = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or_else(|| bad(&"too large"))?
    ];
    let info = reader.next_frame(&mut buf).map_err(|e| bad(&e))?;
    let (w, h) = (info.width, info.height);
    let n = (w * h) as usize;
    let rgba = match info.color_type.samples() {
        4 => {
            buf.truncate(n * 4);
            buf
        }
        3 => buf
            .as_chunks::<3>()
            .0
            .iter()
            .take(n)
            .flat_map(|&[r, g, b]| [r, g, b, 255])
            .collect(),
        2 => buf
            .as_chunks::<2>()
            .0
            .iter()
            .take(n)
            .flat_map(|&[g, a]| [g, g, g, a])
            .collect(),
        _ => buf.iter().take(n).flat_map(|g| [*g, *g, *g, 255]).collect(),
    };
    Ok((rgba, w, h))
}

/// A press and release on the screen: a tap, or a swipe when it moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    Tap(u32, u32),
    Swipe {
        from: (u32, u32),
        to: (u32, u32),
        ms: u32,
    },
}

/// Turns a press and a release (fractions of the screen) into a gesture in
/// screen pixels.
pub fn gesture(down: (f32, f32), up: (f32, f32), held: Duration, size: (u32, u32)) -> Gesture {
    let px = |f: (f32, f32)| {
        let clamp = |v: f32, max: u32| {
            (v.clamp(0.0, 1.0) * max as f32)
                .round()
                .min(max.saturating_sub(1) as f32) as u32
        };
        (clamp(f.0, size.0), clamp(f.1, size.1))
    };
    let moved = ((up.0 - down.0).powi(2) + (up.1 - down.1).powi(2)).sqrt();
    if moved < 0.015 {
        let (x, y) = px(down);
        return Gesture::Tap(x, y);
    }
    Gesture::Swipe {
        from: px(down),
        to: px(up),
        ms: held.as_millis().clamp(80, 2000) as u32,
    }
}

fn pointer(ctx: &Rc<Ctx>, kind: i32, x: f32, y: f32) {
    let (Some(phone), Some(b)) = (selected(ctx), bridge(ctx)) else {
        return;
    };
    if kind == 0 {
        SCREEN.with(|s| s.borrow_mut().press = Some((x, y, Instant::now())));
        return;
    }
    let Some((dx, dy, at)) = SCREEN.with(|s| s.borrow_mut().press.take()) else {
        return;
    };
    let size = SCREEN.with(|s| s.borrow().size);
    if size.0 == 0 {
        return;
    }
    let w = ctx.app.as_weak();
    let (method, params) = match gesture((dx, dy), (x, y), at.elapsed(), size) {
        Gesture::Tap(x, y) => (
            "physical.tap",
            json!({ "device": phone.serial, "x": x, "y": y }),
        ),
        Gesture::Swipe { from, to, ms } => (
            "physical.swipe",
            json!({ "device": phone.serial, "x1": from.0, "y1": from.1, "x2": to.0, "y2": to.1, "duration_ms": ms }),
        ),
    };
    b.call(method, params, report(&w, ""));
}

fn action(ctx: &Rc<Ctx>, a: &str) {
    let (Some(phone), Some(b)) = (selected(ctx), bridge(ctx)) else {
        return;
    };
    let serial = phone.serial.clone();
    let name = phone.display_name().to_string();
    let w = ctx.app.as_weak();
    match a {
        "phone-open" | "phone-close" => {
            ctx.state.borrow_mut().phone_open =
                a == "phone-open" && phone.state == PhoneState::Ready;
            ctx.rerender();
            sync(ctx);
        }
        "back" | "home" | "recents" | "power" | "volume_up" | "volume_down" => {
            b.call(
                "physical.key",
                json!({ "device": serial, "key": a }),
                report(&w, ""),
            );
        }
        "screenshot" => {
            let w2 = w.clone();
            b.call(
                "physical.screenshot",
                json!({ "device": serial }),
                move |r| match r {
                    Ok(v) => toast(
                        &w2,
                        match v["path"].as_str() {
                            Some(path) => tr!("Saved {}", path),
                            None => tr!("Saved the screenshot"),
                        },
                    ),
                    Err(e) => toast(&w2, e.message),
                },
            );
        }
        "record" => record(ctx, &b, &serial),
        "install" => {
            if let Some(apk) = choose(&tr!("Choose an APK to install")) {
                install(ctx, &b, &serial, &name, apk);
            }
        }
        "push" => {
            if let Some(file) = choose(&tr!("Choose a file to copy to the phone's Download folder"))
            {
                push(ctx, &b, &serial, file);
            }
        }
        "pull" => pull(ctx, &serial),
        // A terminal here runs the `adb` path the phone's host answers:
        // only this machine's phones (the view hides them on a saved host).
        "logcat" if crate::app::screen_here(b.host()) => {
            in_terminal(ctx, &b, &serial, "logcat -v color");
        }
        "shell" if crate::app::screen_here(b.host()) => in_terminal(ctx, &b, &serial, "shell"),
        "reboot" => {
            let c2 = ctx.clone();
            crate::launcher::confirm(
                ctx,
                &tr!("Reboot {}?", name),
                &tr!(
                    "The phone restarts. Unsaved work in its apps is lost, and it shows up again once Android has booted."
                ),
                &tr!("Reboot"),
                move || {
                    let w = c2.app.as_weak();
                    b.call(
                        "physical.reboot",
                        json!({ "device": serial }),
                        report(&w, tr!("Rebooting {}", name)),
                    );
                },
            );
        }
        _ => {}
    }
}

fn record(ctx: &Rc<Ctx>, b: &Bridge, serial: &str) {
    let w = ctx.app.as_weak();
    let busy = SCREEN.with(|s| s.borrow().recording.contains(serial));
    if busy {
        b.call(
            "physical.record_stop",
            json!({ "device": serial }),
            report(&w, tr!("Saving the recording…")),
        );
        return;
    }
    SCREEN.with(|s| s.borrow_mut().recording.insert(serial.to_string()));
    ctx.app.set_phone_recording(true);
    let w2 = w.clone();
    let done = serial.to_string();
    b.run(
        "physical.record",
        json!({ "device": serial }),
        |_| {},
        move |r| {
            let text = match r {
                Ok(v) => match v["path"].as_str() {
                    Some(path) => tr!("Saved {}", path),
                    None => tr!("Saved the recording"),
                },
                Err(e) => e.message,
            };
            let _ = slint::invoke_from_event_loop(move || {
                SCREEN.with(|s| s.borrow_mut().recording.remove(&done));
                if let Some(c) = crate::app::ctx() {
                    sync(&c);
                }
            });
            toast(&w2, text);
        },
    );
}

fn install(ctx: &Rc<Ctx>, b: &Bridge, serial: &str, name: &str, apk: PathBuf) {
    let w = ctx.app.as_weak();
    let file = file_name(&apk);
    toast(&w, tr!("Installing {}…", file));
    b.call(
        "physical.install",
        json!({ "device": serial, "apk": apk, "replace": true }),
        report(&w, tr!("Installed {} on {}", file, name)),
    );
}

fn push(ctx: &Rc<Ctx>, b: &Bridge, serial: &str, file: PathBuf) {
    let w = ctx.app.as_weak();
    let name = file_name(&file);
    b.call(
        "physical.push",
        json!({ "device": serial, "local": file }),
        report(&w, tr!("Copied {} to /sdcard/Download", name)),
    );
}

/// What the path prompts start with.
const PULL_DEFAULT: &str = "/sdcard/Download/";

/// The trimmed path on the phone and the file name to suggest for it, with
/// the characters Windows forbids in file names (`<>:"/\|?*`, controls)
/// replaced by `_`; `None` for an empty or blank path.
fn pull_target(input: &str) -> Option<(&str, String)> {
    let remote = input.trim();
    if remote.is_empty() {
        return None;
    }
    let base = remote
        .rsplit('/')
        .next()
        .filter(|b| !b.is_empty())
        .unwrap_or("file")
        .replace(
            |c: char| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*'),
            "_",
        );
    Some((remote, base))
}

/// Asks for the path with macOS's native text dialog.
#[cfg(target_os = "macos")]
fn pull(ctx: &Rc<Ctx>, serial: &str) {
    let Some(path) = crate::desktop::ask_text(&tr!("Path of the file on the phone"), PULL_DEFAULT)
    else {
        return;
    };
    pull_from(ctx, serial, &path);
}

/// Asks for the path with the in-app sheet; `pull-submit` carries on.
#[cfg(not(target_os = "macos"))]
fn pull(ctx: &Rc<Ctx>, serial: &str) {
    let name = selected(ctx)
        .map(|p| p.display_name().to_string())
        .unwrap_or_default();
    let app = &ctx.app;
    app.set_pull_serial(serial.into());
    app.set_pull_name(name.into());
    app.set_pull_path(PULL_DEFAULT.into());
    app.set_pull_open(true);
}

/// Picks where to save, then pulls `input` from the phone `serial`.
/// A blank path does nothing.
fn pull_from(ctx: &Rc<Ctx>, serial: &str, input: &str) {
    let Some((remote, base)) = pull_target(input) else {
        return;
    };
    let Some(b) = bridge(ctx) else { return };
    let Some(local) = save_as(&base) else { return };
    let w = ctx.app.as_weak();
    b.call(
        "physical.pull",
        json!({ "device": serial, "remote": remote, "local": local }),
        report(&w, tr!("Saved {}", local.display())),
    );
}

/// Opens Terminal running adb on the phone (`logcat`, `shell`): a
/// terminal session, not a device action.
fn in_terminal(ctx: &Rc<Ctx>, b: &Bridge, serial: &str, args: &str) {
    let w = ctx.app.as_weak();
    let args = args.to_string();
    b.call(
        "physical.connect_info",
        json!({ "device": serial }),
        move |r| match r.and_then(|v| {
            serde_json::from_value::<PhoneConnectInfo>(v)
                .map_err(|e| jidr_core::JidrError::unexpected(e.to_string()))
        }) {
            Ok(info) => {
                let cmd = format!(
                    "{} -s {} {args}",
                    sh_quote(&info.adb_path.to_string_lossy()),
                    sh_quote(&info.serial)
                );
                let ok = crate::desktop::run_in_terminal(&cmd);
                if !ok {
                    let cmd = crate::desktop::pasteable(&cmd);
                    toast(&w, tr!("Couldn't open a terminal; run: {}", cmd));
                }
            }
            Err(e) => toast(&w, e.message),
        },
    );
}

/// Single-quotes `s` for a POSIX shell.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn choose(prompt: &str) -> Option<PathBuf> {
    crate::desktop::choose_file(prompt, crate::desktop::Filter::default())
}

fn save_as(name: &str) -> Option<PathBuf> {
    crate::desktop::save_file(&tr!("Save the phone's file as"), name)
}

/// True when the open phone screen takes dropped files (no device tab in
/// front).
pub fn takes_drop(ctx: &Rc<Ctx>) -> bool {
    let st = ctx.state.borrow();
    st.active.is_none()
        && st.phone_open
        && selected(ctx).is_some_and(|p| p.state == PhoneState::Ready)
}

/// The drop label while a file hovers the phone screen.
pub fn hover(ctx: &Rc<Ctx>, path: Option<&Path>) {
    let Some(path) = path else {
        ctx.app.set_drop_hover(false);
        return;
    };
    let Some(phone) = selected(ctx) else { return };
    let (t, b) = if is_apk(path) {
        (
            tr!("Release to install {}", file_name(path)),
            tr!(
                "adb install -r on {}. Replaces the installed version and keeps its data.",
                phone.display_name()
            ),
        )
    } else {
        (
            tr!("Release to copy {}", file_name(path)),
            tr!("Goes to /sdcard/Download on {}.", phone.display_name()),
        )
    };
    ctx.app.set_drop_title(t.into());
    ctx.app.set_drop_body(b.into());
    ctx.app.set_drop_hover(true);
}

/// Installs a dropped APK, or copies any other file to Download.
pub fn drop_file(ctx: &Rc<Ctx>, path: &Path) {
    ctx.app.set_drop_hover(false);
    let (Some(phone), Some(b)) = (selected(ctx), bridge(ctx)) else {
        return;
    };
    if is_apk(path) {
        install(
            ctx,
            &b,
            &phone.serial,
            phone.display_name(),
            path.to_path_buf(),
        );
    } else {
        push(ctx, &b, &phone.serial, path.to_path_buf());
    }
}

fn is_apk(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("apk"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_still_press_is_a_tap_and_a_drag_is_a_swipe() {
        let size = (1080, 2400);
        assert_eq!(
            gesture((0.5, 0.5), (0.505, 0.5), Duration::from_millis(90), size),
            Gesture::Tap(540, 1200)
        );
        assert_eq!(
            gesture((0.5, 0.8), (0.5, 0.2), Duration::from_millis(300), size),
            Gesture::Swipe {
                from: (540, 1920),
                to: (540, 480),
                ms: 300
            }
        );
        assert_eq!(
            gesture((1.2, -0.1), (1.2, -0.1), Duration::ZERO, size),
            Gesture::Tap(1079, 0),
            "clamped to the screen"
        );
    }

    #[test]
    fn a_pull_path_is_trimmed_and_named_by_its_last_part() {
        assert_eq!(
            pull_target("  /sdcard/DCIM/a.jpg \n"),
            Some(("/sdcard/DCIM/a.jpg", "a.jpg".to_string()))
        );
        assert_eq!(
            pull_target("/sdcard/Download/"),
            Some(("/sdcard/Download/", "file".to_string()))
        );
        assert_eq!(pull_target("a.txt"), Some(("a.txt", "a.txt".to_string())));
        assert_eq!(
            pull_target("/sdcard/Screenshot 10:41:02?*.png").map(|t| t.1),
            Some("Screenshot 10_41_02__.png".to_string())
        );
        assert_eq!(pull_target(""), None);
        assert_eq!(pull_target(" \t "), None);
    }

    /// Regression: the phone page's texts were plain strings, English in
    /// every language.
    #[test]
    fn phone_texts_follow_the_language() {
        use crate::i18n::{Lang, set};
        crate::offscreen::init().unwrap();
        let app = AppWindow::new().unwrap();
        let phone = crate::fixtures::phones()[0].clone();
        set(Lang::En);
        let english = crate::model::phone_vm(&phone);
        let hover_title = |app: &AppWindow, ctx: &Rc<Ctx>| {
            hover(ctx, Some(Path::new("a.apk")));
            app.get_drop_title()
        };
        let tmp = tempfile::tempdir().unwrap();
        let ctx = crate::app::tests::test_ctx(&app, tmp.path());
        {
            let mut st = ctx.state.borrow_mut();
            st.selected_phone = Some((crate::bridge::HostKey::Local, phone.serial.clone()));
            st.data.insert(
                crate::bridge::HostKey::Local,
                crate::bridge::Data {
                    phones: vec![phone.clone()],
                    ..Default::default()
                },
            );
        }
        let english_title = hover_title(&app, &ctx);
        set(Lang::Es);
        let spanish = crate::model::phone_vm(&phone);
        assert_ne!(spanish.status, english.status);
        assert_ne!(hover_title(&app, &ctx), english_title);
        action(&ctx, "reboot");
        assert_ne!(app.get_confirm_action(), "Reboot");
        set(Lang::En);
    }

    /// Regression: with one phone recording, Record on a second sent it a
    /// stop instead of starting.
    #[test]
    fn each_phone_records_on_its_own() {
        crate::offscreen::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let app = AppWindow::new().unwrap();
        let ctx = crate::app::tests::test_ctx(&app, tmp.path());
        let b = ctx.bridges.local().clone();
        SCREEN.with(|s| s.borrow_mut().recording.insert("first".into()));
        record(&ctx, &b, "second");
        let now = SCREEN.with(|s| s.borrow().recording.clone());
        assert_eq!(
            now,
            HashSet::from(["first".to_string(), "second".to_string()])
        );
        assert!(app.get_phone_recording());
    }

    #[test]
    fn shell_quoting() {
        assert_eq!(sh_quote("/Users/a b/adb"), "'/Users/a b/adb'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn screen_pngs_decode_to_rgba() {
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 2, 1);
            enc.set_color(png::ColorType::Rgb);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[1, 2, 3, 4, 5, 6]).unwrap();
        }
        let (rgba, w, h) = decode(&png).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![1, 2, 3, 255, 4, 5, 6, 255]);
    }
}
