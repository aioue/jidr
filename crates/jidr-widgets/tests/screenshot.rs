//! `media.screenshot` of a display that is off, offline: a daemon with the
//! fake backend and an emulator that answers with an empty image.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use jidr_client::Client;
use jidr_daemon::testing::TestDaemon;
use serde_json::json;

/// One HTTP/2 frame.
fn frame(s: &mut TcpStream, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
    let mut f = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    f.extend([kind, flags]);
    f.extend(stream.to_be_bytes());
    f.extend(payload);
    let _ = s.write_all(&f);
}

/// Just enough gRPC: every call is answered with an empty message, which is
/// an `Image` without pixels.
fn answer_empty(mut s: TcpStream) {
    const DATA: u8 = 0;
    const HEADERS: u8 = 1;
    const SETTINGS: u8 = 4;
    const END_STREAM: u8 = 1;
    const END_HEADERS: u8 = 4;
    let mut preface = [0; 24];
    if s.read_exact(&mut preface).is_err() {
        return;
    }
    frame(&mut s, SETTINGS, 0, 0, &[]);
    let mut head = [0; 9];
    while s.read_exact(&mut head).is_ok() {
        let len = u32::from_be_bytes([0, head[0], head[1], head[2]]);
        let stream = u32::from_be_bytes([head[5], head[6], head[7], head[8]]);
        let mut payload = vec![0; len as usize];
        if s.read_exact(&mut payload).is_err() {
            return;
        }
        let (kind, flags) = (head[3], head[4]);
        if kind == SETTINGS && flags & 1 == 0 {
            frame(&mut s, SETTINGS, 1, 0, &[]);
        }
        // The request is complete.
        if kind == DATA && flags & END_STREAM != 0 {
            // HPACK: `:status 200`, then literal `content-type`.
            let mut headers = vec![0x88, 0x0f, 0x10, 16];
            headers.extend(b"application/grpc");
            frame(&mut s, HEADERS, END_HEADERS, stream, &headers);
            // Not compressed, zero bytes long.
            frame(&mut s, DATA, 0, stream, &[0; 5]);
            let mut trailers = vec![0, 11];
            trailers.extend(b"grpc-status");
            trailers.extend([1, b'0']);
            frame(&mut s, HEADERS, END_HEADERS | END_STREAM, stream, &trailers);
        }
    }
}

/// Regression: only `inline` checked for the empty image; the other form
/// saved a 0-byte file and reported success.
#[tokio::test]
async fn a_display_that_is_off_is_an_error_and_saves_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            std::thread::spawn(|| answer_empty(s));
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_with_providers(tmp.path(), vec![jidr_widgets::provider()])
        .await
        .unwrap();
    d.backend.set_grpc_port(port);
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    c.call("device.create", json!({ "name": "P", "image": "35" }))
        .await
        .unwrap();
    c.run("device.start", json!({ "device": "P" }), |_| {})
        .await
        .unwrap();

    let path = tmp.path().join("shot.png");
    for params in [
        json!({ "device": "P", "path": path }),
        json!({ "device": "P", "inline": true }),
    ] {
        let e = c.call("media.screenshot", params).await.unwrap_err();
        assert!(e.message.contains("display is off"), "{}", e.message);
    }
    assert!(!path.exists());
    d.stop().await;
}
