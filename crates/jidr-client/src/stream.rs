//! A stream opened with [`Client::open_stream`](crate::Client::open_stream)
//! (D53): the frames of one `stream.open` connection, split into a reader and
//! a writer that two tasks can own. A device's screen
//! ([`Client::open_screen`](crate::Client::open_screen), #140) is a
//! [`Screen`]: the same frames, read as images and written as input events.
//!
//! A stream never reconnects. When its connection breaks, the next read or
//! write fails with an `unexpected` error that names the host (`details.lost`
//! and `details.host`, like a lost call). Dropping every half of a remote
//! stream kills its `ssh`.

use std::sync::{Arc, Mutex};

use jidr_core::stream::{
    CODEC_JPEG, ClosePayload, Frame, FrameType, MAX_PAYLOAD, ResizePayload, SCREEN_HEADER_LEN,
    SCREEN_SIDE_MIN, ScreenResize, StreamOpenResult, read_frame, write_frame,
};
use jidr_core::{JidrError, JidrResult};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

pub use jidr_core::stream::{
    InputEvent, KeyAction, ScreenFrameHeader, StreamOpenParams, TouchAction,
};

use crate::ssh::Ssh;
use crate::transport;

/// The `ssh` of a remote stream, shared by its halves: it is killed when the
/// last one drops.
type Hold = Arc<Mutex<Option<Ssh>>>;

/// What a [`StreamReader`] gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Bytes of the stream.
    Data(Vec<u8>),
    /// The stream ended: the target hung up (empty payload), a shell exited
    /// (`exit_code`) or the daemon ended it (`error`). Every later read
    /// returns the same event.
    Close(ClosePayload),
}

/// An open stream. [`split`](Self::split) it, or [`pump`](Self::pump) it into
/// a byte stream such as a `TcpStream`.
pub struct Stream {
    info: StreamOpenResult,
    reader: StreamReader,
    writer: StreamWriter,
}

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stream")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

/// The reading half of a [`Stream`].
pub struct StreamReader {
    reader: BufReader<transport::Reader>,
    host: Option<String>,
    closed: Option<ClosePayload>,
    _hold: Option<Hold>,
}

/// The writing half of a [`Stream`].
pub struct StreamWriter {
    writer: transport::Writer,
    host: Option<String>,
    closed: bool,
    _hold: Option<Hold>,
}

impl Stream {
    pub(crate) fn new(
        info: StreamOpenResult,
        reader: BufReader<transport::Reader>,
        writer: transport::Writer,
        host: Option<String>,
        ssh: Option<Ssh>,
    ) -> Self {
        let hold = ssh.map(|s| Arc::new(Mutex::new(Some(s))));
        Self {
            info,
            reader: StreamReader {
                reader,
                host: host.clone(),
                closed: None,
                _hold: hold.clone(),
            },
            writer: StreamWriter {
                writer,
                host,
                closed: false,
                _hold: hold,
            },
        }
    }

    /// What the daemon answered to `stream.open`: the stream's id, kind and target.
    pub fn info(&self) -> &StreamOpenResult {
        &self.info
    }

    /// The two halves, each usable from its own task.
    pub fn split(self) -> (StreamReader, StreamWriter) {
        (self.reader, self.writer)
    }

    /// Copies bytes both ways between the stream and `io` (a `TcpStream`, say)
    /// until one side ends, and returns the stream's close. Data from the
    /// stream is written to `io`; what `io` yields is sent as data. `io`
    /// reaching its end (or failing) closes the stream, which ends it for the
    /// target too (a stream has no half-close), and returns an empty close.
    /// The stream ending shuts `io`'s write side down.
    pub async fn pump<T>(self, io: T) -> JidrResult<ClosePayload>
    where
        T: AsyncRead + AsyncWrite + Unpin,
    {
        let (mut from_io, mut to_io) = tokio::io::split(io);
        let (mut reader, mut writer) = self.split();
        let down = async {
            loop {
                match reader.next().await? {
                    StreamEvent::Data(bytes) => {
                        if to_io.write_all(&bytes).await.is_err() {
                            // `io` is gone: nobody to read the rest.
                            return Ok(ClosePayload::default());
                        }
                    }
                    StreamEvent::Close(close) => {
                        let _ = to_io.shutdown().await;
                        return Ok(close);
                    }
                }
            }
        };
        let up = async {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match from_io.read(&mut buf).await {
                    Ok(0) | Err(_) => {
                        writer.close().await?;
                        return Ok(ClosePayload::default());
                    }
                    Ok(n) => writer.data(&buf[..n]).await?,
                }
            }
        };
        tokio::select! {
            done = down => done,
            done = up => done,
        }
    }
}

fn broke(host: Option<&str>, what: &str, e: impl std::fmt::Display) -> JidrError {
    match host {
        Some(host) => JidrError::unexpected(format!("stream to {host} {what}: {e}"))
            .with_data(json!({ "lost": true, "host": host })),
        None => JidrError::unexpected(format!("stream to the daemon {what}: {e}")),
    }
}

impl StreamReader {
    /// The next data or the close of the stream. A connection that ends
    /// without a close, or sends something that isn't a frame, is an
    /// `unexpected` error naming the host. Frames of other types are skipped.
    pub async fn next(&mut self) -> JidrResult<StreamEvent> {
        if let Some(close) = &self.closed {
            return Ok(StreamEvent::Close(close.clone()));
        }
        loop {
            let frame = match read_frame(&mut self.reader).await {
                Ok(Some(frame)) => frame,
                Ok(None) => {
                    return Err(broke(self.host.as_deref(), "broke", "the connection ended"));
                }
                Err(e) => return Err(broke(self.host.as_deref(), "broke", e)),
            };
            match frame {
                Frame {
                    ty: FrameType::Data,
                    payload,
                } => return Ok(StreamEvent::Data(payload)),
                Frame {
                    ty: FrameType::Close,
                    payload,
                } => {
                    let close = ClosePayload::parse(&payload)
                        .map_err(|e| broke(self.host.as_deref(), "sent a bad close", e))?;
                    self.closed = Some(close.clone());
                    return Ok(StreamEvent::Close(close));
                }
                _ => {}
            }
        }
    }
}

impl StreamWriter {
    /// Sends `bytes` as data frames (split at the frame limit). Nothing is
    /// sent for an empty slice.
    pub async fn data(&mut self, bytes: &[u8]) -> JidrResult<()> {
        for chunk in bytes.chunks(MAX_PAYLOAD) {
            self.send(FrameType::Data, chunk).await?;
        }
        Ok(())
    }

    /// Resizes a PTY shell's terminal.
    pub async fn resize(&mut self, rows: u16, cols: u16) -> JidrResult<()> {
        let payload = serde_json::to_vec(&ResizePayload { rows, cols })
            .map_err(|e| JidrError::unexpected(format!("encoding resize: {e}")))?;
        self.send(FrameType::Resize, &payload).await
    }

    /// Sends one input event as an input frame (a screen stream's). A touch
    /// out of range (see [`InputEvent::check`]) is `usage` and sends nothing:
    /// the daemon would close the stream for it.
    async fn input(&mut self, event: &InputEvent) -> JidrResult<()> {
        event.check()?;
        let payload = serde_json::to_vec(event)
            .map_err(|e| JidrError::unexpected(format!("encoding an input event: {e}")))?;
        self.send(FrameType::Input, &payload).await
    }

    /// Ends the stream: sends a close frame, then shuts the connection's write
    /// side. A second close does nothing.
    pub async fn close(&mut self) -> JidrResult<()> {
        if self.closed {
            return Ok(());
        }
        self.send(FrameType::Close, &[]).await?;
        self.closed = true;
        let _ = self.writer.shutdown().await;
        Ok(())
    }

    async fn send(&mut self, ty: FrameType, payload: &[u8]) -> JidrResult<()> {
        if self.closed {
            return Err(JidrError::unexpected("the stream is closed"));
        }
        write_frame(&mut self.writer, ty, payload)
            .await
            .map_err(|e| broke(self.host.as_deref(), "broke", e))
    }
}

/// What [`Client::open_screen`](crate::Client::open_screen) opens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScreenOpen {
    /// `emulator` (a Jidr device), `physical` (a USB phone) or `simulator`
    /// (an iOS simulator): [`jidr_core::stream::TARGET_EMULATOR`] and the
    /// other `TARGET_*` names.
    pub target: String,
    /// The device, named as for pipes: a Jidr device, a phone's serial or
    /// model, a simulator's UDID or name.
    pub device: String,
    /// The widest frame wanted, in physical pixels. `None`: no limit.
    pub max_width: Option<u32>,
    /// The tallest frame wanted, in physical pixels. `None`: no limit.
    pub max_height: Option<u32>,
    /// The most frames a second wanted, at most the daemon's own cap.
    pub fps: Option<u32>,
    /// Only watch: the stream doesn't keep the device from auto-hibernating,
    /// and the daemon closes it when it gets input. A server that predates it
    /// refuses the open (`usage`, naming the field).
    pub watch_only: bool,
}

impl ScreenOpen {
    /// The `stream.open` params, asking for JPEG frames.
    pub(crate) fn params(self) -> StreamOpenParams {
        StreamOpenParams {
            kind: "screen".into(),
            target: self.target,
            device: self.device,
            codecs: Some(vec![CODEC_JPEG.into()]),
            max_width: self.max_width,
            max_height: self.max_height,
            fps: self.fps,
            // Only when set: an older daemon refuses the field.
            watch_only: self.watch_only.then_some(true),
            ..Default::default()
        }
    }
}

/// What the daemon answered to a screen's `stream.open`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenInfo {
    /// The stream's id.
    pub stream: String,
    /// The target, as asked.
    pub target: String,
    /// The codec of the frames: `jpeg`.
    pub codec: String,
    /// The device's own width, in pixels (each frame says its own size).
    pub width: u32,
    /// The device's own height, in pixels.
    pub height: u32,
}

/// What a [`ScreenReader`] gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenEvent {
    /// One image: its prefix and the encoded image (a whole JPEG). Ack it
    /// with [`ScreenWriter::ack`] once it is used: the daemon sends nothing
    /// past two unacknowledged frames.
    Frame {
        header: ScreenFrameHeader,
        bytes: Vec<u8>,
    },
    /// The stream ended (as [`StreamEvent::Close`]). Every later read
    /// returns the same event.
    Close(ClosePayload),
}

/// A device's open screen. [`split`](Self::split) it into a reader of
/// frames and a writer of input.
pub struct Screen {
    info: ScreenInfo,
    reader: ScreenReader,
    writer: ScreenWriter,
}

impl std::fmt::Debug for Screen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Screen")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

/// The reading half of a [`Screen`].
pub struct ScreenReader {
    inner: StreamReader,
}

/// The writing half of a [`Screen`].
pub struct ScreenWriter {
    inner: StreamWriter,
}

impl Screen {
    /// A screen over an opened stream. An answer without a JPEG codec or the
    /// device's size is `unexpected`.
    pub(crate) fn new(stream: Stream) -> JidrResult<Self> {
        let Stream {
            info,
            reader,
            writer,
        } = stream;
        let (Some(codec), Some(width), Some(height)) = (info.codec, info.width, info.height) else {
            return Err(JidrError::unexpected(
                "bad stream.open: a screen's answer without its codec and size",
            ));
        };
        if codec != CODEC_JPEG {
            return Err(JidrError::unexpected(format!(
                "bad stream.open: the daemon chose codec '{codec}', not the '{CODEC_JPEG}' asked for"
            )));
        }
        Ok(Self {
            info: ScreenInfo {
                stream: info.stream,
                target: info.target,
                codec,
                width,
                height,
            },
            reader: ScreenReader { inner: reader },
            writer: ScreenWriter { inner: writer },
        })
    }

    /// The codec and the device's own size.
    pub fn info(&self) -> &ScreenInfo {
        &self.info
    }

    /// The two halves, each usable from its own task.
    pub fn split(self) -> (ScreenReader, ScreenWriter) {
        (self.reader, self.writer)
    }
}

impl ScreenReader {
    /// The next frame or the close of the stream. A broken connection is
    /// `unexpected` naming the host, as for [`StreamReader::next`], and so
    /// is a data frame whose prefix doesn't decode.
    pub async fn next(&mut self) -> JidrResult<ScreenEvent> {
        match self.inner.next().await? {
            StreamEvent::Data(mut payload) => {
                let header = ScreenFrameHeader::decode(&payload)
                    .map(|(header, _)| header)
                    .map_err(|e| {
                        broke(
                            self.inner.host.as_deref(),
                            "sent a bad screen frame",
                            e.message,
                        )
                    })?;
                payload.drain(..SCREEN_HEADER_LEN);
                Ok(ScreenEvent::Frame {
                    header,
                    bytes: payload,
                })
            }
            StreamEvent::Close(close) => Ok(ScreenEvent::Close(close)),
        }
    }
}

impl ScreenWriter {
    /// Sends a touch, key, text or wheel event. A touch out of range is
    /// `usage` and sends nothing.
    pub async fn input(&mut self, event: &InputEvent) -> JidrResult<()> {
        self.inner.input(event).await
    }

    /// Acknowledges frame `seq` and every frame before it.
    pub async fn ack(&mut self, seq: u32) -> JidrResult<()> {
        self.inner.input(&InputEvent::Ack { seq }).await
    }

    /// Asks for frames of at most `width` x `height` from now on. A side
    /// under 2 is `usage` and sends nothing (the daemon would close the
    /// stream for it).
    pub async fn resize(&mut self, width: u32, height: u32) -> JidrResult<()> {
        if width < SCREEN_SIDE_MIN || height < SCREEN_SIDE_MIN {
            return Err(JidrError::usage(format!(
                "a screen's width and height must be at least {SCREEN_SIDE_MIN}, not {width}x{height}"
            )));
        }
        let payload = serde_json::to_vec(&ScreenResize { width, height })
            .map_err(|e| JidrError::unexpected(format!("encoding resize: {e}")))?;
        self.inner.send(FrameType::Resize, &payload).await
    }

    /// Ends the stream. A second close does nothing.
    pub async fn close(&mut self) -> JidrResult<()> {
        self.inner.close().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon that predates `watch_only` refuses the field.
    #[test]
    fn watch_only_is_sent_only_when_set() {
        let sent = |watch_only| {
            let open = ScreenOpen {
                watch_only,
                ..Default::default()
            };
            serde_json::to_value(open.params()).unwrap()
        };
        assert_eq!(sent(false).get("watch_only"), None);
        assert_eq!(sent(true)["watch_only"], true);
    }

    #[test]
    fn the_halves_move_to_other_tasks() {
        fn assert_send<T: Send + 'static>() {}
        assert_send::<StreamReader>();
        assert_send::<StreamWriter>();
        assert_send::<Stream>();
        assert_send::<ScreenReader>();
        assert_send::<ScreenWriter>();
        assert_send::<Screen>();
    }
}
