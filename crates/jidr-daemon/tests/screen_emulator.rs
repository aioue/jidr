//! Screen streams (D53) on a real emulator: 20 decodable JPEG frames at about
//! 400 px with the device's aspect ratio while Settings scrolls (a still
//! screen sends no new frames), the emulator turned through gRPC (as
//! `sensor.rotate` does) showing in the frames' `quarter`, a swipe down from the top through the stream pulling the
//! notification shade (seen with `dumpsys window`: SystemUI's NotificationShade
//! window turns visible; not widgets commands: the emulator harness registers
//! core providers only), and the device stopping closing the stream with `{}`.
#![cfg(feature = "emulator")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::emulator::{Emu, name};
use jidr_client::transport::{Reader, Writer, connect};
use jidr_core::stream::{
    ClosePayload, Frame, FrameType, ScreenFrameHeader, read_frame, write_frame,
};
use jidr_proto::Controller;
use jidr_proto::control as pb;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;

/// The box the frames are fitted into.
const BOX: u32 = 400;

/// `adb -s <serial> ...` of the SDK the daemon uses.
#[derive(Clone)]
struct Adb {
    adb: PathBuf,
    serial: String,
}

impl Adb {
    fn run(&self, args: &[&str]) -> String {
        let o = Command::new(&self.adb)
            .args(["-s", &self.serial])
            .args(args)
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    }

    fn shell(&self, command: &str) -> String {
        self.run(&["shell", command])
    }

    /// The UI hierarchy as XML; empty when `uiautomator` could not dump (it
    /// fails now and then while the screen is still changing).
    fn dump(&self) -> String {
        const FILE: &str = "/data/local/tmp/jidr_screen_test.xml";
        self.shell(&format!("uiautomator dump {FILE} >/dev/null 2>&1"));
        let xml = self.shell(&format!("cat {FILE}"));
        if xml.contains("<hierarchy") {
            xml
        } else {
            String::new()
        }
    }

    /// The window manager's focus lines (`mCurrentFocus`, `mFocusedWindow`)
    /// from `dumpsys window`, trimmed and without repeats.
    fn focus(&self) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        for line in self.shell("dumpsys window").lines() {
            let line = line.trim();
            if (line.contains("mCurrentFocus") || line.contains("mFocusedWindow"))
                && !lines.iter().any(|l| l == line)
            {
                lines.push(line.to_string());
            }
        }
        lines
    }

    /// The `mViewVisibility` and `isVisible` lines of SystemUI's
    /// NotificationShade window in `dumpsys window windows`, trimmed. The
    /// shade has had its own window since API 30: `0x4` (invisible) and
    /// `false` while the shade is closed, `0x0` and `true` from about a second
    /// after it starts to open (seen on API 30 and 35).
    fn shade_window(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut inside = false;
        for line in self.shell("dumpsys window windows").lines() {
            let line = line.trim();
            if line.starts_with("Window #") {
                inside = line.contains("NotificationShade}");
            } else if inside && (line.contains("mViewVisibility=") || line.contains("isVisible=")) {
                lines.push(line.to_string());
            }
        }
        lines
    }

    /// The last events the guest's input dispatcher handled (`RecentQueue` in
    /// `dumpsys input`, ten at most, oldest first): whether a touch reached
    /// Android at all, and where. For a failure message.
    fn recent_input(&self) -> Vec<String> {
        self.shell("dumpsys input")
            .lines()
            .map(str::trim)
            .skip_while(|l| !l.starts_with("RecentQueue:"))
            .skip(1)
            .take_while(|l| l.contains("age="))
            .map(str::to_string)
            .collect()
    }

    /// The package of the home screen (`com.google.android.apps.nexuslauncher`
    /// on the google_apis images); empty when it can't be resolved.
    fn home_package(&self) -> String {
        let out = self.shell(
            "cmd package resolve-activity --brief -a android.intent.action.MAIN \
             -c android.intent.category.HOME",
        );
        out.lines()
            .rev()
            .find_map(|l| l.trim().split_once('/').map(|(pkg, _)| pkg.to_string()))
            .unwrap_or_default()
    }
}

/// Swipes the screen up and down from another thread until dropped, so it
/// keeps drawing new frames (`streamScreenshot` sends one only when the
/// screen changes).
struct Scroller {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Scroller {
    /// Scrolls a `width` x `height` screen.
    fn start(adb: Adb, width: u64, height: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let x = width / 2;
        let (top, bottom) = (height * 3 / 10, height * 7 / 10);
        let thread = std::thread::spawn(move || {
            for (from, to) in [(bottom, top), (top, bottom)].into_iter().cycle() {
                if stopped.load(Ordering::Relaxed) {
                    break;
                }
                adb.shell(&format!("input swipe {x} {from} {x} {to} 300"));
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Scroller {
    /// Stops the swipes and waits for the one under way: a swipe down that
    /// lands after the test pressed HOME pulls the shade, as a swipe down
    /// anywhere on the Pixel launcher's home screen does.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            tokio::task::block_in_place(|| {
                let _ = thread.join();
            });
        }
    }
}

/// Turns the emulator itself the way `sensor.rotate` does: gRPC
/// `setPhysicalModel` on the rotation, `degrees` counter-clockwise about z.
/// The frames' `quarter` follows this, not the guest's own rotation setting.
async fn rotate(grpc: &mut Controller, degrees: f32) -> Result<(), String> {
    grpc.set_physical_model(pb::PhysicalModelValue {
        target: pb::physical_model_value::PhysicalType::Rotation as i32,
        value: Some(pb::ParameterValue {
            data: vec![0.0, 0.0, degrees],
        }),
        ..Default::default()
    })
    .await
    .map(|_| ())
    .map_err(|s| format!("setPhysicalModel {degrees}°: {s}"))
}

/// Turns the emulator back upright however the test ends (best effort).
struct RestoreRotation(Controller);

impl Drop for RestoreRotation {
    fn drop(&mut self) {
        let mut grpc = self.0.clone();
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(5), rotate(&mut grpc, 0.0)).await;
            });
        });
    }
}

/// The value of attribute `name` in one `<node ` of a dump.
fn attr<'a>(node: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let start = node
        .find(&key)
        .map(|i| i + key.len())
        .or_else(|| node.strip_prefix(&key[1..]).map(|_| key.len() - 1))?;
    let end = node[start..].find('"')? + start;
    Some(&node[start..end])
}

/// The nodes of a dump.
fn nodes(dump: &str) -> impl Iterator<Item = &str> {
    dump.split("<node ").skip(1)
}

/// A dump for a failure message: how many nodes each package has, then one
/// line per node with an id, a text or a description (package, id, text,
/// description, bounds).
fn excerpt(dump: &str) -> String {
    if dump.is_empty() {
        return "(uiautomator dump failed)".to_string();
    }
    let mut packages: Vec<(&str, usize)> = Vec::new();
    for node in nodes(dump) {
        let pkg = attr(node, "package").unwrap_or_default();
        match packages.iter_mut().find(|(p, _)| *p == pkg) {
            Some((_, n)) => *n += 1,
            None => packages.push((pkg, 1)),
        }
    }
    let mut lines = vec![format!("nodes by package: {packages:?}")];
    lines.extend(nodes(dump).filter_map(|node| {
        let id = attr(node, "resource-id").unwrap_or_default();
        let text = attr(node, "text").unwrap_or_default();
        let desc = attr(node, "content-desc").unwrap_or_default();
        if id.is_empty() && text.is_empty() && desc.is_empty() {
            return None;
        }
        let pkg = attr(node, "package").unwrap_or_default();
        let bounds = attr(node, "bounds").unwrap_or_default();
        Some(format!(
            "{pkg} id={id} text={text:?} desc={desc:?} {bounds}"
        ))
    }));
    lines.join("\n").chars().take(8000).collect()
}

/// What the window manager shows of the notification shade.
struct ShadeState {
    /// [`Adb::focus`].
    focus: Vec<String>,
    /// [`Adb::shade_window`].
    window: Vec<String>,
}

impl ShadeState {
    fn read(adb: &Adb) -> Self {
        Self {
            focus: adb.focus(),
            window: adb.shade_window(),
        }
    }

    /// The signs of an open shade, any one enough; none while it is closed.
    /// - The NotificationShade window is visible (`isVisible=true` or
    ///   `mViewVisibility=0x0`): SystemUI hides it while the shade is closed.
    /// - The window manager's focus is on that window (it moves there a few
    ///   seconds after the shade opens).
    ///
    /// Not SystemUI's nodes or ids in `uiautomator dump`: the expanded
    /// shade's views exist while it is being pulled or put away, and on API 30
    /// the dump showed them while the launcher had the focus.
    fn signals(&self) -> Vec<String> {
        let mut signals: Vec<String> = self
            .window
            .iter()
            .filter(|l| {
                l.split_whitespace()
                    .any(|t| t == "isVisible=true" || t == "mViewVisibility=0x0")
            })
            .map(|l| format!("NotificationShade window: {l}"))
            .collect();
        if let Some(line) = self.focus.iter().find(|l| l.contains("NotificationShade")) {
            signals.push(format!("focus: {line}"));
        }
        signals
    }

    /// Whether the window manager's focus is on `package` (true when it is
    /// empty: the home package could not be resolved).
    fn focused_on(&self, package: &str) -> bool {
        package.is_empty()
            || self
                .focus
                .iter()
                .any(|l| l.contains("mCurrentFocus") && l.contains(package))
    }

    /// The focus lines and the shade window's lines, for a failure message.
    fn report(&self) -> String {
        format!(
            "focus: {:?}\nNotificationShade window: {:?}",
            self.focus, self.window
        )
    }
}

/// One screen stream, read the way a client does: every data frame is
/// acknowledged right after it is read. A task reads the frames into a
/// channel, so a wait that times out never drops half a frame
/// (`read_frame` is not cancel-safe).
struct Screen {
    frames: mpsc::UnboundedReceiver<std::io::Result<Option<Frame>>>,
    writer: Writer,
    /// The newest frame's quarter: how the daemon turns the touches.
    quarter: Option<u8>,
}

/// One request on a connection that has not opened a stream yet, and its answer.
async fn call(
    reader: &mut BufReader<Reader>,
    writer: &mut Writer,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    writer
        .write_all(format!("{req}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(30), reader.read_line(&mut line))
        .await
        .expect("an answer line")
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

impl Screen {
    async fn open(endpoint: &jidr_core::Endpoint, device: &str) -> (Self, Value) {
        let (r, mut writer) = connect(endpoint).await.unwrap();
        let mut reader = BufReader::new(r);
        let hello = call(
            &mut reader,
            &mut writer,
            1,
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "test" }),
        )
        .await;
        assert!(hello.get("result").is_some(), "{hello}");
        let open = call(
            &mut reader,
            &mut writer,
            2,
            "stream.open",
            json!({
                "kind": "screen",
                "target": "emulator",
                "device": device,
                "max_width": BOX,
                "max_height": BOX,
            }),
        )
        .await;
        let result = open
            .get("result")
            .unwrap_or_else(|| panic!("stream.open failed: {open}"))
            .clone();
        // The reader keeps whatever it buffered past the answer line.
        let (tx, frames) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let frame = read_frame(&mut reader).await;
                let more = matches!(frame, Ok(Some(_)));
                if tx.send(frame).is_err() || !more {
                    break;
                }
            }
        });
        let screen = Self {
            frames,
            writer,
            quarter: None,
        };
        (screen, result)
    }

    /// The next frame of any type, not acknowledged; `None` when none comes
    /// within `wait`.
    async fn frame(&mut self, wait: Duration) -> Option<Frame> {
        let frame = tokio::time::timeout(wait, self.frames.recv())
            .await
            .ok()?
            .expect("the frame reader stopped");
        Some(frame.unwrap().expect("the stream ended"))
    }

    async fn input(&mut self, event: Value) {
        write_frame(
            &mut self.writer,
            FrameType::Input,
            event.to_string().as_bytes(),
        )
        .await
        .unwrap();
    }

    /// The next frame's header and the size its JPEG decodes to, acknowledged;
    /// `None` when none comes within `wait`.
    async fn next(&mut self, wait: Duration) -> Option<(ScreenFrameHeader, (usize, usize))> {
        let frame = self.frame(wait).await?;
        assert_eq!(
            frame.ty,
            FrameType::Data,
            "{:?}",
            ClosePayload::parse(&frame.payload)
        );
        let (header, jpeg) = ScreenFrameHeader::decode(&frame.payload).unwrap();
        let mut d = JpegDecoder::new(ZCursor::new(jpeg));
        d.decode().expect("a decodable JPEG");
        let size = d.dimensions().unwrap();
        self.quarter = Some(header.quarter);
        self.input(json!({ "type": "ack", "seq": header.seq }))
            .await;
        Some((header, size))
    }

    /// Reads and acknowledges frames until one is turned `quarter`, for at
    /// most `wait`; the last frame's quarter, `None` when none came.
    async fn wait_quarter(&mut self, quarter: u8, wait: Duration) -> Option<u8> {
        let end = Instant::now() + wait;
        let mut seen = None;
        while seen != Some(quarter) {
            let Some(left) = end.checked_duration_since(Instant::now()) else {
                break;
            };
            if let Some((header, _)) = self.next(left).await {
                seen = Some(header.quarter);
            }
        }
        seen
    }

    /// Reads and acknowledges frames for `ms` milliseconds.
    async fn pump(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            self.next(left).await;
        }
    }

    async fn touch(&mut self, action: &str, x: f64, y: f64) {
        self.input(json!({ "type": "touch", "action": action, "pointer": 0, "x": x, "y": y }))
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_screen_stream_follows_rotation_and_a_swipe_pulls_the_shade() {
    let h = Emu::start().await;
    let mut c = h.client().await;
    let dev = name("screen");
    h.create(&mut c, &dev, "small-phone-5").await;
    c.run_long("device.start", json!({ "device": dev })).await;
    let info = c.ok("device.connect_info", json!({ "device": dev })).await;
    let adb = Adb {
        adb: PathBuf::from(info["adb_path"].as_str().unwrap()),
        serial: info["adb_serial"].as_str().unwrap().to_string(),
    };
    // The guest stays portrait whichever way the emulator is turned, so the
    // scroller's swipes stay on the screen.
    adb.shell("settings put system accelerometer_rotation 0");
    adb.shell("settings put system user_rotation 0");
    let (mut grpc, _) = jidr_backend::grpc::connect_port(
        u16::try_from(info["grpc_port"].as_u64().unwrap()).unwrap(),
        info["grpc_token"].as_str().unwrap(),
    )
    .await
    .unwrap();

    let endpoint = h.paths.endpoint();
    let (mut screen, open) = Screen::open(&endpoint, &dev).await;
    let device_ratio = open["width"].as_f64().unwrap() / open["height"].as_f64().unwrap();

    // The first frame comes at once, whatever the screen does; after it a
    // frame comes only when the screen changes, so Settings scrolls while
    // 20 more are counted within 30 s. Each is a JPEG of the device's aspect
    // ratio that fits the box (sides rounded to even numbers).
    let first = screen
        .next(Duration::from_secs(10))
        .await
        .expect("no first frame within 10 s");
    adb.shell("am start -a android.settings.SETTINGS");
    let scroller = Scroller::start(
        adb.clone(),
        open["width"].as_u64().unwrap(),
        open["height"].as_u64().unwrap(),
    );
    let start = Instant::now();
    let mut frames = vec![first];
    while frames.len() < 21 {
        let left = Duration::from_secs(30).saturating_sub(start.elapsed());
        let frame = screen
            .next(left)
            .await
            .unwrap_or_else(|| panic!("only {} frames in 30 s of scrolling", frames.len() - 1));
        frames.push(frame);
    }
    drop(scroller);
    for (header, size) in frames {
        assert_eq!(size, (header.width.into(), header.height.into()));
        assert!(
            u32::from(header.width) <= BOX && u32::from(header.height) <= BOX,
            "{header:?} is outside {BOX} x {BOX}"
        );
        let ratio = f64::from(header.width) / f64::from(header.height);
        assert!(
            (ratio - device_ratio).abs() < 0.02,
            "frame {ratio} vs device {device_ratio}: {header:?}"
        );
    }

    // The emulator turned 90° counter-clockwise shows as quarter 1 in a later
    // frame's header (Settings scrolls on, so frames keep coming), and turned
    // back as quarter 0.
    let restore = RestoreRotation(grpc.clone());
    let scroller = Scroller::start(
        adb.clone(),
        open["width"].as_u64().unwrap(),
        open["height"].as_u64().unwrap(),
    );
    rotate(&mut grpc, 90.0).await.unwrap();
    let seen = screen.wait_quarter(1, Duration::from_secs(20)).await;
    assert_eq!(
        seen,
        Some(1),
        "no frame turned a quarter counter-clockwise within 20 s of turning the emulator 90°"
    );
    rotate(&mut grpc, 0.0).await.unwrap();
    let seen = screen.wait_quarter(0, Duration::from_secs(20)).await;
    assert_eq!(
        seen,
        Some(0),
        "no frame turned back upright within 20 s of turning the emulator back"
    );
    // Dropping the scroller waits for its last swipe.
    drop(scroller);
    drop(restore);

    // The shade is closed and the home screen has the focus before the swipe:
    // the shade collapsed and HOME pressed, then up to 15 s for the window
    // manager to show both (its focus follows a few seconds behind).
    adb.shell("cmd statusbar collapse");
    adb.shell("input keyevent KEYCODE_HOME");
    let home = adb.home_package();
    let start = Instant::now();
    let mut before = ShadeState::read(&adb);
    while !(before.signals().is_empty() && before.focused_on(&home))
        && start.elapsed() < Duration::from_secs(15)
    {
        screen.pump(500).await;
        before = ShadeState::read(&adb);
    }
    assert!(
        before.signals().is_empty(),
        "the shade is still open 15 s after collapsing it and pressing HOME: {:?}\n{}",
        before.signals(),
        before.report()
    );
    screen.pump(1000).await;

    // Drag down from the very top centre through the stream, in small steps
    // a few frames apart (a drag the status bar follows, not a fling),
    // acknowledging frames throughout.
    const STEPS: u32 = 20;
    const FROM: f64 = 0.005;
    const TO: f64 = 0.8;
    screen.touch("down", 0.5, FROM).await;
    for step in 1..=STEPS {
        screen.pump(25).await;
        let y = FROM + (TO - FROM) * f64::from(step) / f64::from(STEPS);
        screen.touch("move", 0.5, y).await;
    }
    screen.pump(100).await;
    screen.touch("up", 0.5, TO).await;
    // For the failure message: with these, a shade that stays closed says
    // whether the drag got lost, landed elsewhere, or was ignored by SystemUI.
    let quarter = screen.quarter;
    screen.pump(500).await;
    let input = adb.recent_input();

    let start = Instant::now();
    let mut after = ShadeState::read(&adb);
    while after.signals().is_empty() && start.elapsed() < Duration::from_secs(10) {
        screen.pump(500).await;
        after = ShadeState::read(&adb);
    }
    // What the screen shows, for the failure message.
    let shown = if after.signals().is_empty() {
        excerpt(&adb.dump())
    } else {
        String::new()
    };
    adb.shell("cmd statusbar collapse");
    assert!(
        !after.signals().is_empty(),
        "no sign of an open shade (NotificationShade window visible or focused) 10 s after \
         the swipe\nbefore:\n{}\nafter:\n{}\nthe frame's quarter at the swipe: {quarter:?}\n\
         the guest's last input events:\n{}\n{shown}",
        before.report(),
        after.report(),
        input.join("\n")
    );
    println!("the shade opened: {:?}", after.signals());

    // The device stopping ends the stream with `{}`, not a capture error,
    // though its gRPC stream usually ends with an error status.
    c.ok("device.stop", json!({ "device": dev })).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let close = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let frame = screen
            .frame(left)
            .await
            .expect("a close frame within 30 s of device.stop");
        if frame.ty == FrameType::Close {
            break ClosePayload::parse(&frame.payload).unwrap();
        }
    };
    assert_eq!(
        close,
        ClosePayload::default(),
        "a stopped device closes with {{}}"
    );
    drop(screen);
    c.ok("device.delete", json!({ "device": dev })).await;
    h.stop().await;
}
