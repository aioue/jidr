//! Binary frames of a `stream.open` connection (D53).
//!
//! After the JSON-RPC answer to `stream.open`, the connection carries only
//! frames, both ways. A frame is a 4-byte big-endian length of what follows
//! (the type byte plus the payload), a 1-byte type, then the payload. A
//! payload is at most [`MAX_PAYLOAD`] bytes. The header is fixed for every
//! stream kind; changing it needs a protocol changelog row.

use std::io;

use crate::error::{JidrError, JidrResult};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The largest payload of one frame: 1 MiB.
pub const MAX_PAYLOAD: usize = 1024 * 1024;

/// Bytes of the prefix of a screen stream's data frames.
pub const SCREEN_HEADER_LEN: usize = 16;
/// The JPEG codec of a screen stream.
pub const CODEC_JPEG: &str = "jpeg";
/// Frames a screen stream's daemon sends before the client acknowledges one.
pub const SCREEN_ACK_WINDOW: u32 = 2;
/// The smallest side a screen stream's `max_width`, `max_height` or resize
/// may give: a JPEG's sides are even, so a smaller box would give no frame.
pub const SCREEN_SIDE_MIN: u32 = 2;
/// A screen stream's target: a Jidr emulator.
pub const TARGET_EMULATOR: &str = "emulator";
/// A screen stream's target: a USB phone, by adb serial.
pub const TARGET_PHYSICAL: &str = "physical";
/// A screen stream's target: an iOS simulator, by UDID.
pub const TARGET_SIMULATOR: &str = "simulator";
/// [`ScreenFrameHeader::flags`] bit 0: the frame is a keyframe.
pub const FLAG_KEYFRAME: u8 = 1;
/// [`ScreenFrameHeader::flags`] bit 1: reserved for a frame split over several data frames.
pub const FLAG_CONTINUED: u8 = 2;

/// The type byte of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    /// Bytes of the stream, both ways.
    Data = 1,
    /// Client to server: input events of a screen stream (phase 2).
    Input = 2,
    /// Client to server: a [`ResizePayload`] as JSON.
    Resize = 3,
    /// Either way: a [`ClosePayload`] as JSON, possibly empty.
    Close = 4,
}

impl FrameType {
    /// The type for a wire byte, `None` when it is unknown.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Data),
            2 => Some(Self::Input),
            3 => Some(Self::Resize),
            4 => Some(Self::Close),
            _ => None,
        }
    }
}

/// One frame read from a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub ty: FrameType,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(ty: FrameType, payload: Vec<u8>) -> Self {
        Self { ty, payload }
    }

    /// A frame whose payload is `value` as JSON.
    pub fn json<T: Serialize>(ty: FrameType, value: &T) -> io::Result<Self> {
        let payload = serde_json::to_vec(value).map_err(io::Error::other)?;
        Ok(Self { ty, payload })
    }

    /// The payload parsed as JSON; `InvalidData` when it isn't a `T`.
    pub fn parse_json<T: DeserializeOwned>(&self) -> io::Result<T> {
        serde_json::from_slice(&self.payload)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

/// Params of `stream.open`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamOpenParams {
    /// `pipe` (screen streams come in a later phase).
    pub kind: String,
    /// For a pipe: `adb`, `shell` or `physical.shell`.
    pub target: String,
    /// The emulator, or the USB phone's serial for `physical.shell`.
    pub device: String,
    /// A shell's command; without one the shell is interactive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Run the shell under a PTY; the default is a PTY when there is no command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tty: Option<bool>,
    /// The PTY's size in rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u16>,
    /// The PTY's size in columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cols: Option<u16>,
    /// A screen stream: what the client decodes, in order of preference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codecs: Option<Vec<String>>,
    /// A screen stream: the widest frame the client wants, in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u32>,
    /// A screen stream: the tallest frame the client wants, in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u32>,
    /// A screen stream: the client's frame-rate cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
    /// A screen stream: only watch. It doesn't count as using the device for
    /// auto-hibernate (D42), and an input event closes it. A daemon that
    /// predates the field refuses it, so clients leave it out unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_only: Option<bool>,
}

/// Result of `stream.open`; the connection carries frames after its line.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamOpenResult {
    /// The stream's id.
    pub stream: String,
    pub kind: String,
    pub target: String,
    /// A screen stream: the codec of its frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    /// A screen stream: the device's own width in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// A screen stream: the device's own height in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Payload of a [`FrameType::Resize`] frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResizePayload {
    pub rows: u16,
    pub cols: u16,
}

/// Payload of a [`FrameType::Close`] frame.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClosePayload {
    /// A shell's exit code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Why the stream ended, when it ended on an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ClosePayload {
    /// Parses a close frame's payload; an empty payload is the default.
    pub fn parse(payload: &[u8]) -> io::Result<Self> {
        if payload.is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_slice(payload).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

/// The 16-byte prefix of a data frame on a screen stream, all big-endian.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenFrameHeader {
    /// Always 1.
    pub version: u8,
    /// [`FLAG_KEYFRAME`], [`FLAG_CONTINUED`]; other bits are kept as they came.
    pub flags: u8,
    /// Rotation in quarter turns, 0 to 3, the way the frame is shown.
    pub quarter: u8,
    /// The image's width in pixels.
    pub width: u16,
    /// The image's height in pixels.
    pub height: u16,
    /// +1 per frame sent.
    pub seq: u32,
    /// Milliseconds since the stream opened, on the daemon's clock.
    pub captured_ms: u32,
}

impl ScreenFrameHeader {
    /// The prefix as it goes on the wire.
    pub fn encode(&self) -> [u8; SCREEN_HEADER_LEN] {
        let mut out = [0u8; SCREEN_HEADER_LEN];
        out[0] = self.version;
        out[1] = self.flags;
        out[2] = self.quarter;
        out[4..6].copy_from_slice(&self.width.to_be_bytes());
        out[6..8].copy_from_slice(&self.height.to_be_bytes());
        out[8..12].copy_from_slice(&self.seq.to_be_bytes());
        out[12..16].copy_from_slice(&self.captured_ms.to_be_bytes());
        out
    }

    /// Splits a data frame's payload into its prefix and the encoded image.
    /// An error for a payload under 16 bytes, a version other than 1 or a
    /// quarter above 3.
    pub fn decode(payload: &[u8]) -> JidrResult<(Self, &[u8])> {
        let Some((head, image)) = payload.split_at_checked(SCREEN_HEADER_LEN) else {
            return Err(JidrError::usage(format!(
                "screen frame of {} bytes, shorter than its {SCREEN_HEADER_LEN} byte prefix",
                payload.len()
            )));
        };
        let header = Self {
            version: head[0],
            flags: head[1],
            quarter: head[2],
            width: u16::from_be_bytes([head[4], head[5]]),
            height: u16::from_be_bytes([head[6], head[7]]),
            seq: u32::from_be_bytes([head[8], head[9], head[10], head[11]]),
            captured_ms: u32::from_be_bytes([head[12], head[13], head[14], head[15]]),
        };
        if header.version != 1 {
            return Err(JidrError::usage(format!(
                "screen frame version {}, expected 1",
                header.version
            )));
        }
        if header.quarter > 3 {
            return Err(JidrError::usage(format!(
                "screen frame rotation {}, expected 0 to 3",
                header.quarter
            )));
        }
        Ok((header, image))
    }
}

/// What a touch event does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TouchAction {
    Down,
    Move,
    Up,
}

/// What a key event does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeyAction {
    Down,
    Up,
    Press,
}

/// One input event of a screen stream, the JSON of an input frame. Unknown
/// fields are ignored and an unknown `type` is [`InputEvent::Unknown`], so
/// later clients can add events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    /// A finger; `x` and `y` are fractions (0 to 1) of the frame as shown.
    Touch {
        action: TouchAction,
        pointer: u8,
        x: f32,
        y: f32,
    },
    /// A key; `key` is a W3C `KeyboardEvent.key` value.
    Key { key: String, action: KeyAction },
    /// Unicode text.
    Text { text: String },
    /// The mouse wheel.
    Wheel { dx: f32, dy: f32 },
    /// The last frame the client has shown.
    Ack { seq: u32 },
    /// Reserved for H.264; ignored on JPEG.
    Keyframe {},
    /// A type this version doesn't know.
    #[serde(other)]
    Unknown,
}

impl InputEvent {
    /// Refuses a touch with `x` or `y` outside 0 to 1 (or not finite) and a
    /// pointer above 9.
    pub fn check(&self) -> JidrResult<()> {
        if let Self::Touch { pointer, x, y, .. } = self {
            if *pointer > 9 {
                return Err(JidrError::usage(format!(
                    "touch pointer {pointer}, expected 0 to 9"
                )));
            }
            for (name, v) in [("x", x), ("y", y)] {
                if !v.is_finite() || !(0.0..=1.0).contains(v) {
                    return Err(JidrError::usage(format!(
                        "touch {name} {v}, expected a fraction from 0 to 1"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Payload of a resize frame on a screen stream: the client's new largest
/// frame. Unknown fields are ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScreenResize {
    pub width: u32,
    pub height: u32,
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Reads one frame. `Ok(None)` when the stream ends before a header (a clean
/// end). `UnexpectedEof` when it ends inside a frame; `InvalidData` for a
/// length of 0 or over `MAX_PAYLOAD + 1`, or an unknown type, in which case
/// the payload is not read.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Frame>> {
    let mut header = [0u8; 4];
    let mut filled = 0;
    while filled < header.len() {
        let n = reader.read(&mut header[filled..]).await?;
        if n == 0 {
            if filled == 0 {
                return Ok(None);
            }
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        filled += n;
    }
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 {
        return Err(invalid("frame without a type byte".into()));
    }
    if len > MAX_PAYLOAD + 1 {
        return Err(invalid(format!(
            "frame of {} bytes, more than the {MAX_PAYLOAD} byte limit",
            len - 1
        )));
    }
    let mut byte = [0u8; 1];
    reader.read_exact(&mut byte).await?;
    let ty = FrameType::from_byte(byte[0])
        .ok_or_else(|| invalid(format!("unknown frame type {}", byte[0])))?;
    let mut payload = vec![0u8; len - 1];
    reader.read_exact(&mut payload).await?;
    Ok(Some(Frame { ty, payload }))
}

/// Writes one frame and flushes. `InvalidInput` when the payload is over
/// [`MAX_PAYLOAD`].
pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    ty: FrameType,
    payload: &[u8],
) -> io::Result<()> {
    if payload.len() > MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "payload of {} bytes, more than {MAX_PAYLOAD}",
                payload.len()
            ),
        ));
    }
    let len = (payload.len() + 1) as u32;
    let mut head = [0u8; 5];
    head[..4].copy_from_slice(&len.to_be_bytes());
    head[4] = ty as u8;
    writer.write_all(&head).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn roundtrip(ty: FrameType, payload: &[u8]) -> Frame {
        let mut wire = Vec::new();
        write_frame(&mut wire, ty, payload).await.unwrap();
        assert_eq!(wire.len(), 5 + payload.len());
        let mut reader = wire.as_slice();
        let frame = read_frame(&mut reader).await.unwrap().unwrap();
        assert!(read_frame(&mut reader).await.unwrap().is_none());
        frame
    }

    #[tokio::test]
    async fn every_type_round_trips() {
        for ty in [
            FrameType::Data,
            FrameType::Input,
            FrameType::Resize,
            FrameType::Close,
        ] {
            let frame = roundtrip(ty, b"hello").await;
            assert_eq!(frame, Frame::new(ty, b"hello".to_vec()));
        }
        assert_eq!(
            roundtrip(FrameType::Close, b"").await,
            Frame::new(FrameType::Close, Vec::new())
        );
        let big = vec![7u8; MAX_PAYLOAD];
        assert_eq!(roundtrip(FrameType::Data, &big).await.payload, big);
    }

    #[tokio::test]
    async fn header_is_big_endian_length_then_type() {
        let mut wire = Vec::new();
        write_frame(&mut wire, FrameType::Resize, b"ab")
            .await
            .unwrap();
        assert_eq!(wire, [0, 0, 0, 3, 3, b'a', b'b']);
    }

    #[tokio::test]
    async fn oversize_write_is_refused() {
        let mut wire = Vec::new();
        let err = write_frame(&mut wire, FrameType::Data, &vec![0; MAX_PAYLOAD + 1])
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(wire.is_empty());
    }

    #[tokio::test]
    async fn oversize_length_is_an_error_without_reading_the_payload() {
        let mut wire = ((MAX_PAYLOAD + 2) as u32).to_be_bytes().to_vec();
        wire.push(1);
        let mut reader = wire.as_slice();
        let err = read_frame(&mut reader).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        // Only the 4 header bytes were consumed.
        assert_eq!(reader.len(), 1);
    }

    #[tokio::test]
    async fn zero_length_is_an_error() {
        let wire = [0u8; 4];
        let err = read_frame(&mut wire.as_slice()).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn unknown_type_is_an_error_without_reading_the_payload() {
        for ty in [0u8, 5, 255] {
            let wire = [0, 0, 0, 4, ty, 1, 2, 3];
            let mut reader = wire.as_slice();
            let err = read_frame(&mut reader).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(reader.len(), 3);
        }
    }

    #[tokio::test]
    async fn eof_mid_frame_is_an_error_and_eof_before_a_header_is_clean() {
        assert!(read_frame(&mut [].as_slice()).await.unwrap().is_none());
        for wire in [vec![0u8, 0], vec![0, 0, 0, 5], vec![0, 0, 0, 5, 1, 9, 9]] {
            let err = read_frame(&mut wire.as_slice()).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "{wire:?}");
        }
    }

    #[test]
    fn json_payloads_round_trip() {
        let frame = Frame::json(FrameType::Resize, &ResizePayload { rows: 24, cols: 80 }).unwrap();
        let got: ResizePayload = frame.parse_json().unwrap();
        assert_eq!(got, ResizePayload { rows: 24, cols: 80 });
        assert_eq!(ClosePayload::parse(b"").unwrap(), ClosePayload::default());
        let close = ClosePayload::parse(br#"{"exit_code":3}"#).unwrap();
        assert_eq!(close.exit_code, Some(3));
        assert!(ClosePayload::parse(b"nope").is_err());
    }

    #[test]
    fn open_params_reject_unknown_fields_and_skip_unset_ones() {
        let p: StreamOpenParams =
            serde_json::from_str(r#"{"kind":"pipe","target":"adb","device":"d"}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&p).unwrap(),
            r#"{"kind":"pipe","target":"adb","device":"d"}"#
        );
        assert!(
            serde_json::from_str::<StreamOpenParams>(
                r#"{"kind":"pipe","target":"adb","device":"d","x":1}"#
            )
            .is_err()
        );
    }
    #[test]
    fn screen_header_matches_its_byte_layout() {
        let header = ScreenFrameHeader {
            version: 1,
            flags: FLAG_KEYFRAME,
            quarter: 3,
            width: 0x0438,
            height: 0x0870,
            seq: 0x0102_0304,
            captured_ms: 0x0A0B_0C0D,
        };
        let bytes = [
            1, 1, 3, 0, 0x04, 0x38, 0x08, 0x70, 1, 2, 3, 4, 0x0A, 0x0B, 0x0C, 0x0D,
        ];
        assert_eq!(header.encode(), bytes);
        let mut payload = bytes.to_vec();
        payload.extend_from_slice(b"jpeg");
        let (got, image) = ScreenFrameHeader::decode(&payload).unwrap();
        assert_eq!(got, header);
        assert_eq!(image, b"jpeg");
    }

    #[test]
    fn screen_header_refuses_bad_prefixes_and_keeps_unknown_flags() {
        let mut bytes = [0u8; SCREEN_HEADER_LEN];
        bytes[0] = 1;
        assert!(ScreenFrameHeader::decode(&bytes[..15]).is_err());
        bytes[0] = 2;
        assert!(ScreenFrameHeader::decode(&bytes).is_err());
        bytes[0] = 1;
        bytes[2] = 4;
        assert!(ScreenFrameHeader::decode(&bytes).is_err());
        bytes[2] = 0;
        bytes[1] = 0xF5;
        let (got, image) = ScreenFrameHeader::decode(&bytes).unwrap();
        assert_eq!(got.flags, 0xF5);
        assert!(image.is_empty());
        assert_eq!(FLAG_CONTINUED, 2);
    }

    fn event(json: &str) -> InputEvent {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn input_events_parse_and_unknown_things_are_ignored() {
        assert_eq!(
            event(r#"{"type":"touch","action":"down","pointer":1,"x":0.5,"y":0.25}"#),
            InputEvent::Touch {
                action: TouchAction::Down,
                pointer: 1,
                x: 0.5,
                y: 0.25
            }
        );
        assert_eq!(
            event(r#"{"type":"key","key":"ArrowLeft","action":"press"}"#),
            InputEvent::Key {
                key: "ArrowLeft".into(),
                action: KeyAction::Press
            }
        );
        assert_eq!(
            event(r#"{"type":"text","text":"héllo"}"#),
            InputEvent::Text {
                text: "héllo".into()
            }
        );
        assert_eq!(
            event(r#"{"type":"wheel","dx":0,"dy":-1.5}"#),
            InputEvent::Wheel { dx: 0.0, dy: -1.5 }
        );
        assert_eq!(
            event(r#"{"type":"ack","seq":7}"#),
            InputEvent::Ack { seq: 7 }
        );
        assert_eq!(event(r#"{"type":"keyframe"}"#), InputEvent::Keyframe {});
        assert_eq!(
            event(r#"{"type":"keyframe","later":true}"#),
            InputEvent::Keyframe {}
        );
        assert_eq!(
            event(r#"{"type":"ack","seq":7,"later":[1]}"#),
            InputEvent::Ack { seq: 7 }
        );
        assert_eq!(
            event(r#"{"type":"gamepad","stick":[0,1]}"#),
            InputEvent::Unknown
        );
        assert!(serde_json::from_str::<InputEvent>(r#"{"type":"touch""#).is_err());
        assert!(serde_json::from_str::<InputEvent>(r#"{"type":"ack","seq":-1}"#).is_err());
    }

    #[test]
    fn input_check_bounds_touches() {
        let touch = |pointer, x, y| InputEvent::Touch {
            action: TouchAction::Move,
            pointer,
            x,
            y,
        };
        assert!(touch(0, 0.0, 1.0).check().is_ok());
        assert!(touch(9, 0.5, 0.5).check().is_ok());
        assert!(touch(10, 0.5, 0.5).check().is_err());
        assert!(touch(0, -0.01, 0.5).check().is_err());
        assert!(touch(0, 0.5, 1.01).check().is_err());
        assert!(touch(0, f32::NAN, 0.5).check().is_err());
        assert!(touch(0, 0.5, f32::INFINITY).check().is_err());
        assert!(InputEvent::Unknown.check().is_ok());
        assert!(InputEvent::Ack { seq: 1 }.check().is_ok());
    }

    #[test]
    fn screen_resize_ignores_unknown_fields() {
        let r: ScreenResize = serde_json::from_str(r#"{"width":720,"height":1280,"x":1}"#).unwrap();
        assert_eq!(
            r,
            ScreenResize {
                width: 720,
                height: 1280
            }
        );
    }

    #[test]
    fn pipe_result_serializes_as_before_and_screen_fields_show_up() {
        let pipe = StreamOpenResult {
            stream: "s".into(),
            kind: "pipe".into(),
            target: "adb".into(),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_string(&pipe).unwrap(),
            r#"{"stream":"s","kind":"pipe","target":"adb"}"#
        );
        let old: StreamOpenResult =
            serde_json::from_str(r#"{"stream":"s","kind":"pipe","target":"adb"}"#).unwrap();
        assert_eq!(old, pipe);
        let screen = StreamOpenResult {
            codec: Some(CODEC_JPEG.into()),
            width: Some(1080),
            height: Some(2400),
            ..pipe
        };
        assert_eq!(
            serde_json::to_string(&screen).unwrap(),
            r#"{"stream":"s","kind":"pipe","target":"adb","codec":"jpeg","width":1080,"height":2400}"#
        );
    }

    #[test]
    fn screen_open_params_round_trip_and_still_reject_unknown_fields() {
        let json = format!(
            r#"{{"kind":"screen","target":"{TARGET_EMULATOR}","device":"d","codecs":["jpeg"],"max_width":720,"max_height":1280,"fps":30}}"#
        );
        let p: StreamOpenParams = serde_json::from_str(&json).unwrap();
        assert_eq!(p.codecs, Some(vec![CODEC_JPEG.to_string()]));
        assert_eq!(
            (p.max_width, p.max_height, p.fps),
            (Some(720), Some(1280), Some(30))
        );
        assert_eq!(p.watch_only, None);
        assert_eq!(serde_json::to_string(&p).unwrap(), json);
        let json = r#"{"kind":"screen","target":"emulator","device":"d","watch_only":true}"#;
        let p: StreamOpenParams = serde_json::from_str(json).unwrap();
        assert_eq!(p.watch_only, Some(true));
        assert_eq!(serde_json::to_string(&p).unwrap(), json);
        assert!(
            serde_json::from_str::<StreamOpenParams>(
                r#"{"kind":"screen","target":"emulator","device":"d","bitrate":1}"#
            )
            .is_err()
        );
        assert_eq!(
            [TARGET_PHYSICAL, TARGET_SIMULATOR, "x"].len() as u32 + SCREEN_ACK_WINDOW,
            5
        );
    }
}
