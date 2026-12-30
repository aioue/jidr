//! `stream.open` (D53): the handshake and the `adb` pipe, on the fake backend
//! with a listener of the test standing in for the emulator's adb port, and
//! screen streams of the fake backend's test pattern (#140).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::{Duration, Instant};

use common::Harness;
use jidr_client::transport::{Reader, Writer, connect};
use jidr_core::stream::{ClosePayload, Frame, FrameType, MAX_PAYLOAD, read_frame, write_frame};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// A raw connection: JSON lines first, frames after `stream.open`.
struct Raw {
    reader: BufReader<Reader>,
    writer: Writer,
    next: u64,
}

impl Raw {
    async fn open(h: &Harness) -> Self {
        let (r, w) = connect(&h.paths.endpoint()).await.unwrap();
        Self {
            reader: BufReader::new(r),
            writer: w,
            next: 1,
        }
    }

    async fn hello(h: &Harness) -> Self {
        let mut c = Self::open(h).await;
        let r = c
            .call(
                "hello",
                json!({ "version": jidr_daemon::VERSION, "client": "test" }),
            )
            .await;
        assert!(r.get("result").is_some(), "{r}");
        c
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.writer
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let mut l = String::new();
        tokio::time::timeout(Duration::from_secs(10), self.reader.read_line(&mut l))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&l).unwrap()
    }

    async fn frame(&mut self) -> Option<Frame> {
        tokio::time::timeout(Duration::from_secs(10), read_frame(&mut self.reader))
            .await
            .expect("a frame or the end of the stream")
            .unwrap()
    }

    async fn send(&mut self, ty: FrameType, payload: &[u8]) {
        write_frame(&mut self.writer, ty, payload).await.unwrap();
    }
}

fn open_params(target: &str, device: &str) -> Value {
    json!({ "kind": "pipe", "target": target, "device": device })
}

/// A running device named `E` whose adb port is the test's listener.
///
/// Returns once the daemon has seen its own setup connection close, so a
/// test's `client_count()` baseline doesn't count it (the daemon notices the
/// hang-up later on macOS than on Linux).
async fn emulator_with_adb(h: &Harness) -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    h.backend
        .set_adb_port(listener.local_addr().unwrap().port());
    let base = h.daemon.client_count();
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "E", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "E" })).await;
    drop(c);
    wait_for_clients(h, base).await;
    listener
}

async fn wait_for_clients(h: &Harness, count: usize) {
    for _ in 0..100 {
        if h.daemon.client_count() == count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "{} connections stayed open, expected {count}",
        h.daemon.client_count()
    );
}

#[tokio::test]
async fn an_adb_pipe_copies_frames_and_bytes_both_ways() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;
    let before = h.daemon.client_count();

    let mut c = Raw::hello(&h).await;
    let r = c.call("stream.open", open_params("adb", "E")).await;
    assert_eq!(r["result"]["kind"], "pipe", "{r}");
    assert_eq!(r["result"]["target"], "adb");
    assert!(!r["result"]["stream"].as_str().unwrap().is_empty());
    let (mut adb, _) = listener.accept().await.unwrap();

    c.send(FrameType::Data, b"host:version").await;
    let mut got = [0u8; 12];
    adb.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"host:version");

    adb.write_all(b"0004").await.unwrap();
    let f = c.frame().await.unwrap();
    assert_eq!(
        (f.ty, f.payload.as_slice()),
        (FrameType::Data, &b"0004"[..])
    );

    // A resize or input frame means nothing to a pipe and is ignored.
    c.send(FrameType::Resize, br#"{"rows":24,"cols":80}"#).await;
    c.send(FrameType::Data, b"x").await;
    let mut one = [0u8; 1];
    adb.read_exact(&mut one).await.unwrap();
    assert_eq!(&one, b"x");

    // The target closing ends the stream with a close frame, then the connection.
    drop(adb);
    let f = c.frame().await.unwrap();
    assert_eq!(f.ty, FrameType::Close);
    assert_eq!(
        ClosePayload::parse(&f.payload).unwrap(),
        ClosePayload::default()
    );
    assert!(c.frame().await.is_none());
    wait_for_clients(&h, before).await;
    h.stop().await;
}

#[tokio::test]
async fn a_client_close_or_hang_up_closes_the_target_and_the_count_drops() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;
    let before = h.daemon.client_count();

    let mut c = Raw::hello(&h).await;
    c.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let (mut adb, _) = listener.accept().await.unwrap();
    assert_eq!(h.daemon.client_count(), before + 1);
    c.send(FrameType::Close, b"").await;
    let mut rest = Vec::new();
    adb.read_to_end(&mut rest).await.unwrap();
    assert!(rest.is_empty());
    wait_for_clients(&h, before).await;

    let mut c = Raw::hello(&h).await;
    c.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let (mut adb, _) = listener.accept().await.unwrap();
    drop(c);
    adb.read_to_end(&mut Vec::new()).await.unwrap();
    wait_for_clients(&h, before).await;
    h.stop().await;
}

#[tokio::test]
async fn a_frame_over_the_limit_closes_the_stream() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;
    let before = h.daemon.client_count();

    let mut c = Raw::hello(&h).await;
    c.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let (mut adb, _) = listener.accept().await.unwrap();
    // A header that announces more than 1 MiB; the daemon doesn't wait for the payload.
    let len = (MAX_PAYLOAD as u32 + 2).to_be_bytes();
    c.writer.write_all(&len).await.unwrap();
    c.writer.write_all(&[1]).await.unwrap();
    let f = c.frame().await.unwrap();
    assert_eq!(f.ty, FrameType::Close);
    assert!(ClosePayload::parse(&f.payload).unwrap().error.is_some());
    assert!(c.frame().await.is_none());
    adb.read_to_end(&mut Vec::new()).await.unwrap();
    wait_for_clients(&h, before).await;
    h.stop().await;
}

#[tokio::test]
async fn an_unknown_frame_type_closes_the_stream() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;

    let mut c = Raw::hello(&h).await;
    c.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let _adb = listener.accept().await.unwrap();
    c.writer.write_all(&[0, 0, 0, 1, 99]).await.unwrap();
    let f = c.frame().await.unwrap();
    assert_eq!(f.ty, FrameType::Close);
    assert!(ClosePayload::parse(&f.payload).unwrap().error.is_some());
    h.stop().await;
}

#[tokio::test]
async fn stream_open_is_only_the_first_request_after_hello() {
    let h = Harness::start().await;
    let _listener = emulator_with_adb(&h).await;

    // Before hello.
    let mut c = Raw::open(&h).await;
    let r = c.call("stream.open", open_params("adb", "E")).await;
    assert_eq!(r["error"]["message"], "call hello first", "{r}");

    // After another request.
    let mut c = Raw::hello(&h).await;
    c.call("daemon.status", json!({})).await;
    let r = c.call("stream.open", open_params("adb", "E")).await;
    assert_eq!(r["error"]["data"]["code"], "usage", "{r}");

    // Twice: a failed attempt counts, and the connection stays in NDJSON mode.
    let mut c = Raw::hello(&h).await;
    let r = c.call("stream.open", open_params("adb", "nope")).await;
    assert_eq!(r["error"]["data"]["code"], "not_found", "{r}");
    let r = c.call("stream.open", open_params("adb", "E")).await;
    assert_eq!(r["error"]["data"]["code"], "usage", "{r}");
    let r = c.call("daemon.status", json!({})).await;
    assert!(r.get("result").is_some(), "{r}");
    h.stop().await;
}

#[tokio::test]
async fn bad_stream_params_are_usage_or_not_found() {
    let h = Harness::start().await;
    let _listener = emulator_with_adb(&h).await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "S", "image": "35" }))
        .await;

    let cases = [
        // `adb` isn't a screen target (screen streams have their own tests).
        (
            json!({ "kind": "screen", "target": "adb", "device": "E" }),
            "usage",
        ),
        // A screen stream's params on a pipe.
        (
            json!({ "kind": "pipe", "target": "adb", "device": "E", "codecs": ["jpeg"] }),
            "usage",
        ),
        (
            json!({ "kind": "pipe", "target": "adb", "device": "E", "watch_only": true }),
            "usage",
        ),
        (
            json!({ "kind": "tunnel", "target": "adb", "device": "E" }),
            "usage",
        ),
        (open_params("nope", "E"), "usage"),
        // Zero rows or columns, before anything is started.
        (
            json!({ "kind": "pipe", "target": "shell", "device": "E", "rows": 0 }),
            "usage",
        ),
        (
            json!({ "kind": "pipe", "target": "physical.shell", "device": "E", "cols": 0 }),
            "usage",
        ),
        // Shell streams need a Unix daemon: on Windows both targets are `usage`.
        (
            open_params("shell", "S"),
            if cfg!(windows) { "usage" } else { "not_found" },
        ),
        (
            open_params("physical.shell", "nope"),
            if cfg!(windows) { "usage" } else { "not_found" },
        ),
        (
            json!({ "kind": "pipe", "target": "adb", "device": "E", "tty": true }),
            "usage",
        ),
        (
            json!({ "kind": "pipe", "target": "adb", "device": "E", "extra": 1 }),
            "usage",
        ),
        // A device that exists but isn't running, and one that doesn't exist.
        (open_params("adb", "S"), "not_found"),
        (open_params("adb", "missing"), "not_found"),
    ];
    for (params, code) in cases {
        let mut raw = Raw::hello(&h).await;
        let r = raw.call("stream.open", params.clone()).await;
        assert_eq!(r["error"]["data"]["code"], code, "{params}: {r}");
    }
    let methods = c.ok("commands.list", json!({})).await;
    assert!(
        methods
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["id"] != "stream.open")
    );
    h.stop().await;
}

#[tokio::test]
async fn a_remote_stream_open_is_audited_and_a_local_one_is_not() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;

    let mut local = Raw::hello(&h).await;
    local.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let _local_adb = listener.accept().await.unwrap();
    assert!(!h.paths.audit_log().exists());

    let mut remote = Raw::open(&h).await;
    remote
        .writer
        .write_all(
            format!(
                "{}\n",
                json!({ "jsonrpc": "2.0", "method": "dial", "params": { "ssh_client": "10.0.0.2 5000 22" } })
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let r = remote
        .call(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "streams-test", "protocol": "0.1" }),
        )
        .await;
    assert!(r.get("result").is_some(), "{r}");
    remote.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let _remote_adb = listener.accept().await.unwrap();

    let text = std::fs::read_to_string(h.paths.audit_log()).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0]["event"], "connection");
    assert_eq!(lines[1]["event"], "stream");
    assert_eq!(lines[1]["kind"], "pipe");
    assert_eq!(lines[1]["target"], "adb");
    assert_eq!(lines[1]["device"], "E");
    h.stop().await;
}

/// An open stream is activity (D42): auto-hibernate leaves the device alone
/// for as long as it lives, and the idle timer starts again when it ends.
#[tokio::test]
async fn an_open_stream_keeps_its_device_from_auto_hibernating() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;
    let mut c = h.client().await;
    c.ok("settings.set", json!({ "auto_hibernate_minutes": 10 }))
        .await;
    let before = h.daemon.client_count();
    let state = h.daemon.state().clone();
    let later = |m: u64| Instant::now() + Duration::from_secs(m * 60 + 1);

    let mut s = Raw::hello(&h).await;
    let r = s.call("stream.open", open_params("adb", "E")).await;
    assert!(r.get("result").is_some(), "{r}");
    let (adb, _) = listener.accept().await.unwrap();
    assert!(
        state.auto_hibernate(later(30)).await.is_empty(),
        "an open stream is not idle"
    );

    // The target hanging up ends the stream.
    drop(adb);
    assert_eq!(s.frame().await.unwrap().ty, FrameType::Close);
    drop(s);
    wait_for_clients(&h, before).await;
    assert!(
        state.auto_hibernate(later(5)).await.is_empty(),
        "the idle timer restarts when the stream ends"
    );
    assert_eq!(state.auto_hibernate(later(11)).await.len(), 1);
    h.stop().await;
}

/// Screen streams (#140, D53): the fake backend's test pattern as JPEG.
mod screen {
    use jidr_backend::DeviceInput;
    use jidr_core::stream::{FLAG_KEYFRAME, KeyAction, ScreenFrameHeader};
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;

    use super::*;

    /// The `small-phone-5` profile's panel: the device's own size.
    const PANEL: (u32, u32) = (720, 1280);

    fn screen_params(extra: Value) -> Value {
        let mut p = json!({ "kind": "screen", "target": "emulator", "device": "P" });
        if let (Some(p), Some(extra)) = (p.as_object_mut(), extra.as_object()) {
            p.extend(extra.clone());
        }
        p
    }

    /// A running emulator `P` on the small profile, the fake's screen its size.
    async fn running(h: &Harness) {
        h.backend.set_screen(PANEL.0, PANEL.1);
        let base = h.daemon.client_count();
        let mut c = h.client().await;
        c.ok(
            "device.create",
            json!({ "name": "P", "image": "35", "profile": "small-phone-5" }),
        )
        .await;
        c.run("device.start", json!({ "device": "P" })).await;
        drop(c);
        wait_for_clients(h, base).await;
    }

    async fn open(h: &Harness, extra: Value) -> Raw {
        let mut c = Raw::hello(h).await;
        let r = c.call("stream.open", screen_params(extra)).await;
        assert!(r.get("result").is_some(), "{r}");
        c
    }

    /// The fake's input once it holds `count` events (its sinks deliver on
    /// their own tasks).
    async fn inputs(h: &Harness, count: usize) -> Vec<DeviceInput> {
        for _ in 0..200 {
            let events = h.backend.input_events();
            if events.len() >= count {
                return events;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "{} input events reached the device, expected {count}: {:?}",
            h.backend.input_events().len(),
            h.backend.input_events()
        );
    }

    impl Raw {
        /// The next data frame's prefix, and the size its JPEG decodes to.
        async fn screen(&mut self) -> (ScreenFrameHeader, (usize, usize)) {
            let f = self.frame().await.expect("a frame");
            assert_eq!(
                f.ty,
                FrameType::Data,
                "{:?}",
                ClosePayload::parse(&f.payload)
            );
            let (header, jpeg) = ScreenFrameHeader::decode(&f.payload).unwrap();
            let mut d = JpegDecoder::new(ZCursor::new(jpeg));
            d.decode().unwrap();
            (header, d.dimensions().unwrap())
        }

        async fn input(&mut self, event: Value) {
            self.send(FrameType::Input, event.to_string().as_bytes())
                .await;
        }

        async fn ack(&mut self, seq: u32) {
            self.input(json!({ "type": "ack", "seq": seq })).await;
        }

        async fn ack_unless_closed(&mut self, seq: u32) {
            let event = json!({ "type": "ack", "seq": seq }).to_string();
            let _ = write_frame(&mut self.writer, FrameType::Input, event.as_bytes()).await;
        }

        /// True when no frame comes within `ms`.
        async fn quiet(&mut self, ms: u64) -> bool {
            tokio::time::timeout(Duration::from_millis(ms), read_frame(&mut self.reader))
                .await
                .is_err()
        }

        /// The error of the `close` frame that ends the stream.
        async fn closed_with_error(&mut self) -> String {
            for _ in 0..10 {
                let f = self.frame().await.expect("a close frame");
                if f.ty == FrameType::Close {
                    return ClosePayload::parse(&f.payload).unwrap().error.unwrap();
                }
            }
            panic!("no close frame");
        }
    }

    #[tokio::test]
    async fn screen_frames_are_jpeg_at_the_asked_size_and_the_result_is_the_device() {
        let h = Harness::start().await;
        running(&h).await;
        let mut c = Raw::hello(&h).await;
        let r = c
            .call(
                "stream.open",
                screen_params(
                    json!({ "max_width": 201, "max_height": 2000, "codecs": ["h264", "jpeg"] }),
                ),
            )
            .await;
        let res = &r["result"];
        assert_eq!(res["kind"], "screen", "{r}");
        assert_eq!(res["target"], "emulator");
        assert_eq!(res["codec"], "jpeg");
        assert_eq!(
            (res["width"].as_u64(), res["height"].as_u64()),
            (Some(u64::from(PANEL.0)), Some(u64::from(PANEL.1)))
        );
        // 720×1280 fitted 201 wide is 201×357, cut to even sides.
        let mut last = 0;
        for _ in 0..3 {
            let (header, size) = c.screen().await;
            assert_eq!((header.width, header.height), (200, 356));
            assert_eq!(size, (200, 356));
            assert_eq!(header.version, 1);
            assert_ne!(header.flags & FLAG_KEYFRAME, 0);
            assert_eq!(header.quarter, 0);
            assert_eq!(header.seq, last + 1);
            last = header.seq;
            c.ack(header.seq).await;
        }
        h.stop().await;
    }

    #[tokio::test]
    async fn screen_resize_restarts_the_capture_at_the_new_size() {
        let h = Harness::start().await;
        running(&h).await;
        // One side only: 100 wide, 1280 × 100 / 720 = 177 tall, cut to 176.
        let mut c = open(&h, json!({ "max_width": 100 })).await;
        let (first, size) = c.screen().await;
        assert_eq!((first.width, first.height, size), (100, 176, (100, 176)));
        c.ack(first.seq).await;

        c.send(
            FrameType::Resize,
            br#"{"width":360,"height":640,"later":1}"#,
        )
        .await;
        for _ in 0..10 {
            let (header, size) = c.screen().await;
            c.ack(header.seq).await;
            if header.width == 360 {
                assert_eq!((header.height, size), (640, (360, 640)));
                h.stop().await;
                return;
            }
            assert_eq!(header.width, 100, "only the old size or the new one");
        }
        panic!("no frame at the new size");
    }

    #[tokio::test]
    async fn screen_frames_wait_for_acks_and_the_next_one_is_the_newest() {
        let h = Harness::start().await;
        running(&h).await;
        let mut c = open(&h, json!({ "max_width": 90, "max_height": 160 })).await;
        let (first, _) = c.screen().await;
        let since_first = Instant::now();
        let (second, _) = c.screen().await;
        assert_eq!((first.seq, second.seq), (1, 2));

        // Two frames unacknowledged: nothing more, however long the client takes.
        assert!(c.quiet(1000).await, "a third frame before an ack");
        let waited = since_first.elapsed().as_millis() as u32;
        c.ack(1).await;
        let (third, _) = c.screen().await;
        assert_eq!(third.seq, 3);
        // Captured after the pause, not kept from before it.
        assert!(
            third.captured_ms + 100 >= first.captured_ms + waited,
            "frame 3 captured at {} ms, frame 1 at {} ms, {waited} ms apart on the client",
            third.captured_ms,
            first.captured_ms
        );

        // Frames 2 and 3 are out; acking 3 acks both.
        assert!(c.quiet(300).await, "a fourth frame before an ack");
        c.ack(3).await;
        let (fourth, _) = c.screen().await;
        let (fifth, _) = c.screen().await;
        assert_eq!((fourth.seq, fifth.seq), (4, 5));
        assert!(c.quiet(300).await, "a sixth frame before an ack");
        h.stop().await;
    }

    #[tokio::test]
    async fn screen_open_refuses_bad_params_and_devices_that_are_not_running() {
        let h = Harness::start().await;
        running(&h).await;
        let mut c = h.client().await;
        c.ok(
            "device.create",
            json!({ "name": "S", "image": "35", "profile": "small-phone-5" }),
        )
        .await;

        let cases = [
            (screen_params(json!({ "codecs": ["h264"] })), "usage"),
            (screen_params(json!({ "codecs": [] })), "usage"),
            // A pipe's params on a screen.
            (screen_params(json!({ "command": "ls" })), "usage"),
            (screen_params(json!({ "tty": true })), "usage"),
            (screen_params(json!({ "rows": 24, "cols": 80 })), "usage"),
            (screen_params(json!({ "fps": 0 })), "usage"),
            (screen_params(json!({ "max_width": 0 })), "usage"),
            (screen_params(json!({ "max_height": 0 })), "usage"),
            // Under 2 px a side there could be no frame.
            (screen_params(json!({ "max_width": 1 })), "usage"),
            (
                screen_params(json!({ "max_height": 1, "max_width": 400 })),
                "usage",
            ),
            (screen_params(json!({ "extra": 1 })), "usage"),
            // `P` is no phone adb sees; `adb` is a pipe's target. Simulators
            // need a fake simctl: `screen_simulator.rs`.
            (screen_params(json!({ "target": "physical" })), "not_found"),
            (screen_params(json!({ "target": "adb" })), "usage"),
            // A device that isn't running, and one that doesn't exist.
            (screen_params(json!({ "device": "S" })), "not_found"),
            (screen_params(json!({ "device": "missing" })), "not_found"),
            // A screen's params on a pipe.
            (
                json!({ "kind": "pipe", "target": "adb", "device": "P", "max_width": 100 }),
                "usage",
            ),
            (
                json!({ "kind": "pipe", "target": "shell", "device": "P", "fps": 5 }),
                "usage",
            ),
        ];
        for (params, code) in cases {
            let mut raw = Raw::hello(&h).await;
            let r = raw.call("stream.open", params.clone()).await;
            assert_eq!(r["error"]["data"]["code"], code, "{params}: {r}");
        }
        let mut raw = Raw::hello(&h).await;
        let r = raw
            .call(
                "stream.open",
                json!({ "kind": "tunnel", "target": "emulator", "device": "P" }),
            )
            .await;
        let message = r["error"]["message"].as_str().unwrap();
        assert!(message.contains(r#"use "pipe" or "screen""#), "{r}");
        h.stop().await;
    }

    #[tokio::test]
    async fn screen_input_touches_reach_the_device_in_panel_pixels_in_every_quarter() {
        let h = Harness::start().await;
        running(&h).await;
        // A drag along the middle of the frame as shown, from a quarter of
        // its width to three quarters, on the 720×1280 panel.
        let expect: [[(i32, i32); 3]; 4] = [
            // Upright: the frame is the panel.
            [(180, 640), (360, 640), (540, 640)],
            // Turned a quarter counter-clockwise: the frame (1280 wide) runs
            // down the panel's middle column.
            [(359, 320), (359, 640), (359, 960)],
            // Upside down: right to left along the panel's middle row.
            [(539, 639), (359, 639), (179, 639)],
            // Turned a quarter clockwise: up the panel's middle column.
            [(360, 959), (360, 639), (360, 319)],
        ];
        let mut want = Vec::new();
        for (quarter, points) in expect.iter().enumerate() {
            h.backend.set_quarter(quarter as u8);
            let mut c = open(&h, json!({ "max_width": 90, "max_height": 160 })).await;
            let (header, _) = c.screen().await;
            assert_eq!(header.quarter, quarter as u8);
            for (action, x) in [("down", 0.25), ("move", 0.5), ("up", 0.75)] {
                c.input(
                    json!({ "type": "touch", "action": action, "pointer": 1, "x": x, "y": 0.5 }),
                )
                .await;
            }
            for (&(x, y), down) in points.iter().zip([true, true, false]) {
                want.push(DeviceInput::Touch {
                    pointer: 1,
                    x,
                    y,
                    down,
                });
            }
            assert_eq!(inputs(&h, want.len()).await, want, "quarter {quarter}");
            c.send(FrameType::Close, b"{}").await;
        }
        h.stop().await;
    }

    #[tokio::test]
    async fn screen_input_keys_text_and_wheel_reach_the_device() {
        let h = Harness::start().await;
        running(&h).await;
        let mut c = open(&h, json!({ "max_width": 90, "max_height": 160 })).await;
        c.screen().await;
        c.input(json!({ "type": "key", "key": "Enter", "action": "down" }))
            .await;
        c.input(json!({ "type": "key", "key": "Enter", "action": "up" }))
            .await;
        c.input(json!({ "type": "text", "text": "héllo ✓" })).await;
        // Pixels of scroll, 40 a notch: the emulator's 120 units a notch.
        c.input(json!({ "type": "wheel", "dx": 20, "dy": -40 }))
            .await;
        assert_eq!(
            inputs(&h, 4).await,
            [
                DeviceInput::Key {
                    key: "Enter".into(),
                    action: KeyAction::Down
                },
                DeviceInput::Key {
                    key: "Enter".into(),
                    action: KeyAction::Up
                },
                DeviceInput::Text("héllo ✓".into()),
                DeviceInput::Wheel { dx: 60, dy: -120 },
            ]
        );
        h.stop().await;
    }

    #[tokio::test]
    async fn screen_input_unknown_events_and_keys_are_ignored_and_bad_ones_close_the_stream() {
        let h = Harness::start().await;
        running(&h).await;
        let small = json!({ "max_width": 90, "max_height": 160 });

        // Unknown types, fields and keys, and `keyframe`: the stream goes on.
        let mut c = open(&h, small.clone()).await;
        let (first, _) = c.screen().await;
        c.input(json!({ "type": "wobble", "x": 2 })).await;
        c.input(json!({ "type": "keyframe", "extra": 1 })).await;
        c.input(json!({ "type": "key", "key": "NoSuchKey", "action": "press" }))
            .await;
        c.input(json!({ "type": "touch", "action": "down", "pointer": 0, "x": 0.5, "y": 0.5, "later": true }))
            .await;
        c.send(FrameType::Data, b"ignored").await;
        c.ack(first.seq).await;
        c.screen().await;
        // The unknown key goes to the device, which ignores it.
        let events = inputs(&h, 2).await;
        assert_eq!(
            events[0],
            DeviceInput::Key {
                key: "NoSuchKey".into(),
                action: KeyAction::Press
            }
        );
        assert!(matches!(events[1], DeviceInput::Touch { down: true, .. }));

        // Not JSON, a point off the frame, and a resize without a size.
        let mut c = open(&h, small.clone()).await;
        c.send(FrameType::Input, b"{not json").await;
        assert!(c.closed_with_error().await.contains("input"));
        let mut c = open(&h, small.clone()).await;
        c.input(json!({ "type": "touch", "action": "down", "pointer": 0, "x": 1.5, "y": 0.5 }))
            .await;
        assert!(c.closed_with_error().await.contains("x"));
        let mut c = open(&h, small.clone()).await;
        c.send(FrameType::Resize, br#"{"width":0,"height":10}"#)
            .await;
        assert!(c.closed_with_error().await.contains("resize"));
        // Nor a side under 2.
        let mut c = open(&h, small).await;
        c.send(FrameType::Resize, br#"{"width":400,"height":1}"#)
            .await;
        assert!(c.closed_with_error().await.contains("at least 2"));
        h.stop().await;
    }

    #[tokio::test]
    async fn screen_stream_lifts_the_fingers_it_left_pressed_when_it_ends() {
        let h = Harness::start().await;
        running(&h).await;
        let mut c = open(&h, json!({ "max_width": 90, "max_height": 160 })).await;
        c.screen().await;
        // Pointer 1 goes down and moves; pointer 0 taps and lifts.
        for (action, pointer, x) in [
            ("down", 1, 0.25),
            ("move", 1, 0.5),
            ("down", 0, 0.75),
            ("up", 0, 0.75),
        ] {
            c.input(
                json!({ "type": "touch", "action": action, "pointer": pointer, "x": x, "y": 0.5 }),
            )
            .await;
        }
        inputs(&h, 4).await;
        // The client goes mid-gesture: pointer 1 is lifted where it was.
        c.send(FrameType::Close, b"{}").await;
        let events = inputs(&h, 5).await;
        assert_eq!(
            events[4],
            DeviceInput::Touch {
                pointer: 1,
                x: 360,
                y: 640,
                down: false
            },
            "{events:?}"
        );
        // Nothing else: the lifted finger isn't lifted again.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(h.backend.input_events().len(), 5);
        h.stop().await;
    }

    /// A real emulator's frames usually end with an error status when it
    /// stops: that is still the device stopping, `{}`, not a capture error.
    #[tokio::test]
    async fn screen_stream_ends_with_an_empty_close_when_the_device_stops_with_an_error() {
        let h = Harness::start().await;
        running(&h).await;
        h.backend.fail_frames_on_stop();
        let mut c = open(&h, json!({ "max_width": 90, "max_height": 160 })).await;
        let (first, _) = c.screen().await;
        c.ack(first.seq).await;
        let mut other = h.client().await;
        other.ok("device.stop", json!({ "device": "P" })).await;
        for _ in 0..100 {
            let f = c.frame().await.expect("a frame");
            if f.ty == FrameType::Close {
                assert_eq!(
                    ClosePayload::parse(&f.payload).unwrap(),
                    ClosePayload::default()
                );
                h.stop().await;
                return;
            }
            let (header, _) = ScreenFrameHeader::decode(&f.payload).unwrap();
            c.ack_unless_closed(header.seq).await;
        }
        panic!("the stream outlived its device");
    }

    #[tokio::test]
    async fn screen_stream_ends_when_the_device_stops() {
        let h = Harness::start().await;
        running(&h).await;
        let mut c = open(&h, json!({ "max_width": 90, "max_height": 160 })).await;
        let (first, _) = c.screen().await;
        c.ack(first.seq).await;
        let mut other = h.client().await;
        other.ok("device.stop", json!({ "device": "P" })).await;
        for _ in 0..100 {
            let f = c.frame().await.expect("a frame");
            match f.ty {
                FrameType::Close => {
                    assert_eq!(
                        ClosePayload::parse(&f.payload).unwrap(),
                        ClosePayload::default()
                    );
                    assert!(c.frame().await.is_none());
                    h.stop().await;
                    return;
                }
                _ => {
                    let (header, _) = ScreenFrameHeader::decode(&f.payload).unwrap();
                    c.ack_unless_closed(header.seq).await;
                }
            }
        }
        panic!("the stream outlived its device");
    }

    #[tokio::test]
    async fn screen_stream_keeps_its_device_from_auto_hibernating() {
        let h = Harness::start().await;
        running(&h).await;
        let mut c = h.client().await;
        c.ok("settings.set", json!({ "auto_hibernate_minutes": 10 }))
            .await;
        let state = h.daemon.state().clone();
        let later = Instant::now() + Duration::from_secs(30 * 60);

        let mut s = open(&h, json!({ "max_width": 90, "max_height": 160 })).await;
        s.screen().await;
        assert!(
            state.auto_hibernate(later).await.is_empty(),
            "a watched device is not idle"
        );
        drop(s);
        h.stop().await;
    }

    /// `watch_only` (#203): neither opening, watching nor closing it is
    /// activity, and hibernation ends it like a stop.
    #[tokio::test]
    async fn a_watch_only_screen_stream_lets_its_device_auto_hibernate_on_time() {
        let h = Harness::start().await;
        running(&h).await;
        let mut c = h.client().await;
        c.ok("settings.set", json!({ "auto_hibernate_minutes": 10 }))
            .await;
        let state = h.daemon.state().clone();
        let small = json!({ "max_width": 90, "max_height": 160, "watch_only": true });
        let before = h.daemon.client_count();
        let limit = Duration::from_secs(10 * 60);

        // Were any of the below activity, the device would be idle for less
        // than the limit at `due`.
        let due = Instant::now() + limit;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut s = open(&h, small.clone()).await;
        let (first, _) = s.screen().await;
        s.ack(first.seq).await;
        drop(s);
        wait_for_clients(&h, before).await;

        let mut s = open(&h, small).await;
        s.screen().await;
        assert!(
            state
                .auto_hibernate(due - Duration::from_secs(60))
                .await
                .is_empty(),
            "not before its time"
        );
        assert_eq!(state.auto_hibernate(due).await.len(), 1);
        loop {
            let f = s.frame().await.expect("a close frame");
            if f.ty == FrameType::Close {
                assert_eq!(
                    ClosePayload::parse(&f.payload).unwrap(),
                    ClosePayload::default()
                );
                break;
            }
        }
        h.stop().await;
    }

    /// A normal stream still protects the device a watch-only one is on.
    #[tokio::test]
    async fn a_normal_screen_stream_counts_next_to_a_watch_only_one() {
        let h = Harness::start().await;
        running(&h).await;
        let mut c = h.client().await;
        c.ok("settings.set", json!({ "auto_hibernate_minutes": 10 }))
            .await;
        let state = h.daemon.state().clone();
        let later = Instant::now() + Duration::from_secs(30 * 60);
        let _watching = open(&h, json!({ "max_width": 90, "watch_only": true })).await;
        // `false` is the same as leaving it out.
        let _using = open(&h, json!({ "max_width": 90, "watch_only": false })).await;
        assert!(state.auto_hibernate(later).await.is_empty());
        h.stop().await;
    }

    #[tokio::test]
    async fn a_watch_only_screen_stream_is_closed_by_input_and_takes_the_rest() {
        let h = Harness::start().await;
        running(&h).await;
        let small = json!({ "max_width": 90, "max_height": 160, "watch_only": true });
        for event in [
            json!({ "type": "touch", "action": "down", "pointer": 0, "x": 0.5, "y": 0.5 }),
            json!({ "type": "key", "key": "a", "action": "press" }),
            json!({ "type": "text", "text": "a" }),
            json!({ "type": "wheel", "dx": 0, "dy": 40 }),
        ] {
            let mut c = open(&h, small.clone()).await;
            let (first, _) = c.screen().await;
            c.ack(first.seq).await;
            c.input(event.clone()).await;
            assert_eq!(
                c.closed_with_error().await,
                "this stream is watch-only",
                "{event}"
            );
        }
        assert!(h.backend.input_events().is_empty());

        // Acks, a resize, a keyframe request and unknown events are no input.
        let mut c = open(&h, small).await;
        let (first, _) = c.screen().await;
        c.ack(first.seq).await;
        c.input(json!({ "type": "keyframe" })).await;
        c.input(json!({ "type": "later" })).await;
        c.send(FrameType::Resize, br#"{"width":46,"height":80}"#)
            .await;
        for _ in 0..20 {
            let (header, _) = c.screen().await;
            c.ack(header.seq).await;
            if header.width <= 46 {
                h.stop().await;
                return;
            }
        }
        panic!("the resize had no effect");
    }
}

/// The `shell` and `physical.shell` targets: adb is a fake that prints and
/// exits as its rules say. Windows daemons refuse both (`usage`, covered in
/// `bad_stream_params_are_usage_or_not_found`).
#[cfg(unix)]
mod shell {
    use std::path::PathBuf;

    use super::*;

    const PHONE: &str = "R5CT1234ABC";
    const PHONE_LINE: &str = "List of devices attached\nR5CT1234ABC device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n\n";

    fn adb_path(h: &Harness) -> PathBuf {
        h.tmp
            .path()
            .join("studio/platform-tools")
            .join(format!("adb{}", std::env::consts::EXE_SUFFIX))
    }

    fn set_adb(h: &Harness, rules: Value) {
        jidr_testkit::set_rules(&adb_path(h), &rules).unwrap();
    }

    fn log_path(h: &Harness) -> PathBuf {
        h.tmp.path().join("adb.log")
    }

    fn adb_log(h: &Harness) -> String {
        std::fs::read_to_string(log_path(h)).unwrap_or_default()
    }

    /// Opens a stream with `extra` params added to the pipe's.
    async fn open(h: &Harness, target: &str, device: &str, extra: Value) -> Raw {
        let mut params = open_params(target, device);
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let mut c = Raw::hello(h).await;
        let r = c.call("stream.open", params).await;
        assert_eq!(r["result"]["target"], target, "{r}");
        c
    }

    /// Everything the shell printed, then its close frame.
    async fn until_close(c: &mut Raw) -> (Vec<u8>, ClosePayload) {
        let mut data = Vec::new();
        loop {
            let f = c.frame().await.expect("a close frame before the end");
            match f.ty {
                FrameType::Data => data.extend_from_slice(&f.payload),
                FrameType::Close => return (data, ClosePayload::parse(&f.payload).unwrap()),
                other => panic!("unexpected {other:?} frame"),
            }
        }
    }

    /// Reads data frames until `needle` has arrived; returns all of it.
    async fn until_contains(c: &mut Raw, needle: &str) -> String {
        let mut text = String::new();
        while !text.contains(needle) {
            let f = c.frame().await.expect("output before the end");
            assert_eq!(f.ty, FrameType::Data, "{f:?}");
            text.push_str(&String::from_utf8_lossy(&f.payload));
        }
        text
    }

    #[tokio::test]
    async fn shell_with_a_command_sends_its_output_and_exit_code() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        set_adb(
            &h,
            json!([{
                "args": ["shell"], "skip_serial": true, "log_args_to": log_path(&h),
                "stdout": "out\n", "stderr": "err\n", "exit": 3
            }]),
        );
        let before = h.daemon.client_count();

        let mut c = open(&h, "shell", "E", json!({ "command": "echo hi" })).await;
        let (data, close) = until_close(&mut c).await;
        let text = String::from_utf8(data).unwrap();
        // stdout and stderr are both data, in either order; no PTY adds `\r`.
        assert!(text.contains("out\n") && text.contains("err\n"), "{text:?}");
        assert_eq!(close.exit_code, Some(3));
        assert_eq!(close.error, None);
        assert!(c.frame().await.is_none());
        wait_for_clients(&h, before).await;

        // A command with no tty is `adb -s <serial> shell <command>`.
        let log = adb_log(&h);
        assert!(log.contains("-s "), "{log}");
        assert!(log.trim_end().ends_with("shell echo hi"), "{log}");
        h.stop().await;
    }

    #[tokio::test]
    async fn shell_with_a_clean_exit_reports_exit_code_zero() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        set_adb(
            &h,
            json!([{ "args": ["shell"], "skip_serial": true, "stdout": "fine\n" }]),
        );
        let mut c = open(&h, "shell", "E", json!({ "command": "true", "tty": false })).await;
        let (data, close) = until_close(&mut c).await;
        assert_eq!(data, b"fine\n");
        assert_eq!(close.exit_code, Some(0));
        h.stop().await;
    }

    #[tokio::test]
    async fn shell_with_a_tty_and_a_command_runs_under_a_pty_with_dash_t() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        set_adb(
            &h,
            json!([{
                "args": ["shell"], "skip_serial": true, "log_args_to": log_path(&h),
                "stdout": "out\n", "exit": 4
            }]),
        );
        let mut c = open(
            &h,
            "shell",
            "E",
            json!({ "command": "ls", "tty": true, "rows": 30, "cols": 100 }),
        )
        .await;
        let (data, close) = until_close(&mut c).await;
        // The PTY turns `\n` into `\r\n`.
        assert_eq!(data, b"out\r\n");
        assert_eq!(close.exit_code, Some(4));
        assert!(adb_log(&h).trim_end().ends_with("shell -t ls"));
        h.stop().await;
    }

    #[tokio::test]
    async fn shell_sends_all_output_before_the_exit_code() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        let big = "y".repeat(300_000);
        set_adb(
            &h,
            json!([{
                "args": ["shell"], "skip_serial": true,
                "stdout": format!("{big}END\n"), "exit": 5
            }]),
        );
        for (extra, tail) in [
            (json!({ "command": "big" }), "END\n"),
            (json!({ "command": "big", "tty": true }), "END\r\n"),
        ] {
            let mut c = open(&h, "shell", "E", extra).await;
            let (data, close) = until_close(&mut c).await;
            assert_eq!(data.len(), 300_000 + tail.len());
            assert!(data.ends_with(tail.as_bytes()));
            assert_eq!(close.exit_code, Some(5));
        }
        h.stop().await;
    }

    #[tokio::test]
    async fn shell_without_a_command_is_a_pty_that_follows_resize_frames() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        // A fake adb whose shell reports the terminal's size, waits for a
        // line, and reports the size again.
        set_adb(
            &h,
            json!([{
                "args": ["shell"], "skip_serial": true, "log_args_to": log_path(&h),
                "exec": "/bin/sh",
                "exec_args": ["-c", "stty size; read line; stty size; echo got:$line"]
            }]),
        );
        let mut c = open(&h, "shell", "E", json!({ "rows": 30, "cols": 100 })).await;
        until_contains(&mut c, "30 100").await;
        c.send(FrameType::Resize, br#"{"rows":50,"cols":120}"#)
            .await;
        // Data frames are the terminal's input.
        c.send(FrameType::Data, b"abc\n").await;
        let (data, close) = until_close(&mut c).await;
        let text = String::from_utf8_lossy(&data);
        assert!(text.contains("50 120"), "{text:?}");
        assert!(text.contains("got:abc"), "{text:?}");
        assert_eq!(close.exit_code, Some(0));
        // No command and no `-t`: adb allocates the device's terminal itself.
        assert!(adb_log(&h).trim_end().ends_with("shell"));
        h.stop().await;
    }

    #[tokio::test]
    async fn shell_defaults_to_a_24_by_80_terminal() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        set_adb(
            &h,
            json!([{
                "args": ["shell"], "skip_serial": true,
                "exec": "/bin/sh", "exec_args": ["-c", "stty size"]
            }]),
        );
        let mut c = open(&h, "shell", "E", json!({})).await;
        let (data, _) = until_close(&mut c).await;
        assert!(String::from_utf8_lossy(&data).contains("24 80"));
        h.stop().await;
    }

    #[tokio::test]
    async fn shell_stops_when_the_client_closes_or_hangs_up() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        set_adb(
            &h,
            json!([{ "args": ["shell"], "skip_serial": true, "sleep_ms": 60_000 }]),
        );
        let before = h.daemon.client_count();

        for tty in [false, true] {
            let params = json!({ "command": "sleep", "tty": tty });
            let mut c = open(&h, "shell", "E", params.clone()).await;
            wait_for_clients(&h, before + 1).await;
            c.send(FrameType::Close, b"").await;
            wait_for_clients(&h, before).await;

            let c = open(&h, "shell", "E", params).await;
            wait_for_clients(&h, before + 1).await;
            drop(c);
            wait_for_clients(&h, before).await;
        }
        h.stop().await;
    }

    #[tokio::test]
    async fn shell_closes_on_a_bad_resize_frame() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        set_adb(
            &h,
            json!([{ "args": ["shell"], "skip_serial": true, "sleep_ms": 60_000 }]),
        );
        let mut c = open(&h, "shell", "E", json!({})).await;
        c.send(FrameType::Resize, b"not json").await;
        let f = c.frame().await.unwrap();
        assert_eq!(f.ty, FrameType::Close);
        assert!(ClosePayload::parse(&f.payload).unwrap().error.is_some());
        h.stop().await;
    }

    #[tokio::test]
    async fn physical_shell_runs_adb_shell_on_a_ready_phone() {
        let h = Harness::start().await;
        set_adb(
            &h,
            json!([
                { "args": ["devices"], "stdout": PHONE_LINE },
                // What resolving the phone asks (not logged).
                { "args": ["shell", "getprop"], "skip_serial": true },
                { "args": ["shell", "dumpsys*"], "skip_serial": true },
                {
                    "args": ["shell"], "skip_serial": true, "log_args_to": log_path(&h),
                    "stdout": "phone\n", "exit": 0
                }
            ]),
        );
        // By serial, and by model like every `physical.*` command.
        for device in [PHONE, "pixel_8"] {
            let mut c = open(&h, "physical.shell", device, json!({ "command": "id" })).await;
            let (data, close) = until_close(&mut c).await;
            assert_eq!(data, b"phone\n");
            assert_eq!(close.exit_code, Some(0));
        }
        let log = adb_log(&h);
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines, vec![format!("-s {PHONE} shell id"); 2], "{log}");
        h.stop().await;
    }

    /// A TCP serial whose props say it is an emulator isn't a phone, even
    /// though it isn't an `emulator-N` serial.
    #[tokio::test]
    async fn physical_shell_refuses_an_emulator_that_adb_lists_by_a_tcp_serial() {
        let h = Harness::start().await;
        set_adb(
            &h,
            json!([
                {
                    "args": ["devices"],
                    "stdout": "List of devices attached\n127.0.0.1:5555 device product:sdk model:sdk_gphone64 device:emu64a transport_id:1\n\n"
                },
                { "args": ["shell", "getprop"], "skip_serial": true, "stdout": "[ro.kernel.qemu]: [1]\n" },
                { "stdout": "ok\n" }
            ]),
        );
        let mut raw = Raw::hello(&h).await;
        let r = raw
            .call(
                "stream.open",
                open_params("physical.shell", "127.0.0.1:5555"),
            )
            .await;
        assert_eq!(r["error"]["data"]["code"], "not_found", "{r}");
        h.stop().await;
    }

    /// A command gets no stdin (a stream has no half-close): one that reads
    /// it sees the end at once instead of hanging.
    #[tokio::test]
    async fn a_command_that_reads_stdin_ends_with_its_exit_code() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        set_adb(
            &h,
            json!([{ "args": ["shell"], "skip_serial": true, "exec": "/bin/cat" }]),
        );
        let mut c = open(&h, "shell", "E", json!({ "command": "cat" })).await;
        let (data, close) = until_close(&mut c).await;
        assert!(data.is_empty(), "{data:?}");
        assert_eq!(close.exit_code, Some(0));
        h.stop().await;
    }

    #[tokio::test]
    async fn shell_targets_are_not_found_for_an_unknown_phone_or_a_stopped_emulator() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        let mut c = h.client().await;
        c.ok("device.create", json!({ "name": "S", "image": "35" }))
            .await;
        set_adb(
            &h,
            json!([
                { "args": ["devices"], "stdout": PHONE_LINE },
                { "stdout": "ok\n" }
            ]),
        );
        for (target, device) in [
            ("physical.shell", "UNKNOWN"),
            // A Jidr device isn't a phone, running or not.
            ("physical.shell", "E"),
            ("shell", "S"),
            // A phone isn't an emulator.
            ("shell", PHONE),
            ("shell", "missing"),
        ] {
            let mut raw = Raw::hello(&h).await;
            let r = raw.call("stream.open", open_params(target, device)).await;
            assert_eq!(
                r["error"]["data"]["code"], "not_found",
                "{target} {device}: {r}"
            );
        }
        h.stop().await;
    }

    #[tokio::test]
    async fn shell_on_a_remote_connection_is_audited() {
        let h = Harness::start().await;
        let _listener = emulator_with_adb(&h).await;
        set_adb(
            &h,
            json!([{ "args": ["shell"], "skip_serial": true, "stdout": "x\n" }]),
        );
        let mut remote = Raw::open(&h).await;
        remote
            .writer
            .write_all(
                format!(
                    "{}\n",
                    json!({ "jsonrpc": "2.0", "method": "dial", "params": { "ssh_client": "10.0.0.2 5000 22" } })
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let r = remote
            .call(
                "hello",
                json!({ "version": jidr_daemon::VERSION, "client": "streams-test", "protocol": "0.1" }),
            )
            .await;
        assert!(r.get("result").is_some(), "{r}");
        let r = remote
            .call(
                "stream.open",
                json!({ "kind": "pipe", "target": "shell", "device": "E", "command": "x" }),
            )
            .await;
        assert!(r.get("result").is_some(), "{r}");
        until_close(&mut remote).await;
        let text = std::fs::read_to_string(h.paths.audit_log()).unwrap();
        assert!(
            text.lines()
                .any(|l| l.contains("\"stream\"") && l.contains("\"shell\"")),
            "{text}"
        );
        h.stop().await;
    }
}
