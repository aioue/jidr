//! A device's screen from the daemon's screen stream (#140, D53): frames
//! read off the UI thread, decoded, and handed to the UI thread one at a
//! time.
//!
//! The newest decoded frame waits in a slot with one hop to the UI thread in
//! flight (ADR-0001 rule 5): a frame that arrives before the UI took the last
//! one replaces it. Every frame is acknowledged once the UI took it or a
//! newer one replaced it, so a busy UI never stalls the daemon's window.
//!
//! The Library's live preview (#203) is the first user. It only watches, at a
//! fixed size, so a session has no input, no resize, no stats and no reopen
//! after a lost stream yet: the remote player (#140 part 3) adds them here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jidr_client::Client;
use jidr_client::stream::{ScreenEvent, ScreenFrameHeader, ScreenOpen};
use jidr_core::{JidrError, JidrResult};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::player::session::lock;

/// What a session tells the UI thread.
#[derive(Debug)]
pub enum Event {
    Frame(Frame),
    /// The stream is over: `Ok` when the device stopped, else why it failed
    /// (also when it couldn't be opened). Nothing follows.
    Ended(JidrResult<()>),
}

/// One decoded frame, upright as the device shows it.
#[derive(Debug)]
pub struct Frame {
    pub header: ScreenFrameHeader,
    pub pixels: SharedPixelBuffer<Rgba8Pixel>,
}

/// How a stream's frames are encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decoder {
    Jpeg,
}

impl Decoder {
    /// Decodes one whole image.
    pub fn decode(self, bytes: &[u8]) -> JidrResult<SharedPixelBuffer<Rgba8Pixel>> {
        match self {
            Self::Jpeg => {
                let bad = |e| JidrError::unexpected(format!("bad JPEG frame: {e:?}"));
                let rgba = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
                let mut jpeg = JpegDecoder::new_with_options(ZCursor::new(bytes), rgba);
                jpeg.decode_headers().map_err(bad)?;
                let (width, height) = jpeg
                    .dimensions()
                    .ok_or_else(|| JidrError::unexpected("bad JPEG frame: no size"))?;
                let mut pixels = SharedPixelBuffer::new(width as u32, height as u32);
                jpeg.decode_into(pixels.make_mut_bytes()).map_err(bad)?;
                Ok(pixels)
            }
        }
    }
}

type Job = Box<dyn FnOnce() + Send>;
/// Runs a job on the UI thread.
type Hop = Box<dyn Fn(Job) + Send + Sync>;

/// What the reading task and the UI thread share.
struct Shared {
    /// The newest frame the UI hasn't taken.
    slot: Mutex<Option<Frame>>,
    /// A hop that will empty the slot is on its way.
    hopping: AtomicBool,
    /// The session was dropped: the UI hears nothing more.
    closed: AtomicBool,
    /// The newest frame the daemon may count as used.
    acks: watch::Sender<u32>,
    hop: Hop,
    on: Box<dyn Fn(Event) + Send + Sync>,
}

impl Shared {
    fn new(hop: Hop, on: impl Fn(Event) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            slot: Mutex::default(),
            hopping: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            acks: watch::channel(0).0,
            hop,
            on: Box::new(on),
        })
    }

    /// An ack covers every frame before it, so only a newer one counts.
    fn ack(&self, seq: u32) {
        self.acks.send_if_modified(|a| {
            let newer = seq > *a;
            if newer {
                *a = seq;
            }
            newer
        });
    }

    fn put(self: &Arc<Self>, frame: Frame) {
        let replaced = lock(&self.slot).replace(frame);
        if let Some(old) = replaced {
            self.ack(old.header.seq);
        }
        if !self.hopping.swap(true, Ordering::AcqRel) {
            let me = self.clone();
            (self.hop)(Box::new(move || me.show()));
        }
    }

    /// Hands the newest frame over (UI thread).
    fn show(&self) {
        self.hopping.store(false, Ordering::Release);
        let Some(frame) = lock(&self.slot).take() else {
            return;
        };
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.ack(frame.header.seq);
        (self.on)(Event::Frame(frame));
    }

    fn end(self: &Arc<Self>, how: JidrResult<()>) {
        let me = self.clone();
        (self.hop)(Box::new(move || {
            if !me.closed.load(Ordering::Acquire) {
                (me.on)(Event::Ended(how));
            }
        }));
    }
}

/// An open screen. Dropping it on the UI thread closes the stream, and `on`
/// isn't called again.
pub struct ScreenSession {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl std::fmt::Debug for ScreenSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenSession").finish_non_exhaustive()
    }
}

impl Drop for ScreenSession {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        // Both halves of the stream go with the task, which ends it.
        self.task.abort();
    }
}

impl ScreenSession {
    /// Opens `screen` through `client` on `rt`; `on` runs on the UI thread.
    pub fn open(
        rt: &tokio::runtime::Handle,
        client: Arc<Client>,
        screen: ScreenOpen,
        on: impl Fn(Event) + Send + Sync + 'static,
    ) -> Self {
        let hop: Hop = Box::new(|job| {
            let _ = slint::invoke_from_event_loop(job);
        });
        Self::start(rt, client, screen, Shared::new(hop, on))
    }

    fn start(
        rt: &tokio::runtime::Handle,
        client: Arc<Client>,
        screen: ScreenOpen,
        shared: Arc<Shared>,
    ) -> Self {
        let s = shared.clone();
        let task = rt.spawn(async move {
            let how = follow(&client, screen, &s).await;
            s.end(how);
        });
        Self { shared, task }
    }
}

/// Reads frames until the stream ends.
async fn follow(client: &Client, screen: ScreenOpen, shared: &Arc<Shared>) -> JidrResult<()> {
    // `open_screen` asks for JPEG and refuses any other answer.
    let decoder = Decoder::Jpeg;
    let (mut reader, mut writer) = client.open_screen(screen).await?.split();
    let mut acks = shared.acks.subscribe();
    let read = async {
        loop {
            match reader.next().await? {
                ScreenEvent::Frame { header, bytes } => {
                    let pixels = tokio::task::spawn_blocking(move || decoder.decode(&bytes))
                        .await
                        .map_err(|e| JidrError::unexpected(format!("decoding a frame: {e}")))??;
                    shared.put(Frame { header, pixels });
                }
                ScreenEvent::Close(close) => {
                    return match close.error {
                        Some(why) => Err(JidrError::unexpected(why)),
                        None => Ok(()),
                    };
                }
            }
        }
    };
    let write = async {
        while acks.changed().await.is_ok() {
            let seq = *acks.borrow_and_update();
            writer.ack(seq).await?;
        }
        Ok(())
    };
    tokio::select! {
        r = read => r,
        r = write => r,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use jidr_core::stream::TARGET_EMULATOR;
    use jidr_daemon::testing::TestDaemon;
    use serde_json::json;

    use super::*;

    fn jpeg(width: u16, height: u16, rgb: [u8; 3]) -> Vec<u8> {
        let pixels = rgb.repeat(usize::from(width) * usize::from(height));
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 90)
            .encode(&pixels, width, height, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        out
    }

    fn frame(seq: u32) -> Frame {
        Frame {
            header: ScreenFrameHeader {
                version: 1,
                flags: 1,
                quarter: 0,
                width: 2,
                height: 2,
                seq,
                captured_ms: 0,
            },
            pixels: SharedPixelBuffer::new(2, 2),
        }
    }

    /// A hop whose jobs the test runs itself, as the UI thread would.
    fn by_hand() -> (Hop, mpsc::Receiver<Job>) {
        let (tx, rx) = mpsc::channel();
        let hop = Box::new(move |job| {
            let _ = tx.send(job);
        });
        (hop, rx)
    }

    #[test]
    fn a_jpeg_decodes_to_its_size_and_colour() {
        let px = Decoder::Jpeg.decode(&jpeg(16, 34, [200, 40, 90])).unwrap();
        assert_eq!((px.width(), px.height()), (16, 34));
        for p in px.as_slice() {
            for (got, want) in [(p.r, 200u8), (p.g, 40), (p.b, 90)] {
                assert!(got.abs_diff(want) <= 4, "{p:?}");
            }
            assert_eq!(p.a, 255);
        }
        assert!(Decoder::Jpeg.decode(b"not a jpeg").is_err());
    }

    #[test]
    fn a_newer_frame_replaces_one_the_ui_has_not_taken_and_both_are_acked() {
        let (hop, jobs) = by_hand();
        let (tx, shown) = mpsc::channel();
        let shared = Shared::new(hop, move |e| {
            if let Event::Frame(f) = e {
                tx.send(f.header.seq).unwrap();
            }
        });
        shared.put(frame(1));
        assert_eq!(*shared.acks.borrow(), 0, "the UI has nothing yet");
        shared.put(frame(2));
        assert_eq!(*shared.acks.borrow(), 1, "the replaced frame is acked");
        shared.put(frame(3));
        let hops: Vec<Job> = jobs.try_iter().collect();
        assert_eq!(hops.len(), 1, "one hop in flight");
        hops.into_iter().for_each(|j| j());
        assert_eq!(shown.try_iter().collect::<Vec<_>>(), [3]);
        assert_eq!(*shared.acks.borrow(), 3);
        // The next frame hops again; after a close it isn't shown.
        shared.put(frame(4));
        shared.closed.store(true, Ordering::Release);
        jobs.try_iter().for_each(|j| j());
        assert!(shown.try_iter().next().is_none());
    }

    /// Against a daemon with a fake backend: frames keep coming (so they are
    /// acked), fit the box, and the stream's end is told.
    #[test]
    fn a_session_shows_a_devices_frames_until_it_stops() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let td = rt.block_on(TestDaemon::start(tmp.path())).unwrap();
        let client = rt.block_on(async {
            let c = Client::connect(&td.paths.endpoint(), "test").await.unwrap();
            c.call("device.create", json!({ "name": "P", "image": "35" }))
                .await
                .unwrap();
            c.run("device.start", json!({ "device": "P" }), |_| {})
                .await
                .unwrap();
            Arc::new(c)
        });

        let (hop, jobs) = by_hand();
        let (tx, events) = mpsc::channel();
        let shared = Shared::new(hop, move |e| {
            let _ = tx.send(e);
        });
        let screen = ScreenOpen {
            target: TARGET_EMULATOR.into(),
            device: "P".into(),
            max_width: Some(64),
            max_height: Some(64),
            fps: Some(30),
            watch_only: true,
        };
        let session = ScreenSession::start(rt.handle(), client.clone(), screen, shared);
        let next = || {
            let job = jobs.recv_timeout(Duration::from_secs(20)).unwrap();
            job();
            events.try_recv().unwrap()
        };
        // More than the daemon sends without an ack.
        for _ in 0..4 {
            let Event::Frame(f) = next() else {
                panic!("the stream ended early");
            };
            assert!(f.pixels.width() <= 64 && f.pixels.height() <= 64);
            assert_eq!(f.pixels.width(), u32::from(f.header.width));
        }
        rt.block_on(client.call("device.stop", json!({ "device": "P" })))
            .unwrap();
        while !matches!(next(), Event::Ended(_)) {}

        drop(session);
        drop(client);
        rt.block_on(td.stop());
    }
}
