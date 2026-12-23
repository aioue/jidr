//! Screen streams (D53) on a real emulator: 20 decodable JPEG frames at about
//! 400 px with the device's aspect ratio while Settings scrolls (a still
//! screen sends no new frames), the emulator turned through gRPC (as
//! `sensor.rotate` does) showing in the frames' `quarter`, a drag down from the
//! top through the stream reaching the guest whole, in order and in the right
//! place (seen with `getevent`) and pulling the notification shade (seen with
//! `dumpsys window`: SystemUI's NotificationShade window turns visible; not
//! widgets commands: the emulator harness registers core providers only), and
//! the device stopping closing the stream with `{}`.
#![cfg(feature = "emulator")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::HashMap;
use std::io::BufRead;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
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

/// The shade drag: from the very top centre down, in small steps a few frames
/// apart. Fractions of the frame.
const DRAG_X: f64 = 0.5;
const DRAG_FROM: f64 = 0.005;
const DRAG_TO: f64 = 0.8;
const DRAG_STEPS: u32 = 20;
/// How many drags SystemUI gets to open the shade.
const DRAGS: u32 = 4;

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

    /// What SystemUI says it did with a drag, for a failure message: the end
    /// of its shade log buffers (Android 15 logs each down and up there, and
    /// whether the panel opens or closes after it) and of its logcat.
    fn systemui_log(&self) -> String {
        let shade = self.shell(
            "dumpsys activity service com.android.systemui/.SystemUIService \
             ShadeLog ShadeWindowLog --tail 40",
        );
        let logcat =
            self.shell("logcat -d -v threadtime -t 60 --pid=$(pidof -s com.android.systemui)");
        [shade, logcat]
            .iter()
            .flat_map(|log| log.lines().take(120))
            .map(|line| line.chars().take(300).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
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

/// One finger's touch as the guest's kernel got it, in panel pixels.
#[derive(Debug, Default)]
struct Contact {
    /// Where the finger was, each time it moved: seconds, x, y. The first is
    /// where it went down.
    points: Vec<(f64, f64, f64)>,
    lifted: bool,
}

/// Puts `getevent -lt` lines together into [`Contact`]s.
struct TouchParser {
    /// The panel's size in pixels.
    panel: (f64, f64),
    /// The largest raw x and y of each touch device, by its path.
    max: HashMap<String, (f64, f64)>,
    /// The finger's raw position over the largest one. Kept from one contact
    /// to the next: the kernel leaves out a value that did not change.
    at: (f64, f64),
    moved: bool,
    contact: Option<Contact>,
}

impl TouchParser {
    /// `devices` is what `getevent -lp` prints.
    fn new(devices: &str, panel: (f64, f64)) -> Self {
        let mut max: HashMap<String, (f64, f64)> = HashMap::new();
        let mut device = String::new();
        for line in devices.lines() {
            if line.starts_with("add device") {
                device = line.rsplit(' ').next().unwrap_or_default().to_string();
            }
            let largest = line
                .split_once(" max ")
                .and_then(|(_, rest)| rest.split(',').next()?.trim().parse::<f64>().ok());
            if let Some(largest) = largest {
                if line.contains("ABS_MT_POSITION_X") {
                    max.entry(device.clone()).or_default().0 = largest;
                } else if line.contains("ABS_MT_POSITION_Y") {
                    max.entry(device.clone()).or_default().1 = largest;
                }
            }
        }
        Self {
            panel,
            max,
            at: (f64::NAN, f64::NAN),
            moved: false,
            contact: None,
        }
    }

    /// Takes one line; the contact it ends, if it does.
    fn feed(&mut self, line: &str) -> Option<Contact> {
        let (time, event) = line.split_once("] ")?;
        let (device, event) = event.split_once(": ")?;
        let max = *self.max.get(device.trim())?;
        let mut words = event.split_whitespace().skip(1);
        let (code, value) = (words.next()?, words.next()?);
        let raw = u32::from_str_radix(value, 16);
        match code {
            "ABS_MT_TRACKING_ID" if raw == Ok(u32::MAX) => {
                if let Some(contact) = &mut self.contact {
                    contact.lifted = true;
                }
            }
            "ABS_MT_TRACKING_ID" => {
                self.contact = Some(Contact::default());
                self.moved = true;
            }
            "ABS_MT_POSITION_X" => {
                self.at.0 = f64::from(raw.ok()?) / max.0;
                self.moved = true;
            }
            "ABS_MT_POSITION_Y" => {
                self.at.1 = f64::from(raw.ok()?) / max.1;
                self.moved = true;
            }
            "SYN_REPORT" => {
                let contact = self.contact.as_mut()?;
                if self.moved && !contact.lifted {
                    let seconds = time.trim_start_matches('[').trim().parse().ok()?;
                    let (x, y) = (self.at.0 * self.panel.0, self.at.1 * self.panel.1);
                    contact.points.push((seconds, x, y));
                }
                self.moved = false;
                if contact.lifted {
                    return self.contact.take();
                }
            }
            _ => {}
        }
        None
    }
}

/// The touches the guest's kernel gets from the emulator, read with
/// `getevent` until dropped: all of a drag, where `dumpsys input` keeps ten
/// events.
struct Touches {
    getevent: Child,
    lines: mpsc::UnboundedReceiver<String>,
    parser: TouchParser,
}

impl Touches {
    /// Returns once `getevent` listens to every input device.
    async fn listen(adb: &Adb, panel: (f64, f64)) -> Self {
        let devices = adb.shell("getevent -lp 2>/dev/null");
        let parser = TouchParser::new(&devices, panel);
        assert!(!parser.max.is_empty(), "no touch device in:\n{devices}");
        let mut getevent = Command::new(&adb.adb)
            .args(["-s", &adb.serial, "shell", "getevent -lt 2>/dev/null"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = std::io::BufReader::new(getevent.stdout.take().unwrap());
        let (tx, mut lines) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        // It names each device after opening it, and misses nothing after.
        let is_device = |l: &str| l.starts_with("add device");
        let mut closed = devices.lines().filter(|l| is_device(l)).count();
        while closed > 0 {
            let line = tokio::time::timeout(Duration::from_secs(30), lines.recv())
                .await
                .expect("getevent did not open the input devices within 30 s")
                .expect("getevent ended");
            closed -= usize::from(is_device(&line));
        }
        Self {
            getevent,
            lines,
            parser,
        }
    }

    /// The next contact, once its finger is lifted, while `screen` goes on
    /// acknowledging frames; after `wait` what there is of it (nothing when
    /// no touch arrived).
    async fn contact(&mut self, screen: &mut Screen, wait: Duration) -> Contact {
        let end = Instant::now() + wait;
        loop {
            while let Ok(line) = self.lines.try_recv() {
                if let Some(contact) = self.parser.feed(&line) {
                    return contact;
                }
            }
            if Instant::now() >= end {
                return self.parser.contact.take().unwrap_or_default();
            }
            screen.pump(50).await;
        }
    }
}

impl Drop for Touches {
    fn drop(&mut self) {
        let _ = self.getevent.kill();
        let _ = self.getevent.wait();
    }
}

/// Asserts that `got` is the drag `sent` (panel pixels, the down first): down
/// at its start, only through its points and in their order, up at its end. A
/// few steps may be missing, since a full input queue drops moves (D53).
fn assert_drag(sent: &[(f64, f64)], got: &Contact, quarter: Option<u8>) {
    let near =
        |s: &(f64, f64), p: &(f64, f64, f64)| (s.0 - p.1).abs() <= 1.5 && (s.1 - p.2).abs() <= 1.5;
    let ends = |s: Option<&(f64, f64)>, p: Option<&(f64, f64, f64)>| {
        s.zip(p).is_some_and(|(s, p)| near(s, p))
    };
    let mut left = sent.iter();
    let in_order = got.points.iter().all(|p| left.any(|s| near(s, p)));
    assert!(
        got.lifted
            && in_order
            && ends(sent.first(), got.points.first())
            && ends(sent.last(), got.points.last())
            && got.points.len() * 2 >= sent.len(),
        "the guest did not get the drag that was sent\n\
         the frame's quarter at the drag: {quarter:?}\nsent (x, y): {sent:?}\n\
         got (seconds, x, y): {got:?}"
    );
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

    /// The shade drag: down, [`DRAG_STEPS`] moves, up, acknowledging frames
    /// throughout. With `rest` the finger lies still before it is lifted;
    /// without, it is lifted while it moves. The points sent, as fractions.
    async fn drag(&mut self, rest: bool) -> Vec<(f64, f64)> {
        let mut sent = vec![(DRAG_X, DRAG_FROM)];
        self.touch("down", DRAG_X, DRAG_FROM).await;
        for step in 1..=DRAG_STEPS {
            self.pump(25).await;
            let y = DRAG_FROM + (DRAG_TO - DRAG_FROM) * f64::from(step) / f64::from(DRAG_STEPS);
            self.touch("move", DRAG_X, y).await;
            sent.push((DRAG_X, y));
        }
        if rest {
            self.pump(100).await;
        }
        self.touch("up", DRAG_X, DRAG_TO).await;
        sent
    }
}

/// `getevent`'s output as toolbox prints it: the second contact leaves out the
/// x that did not change, and another device's events don't count.
#[test]
fn getevent_lines_become_contacts() {
    let devices = "add device 1: /dev/input/event2\n  name:     \"virtio_input_multi_touch_1\"\n\
        \x20   ABS (0003): ABS_MT_SLOT           : value 0, min 0, max 10, fuzz 0, flat 0, resolution 0\n\
        \x20               ABS_MT_POSITION_X     : value 0, min 0, max 32767, fuzz 0, flat 0, resolution 0\n\
        \x20               ABS_MT_POSITION_Y     : value 0, min 0, max 32767, fuzz 0, flat 0, resolution 0\n\
        add device 2: /dev/input/event0\n  name:     \"Power Button\"\n";
    let mut parser = TouchParser::new(devices, (720.0, 1280.0));
    let mut contacts = Vec::new();
    for (device, code, value) in [
        ("event2", "EV_ABS       ABS_MT_TRACKING_ID  ", "00000000"),
        ("event2", "EV_ABS       ABS_MT_POSITION_X   ", "00004000"),
        ("event2", "EV_ABS       ABS_MT_POSITION_Y   ", "00000099"),
        ("event2", "EV_SYN       SYN_REPORT          ", "00000000"),
        ("event0", "EV_SYN       SYN_REPORT          ", "00000000"),
        ("event2", "EV_ABS       ABS_MT_POSITION_Y   ", "00006666"),
        ("event2", "EV_SYN       SYN_REPORT          ", "00000000"),
        ("event2", "EV_ABS       ABS_MT_TRACKING_ID  ", "ffffffff"),
        ("event2", "EV_SYN       SYN_REPORT          ", "00000000"),
        ("event2", "EV_ABS       ABS_MT_TRACKING_ID  ", "00000001"),
        ("event2", "EV_ABS       ABS_MT_POSITION_Y   ", "00000099"),
        ("event2", "EV_SYN       SYN_REPORT          ", "00000000"),
        ("event2", "EV_ABS       ABS_MT_TRACKING_ID  ", "ffffffff"),
        ("event2", "EV_SYN       SYN_REPORT          ", "00000000"),
    ] {
        let line = format!("[      37.426847] /dev/input/{device}: {code} {value}            ");
        contacts.extend(parser.feed(&line));
    }
    assert_eq!(contacts.len(), 2);
    assert_drag(&[(360.0, 6.0), (360.0, 1024.0)], &contacts[0], Some(0));
    assert_drag(&[(360.0, 6.0)], &contacts[1], Some(0));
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

    // Two things are checked here, and only the first is Jidr's work alone.
    // Every drag must reach the guest as it was sent. Whether a drag that did
    // opens the shade is SystemUI's decision, and on Android 15 it sometimes
    // leaves the shade closed (about half of the CI tries in December 2026,
    // though the late moves and the up were in the right place), so it gets up
    // to `DRAGS` of them. They take turns in how they end: after a rest
    // SystemUI goes by how far the shade is open, and when the finger is
    // lifted moving, by its speed. What it did with an ignored one is printed,
    // also when the test passes (`.config/nextest.toml`).
    let panel = (
        open["width"].as_f64().unwrap(),
        open["height"].as_f64().unwrap(),
    );
    let mut touches = Touches::listen(&adb, panel).await;
    let home = adb.home_package();
    let mut opened = Vec::new();
    for drag in 1..=DRAGS {
        // The shade is closed and the home screen has the focus before the
        // drag: the shade collapsed and HOME pressed, then up to 15 s for the
        // window manager to show both (its focus follows a few seconds
        // behind). An ignored drag leaves both so; pressing them again would
        // only give SystemUI more to do.
        let mut before = ShadeState::read(&adb);
        if drag == 1 || !before.signals().is_empty() {
            adb.shell("cmd statusbar collapse");
            adb.shell("input keyevent KEYCODE_HOME");
            before = ShadeState::read(&adb);
        }
        let start = Instant::now();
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

        let rest = drag % 2 == 1;
        let sent: Vec<(f64, f64)> = screen
            .drag(rest)
            .await
            .into_iter()
            .map(|(x, y)| ((x * panel.0).floor(), (y * panel.1).floor()))
            .collect();
        let quarter = screen.quarter;
        let got = touches.contact(&mut screen, Duration::from_secs(20)).await;
        assert_drag(&sent, &got, quarter);
        let input = adb.recent_input();

        let start = Instant::now();
        let mut after = ShadeState::read(&adb);
        while after.signals().is_empty() && start.elapsed() < Duration::from_secs(10) {
            screen.pump(500).await;
            after = ShadeState::read(&adb);
        }
        opened = after.signals();
        if !opened.is_empty() {
            println!("the shade opened at drag {drag}: {opened:?}");
            break;
        }
        println!(
            "drag {drag} (rested before the up: {rest}) reached the guest, and 10 s later there \
             is no sign of an open shade (NotificationShade window visible or focused)\n\
             before:\n{}\nafter:\n{}\nthe frame's quarter at the drag: {quarter:?}\n\
             the kernel's touches (seconds, x, y): {:?}\n\
             the guest's last input events:\n{}\nSystemUI's log:\n{}\n",
            before.report(),
            after.report(),
            got.points,
            input.join("\n"),
            adb.systemui_log()
        );
    }
    assert!(
        !opened.is_empty(),
        "SystemUI ignored {DRAGS} correct drags (each one is described in the output); \
         on the screen:\n{}",
        excerpt(&adb.dump())
    );
    adb.shell("cmd statusbar collapse");
    drop(touches);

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
