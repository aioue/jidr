//! An in-memory backend for daemon, client and CLI tests: no emulator, but
//! the same lifecycle, with hooks to hold a start, trigger a crash and see
//! what was launched. Its screen is a test pattern and its input is recorded.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use jidr_core::{Cancel, JidrError, JidrResult};
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio::time::MissedTickBehavior;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::IntervalStream;

use crate::crash::{CrashKind, CrashReport};
use crate::screen::{DeviceInput, FrameStream, INPUT_QUEUE, InputSink, RawFrame};
use crate::{
    Backend, BootProgress, BootStage, InstanceInfo, LaunchOptions, LaunchSpec, StopOutcome,
};

/// The fake device's own size until [`FakeBackend::set_screen`]: small, so
/// tests encode its frames quickly.
pub const FAKE_SCREEN: (u32, u32) = (360, 800);
/// The fake's frame rate cap.
pub const FAKE_FPS: u32 = 30;

#[derive(Debug, Default)]
struct FakeState {
    next: u16,
    running: HashMap<u32, String>,
    crashes: HashMap<u32, Arc<Notify>>,
    /// Instances that crash as [`CrashKind::Unresponsive`].
    hung: Vec<u32>,
    launches: Vec<(String, LaunchOptions)>,
    specs: Vec<LaunchSpec>,
    fail_next: Option<JidrError>,
    fail_next_stop: Option<JidrError>,
    /// Every instance started, for [`Backend::adopt`].
    instances: Vec<InstanceInfo>,
    /// The next [`Backend::adopt`] finds nothing.
    miss_next_adopt: bool,
    footprints: HashMap<String, u64>,
    /// Snapshots saved: (AVD, name).
    saves: Vec<(String, String)>,
    loads: Vec<(String, String)>,
    /// `save_snapshot` writes an empty `ram.bin` (a failed save).
    empty_saves: bool,
    /// `stop` kills the instance, leaving a half-written `default_boot` in
    /// this AVD folder.
    cut_short_stop: Option<std::path::PathBuf>,
    /// Instances stopped without the exit save.
    unsaved_stops: Vec<String>,
    /// Instances waited on to power off (an Android shutdown).
    power_offs: Vec<String>,
    /// `wait_powered_off` says the guest never powered off.
    stuck_power_off: bool,
    clients: HashMap<String, bool>,
    /// The gRPC port started instances report (default `20000 + n`).
    grpc_port: Option<u16>,
    /// The adb port started instances report (default console + 1).
    adb_port: Option<u16>,
    /// The device's own size (default [`FAKE_SCREEN`]).
    screen: Option<(u32, u32)>,
    /// How the device is turned, 0 to 3.
    quarter: u8,
    /// Input sent to [`Backend::screen_input`] sinks, in order.
    inputs: Vec<DeviceInput>,
    /// Screen streams end with an error, not cleanly, when their instance
    /// stops ([`FakeBackend::fail_frames_on_stop`]).
    frames_fail_on_stop: bool,
}

fn lock(state: &Mutex<FakeState>) -> std::sync::MutexGuard<'_, FakeState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Default)]
pub struct FakeBackend {
    /// Shared with the screen streams and input sinks, which outlive a call.
    state: Arc<Mutex<FakeState>>,
    gate: Mutex<Option<Arc<Semaphore>>>,
}

impl FakeBackend {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
        lock(&self.state)
    }

    /// From now on each start waits for one permit: `gate.add_permits(1)`.
    pub fn gate_starts(&self) -> Arc<Semaphore> {
        let sem = Arc::new(Semaphore::new(0));
        *self.gate.lock().unwrap_or_else(|e| e.into_inner()) = Some(sem.clone());
        sem
    }

    /// The next start fails with `err`.
    pub fn fail_next_start(&self, err: JidrError) {
        self.lock().fail_next = Some(err);
    }

    /// The next graceful stop fails with `err`, leaving the instance running.
    pub fn fail_next_stop(&self, err: JidrError) {
        self.lock().fail_next_stop = Some(err);
    }

    /// The next look for running instances finds none, as when an emulator
    /// hasn't written its discovery file yet.
    pub fn miss_next_adopt(&self) {
        self.lock().miss_next_adopt = true;
    }

    /// Simulates the emulator `pid` dying.
    pub fn crash(&self, pid: u32) {
        let mut s = self.lock();
        s.running.remove(&pid);
        if let Some(n) = s.crashes.get(&pid) {
            n.notify_one();
        }
    }

    /// Simulates the emulator `pid` no longer answering: its process stays.
    pub fn hang(&self, pid: u32) {
        let mut s = self.lock();
        s.hung.push(pid);
        if let Some(n) = s.crashes.get(&pid) {
            n.notify_one();
        }
    }

    /// Every start so far: AVD and options.
    pub fn launches(&self) -> Vec<(String, LaunchOptions)> {
        self.lock().launches.clone()
    }

    /// Every start so far: what the daemon asked to launch.
    pub fn specs(&self) -> Vec<LaunchSpec> {
        self.lock().specs.clone()
    }

    pub fn running(&self) -> Vec<u32> {
        self.lock().running.keys().copied().collect()
    }

    /// From now on `save_snapshot` leaves an empty `ram.bin`.
    pub fn fail_saves(&self) {
        self.lock().empty_saves = true;
    }

    /// From now on `stop` reports it killed the emulator while it was saving
    /// `default_boot` into `avd_dir`.
    pub fn cut_short_stops(&self, avd_dir: &Path) {
        self.lock().cut_short_stop = Some(avd_dir.to_path_buf());
    }

    /// Every `save_snapshot` so far: (AVD, snapshot name).
    pub fn saves(&self) -> Vec<(String, String)> {
        self.lock().saves.clone()
    }

    /// `(avd, snapshot)` of every restore, in order.
    pub fn loads(&self) -> Vec<(String, String)> {
        self.lock().loads.clone()
    }

    /// AVDs stopped with `stop_without_save`.
    pub fn unsaved_stops(&self) -> Vec<String> {
        self.lock().unsaved_stops.clone()
    }

    /// AVDs waited on to power off, in order.
    pub fn power_offs(&self) -> Vec<String> {
        self.lock().power_offs.clone()
    }

    /// From now on the guest never powers off when asked to shut down.
    pub fn stick_power_off(&self) {
        self.lock().stuck_power_off = true;
    }

    /// Pretends a player is attached to AVD `avd` (idle detection).
    pub fn set_clients(&self, avd: &str, attached: bool) {
        self.lock().clients.insert(avd.to_string(), attached);
    }

    /// From now on started instances report gRPC on `port`: a test server
    /// of its own, or a closed port to exercise "emulator unreachable".
    pub fn set_grpc_port(&self, port: u16) {
        self.lock().grpc_port = Some(port);
    }

    /// From now on started instances report adb on `port`: a listener of a
    /// test (stream pipes), or a closed port.
    pub fn set_adb_port(&self, port: u16) {
        self.lock().adb_port = Some(port);
    }

    /// What [`Backend::footprint_mb`] reports for AVD `avd` while it runs.
    pub fn set_footprint(&self, avd: &str, mb: u64) {
        self.lock().footprints.insert(avd.to_string(), mb);
    }

    /// The device's own size, in its natural orientation (default
    /// [`FAKE_SCREEN`]). Streams already open follow it from their next frame.
    pub fn set_screen(&self, width: u32, height: u32) {
        self.lock().screen = Some((width.max(1), height.max(1)));
    }

    /// Turns the device `quarter` quarter turns (taken modulo 4), as the
    /// emulator's frame rotation: odd quarters swap the frames' sides.
    /// Streams already open follow it from their next frame.
    pub fn set_quarter(&self, quarter: u8) {
        self.lock().quarter = quarter % 4;
    }

    /// From now on a screen stream whose instance stops yields an error
    /// before it ends, as a real emulator's gRPC stream usually does when its
    /// process exits.
    pub fn fail_frames_on_stop(&self) {
        self.lock().frames_fail_on_stop = true;
    }

    /// Every input sent to a [`Backend::screen_input`] sink so far, in order.
    /// A sink delivers on its own task: poll until the events arrive.
    pub fn input_events(&self) -> Vec<DeviceInput> {
        self.lock().inputs.clone()
    }

    /// The counter of a fake frame: 0 for the first frame of a stream, +1 for
    /// each next one. It sits in the red bytes of the first four pixels,
    /// big-endian (each byte is also the pixel's green and blue, a grey).
    pub fn frame_counter(frame: &RawFrame) -> u32 {
        let byte = |i: usize| frame.rgba.get(i * 4).copied().unwrap_or(0);
        u32::from_be_bytes([byte(0), byte(1), byte(2), byte(3)])
    }
}

/// The frame size for a device shown at `shown` when `want` is asked, as the
/// emulator does it: the aspect ratio kept, never above `shown`, and 0 on
/// either side for `shown` itself.
fn fit(shown: (u32, u32), want: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (u64::from(shown.0.max(1)), u64::from(shown.1.max(1)));
    if want.0 == 0 || want.1 == 0 {
        return shown;
    }
    let (ww, wh) = (u64::from(want.0).min(sw), u64::from(want.1).min(sh));
    let (w, h) = if ww * sh <= wh * sw {
        (ww, sh * ww / sw)
    } else {
        (sw * wh / sh, wh)
    };
    // Both are at most `shown`'s sides, so they fit in a u32.
    (w.max(1) as u32, h.max(1) as u32)
}

/// A test pattern of `width` × `height`: red grows to the right, green
/// downwards, blue with the quarter turn; `counter` in the first pixels
/// (see [`FakeBackend::frame_counter`]).
fn test_pattern(width: u32, height: u32, quarter: u8, counter: u32) -> RawFrame {
    let (w, h) = (width as usize, height as usize);
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            rgba.extend_from_slice(&[
                (x * 255 / w.max(1)) as u8,
                (y * 255 / h.max(1)) as u8,
                quarter.wrapping_mul(64),
                255,
            ]);
        }
    }
    let (pixels, _) = rgba.as_chunks_mut::<4>();
    for (pixel, byte) in pixels.iter_mut().zip(counter.to_be_bytes()) {
        pixel[..3].fill(byte);
    }
    RawFrame {
        rgba,
        width,
        height,
        quarter,
    }
}

#[async_trait]
impl Backend for FakeBackend {
    async fn start(
        &self,
        spec: &LaunchSpec,
        opts: &LaunchOptions,
        progress: BootProgress<'_>,
        cancel: &Cancel,
    ) -> JidrResult<InstanceInfo> {
        {
            let mut s = self.lock();
            if s.running.values().any(|a| a == &spec.avd) {
                return Err(JidrError::busy(format!("{} is already running", spec.avd)));
            }
            s.launches.push((spec.avd.clone(), opts.clone()));
            s.specs.push(spec.clone());
            if let Some(err) = s.fail_next.take() {
                return Err(err);
            }
        }
        progress(BootStage::Spawned);
        let gate = self.gate.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(gate) = gate {
            loop {
                cancel.check()?;
                if let Ok(Ok(permit)) =
                    tokio::time::timeout(Duration::from_millis(50), gate.acquire()).await
                {
                    permit.forget();
                    break;
                }
            }
        }
        cancel.check()?;
        for stage in [
            BootStage::GrpcReady,
            BootStage::AdbOnline,
            BootStage::Booted,
        ] {
            progress(stage);
        }
        let mut s = self.lock();
        s.next += 1;
        let pid = 4_000_000 + u32::from(s.next);
        let console = 5554 + 2 * s.next;
        s.running.insert(pid, spec.avd.clone());
        s.crashes.insert(pid, Arc::new(Notify::new()));
        let info = InstanceInfo {
            avd: spec.avd.clone(),
            pid,
            console_port: console,
            adb_port: s.adb_port.unwrap_or(console + 1),
            grpc_port: s.grpc_port.unwrap_or(20_000 + s.next),
            adb_serial: format!("emulator-{console}"),
            grpc_token: format!("fake-token-{pid}"),
            started_at: Utc::now(),
            log_path: None,
        };
        s.instances.push(info.clone());
        Ok(info)
    }

    async fn stop(&self, instance: &InstanceInfo) -> JidrResult<StopOutcome> {
        let mut s = self.lock();
        if let Some(err) = s.fail_next_stop.take() {
            return Err(err);
        }
        s.running.remove(&instance.pid);
        let Some(avd_dir) = &s.cut_short_stop else {
            return Ok(StopOutcome::Clean);
        };
        // What a kill mid-save leaves behind.
        let dir = avd_dir.join("snapshots").join("default_boot");
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(dir.join("ram.bin"), vec![1; 4096]))
            .and_then(|()| std::fs::write(dir.join("snapshot.pb"), [0; 11]))
            .and_then(|()| std::fs::write(dir.join("textures.bin"), []))
            .map_err(|e| JidrError::unexpected(format!("fake cut-short stop: {e}")))?;
        Ok(StopOutcome::CutShort)
    }

    async fn is_alive(&self, instance: &InstanceInfo) -> bool {
        self.lock().running.contains_key(&instance.pid)
    }

    async fn adopt(&self, _avd_home: &Path) -> Vec<InstanceInfo> {
        let mut s = self.lock();
        if std::mem::take(&mut s.miss_next_adopt) {
            return Vec::new();
        }
        s.instances
            .iter()
            .filter(|i| s.running.contains_key(&i.pid))
            .cloned()
            .collect()
    }

    async fn save_snapshot(
        &self,
        instance: &InstanceInfo,
        name: &str,
        avd_dir: &Path,
    ) -> JidrResult<()> {
        let empty = {
            let mut s = self.lock();
            if !s.running.contains_key(&instance.pid) {
                return Err(JidrError::not_found("not running"));
            }
            s.saves.push((instance.avd.clone(), name.to_string()));
            s.empty_saves
        };
        let dir = avd_dir.join("snapshots").join(name);
        let ram: &[u8] = if empty { b"" } else { b"fake ram" };
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(dir.join("snapshot.pb"), b"pb"))
            .and_then(|()| std::fs::write(dir.join("ram.bin"), ram))
            .map_err(|e| JidrError::unexpected(format!("fake snapshot: {e}")))
    }

    async fn load_snapshot(&self, instance: &InstanceInfo, name: &str) -> JidrResult<()> {
        let mut s = self.lock();
        if !s.running.contains_key(&instance.pid) {
            return Err(JidrError::not_found("not running"));
        }
        s.loads.push((instance.avd.clone(), name.to_string()));
        Ok(())
    }

    async fn stop_without_save(&self, instance: &InstanceInfo) -> JidrResult<()> {
        let mut s = self.lock();
        s.running.remove(&instance.pid);
        s.unsaved_stops.push(instance.avd.clone());
        Ok(())
    }

    async fn wait_powered_off(&self, instance: &InstanceInfo, _within: Duration) -> bool {
        let mut s = self.lock();
        s.power_offs.push(instance.avd.clone());
        !s.stuck_power_off
    }

    async fn has_clients(&self, instance: &InstanceInfo) -> bool {
        self.lock()
            .clients
            .get(&instance.avd)
            .copied()
            .unwrap_or(false)
    }

    async fn footprint_mb(&self, instance: &InstanceInfo) -> Option<u64> {
        let s = self.lock();
        s.running
            .contains_key(&instance.pid)
            .then(|| s.footprints.get(&instance.avd).copied())
            .flatten()
    }

    /// A [`test_pattern`] at the asked size (fitted like the emulator does),
    /// at most [`FAKE_FPS`] frames a second, following [`set_screen`] and
    /// [`set_quarter`] from frame to frame. It ends when the instance stops.
    ///
    /// [`set_screen`]: FakeBackend::set_screen
    /// [`set_quarter`]: FakeBackend::set_quarter
    async fn screen_frames(
        &self,
        instance: &InstanceInfo,
        width: u32,
        height: u32,
    ) -> JidrResult<FrameStream> {
        if !self.lock().running.contains_key(&instance.pid) {
            return Err(JidrError::not_found(format!(
                "{} is not running",
                instance.avd
            )));
        }
        let mut ticks = tokio::time::interval(Duration::from_secs(1) / FAKE_FPS);
        // After a stall, frames resume at the cap instead of in a burst.
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let (state, pid) = (self.state.clone(), instance.pid);
        let mut counter = 0u32;
        let mut failed = false;
        let frames = IntervalStream::new(ticks).map_while(move |_| {
            let (device, quarter) = {
                let s = lock(&state);
                if !s.running.contains_key(&pid) {
                    if s.frames_fail_on_stop && !failed {
                        failed = true;
                        return Some(Err(JidrError::sdk("streamScreenshot: transport error")));
                    }
                    return None;
                }
                (s.screen.unwrap_or(FAKE_SCREEN), s.quarter)
            };
            let shown = if quarter % 2 == 1 {
                (device.1, device.0)
            } else {
                device
            };
            let (w, h) = fit(shown, (width, height));
            let frame = test_pattern(w, h, quarter, counter);
            counter = counter.wrapping_add(1);
            Some(Ok(frame))
        });
        Ok(Box::pin(frames))
    }

    /// Records each input in order; see [`FakeBackend::input_events`].
    async fn screen_input(&self, instance: &InstanceInfo) -> JidrResult<InputSink> {
        if !self.lock().running.contains_key(&instance.pid) {
            return Err(JidrError::not_found(format!(
                "{} is not running",
                instance.avd
            )));
        }
        let (tx, mut rx) = mpsc::channel(INPUT_QUEUE);
        let state = self.state.clone();
        tokio::spawn(async move {
            while let Some(input) = rx.recv().await {
                lock(&state).inputs.push(input);
            }
        });
        Ok(tx)
    }

    async fn wait_for_crash(&self, instance: &InstanceInfo, _log_dir: &Path) -> CrashReport {
        let notify = self.lock().crashes.get(&instance.pid).cloned();
        match notify {
            Some(n) => n.notified().await,
            None => std::future::pending::<()>().await,
        }
        CrashReport {
            avd: instance.avd.clone(),
            pid: instance.pid,
            kind: if self.lock().hung.contains(&instance.pid) {
                CrashKind::Unresponsive
            } else {
                CrashKind::Exited
            },
            reason: "fake crash".into(),
            exit_code: Some(139),
            at: Utc::now(),
            log: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    async fn started(fake: &FakeBackend) -> InstanceInfo {
        let dir = PathBuf::from("/nonexistent");
        let spec = LaunchSpec {
            avd: "screen-test".into(),
            avd_home: dir.clone(),
            sdk_root: dir.clone(),
            sysdir: dir.clone(),
            emulator: dir.clone(),
            adb: dir.clone(),
            log_dir: dir,
        };
        fake.start(&spec, &LaunchOptions::default(), &|_| {}, &Cancel::new())
            .await
            .unwrap()
    }

    async fn next(frames: &mut FrameStream) -> RawFrame {
        tokio::time::timeout(Duration::from_secs(5), frames.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn fake_screen_frames_have_the_asked_size_and_counters() {
        let fake = FakeBackend::new();
        let dev = started(&fake).await;
        fake.set_screen(1080, 2400);
        // The asked box keeps the device's aspect ratio.
        let mut frames = fake.screen_frames(&dev, 540, 2000).await.unwrap();
        for want in 0..3 {
            let f = next(&mut frames).await;
            assert_eq!((f.width, f.height, f.quarter), (540, 1200, 0));
            assert_eq!(f.rgba.len(), 540 * 1200 * 4);
            assert_eq!(FakeBackend::frame_counter(&f), want);
        }
        // 0 is the device's own size, and a larger box never goes above it.
        let mut full = fake.screen_frames(&dev, 0, 0).await.unwrap();
        assert_eq!(next(&mut full).await.width, 1080);
        let mut big = fake.screen_frames(&dev, 4000, 4000).await.unwrap();
        let f = next(&mut big).await;
        assert_eq!((f.width, f.height), (1080, 2400));
    }

    #[tokio::test]
    async fn fake_screen_frames_follow_the_quarter_and_stop_with_the_device() {
        let fake = FakeBackend::new();
        let dev = started(&fake).await;
        fake.set_screen(100, 200);
        let mut frames = fake.screen_frames(&dev, 0, 0).await.unwrap();
        let f = next(&mut frames).await;
        assert_eq!((f.width, f.height, f.quarter), (100, 200, 0));
        fake.set_quarter(1);
        let f = next(&mut frames).await;
        assert_eq!((f.width, f.height, f.quarter), (200, 100, 1));
        fake.stop(&dev).await.unwrap();
        let end = tokio::time::timeout(Duration::from_secs(5), frames.next()).await;
        assert!(matches!(end, Ok(None)), "{end:?}");
        assert_eq!(
            fake.screen_frames(&dev, 0, 0).await.err().map(|e| e.code),
            Some(jidr_core::ErrorCode::NotFound)
        );
    }

    #[tokio::test]
    async fn fake_screen_frames_are_capped_at_30_fps() {
        let fake = FakeBackend::new();
        let dev = started(&fake).await;
        let mut frames = fake.screen_frames(&dev, 36, 80).await.unwrap();
        let start = tokio::time::Instant::now();
        for _ in 0..7 {
            next(&mut frames).await;
        }
        // The first frame comes at once, then one every 1/30 s.
        assert!(
            start.elapsed() >= Duration::from_millis(195),
            "{:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn fake_screen_input_is_recorded_in_order() {
        use jidr_core::stream::KeyAction;
        let fake = FakeBackend::new();
        let dev = started(&fake).await;
        let sink = fake.screen_input(&dev).await.unwrap();
        let sent = vec![
            DeviceInput::Touch {
                pointer: 0,
                x: 1,
                y: 2,
                down: true,
            },
            DeviceInput::Touch {
                pointer: 0,
                x: 3,
                y: 4,
                down: false,
            },
            DeviceInput::Key {
                key: "Enter".into(),
                action: KeyAction::Press,
            },
            DeviceInput::Text("hi ✓".into()),
            DeviceInput::Wheel { dx: 0, dy: -120 },
        ];
        for e in &sent {
            sink.send(e.clone()).await.unwrap();
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while fake.input_events().len() < sent.len() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(fake.input_events(), sent);
    }

    #[test]
    fn fake_screen_fit_keeps_the_aspect_ratio() {
        assert_eq!(fit((1080, 2400), (540, 2000)), (540, 1200));
        assert_eq!(fit((1080, 2400), (2000, 600)), (270, 600));
        assert_eq!(fit((2400, 1080), (540, 1200)), (540, 243));
        assert_eq!(fit((1080, 2400), (0, 600)), (1080, 2400));
        assert_eq!(fit((10, 2000), (1, 1)), (1, 1));
    }

    #[test]
    fn fake_screen_counter_survives_a_round_trip() {
        let f = test_pattern(8, 2, 3, 0x0102_0304);
        assert_eq!(FakeBackend::frame_counter(&f), 0x0102_0304);
        assert_eq!(&f.rgba[..4], &[1, 1, 1, 255]);
        assert_eq!(f.rgba.len(), 8 * 2 * 4);
    }
}
