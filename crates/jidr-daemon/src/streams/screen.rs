//! Screen streams (#140, D53): `stream.open` with `kind: "screen"`.
//!
//! The daemon keeps only the newest raw frame of the device's screen and
//! encodes it as JPEG when it is about to send it: a data frame is a
//! [`ScreenFrameHeader`] then the image. It sends while the client has fewer
//! than [`SCREEN_ACK_WINDOW`] frames unacknowledged (an `ack {seq}` input
//! acknowledges `seq` and every frame before it), and at most `fps` frames a
//! second, so a slow link lowers the frame rate instead of building a
//! backlog. A resize frame restarts the capture at the new size.
//!
//! Input events go to the device as [`DeviceInput`]s ([`device_input`]): a
//! touch's fractions of the frame as shown become panel pixels through the
//! rotation of the newest frame sent ([`map_touch`]), keys and text pass as
//! they are, and the wheel turns from the client's pixels into the
//! emulator's units. A full input queue drops touch `move`s only, so the
//! client's acks keep being read; the fingers a stream leaves pressed are
//! lifted when it ends ([`Pressed`]).
//!
//! [`Source`] says where frames come from and where input goes: an
//! emulator's [`Backend::screen_frames`] and [`Backend::screen_input`], or a
//! USB phone's `screencap` loop and an iOS simulator's `simctl` screenshot
//! loop (`polled`), with the gesture rule's `physical.*` or `simulator.*`
//! commands (`physical`, `simulator`, `gesture`). Each frame carries the
//! device's size as that frame shows it ([`Captured`]), which a phone's
//! changes when it rotates; touches map to the size of the newest frame sent
//! ([`Shown`]).

use std::borrow::Cow;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use jidr_backend::{Backend, DeviceInput, InputSink, InstanceInfo, RawFrame, map_touch};
use jidr_core::Device;
use jidr_core::provider::DaemonContext;
use jidr_core::stream::{
    CODEC_JPEG, FLAG_KEYFRAME, Frame, FrameType, InputEvent, MAX_PAYLOAD, SCREEN_ACK_WINDOW,
    SCREEN_HEADER_LEN, SCREEN_SIDE_MIN, ScreenFrameHeader, ScreenResize, StreamOpenParams,
    TARGET_EMULATOR, TARGET_PHYSICAL, TARGET_SIMULATOR, TouchAction, read_frame, write_frame,
};
use jidr_core::{JidrError, JidrResult};
use jpeg_encoder::{ColorType, Encoder};
use tokio::io::AsyncRead;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_stream::{Stream, StreamExt};
use uuid::Uuid;

use self::physical::{PHONE_FPS_MAX, Phone};
use self::simulator::{SIM_FPS_MAX, Simulator};
use super::{End, finish, race};
use crate::Daemon;
use crate::state::State;
use crate::transport::Writer;

mod gesture;
mod physical;
mod polled;
mod simulator;

/// The most frames a second an emulator's screen stream sends (GAPS RA-5).
pub(crate) const SCREEN_FPS_MAX: u32 = 30;
/// The JPEG quality of a frame (GAPS RA-5).
pub(crate) const SCREEN_JPEG_QUALITY: u8 = 70;
/// The lowest quality a frame over the payload limit is encoded at before it
/// is skipped.
const SCREEN_JPEG_QUALITY_MIN: u8 = 40;
/// How much lower each new try of a frame over the limit is.
const SCREEN_JPEG_QUALITY_STEP: u8 = 10;
/// Emulator wheel units per pixel of a client's `wheel` event: a notch is
/// about 40 pixels of scroll and 120 units (GAPS RA-18).
const WHEEL_UNITS_PER_PIXEL: f32 = 3.0;
/// How long a frame-stream error waits for the emulator to be seen stopped
/// before it counts as a capture failure.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// How long the lifts at a stream's end wait for room in the input queue.
const LIFT_WAIT: Duration = Duration::from_secs(1);

/// A raw frame and the device's size in pixels as it shows it: what a touch
/// on it maps to.
struct Captured {
    frame: RawFrame,
    /// An emulator's panel in its natural orientation (the frame's quarter
    /// turns it); a phone's or a simulator's screen as captured.
    device: (u32, u32),
}

/// A source's frames, newest last; an item is an error when the capture
/// failed, and the end means the device stopped.
type Frames = Pin<Box<dyn Stream<Item = JidrResult<Captured>> + Send>>;

/// The newest frame sent: what the client's touches are fractions of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shown {
    quarter: u8,
    device: (u32, u32),
}

/// Where a screen stream's frames come from.
enum Source {
    /// A running Jidr emulator, through its backend.
    Emulator {
        backend: Arc<dyn Backend>,
        instance: InstanceInfo,
        /// Its panel's size, in its natural orientation.
        device: (u32, u32),
        /// The daemon's state and the Jidr device's id: whether it stopped.
        state: Arc<State>,
        id: Uuid,
    },
    /// A USB phone, through adb and `physical.*`.
    Physical(Phone),
    /// An iOS simulator, through `simctl` and `simulator.*`.
    Simulator(Simulator),
}

impl Source {
    /// Frames fitted into `width` × `height` (0 × 0: the device's size).
    async fn frames(&self, (width, height): (u32, u32)) -> JidrResult<Frames> {
        match self {
            Self::Emulator {
                backend,
                instance,
                device,
                ..
            } => {
                let device = *device;
                let frames = backend.screen_frames(instance, width, height).await?;
                Ok(Box::pin(frames.map(move |frame| {
                    frame.map(|frame| Captured { frame, device })
                })))
            }
            Self::Physical(phone) => Ok(phone.frames((width, height))),
            Self::Simulator(sim) => Ok(sim.frames((width, height))),
        }
    }

    /// Where the stream's input goes: events in device pixels. `shown` is the
    /// newest frame sent.
    async fn input(&self, shown: watch::Receiver<Option<Shown>>) -> JidrResult<InputSink> {
        match self {
            Self::Emulator {
                backend, instance, ..
            } => backend.screen_input(instance).await,
            Self::Physical(phone) => Ok(phone.input(shown)),
            Self::Simulator(sim) => Ok(sim.input(shown)),
        }
    }

    /// After an error from the frames: whether the device stopped rather
    /// than its capture failing. An emulator's gRPC stream usually ends with
    /// an error status when the emulator exits, not cleanly, so this is an
    /// emulator the daemon no longer runs (`device.stop` and hibernation
    /// forget the instance first) or whose process exited, within
    /// [`STOP_WAIT`]. Phones and simulators retry their captures and never
    /// end their frames with an error.
    async fn stopped(&self) -> bool {
        let Self::Emulator {
            backend,
            instance,
            state,
            id,
            ..
        } = self
        else {
            return false;
        };
        let deadline = Instant::now() + STOP_WAIT;
        loop {
            let forgotten = state
                .instance(*id)
                .is_none_or(|running| running.pid != instance.pid);
            if forgotten || !backend.is_alive(instance).await {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// A screen stream that passed `stream.open`'s checks, its capture started.
pub(crate) struct Screen {
    source: Source,
    frames: Frames,
    input: InputSink,
    /// The newest frame sent, `None` before the first.
    shown: watch::Sender<Option<Shown>>,
    /// The box the frames are fitted into.
    size: (u32, u32),
    fps: u32,
    /// The client only watches: input that would reach the device closes the
    /// stream.
    watch_only: bool,
    /// When the stream opened: frames' `captured_ms` count from it.
    opened: Instant,
}

impl std::fmt::Debug for Screen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Screen")
            .field("size", &self.size)
            .field("fps", &self.fps)
            .finish_non_exhaustive()
    }
}

/// What `stream.open`'s result says about a screen stream.
pub(crate) struct ScreenInfo {
    pub(crate) codec: &'static str,
    /// An emulator's own size in its natural orientation; a phone's or a
    /// simulator's screen as its first capture shows it.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// The Jidr device, kept from auto-hibernating while the stream is open
    /// (`None` for a `watch_only` stream, which isn't activity, and for a
    /// phone or a simulator, which don't hibernate).
    pub(crate) device: Option<Uuid>,
}

impl Daemon {
    /// Checks a screen stream's params and starts its capture.
    pub(super) async fn screen_prepare(
        &self,
        p: &StreamOpenParams,
    ) -> JidrResult<(Screen, ScreenInfo)> {
        if p.command.is_some() || p.tty.is_some() || p.rows.is_some() || p.cols.is_some() {
            return Err(JidrError::usage(
                "command, tty, rows and cols are for pipes, not screen streams",
            ));
        }
        let codec = pick_codec(p.codecs.as_deref())?;
        let watch_only = p.watch_only.unwrap_or(false);
        let fps = match p.fps {
            Some(0) => return Err(JidrError::usage("fps must be at least 1")),
            fps => fps,
        };
        let capped = |cap: u32| fps.map_or(cap, |f| f.min(cap));
        for (name, side) in [("max_width", p.max_width), ("max_height", p.max_height)] {
            if side.is_some_and(|s| s < SCREEN_SIDE_MIN) {
                return Err(JidrError::usage(format!(
                    "{name} must be at least {SCREEN_SIDE_MIN}"
                )));
            }
        }
        let (source, (width, height), device, fps) = match p.target.as_str() {
            TARGET_EMULATOR => {
                let device = self.state.device(&p.device).await?;
                let instance = self
                    .state
                    .instance(device.id)
                    .ok_or_else(|| JidrError::not_found("device is not running; start it first"))?;
                if !watch_only {
                    self.state.touch(device.id);
                }
                let size = device_size(&self.state, &device).ok_or_else(|| {
                    JidrError::unexpected(format!("couldn't tell {}'s screen size", device.name))
                })?;
                let source = Source::Emulator {
                    backend: self.state.backend.clone(),
                    instance,
                    device: size,
                    state: self.state.clone(),
                    id: device.id,
                };
                let active = (!watch_only).then_some(device.id);
                (source, size, active, capped(SCREEN_FPS_MAX))
            }
            TARGET_PHYSICAL => {
                let commands = self
                    .registry
                    .get("physical.tap")
                    .map(|(provider, _)| provider.clone())
                    .ok_or_else(|| JidrError::unexpected("no provider has physical.tap"))?;
                let fps = capped(PHONE_FPS_MAX);
                let (phone, size) =
                    Phone::open(self.state.clone(), commands, &p.device, fps).await?;
                (Source::Physical(phone), size, None, fps)
            }
            TARGET_SIMULATOR => {
                let commands = self
                    .registry
                    .get("simulator.tap")
                    .map(|(provider, _)| provider.clone())
                    .ok_or_else(|| JidrError::unexpected("no provider has simulator.tap"))?;
                let fps = capped(SIM_FPS_MAX);
                let (sim, size) =
                    Simulator::open(self.state.clone(), commands, &p.device, fps).await?;
                (Source::Simulator(sim), size, None, fps)
            }
            other => {
                return Err(JidrError::usage(format!(
                    "unknown screen target \"{other}\"; use \"{TARGET_EMULATOR}\", \"{TARGET_PHYSICAL}\" or \"{TARGET_SIMULATOR}\""
                )));
            }
        };
        let size = frame_box(p.max_width, p.max_height, (width, height));
        let frames = source.frames(size).await?;
        let (shown, seen) = watch::channel(None);
        let input = source.input(seen).await?;
        Ok((
            Screen {
                source,
                frames,
                input,
                shown,
                size,
                fps,
                watch_only,
                opened: Instant::now(),
            },
            ScreenInfo {
                codec,
                width,
                height,
                device,
            },
        ))
    }
}

/// The first of the client's codecs the daemon produces; `None` is `["jpeg"]`.
fn pick_codec(codecs: Option<&[String]>) -> JidrResult<&'static str> {
    match codecs {
        None => Ok(CODEC_JPEG),
        Some(codecs) if codecs.iter().any(|c| c == CODEC_JPEG) => Ok(CODEC_JPEG),
        Some(_) => Err(JidrError::usage(format!(
            "none of codecs is one this daemon produces; it produces \"{CODEC_JPEG}\""
        ))),
    }
}

/// The device's own size, in its natural orientation: `hw.lcd.width` ×
/// `hw.lcd.height` in its `config.ini` (which `device.edit` changes), else
/// its hardware profile's (GAPS RA-15).
fn device_size(state: &State, device: &Device) -> Option<(u32, u32)> {
    let lcd = state.avds().config(&device.avd).ok().and_then(|c| {
        let side = |key| {
            c.get(key)
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|v| *v > 0)
        };
        Some((side("hw.lcd.width")?, side("hw.lcd.height")?))
    });
    lcd.or_else(|| {
        jidr_sdk::profiles::find(&device.profile)
            .ok()
            .map(|p| (p.width, p.height))
    })
}

/// The box frames are fitted into: the client's `max_width` × `max_height`,
/// a side it leaves out as long as the device's longer side (so only the
/// other one counts), and 0 × 0 (the device's size) when it gives neither.
fn frame_box(max_width: Option<u32>, max_height: Option<u32>, device: (u32, u32)) -> (u32, u32) {
    let long = device.0.max(device.1);
    match (max_width, max_height) {
        (None, None) => (0, 0),
        (w, h) => (w.unwrap_or(long), h.unwrap_or(long)),
    }
}

/// Runs a screen stream until either side ends it or the daemon stops.
pub(super) async fn serve<R: AsyncRead + Unpin>(
    screen: Screen,
    reader: &mut R,
    writer: &mut Writer,
    closing: &mut watch::Receiver<bool>,
) {
    let Screen {
        source,
        mut frames,
        input,
        shown,
        size,
        fps,
        watch_only,
        opened,
    } = screen;
    // The newest frame the client has acknowledged (frames start at 1).
    let (acks, mut acked) = watch::channel(0u32);
    let (resize, mut resized) = watch::channel(size);
    let mut pressed = Pressed::default();
    // Client to daemon: acks, resizes and input events.
    let up = async {
        loop {
            match read_frame(reader).await {
                Ok(Some(frame)) => match frame.ty {
                    FrameType::Input => match input_event(&frame) {
                        Ok(InputEvent::Ack { seq }) => {
                            acks.send_if_modified(|a| {
                                let newer = seq > *a;
                                if newer {
                                    *a = seq;
                                }
                                newer
                            });
                        }
                        Ok(event) if watch_only && is_input(&event) => {
                            return End::Invalid("this stream is watch-only".into());
                        }
                        Ok(event) => {
                            // A full queue (the device stalled) drops a
                            // touch `move`, never another event, so acks
                            // keep being read.
                            let droppable = matches!(
                                event,
                                InputEvent::Touch {
                                    action: TouchAction::Move,
                                    ..
                                }
                            );
                            let (quarter, device) = match *shown.borrow() {
                                Some(s) => (Some(s.quarter), s.device),
                                None => (None, (0, 0)),
                            };
                            let Some(event) = device_input(event, quarter, device) else {
                                continue;
                            };
                            let touch =
                                matches!(event, DeviceInput::Touch { .. }).then(|| event.clone());
                            match input.try_send(event) {
                                Ok(()) => {}
                                Err(TrySendError::Full(_)) if droppable => {
                                    tracing::debug!(
                                        "dropped a touch move: the device's input queue is full"
                                    );
                                    continue;
                                }
                                Err(TrySendError::Full(event)) => {
                                    if input.send(event).await.is_err() {
                                        return End::Failed(
                                            "the device stopped taking input".into(),
                                        );
                                    }
                                }
                                Err(TrySendError::Closed(_)) => {
                                    return End::Failed("the device stopped taking input".into());
                                }
                            }
                            if let Some(touch) = &touch {
                                pressed.record(touch);
                            }
                        }
                        Err(e) => return End::Invalid(e),
                    },
                    FrameType::Resize => match frame.parse_json::<ScreenResize>() {
                        Ok(r) if r.width >= SCREEN_SIDE_MIN && r.height >= SCREEN_SIDE_MIN => {
                            resize.send_if_modified(|s| {
                                let changed = *s != (r.width, r.height);
                                *s = (r.width, r.height);
                                changed
                            });
                        }
                        _ => {
                            return End::Invalid(format!(
                                "a resize frame needs a width and a height of at least {SCREEN_SIDE_MIN}"
                            ));
                        }
                    },
                    FrameType::Close => return End::Client,
                    // A screen has no use for data from the client.
                    FrameType::Data => {}
                },
                Ok(None) => return End::Client,
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    return End::Invalid(e.to_string());
                }
                Err(_) => return End::Client,
            }
        }
    };
    // Daemon to client: the newest frame, when the window and the fps cap
    // allow it. A frame in progress is finished before the stream stops (see
    // `race`).
    let (stop, mut stopped) = watch::channel(false);
    let down = async {
        let period = Duration::from_secs(1) / fps;
        let mut newest: Option<(Captured, Instant)> = None;
        // The seq of the last frame sent.
        let mut sent = 0u32;
        let mut next_at = Instant::now();
        loop {
            let ready = newest.is_some();
            tokio::select! {
                biased;
                // Not the `Ref` itself: the handlers below await, and it isn't `Send`.
                () = async { let _ = stopped.wait_for(|s| *s).await; } => return End::Client,
                Ok(()) = resized.changed() => {
                    let size = *resized.borrow_and_update();
                    newest = None;
                    frames = match source.frames(size).await {
                        Ok(f) => f,
                        Err(e) => return End::Failed(e.message),
                    };
                }
                item = frames.next() => match item {
                    Some(Ok(frame)) => newest = Some((frame, Instant::now())),
                    // An emulator that stops usually ends its frames with
                    // an error: that is still the device stopping.
                    Some(Err(e)) => {
                        return if source.stopped().await {
                            End::Target(None)
                        } else {
                            End::Failed(e.message)
                        };
                    }
                    // The device stopped.
                    None => return End::Target(None),
                },
                () = may_send(&mut acked, sent, next_at), if ready => {
                    let Some((Captured { frame, device }, at)) = newest.take() else {
                        continue;
                    };
                    let started = Instant::now();
                    let quarter = frame.quarter;
                    let limit = MAX_PAYLOAD - SCREEN_HEADER_LEN;
                    let jpeg = match tokio::task::spawn_blocking(move || encode(&frame, limit)).await {
                        Ok(Ok(Some(jpeg))) => jpeg,
                        Ok(Ok(None)) => {
                            tracing::debug!("skipped a screen frame: too small, or over 1 MiB as JPEG");
                            continue;
                        }
                        Ok(Err(e)) => return End::Failed(e.message),
                        Err(e) => return End::Failed(format!("encoding a frame: {e}")),
                    };
                    sent = sent.wrapping_add(1);
                    let header = ScreenFrameHeader {
                        version: 1,
                        flags: FLAG_KEYFRAME,
                        quarter,
                        width: jpeg.width,
                        height: jpeg.height,
                        seq: sent,
                        // Wraps after 49 days.
                        captured_ms: at.saturating_duration_since(opened).as_millis() as u32,
                    };
                    let mut payload = Vec::with_capacity(SCREEN_HEADER_LEN + jpeg.bytes.len());
                    payload.extend_from_slice(&header.encode());
                    payload.extend_from_slice(&jpeg.bytes);
                    // Before the write: a touch read while it is under way
                    // is on this frame or a later one.
                    shown.send_replace(Some(Shown { quarter, device }));
                    if write_frame(writer, FrameType::Data, &payload).await.is_err() {
                        return End::ClientGone;
                    }
                    next_at = started + period;
                }
            }
        }
    };
    let end = race(up, down, stop, closing).await;
    // Only an emulator has live fingers: a phone's or a simulator's would
    // become a gesture.
    if matches!(source, Source::Emulator { .. }) {
        lift(&input, &pressed).await;
    }
    if let Some(end) = end {
        finish(end, writer).await;
    }
}

/// The fingers a stream has pressed on an emulator, by pointer (0 to 9):
/// where each one was last sent.
#[derive(Debug, Default)]
struct Pressed([Option<(i32, i32)>; 10]);

impl Pressed {
    /// Notes a touch sent to the device.
    fn record(&mut self, input: &DeviceInput) {
        if let DeviceInput::Touch {
            pointer,
            x,
            y,
            down,
        } = *input
            && let Some(slot) = self.0.get_mut(usize::from(pointer))
        {
            *slot = down.then_some((x, y));
        }
    }

    /// A lift for each finger still pressed, where it is.
    fn lifts(&self) -> Vec<DeviceInput> {
        self.0
            .iter()
            .zip(0u8..)
            .filter_map(|(at, pointer)| {
                at.map(|(x, y)| DeviceInput::Touch {
                    pointer,
                    x,
                    y,
                    down: false,
                })
            })
            .collect()
    }
}

/// Lifts the fingers a stream that ended left pressed (a client gone
/// mid-gesture), so they don't stay down until the emulator lets them go
/// after 120 s. Each lift waits at most [`LIFT_WAIT`] for the input queue.
async fn lift(input: &InputSink, pressed: &Pressed) {
    for event in pressed.lifts() {
        if !matches!(
            tokio::time::timeout(LIFT_WAIT, input.send(event)).await,
            Ok(Ok(()))
        ) {
            tracing::debug!("couldn't lift a finger a screen stream left pressed");
            return;
        }
    }
}

/// An input frame's event, checked; the error says why the frame is refused.
fn input_event(frame: &Frame) -> Result<InputEvent, String> {
    let event: InputEvent = frame
        .parse_json()
        .map_err(|e| format!("bad input event: {e}"))?;
    event.check().map_err(|e| e.message)?;
    Ok(event)
}

/// Whether an event is meant for the device, which a `watch_only` stream
/// refuses. The others only steer the stream, or are unknown and ignored.
fn is_input(event: &InputEvent) -> bool {
    match event {
        InputEvent::Touch { .. }
        | InputEvent::Key { .. }
        | InputEvent::Text { .. }
        | InputEvent::Wheel { .. } => true,
        InputEvent::Ack { .. } | InputEvent::Keyframe {} | InputEvent::Unknown => false,
    }
}

/// What a checked input event does on the device, `None` for nothing.
///
/// A touch maps its fractions of the frame as shown to panel pixels of a
/// `device`-sized panel turned `quarter` times (the newest frame sent); with
/// no frame sent yet it is dropped, since the client had nothing to point
/// at. `down` and `move` press, `up` lifts. Keys and text pass as they are
/// (the emulator ignores a key it doesn't know). The wheel's pixels become
/// emulator units. `ack` (handled by the caller), `keyframe` and unknown
/// types do nothing.
fn device_input(event: InputEvent, quarter: Option<u8>, device: (u32, u32)) -> Option<DeviceInput> {
    match event {
        InputEvent::Touch {
            action,
            pointer,
            x,
            y,
        } => {
            let (x, y) = map_touch(x, y, quarter?, device.0, device.1);
            Some(DeviceInput::Touch {
                pointer,
                x,
                y,
                down: action != TouchAction::Up,
            })
        }
        InputEvent::Key { key, action } => Some(DeviceInput::Key { key, action }),
        InputEvent::Text { text } => Some(DeviceInput::Text(text)),
        InputEvent::Wheel { dx, dy } => Some(DeviceInput::Wheel {
            dx: wheel_units(dx),
            dy: wheel_units(dy),
        }),
        InputEvent::Ack { .. } | InputEvent::Keyframe {} | InputEvent::Unknown => None,
    }
}

/// A `wheel` event's pixels in emulator units, rounded (saturating; NaN 0).
fn wheel_units(pixels: f32) -> i32 {
    (pixels * WHEEL_UNITS_PER_PIXEL).round() as i32
}

/// Waits until fewer than [`SCREEN_ACK_WINDOW`] frames up to `sent` are
/// unacknowledged, then until `at` (the fps cap).
async fn may_send(acked: &mut watch::Receiver<u32>, sent: u32, at: Instant) {
    let open = acked
        .wait_for(|a| sent.saturating_sub(*a) < SCREEN_ACK_WINDOW)
        .await
        .is_ok();
    if !open {
        // The client side has ended; `race` stops this loop.
        std::future::pending::<()>().await;
    }
    tokio::time::sleep_until(at).await;
}

/// A frame encoded for the wire.
struct Jpeg {
    bytes: Vec<u8>,
    width: u16,
    height: u16,
}

/// Encodes `frame` as JPEG with even sides (an odd side loses its last row
/// or column), at [`SCREEN_JPEG_QUALITY`], then lower by steps down to
/// [`SCREEN_JPEG_QUALITY_MIN`] while it is over `limit` bytes. `None` when it
/// is still over, or the frame is smaller than 2 × 2.
fn encode(frame: &RawFrame, limit: usize) -> JidrResult<Option<Jpeg>> {
    let (w, h) = (frame.width & !1, frame.height & !1);
    let (Ok(width), Ok(height)) = (u16::try_from(w), u16::try_from(h)) else {
        return Err(JidrError::unexpected(format!(
            "a {}x{} frame is too large for a screen stream",
            frame.width, frame.height
        )));
    };
    if width == 0 || height == 0 {
        return Ok(None);
    }
    let (fw, rows, cols) = (frame.width as usize, h as usize, w as usize);
    if frame.rgba.len() < fw * frame.height as usize * 4 {
        return Err(JidrError::unexpected(format!(
            "a {}x{} frame of {} bytes",
            frame.width,
            frame.height,
            frame.rgba.len()
        )));
    }
    let rgba: Cow<'_, [u8]> = if cols == fw {
        Cow::Borrowed(&frame.rgba[..rows * cols * 4])
    } else {
        Cow::Owned(
            frame
                .rgba
                .chunks_exact(fw * 4)
                .take(rows)
                .flat_map(|row| &row[..cols * 4])
                .copied()
                .collect(),
        )
    };
    let mut quality = SCREEN_JPEG_QUALITY;
    loop {
        let mut bytes = Vec::new();
        Encoder::new(&mut bytes, quality)
            .encode(&rgba, width, height, ColorType::Rgba)
            .map_err(|e| JidrError::unexpected(format!("encoding a frame as JPEG: {e}")))?;
        if bytes.len() <= limit {
            return Ok(Some(Jpeg {
                bytes,
                width,
                height,
            }));
        }
        if quality <= SCREEN_JPEG_QUALITY_MIN {
            return Ok(None);
        }
        quality = quality
            .saturating_sub(SCREEN_JPEG_QUALITY_STEP)
            .max(SCREEN_JPEG_QUALITY_MIN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noise, so the JPEG is large.
    fn frame(width: u32, height: u32) -> RawFrame {
        let mut seed = 0x2545_f491_u32;
        let rgba = (0..width * height * 4)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        RawFrame {
            rgba,
            width,
            height,
            quarter: 0,
        }
    }

    fn decode(bytes: &[u8]) -> (usize, usize) {
        let mut d =
            zune_jpeg::JpegDecoder::new(zune_jpeg::zune_core::bytestream::ZCursor::new(bytes));
        d.decode().unwrap();
        d.dimensions().unwrap()
    }

    #[test]
    fn odd_sides_are_cut_to_even_ones() {
        let jpeg = encode(&frame(33, 21), MAX_PAYLOAD).unwrap().unwrap();
        assert_eq!((jpeg.width, jpeg.height), (32, 20));
        assert_eq!(decode(&jpeg.bytes), (32, 20));
        let jpeg = encode(&frame(40, 21), MAX_PAYLOAD).unwrap().unwrap();
        assert_eq!(decode(&jpeg.bytes), (40, 20));
        assert!(encode(&frame(1, 50), MAX_PAYLOAD).unwrap().is_none());
    }

    #[test]
    fn a_frame_over_the_limit_is_encoded_lower_then_skipped() {
        let f = frame(64, 64);
        let best = encode(&f, MAX_PAYLOAD).unwrap().unwrap().bytes.len();
        let lowest = {
            let mut bytes = Vec::new();
            Encoder::new(&mut bytes, SCREEN_JPEG_QUALITY_MIN)
                .encode(&f.rgba, 64, 64, ColorType::Rgba)
                .unwrap();
            bytes.len()
        };
        assert!(lowest < best);
        let lower = encode(&f, best - 1).unwrap().unwrap();
        assert!(lower.bytes.len() < best);
        assert_eq!(decode(&lower.bytes), (64, 64));
        assert!(encode(&f, lowest - 1).unwrap().is_none());
    }

    #[test]
    fn a_short_frame_is_an_error() {
        let mut f = frame(4, 4);
        f.rgba.truncate(10);
        assert!(encode(&f, MAX_PAYLOAD).is_err());
    }

    #[test]
    fn the_box_follows_the_sides_the_client_gives() {
        assert_eq!(frame_box(None, None, (720, 1280)), (0, 0));
        assert_eq!(frame_box(Some(400), None, (720, 1280)), (400, 1280));
        assert_eq!(frame_box(None, Some(300), (1280, 720)), (1280, 300));
        assert_eq!(frame_box(Some(400), Some(300), (720, 1280)), (400, 300));
    }

    #[test]
    fn screen_input_touches_map_through_the_newest_frame_and_wait_for_one() {
        let touch = |action, x, y| InputEvent::Touch {
            action,
            pointer: 2,
            x,
            y,
        };
        let panel = (720, 1280);
        // No frame sent yet: nothing to point at.
        assert_eq!(
            device_input(touch(TouchAction::Down, 0.5, 0.5), None, panel),
            None
        );
        assert_eq!(
            device_input(touch(TouchAction::Down, 0.25, 0.75), Some(0), panel),
            Some(DeviceInput::Touch {
                pointer: 2,
                x: 180,
                y: 960,
                down: true
            })
        );
        // A quarter turn: the frame's top-left is the panel's top-right.
        assert_eq!(
            device_input(touch(TouchAction::Move, 0.0, 0.0), Some(1), panel),
            Some(DeviceInput::Touch {
                pointer: 2,
                x: 719,
                y: 0,
                down: true
            })
        );
        assert_eq!(
            device_input(touch(TouchAction::Up, 0.0, 0.0), Some(1), panel),
            Some(DeviceInput::Touch {
                pointer: 2,
                x: 719,
                y: 0,
                down: false
            })
        );
    }

    #[test]
    fn screen_input_keys_text_and_wheel_pass_and_the_rest_does_nothing() {
        use jidr_core::stream::KeyAction;
        let key = InputEvent::Key {
            key: "Unidentified".into(),
            action: KeyAction::Press,
        };
        assert_eq!(
            device_input(key, None, (1, 1)),
            Some(DeviceInput::Key {
                key: "Unidentified".into(),
                action: KeyAction::Press
            })
        );
        let text = InputEvent::Text {
            text: "héllo".into(),
        };
        assert_eq!(
            device_input(text, None, (1, 1)),
            Some(DeviceInput::Text("héllo".into()))
        );
        // 40 pixels is one notch, 120 units; fractions round.
        let wheel = InputEvent::Wheel {
            dx: -13.4,
            dy: 40.0,
        };
        assert_eq!(
            device_input(wheel, None, (1, 1)),
            Some(DeviceInput::Wheel { dx: -40, dy: 120 })
        );
        assert_eq!(wheel_units(f32::MAX), i32::MAX);
        for nothing in [
            InputEvent::Ack { seq: 1 },
            InputEvent::Keyframe {},
            InputEvent::Unknown,
        ] {
            assert_eq!(device_input(nothing, Some(0), (1, 1)), None);
        }
    }

    #[test]
    fn screen_pressed_fingers_are_lifted_where_they_were_last_sent() {
        let touch = |pointer, x, y, down| DeviceInput::Touch {
            pointer,
            x,
            y,
            down,
        };
        let mut p = Pressed::default();
        p.record(&touch(0, 10, 20, true));
        p.record(&touch(3, 5, 5, true));
        p.record(&touch(3, 50, 60, true));
        p.record(&touch(0, 11, 21, false));
        p.record(&DeviceInput::Text("x".into()));
        assert_eq!(p.lifts(), [touch(3, 50, 60, false)]);
        p.record(&touch(3, 50, 60, false));
        assert!(p.lifts().is_empty());
    }

    #[test]
    fn jpeg_is_the_only_codec() {
        assert_eq!(pick_codec(None).unwrap(), CODEC_JPEG);
        let asked = ["h264".to_string(), "jpeg".to_string()];
        assert_eq!(pick_codec(Some(&asked)).unwrap(), CODEC_JPEG);
        assert!(pick_codec(Some(&["h264".to_string()])).is_err());
        assert!(pick_codec(Some(&[])).is_err());
    }
}
