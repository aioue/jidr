//! The WebM recording loop (`media::webm`, used off macOS) against a fake
//! emulator console.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use async_trait::async_trait;
use jidr_core::provider::{CallCtx, DaemonContext, DeviceUpdate};
use jidr_core::{Cancel, ConnectInfo, Device, ImageRef, JidrError, JidrPaths, JidrResult};
use jidr_widgets::device::Target;
use jidr_widgets::media::webm;
use serde_json::{Value, json};
use uuid::Uuid;

/// A daemon whose device has stopped. `record` asks nothing else of it.
struct Stopped(JidrPaths);

#[async_trait]
impl DaemonContext for Stopped {
    fn paths(&self) -> &JidrPaths {
        &self.0
    }
    fn adb_path(&self) -> JidrResult<PathBuf> {
        Err(JidrError::usage("unused"))
    }
    async fn device(&self, _: &str) -> JidrResult<Device> {
        Err(JidrError::usage("unused"))
    }
    async fn devices(&self) -> Vec<Device> {
        Vec::new()
    }
    async fn connect_info(&self, _: Uuid) -> JidrResult<ConnectInfo> {
        Err(JidrError::not_found("device is not running"))
    }
    async fn save_snapshot(&self, _: Uuid, _: &str) -> JidrResult<()> {
        Err(JidrError::usage("unused"))
    }
    async fn load_snapshot(&self, _: Uuid, _: &str) -> JidrResult<()> {
        Err(JidrError::usage("unused"))
    }
    async fn update_device(&self, _: Uuid, _: DeviceUpdate) -> JidrResult<Device> {
        Err(JidrError::usage("unused"))
    }
    async fn start_device(&self, _: Uuid, _: bool, _: &Cancel) -> JidrResult<Device> {
        Err(JidrError::usage("unused"))
    }
    async fn stop_device(&self, _: Uuid) -> JidrResult<Device> {
        Err(JidrError::usage("unused"))
    }
    async fn shut_down_device(&self, _: Uuid) -> JidrResult<Device> {
        Err(JidrError::usage("unused"))
    }
    fn emit(&self, _: &str, _: Value) {}
}

/// Answers `OK` to every console command, and writes the file that
/// `screenrecord start` names.
fn fake_console() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let _ = s.write_all(b"OK\r\n");
            let mut lines = BufReader::new(s.try_clone().unwrap()).lines();
            while let Some(Ok(line)) = lines.next() {
                if line.starts_with("screenrecord start") {
                    let file = line.split_whitespace().last().unwrap();
                    std::fs::write(file, b"webm").unwrap();
                }
                let _ = s.write_all(b"OK\r\n");
            }
        }
    });
    port
}

/// Regression: the loop saw only cancel, stop and the time limit, so it ran on
/// after its device had stopped and reported the whole limit as the length.
#[tokio::test]
async fn a_recording_ends_when_its_device_stops() {
    let tmp = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let device: Device = serde_json::from_value(json!({
        "id": id,
        "name": "P",
        "avd": "p",
        "profile": "small-phone-5",
        "image": ImageRef::new(35, "google_apis", "x86_64"),
        "sdk_root": tmp.path(),
        "created_at": "2026-01-01T00:00:00Z",
    }))
    .unwrap();
    let t = Target {
        device,
        info: ConnectInfo {
            device: id,
            grpc_endpoint: String::new(),
            // Nothing listens there: the size is reported as 0×0.
            grpc_port: 1,
            grpc_token: "t".into(),
            adb_serial: "emulator-5554".into(),
            adb_path: PathBuf::from("adb"),
            console_port: fake_console(),
        },
    };
    let ctx = CallCtx::new(Arc::new(Stopped(JidrPaths::under(tmp.path().join("j")))));
    let path = tmp.path().join("out.webm");
    let stop = Arc::new(AtomicBool::new(false));
    let v = webm::record(&ctx, &t, &path, 30, Duration::from_secs(8), stop)
        .await
        .unwrap();
    assert!(v["duration_s"].as_f64().unwrap() < 4.0, "{v}");
    assert!(path.exists());
}
