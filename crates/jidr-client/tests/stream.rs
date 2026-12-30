//! `Client::open_stream`: streams to a local daemon, and through the fake
//! `ssh` to a remote one (D53). `Client::open_screen`: a device's screen as
//! JPEG frames, with input (#140).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use jidr_client::Client;
use jidr_client::stream::{StreamEvent, StreamOpenParams};
use jidr_core::ErrorCode;
use jidr_core::stream::ClosePayload;
use jidr_daemon::testing::TestDaemon;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn adb_params(device: &str) -> StreamOpenParams {
    StreamOpenParams {
        kind: "pipe".into(),
        target: "adb".into(),
        device: device.into(),
        ..Default::default()
    }
}

/// A running device `E` whose adb port is the returned listener.
async fn emulator_with_adb(d: &TestDaemon, c: &Client) -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    d.backend
        .set_adb_port(listener.local_addr().unwrap().port());
    c.call("device.create", json!({ "name": "E", "image": "35" }))
        .await
        .unwrap();
    c.run("device.start", json!({ "device": "E" }), |_| {})
        .await
        .unwrap();
    listener
}

async fn wait_for_clients(d: &TestDaemon, count: usize) {
    for _ in 0..100 {
        if d.daemon.client_count() == count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "{} connections stayed open, expected {count}",
        d.daemon.client_count()
    );
}

async fn next(r: &mut jidr_client::stream::StreamReader) -> StreamEvent {
    tokio::time::timeout(Duration::from_secs(10), r.next())
        .await
        .expect("an event within 10 s")
        .unwrap()
}

/// Echoes through the adb pipe both ways and ends it from the target's side.
async fn echo_and_end(c: &Client, d: &TestDaemon, listener: &TcpListener) {
    let stream = c.open_stream(adb_params("E")).await.unwrap();
    assert_eq!(stream.info().kind, "pipe");
    assert_eq!(stream.info().target, "adb");
    let (mut adb, _) = listener.accept().await.unwrap();
    let (mut reader, mut writer) = stream.split();

    writer.data(b"host:version").await.unwrap();
    let mut got = [0u8; 12];
    adb.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"host:version");

    adb.write_all(b"0004").await.unwrap();
    assert_eq!(next(&mut reader).await, StreamEvent::Data(b"0004".to_vec()));

    // The client's own connection still answers calls.
    assert_eq!(
        c.call("device.list", json!({})).await.unwrap()[0]["name"],
        "E"
    );

    drop(adb);
    assert_eq!(
        next(&mut reader).await,
        StreamEvent::Close(ClosePayload::default())
    );
    // A closed stream keeps saying so.
    assert_eq!(
        next(&mut reader).await,
        StreamEvent::Close(ClosePayload::default())
    );
    drop((reader, writer));
    wait_for_clients(d, 1).await;
}

#[tokio::test]
async fn a_local_stream_echoes_adb_bytes_and_the_client_still_answers_calls() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    let listener = emulator_with_adb(&d, &c).await;
    echo_and_end(&c, &d, &listener).await;
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn the_halves_work_from_two_tasks_and_a_client_close_ends_the_target() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    let listener = emulator_with_adb(&d, &c).await;
    let (mut reader, mut writer) = c.open_stream(adb_params("E")).await.unwrap().split();
    let (mut adb, _) = listener.accept().await.unwrap();

    // Says when the target's reply has arrived: the client's close stops the
    // daemon forwarding, so bytes still in flight then would be dropped.
    let (pong_tx, pong_rx) = tokio::sync::oneshot::channel();
    let read = tokio::spawn(async move {
        let mut got = Vec::new();
        let mut pong_tx = Some(pong_tx);
        loop {
            // After the client's own close the daemon just hangs up.
            match reader.next().await {
                Ok(StreamEvent::Data(bytes)) => {
                    got.extend(bytes);
                    if got.ends_with(b"pong")
                        && let Some(tx) = pong_tx.take()
                    {
                        let _ = tx.send(());
                    }
                }
                Ok(StreamEvent::Close(_)) | Err(_) => return got,
            }
        }
    });
    let write = tokio::spawn(async move {
        writer.data(b"ping").await.unwrap();
        writer.data(&[]).await.unwrap();
        writer
    });
    let mut ping = [0u8; 4];
    adb.read_exact(&mut ping).await.unwrap();
    assert_eq!(&ping, b"ping");
    adb.write_all(b"pong").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), pong_rx)
        .await
        .unwrap()
        .unwrap();

    let mut writer = write.await.unwrap();
    writer.close().await.unwrap();
    writer.close().await.unwrap();
    assert!(writer.data(b"late").await.is_err());
    // The daemon closes the pipe: the target sees the end of its input.
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), adb.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
    assert!(rest.is_empty());
    drop(adb);
    let got = tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, b"pong");
    drop((c, writer));
    d.stop().await;
}

#[tokio::test]
async fn a_refused_stream_open_comes_back_typed() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    c.call("device.create", json!({ "name": "S", "image": "35" }))
        .await
        .unwrap();

    let stopped = c.open_stream(adb_params("S")).await.unwrap_err();
    assert_eq!(stopped.code, ErrorCode::NotFound, "{stopped:?}");
    let bad = StreamOpenParams {
        kind: "tunnel".into(),
        ..adb_params("S")
    };
    assert_eq!(c.open_stream(bad).await.unwrap_err().code, ErrorCode::Usage);
    // Each attempt had its own connection: this client is fine.
    assert!(c.call("device.list", json!({})).await.is_ok());
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn pump_copies_bytes_between_a_stream_and_a_byte_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    let listener = emulator_with_adb(&d, &c).await;
    let stream = c.open_stream(adb_params("E")).await.unwrap();
    let (mut adb, _) = listener.accept().await.unwrap();
    let (mine, mut theirs) = tokio::io::duplex(1024);
    let pump = tokio::spawn(stream.pump(mine));

    theirs.write_all(b"host:version").await.unwrap();
    let mut got = [0u8; 12];
    adb.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"host:version");
    adb.write_all(b"0004").await.unwrap();
    let mut back = [0u8; 4];
    theirs.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"0004");

    // The target hanging up ends the pump and the byte stream's reads.
    drop(adb);
    let close = tokio::time::timeout(Duration::from_secs(10), pump)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(close, ClosePayload::default());
    let mut rest = Vec::new();
    theirs.read_to_end(&mut rest).await.unwrap();
    assert!(rest.is_empty());
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn pump_closes_the_stream_when_the_byte_stream_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    let listener = emulator_with_adb(&d, &c).await;
    let stream = c.open_stream(adb_params("E")).await.unwrap();
    let (mut adb, _) = listener.accept().await.unwrap();
    let (mine, theirs) = tokio::io::duplex(1024);
    let pump = tokio::spawn(stream.pump(mine));

    drop(theirs);
    tokio::time::timeout(Duration::from_secs(10), pump)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), adb.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
    wait_for_clients(&d, 1).await;
    drop(c);
    d.stop().await;
}

/// `Client::open_screen` on a local daemon with the fake backend.
mod screen {
    use jidr_backend::DeviceInput;
    use jidr_client::stream::{
        InputEvent, KeyAction, ScreenEvent, ScreenFrameHeader, ScreenOpen, ScreenReader,
        TouchAction,
    };
    use jidr_core::stream::{FLAG_KEYFRAME, TARGET_EMULATOR};

    use super::*;

    /// The `small-phone-5` profile's panel: the device's own size.
    pub(super) const PANEL: (u32, u32) = (720, 1280);

    /// A running emulator `P` on the small profile, the fake's screen its size.
    pub(super) async fn running(d: &TestDaemon, c: &Client) {
        d.backend.set_screen(PANEL.0, PANEL.1);
        c.call(
            "device.create",
            json!({ "name": "P", "image": "35", "profile": "small-phone-5" }),
        )
        .await
        .unwrap();
        c.run("device.start", json!({ "device": "P" }), |_| {})
            .await
            .unwrap();
    }

    pub(super) fn open(max_width: Option<u32>, max_height: Option<u32>) -> ScreenOpen {
        ScreenOpen {
            target: TARGET_EMULATOR.into(),
            device: "P".into(),
            max_width,
            max_height,
            fps: None,
            watch_only: false,
        }
    }

    /// The next frame, which must come within 10 s.
    pub(super) async fn frame(r: &mut ScreenReader) -> (ScreenFrameHeader, Vec<u8>) {
        match tokio::time::timeout(Duration::from_secs(10), r.next())
            .await
            .expect("a frame within 10 s")
            .unwrap()
        {
            ScreenEvent::Frame { header, bytes } => (header, bytes),
            ScreenEvent::Close(close) => panic!("closed: {close:?}"),
        }
    }

    /// The fake's input once it holds `count` events.
    pub(super) async fn inputs(d: &TestDaemon, count: usize) -> Vec<DeviceInput> {
        for _ in 0..200 {
            let events = d.backend.input_events();
            if events.len() >= count {
                return events;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "{} input events reached the device, expected {count}: {:?}",
            d.backend.input_events().len(),
            d.backend.input_events()
        );
    }

    pub(super) fn touch(action: TouchAction, x: f32, y: f32) -> InputEvent {
        InputEvent::Touch {
            action,
            pointer: 0,
            x,
            y,
        }
    }

    #[tokio::test]
    async fn screen_frames_arrive_with_their_headers_and_a_close_ends_the_stream() {
        let tmp = tempfile::tempdir().unwrap();
        let d = TestDaemon::start(tmp.path()).await.unwrap();
        let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
        running(&d, &c).await;

        let screen = c.open_screen(open(Some(90), Some(160))).await.unwrap();
        let info = screen.info().clone();
        assert_eq!(info.target, "emulator");
        assert_eq!(info.codec, "jpeg");
        assert_eq!((info.width, info.height), PANEL);
        assert!(!info.stream.is_empty());
        let (mut r, mut w) = screen.split();
        for seq in 1..=3 {
            let (header, bytes) = frame(&mut r).await;
            assert_eq!(header.seq, seq);
            assert_eq!(header.version, 1);
            assert_ne!(header.flags & FLAG_KEYFRAME, 0);
            assert_eq!(header.quarter, 0);
            // 720×1280 fitted into 90×160.
            assert_eq!((header.width, header.height), (90, 160));
            assert!(
                bytes.starts_with(&[0xFF, 0xD8]) && bytes.ends_with(&[0xFF, 0xD9]),
                "a whole JPEG without the prefix"
            );
            w.ack(header.seq).await.unwrap();
        }
        // The client's own connection still answers calls.
        assert!(c.call("device.list", json!({})).await.is_ok());

        w.close().await.unwrap();
        w.close().await.unwrap();
        assert!(w.ack(4).await.is_err());
        drop((r, w));
        wait_for_clients(&d, 1).await;
        drop(c);
        d.stop().await;
    }

    #[tokio::test]
    async fn screen_input_reaches_the_device_and_a_bad_touch_is_refused_unsent() {
        let tmp = tempfile::tempdir().unwrap();
        let d = TestDaemon::start(tmp.path()).await.unwrap();
        let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
        running(&d, &c).await;
        let (mut r, mut w) = c
            .open_screen(open(Some(90), Some(160)))
            .await
            .unwrap()
            .split();
        // A touch before the first frame has nothing to point at.
        let (first, _) = frame(&mut r).await;

        w.input(&touch(TouchAction::Down, 0.5, 0.5)).await.unwrap();
        w.input(&touch(TouchAction::Up, 0.5, 0.5)).await.unwrap();
        w.input(&InputEvent::Key {
            key: "Enter".into(),
            action: KeyAction::Press,
        })
        .await
        .unwrap();
        w.input(&InputEvent::Text { text: "hé".into() })
            .await
            .unwrap();
        // Pixels of scroll, 40 a notch: the emulator's 120 units a notch.
        w.input(&InputEvent::Wheel { dx: 0.0, dy: 40.0 })
            .await
            .unwrap();
        let bad = w
            .input(&touch(TouchAction::Move, 1.5, 0.5))
            .await
            .unwrap_err();
        assert_eq!(bad.code, ErrorCode::Usage, "{bad:?}");
        assert_eq!(
            inputs(&d, 5).await,
            [
                DeviceInput::Touch {
                    pointer: 0,
                    x: 360,
                    y: 640,
                    down: true
                },
                DeviceInput::Touch {
                    pointer: 0,
                    x: 360,
                    y: 640,
                    down: false
                },
                DeviceInput::Key {
                    key: "Enter".into(),
                    action: KeyAction::Press
                },
                DeviceInput::Text("hé".into()),
                DeviceInput::Wheel { dx: 0, dy: 120 },
            ]
        );
        // The refused touch never reached the daemon: the stream goes on.
        w.ack(first.seq).await.unwrap();
        let (next, _) = frame(&mut r).await;
        assert!(next.seq > first.seq);
        drop((r, w, c));
        d.stop().await;
    }

    #[tokio::test]
    async fn screen_resize_changes_the_frame_size() {
        let tmp = tempfile::tempdir().unwrap();
        let d = TestDaemon::start(tmp.path()).await.unwrap();
        let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
        running(&d, &c).await;
        // One side only: 100 wide, 1280 × 100 / 720 = 177 tall, cut to 176.
        let (mut r, mut w) = c.open_screen(open(Some(100), None)).await.unwrap().split();
        let (first, _) = frame(&mut r).await;
        assert_eq!((first.width, first.height), (100, 176));
        w.ack(first.seq).await.unwrap();

        // A side under 2 is refused before it is sent: the stream goes on.
        for (width, height) in [(0, 640), (360, 1)] {
            let e = w.resize(width, height).await.unwrap_err();
            assert_eq!(e.code, ErrorCode::Usage, "{e:?}");
        }
        w.resize(360, 640).await.unwrap();
        for _ in 0..10 {
            let (header, _) = frame(&mut r).await;
            w.ack(header.seq).await.unwrap();
            if header.width == 360 {
                assert_eq!(header.height, 640);
                drop((r, w, c));
                d.stop().await;
                return;
            }
            assert_eq!(header.width, 100, "only the old size or the new one");
        }
        panic!("no frame at the new size");
    }

    #[tokio::test]
    async fn a_refused_screen_open_comes_back_typed() {
        let tmp = tempfile::tempdir().unwrap();
        let d = TestDaemon::start(tmp.path()).await.unwrap();
        let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
        c.call("device.create", json!({ "name": "P", "image": "35" }))
            .await
            .unwrap();

        let stopped = c.open_screen(open(None, None)).await.unwrap_err();
        assert_eq!(stopped.code, ErrorCode::NotFound, "{stopped:?}");
        let adb = ScreenOpen {
            target: "adb".into(),
            ..open(None, None)
        };
        let bad = c.open_screen(adb).await.unwrap_err();
        assert_eq!(bad.code, ErrorCode::Usage, "{bad:?}");
        let zero = c.open_screen(open(Some(0), None)).await.unwrap_err();
        assert_eq!(zero.code, ErrorCode::Usage, "{zero:?}");
        assert!(c.call("device.list", json!({})).await.is_ok());
        drop(c);
        d.stop().await;
    }
}

#[cfg(unix)]
mod remote {
    use std::path::{Path, PathBuf};

    use jidr_client::hosts::Hosts;
    use jidr_client::ssh::SshOptions;
    use jidr_core::{Endpoint, JidrPaths};
    use jidr_testkit::{FakeSsh, install_fake_ssh, set_rules};
    use serde_json::Value;

    use super::*;

    const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

    /// A daemon and a client of host `mini` whose fake `ssh` bridges to it and
    /// appends a line to the returned log for every run.
    async fn remote_client(tmp: &Path) -> (TestDaemon, Client, PathBuf, PathBuf) {
        let d = TestDaemon::start(tmp).await.unwrap();
        let Endpoint::Unix(socket) = d.paths.endpoint() else {
            panic!("a Unix socket");
        };
        let ssh = install_fake_ssh(
            &tmp.join("bin"),
            FakeSsh::Bridge {
                socket: &socket,
                first_line: Some(DIAL),
                stop_file: None,
            },
        )
        .unwrap();
        let log = tmp.join("ssh.log");
        set_rules(
            &ssh,
            &json!([{
                "bridge": socket.to_string_lossy(),
                "bridge_first_line": DIAL,
                "log_args_to": log.to_string_lossy(),
            }]),
        )
        .unwrap();
        let paths = JidrPaths::under(tmp.join("client"));
        let mut hosts = Hosts::default();
        hosts.add("mini", "ssh://me@mini.local:2222").unwrap();
        hosts.save(&paths).unwrap();
        let opts = SshOptions {
            program: Some(ssh.clone()),
            ..Default::default()
        };
        let c = Client::connect_host_with(&paths, "mini", "test", &opts)
            .await
            .unwrap();
        (d, c, ssh, log)
    }

    fn runs(log: &Path) -> usize {
        std::fs::read_to_string(log).map_or(0, |t| t.lines().count())
    }

    #[tokio::test]
    async fn a_remote_stream_runs_its_own_ssh_and_dropping_it_ends_it() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let (d, c, _ssh, log) = remote_client(tmp.path()).await;
        let listener = emulator_with_adb(&d, &c).await;
        assert_eq!(runs(&log), 1, "the client's own ssh");

        echo_and_end(&c, &d, &listener).await;
        assert_eq!(runs(&log), 2, "the stream's own ssh");

        // Dropping a stream that is still open kills its ssh: the daemon
        // sees the connection go.
        let stream = c.open_stream(adb_params("E")).await.unwrap();
        let (_adb, _) = listener.accept().await.unwrap();
        assert_eq!(runs(&log), 3);
        wait_for_clients(&d, 2).await;
        drop(stream);
        wait_for_clients(&d, 1).await;
        assert!(c.call("device.list", json!({})).await.is_ok());
        drop(c);
        d.stop().await;
    }

    #[tokio::test]
    async fn a_remote_refusal_is_typed_and_a_broken_stream_names_the_host() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let (d, c, _ssh, _log) = remote_client(tmp.path()).await;
        c.call("device.create", json!({ "name": "S", "image": "35" }))
            .await
            .unwrap();
        let stopped = c.open_stream(adb_params("S")).await.unwrap_err();
        assert_eq!(stopped.code, ErrorCode::NotFound, "{stopped:?}");

        let listener = emulator_with_adb(&d, &c).await;
        let (mut reader, _writer) = c.open_stream(adb_params("E")).await.unwrap().split();
        let (adb, _) = listener.accept().await.unwrap();
        // The daemon stopping ends the stream with a close or a broken
        // connection; either way a read never hangs.
        d.stop().await;
        drop(adb);
        match tokio::time::timeout(Duration::from_secs(10), reader.next())
            .await
            .expect("a read must not hang")
        {
            Ok(StreamEvent::Close(_)) => {}
            Ok(other) => panic!("{other:?}"),
            Err(e) => assert!(e.message.contains("mini"), "{e:?}"),
        }
    }

    /// A server older than streams: it says hello and has no `stream.open`.
    #[tokio::test]
    async fn an_older_server_without_stream_open_is_a_daemon_stale_error() {
        use jidr_core::rpc::PROTOCOL_VERSION;
        use tokio::io::{AsyncBufReadExt, BufReader};
        use tokio::net::UnixListener;

        let tmp = jidr_testkit::short_tempdir().unwrap();
        let socket = tmp.path().join("old.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((conn, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let (r, mut w) = conn.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) else {
                            continue;
                        };
                        let Some(id) = req.get("id") else { continue };
                        let reply = if req["method"] == "hello" {
                            json!({ "jsonrpc": "2.0", "id": id, "result": {
                                "version": "0.11.0", "protocol": PROTOCOL_VERSION, "pid": 1
                            }})
                        } else {
                            json!({ "jsonrpc": "2.0", "id": id, "error": {
                                "code": -32601,
                                "message": format!("unknown method {}", req["method"].as_str().unwrap_or_default())
                            }})
                        };
                        if w.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });

        let ssh = install_fake_ssh(
            &tmp.path().join("bin"),
            FakeSsh::Bridge {
                socket: &socket,
                first_line: Some(DIAL),
                stop_file: None,
            },
        )
        .unwrap();
        let paths = JidrPaths::under(tmp.path().join("client"));
        let mut hosts = Hosts::default();
        hosts.add("old", "ssh://me@old.local").unwrap();
        hosts.save(&paths).unwrap();
        let opts = SshOptions {
            program: Some(ssh),
            ..Default::default()
        };
        let c = Client::connect_host_with(&paths, "old", "test", &opts)
            .await
            .unwrap();

        let e = c.open_stream(adb_params("E")).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::DaemonStale, "{e:?}");
        let data = e.data.unwrap();
        assert_eq!(data["remote"], true);
        assert_eq!(data["server_too_old"], true);
        assert_eq!(data["command"], "stream.open");
        assert_eq!(data["server_version"], "0.11.0");
        assert_eq!(data["needs_version"], "0.12.0");
    }

    #[tokio::test]
    async fn a_remote_screen_streams_frames_and_input_and_a_broken_link_names_the_host() {
        use jidr_client::stream::{ScreenEvent, TouchAction};

        let tmp = jidr_testkit::short_tempdir().unwrap();
        let (d, c, ssh, log) = remote_client(tmp.path()).await;
        super::screen::running(&d, &c).await;
        // Only an ssh started from now on (the screen's) watches `stop`.
        let Endpoint::Unix(socket) = d.paths.endpoint() else {
            panic!("a Unix socket");
        };
        let stop = tmp.path().join("stop");
        set_rules(
            &ssh,
            &json!([{
                "bridge": socket.to_string_lossy(),
                "bridge_first_line": DIAL,
                "log_args_to": log.to_string_lossy(),
                "stop_file": stop.to_string_lossy(),
            }]),
        )
        .unwrap();

        let screen = c
            .open_screen(super::screen::open(Some(90), Some(160)))
            .await
            .unwrap();
        assert_eq!(runs(&log), 2, "the screen's own ssh");
        let info = screen.info();
        assert_eq!(
            (info.codec.as_str(), info.width, info.height),
            ("jpeg", super::screen::PANEL.0, super::screen::PANEL.1)
        );
        let (mut r, mut w) = screen.split();
        let (first, bytes) = super::screen::frame(&mut r).await;
        assert_eq!((first.seq, first.width, first.height), (1, 90, 160));
        assert!(bytes.starts_with(&[0xFF, 0xD8]));
        w.ack(first.seq).await.unwrap();
        w.input(&super::screen::touch(TouchAction::Down, 0.25, 0.5))
            .await
            .unwrap();
        w.input(&super::screen::touch(TouchAction::Up, 0.25, 0.5))
            .await
            .unwrap();
        assert_eq!(super::screen::inputs(&d, 2).await.len(), 2);

        // The screen's ssh dies: the next read names the host, and the
        // stream doesn't reconnect.
        std::fs::write(&stop, b"").unwrap();
        let e = loop {
            match tokio::time::timeout(Duration::from_secs(10), r.next())
                .await
                .expect("a read must not hang")
            {
                Ok(ScreenEvent::Frame { .. }) => {}
                Ok(close) => panic!("{close:?}"),
                Err(e) => break e,
            }
        };
        assert_eq!(e.code, ErrorCode::Unexpected, "{e:?}");
        assert!(jidr_client::is_lost(&e), "{e:?}");
        assert_eq!(e.data.as_ref().unwrap()["host"], "mini");
        assert!(e.message.contains("mini"), "{e:?}");
        // The client's own connection is untouched.
        assert!(c.call("device.list", json!({})).await.is_ok());
        assert_eq!(runs(&log), 2, "no new ssh for the broken screen");
        drop((r, w, c));
        d.stop().await;
    }

    /// A server of release `version` behind the fake `ssh` of host `old`:
    /// it says hello and answers every other request with `refusal` (a
    /// JSON-RPC error object).
    async fn refusing_server(dir: &Path, version: &'static str, refusal: Value) -> Client {
        use jidr_core::rpc::PROTOCOL_VERSION;
        use tokio::io::{AsyncBufReadExt, BufReader};
        use tokio::net::UnixListener;

        std::fs::create_dir_all(dir).unwrap();
        let socket = dir.join("old.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((conn, _)) = listener.accept().await else {
                    return;
                };
                let refusal = refusal.clone();
                tokio::spawn(async move {
                    let (r, mut w) = conn.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let Ok(req) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        let Some(id) = req.get("id") else { continue };
                        let reply = if req["method"] == "hello" {
                            json!({ "jsonrpc": "2.0", "id": id, "result": {
                                "version": version, "protocol": PROTOCOL_VERSION, "pid": 1
                            }})
                        } else {
                            json!({ "jsonrpc": "2.0", "id": id, "error": refusal })
                        };
                        if w.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let ssh = install_fake_ssh(
            &dir.join("bin"),
            FakeSsh::Bridge {
                socket: &socket,
                first_line: Some(DIAL),
                stop_file: None,
            },
        )
        .unwrap();
        let paths = JidrPaths::under(dir.join("client"));
        let mut hosts = Hosts::default();
        hosts.add("old", "ssh://me@old.local").unwrap();
        hosts.save(&paths).unwrap();
        let opts = SshOptions {
            program: Some(ssh),
            ..Default::default()
        };
        Client::connect_host_with(&paths, "old", "test", &opts)
            .await
            .unwrap()
    }

    /// An older server refuses `codecs` before it reads `kind`, or has no
    /// `stream.open` at all: either way the client says it is too old.
    #[tokio::test]
    async fn an_older_server_refusing_a_screen_open_is_a_daemon_stale_error() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let cases = [
            (
                "fields",
                json!({
                    "code": -32602,
                    "message": "invalid params: unknown field `codecs`, expected one of `kind`, `target`, `device`, `command`, `tty`, `rows`, `cols`",
                    "data": { "code": "usage" },
                }),
                "unknown field `codecs`",
            ),
            (
                "method",
                json!({ "code": -32601, "message": "unknown method stream.open" }),
                "unknown method",
            ),
        ];
        for (dir, refusal, said) in cases {
            let c = refusing_server(&tmp.path().join(dir), "0.11.0", refusal).await;
            let e = c
                .open_screen(super::screen::open(Some(400), Some(400)))
                .await
                .unwrap_err();
            assert_eq!(e.code, ErrorCode::DaemonStale, "{e:?}");
            assert!(e.message.contains("screen streams"), "{e:?}");
            assert!(e.message.contains(said), "{e:?}");
            let data = e.data.unwrap();
            assert_eq!(data["remote"], true);
            assert_eq!(data["server_too_old"], true);
            assert_eq!(data["command"], "stream.open.screen");
            assert_eq!(data["server_version"], "0.11.0");
            assert_eq!(data["needs_version"], "0.12.0");
        }
    }

    /// A server with screen streams: its refusals stay what they are.
    #[tokio::test]
    async fn a_screen_refusal_from_a_current_server_stays_typed() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let refusal = json!({
            "code": -32000,
            "message": "no device named 'P'",
            "data": { "code": "not_found" },
        });
        let c = refusing_server(tmp.path(), "0.12.0", refusal).await;
        let e = c
            .open_screen(super::screen::open(None, None))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
    }

    /// A server built from a checkout before the release still says
    /// 0.11.0: a refusal that isn't an older server's stays typed.
    #[tokio::test]
    async fn a_screen_not_found_from_a_server_saying_0_11_0_stays_typed() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let refusal = json!({
            "code": -32000,
            "message": "no device named 'Pixl'",
            "data": { "code": "not_found" },
        });
        let c = refusing_server(tmp.path(), "0.11.0", refusal).await;
        let e = c
            .open_screen(super::screen::open(None, None))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
        assert!(e.message.contains("no device named 'Pixl'"), "{e:?}");
    }
}
