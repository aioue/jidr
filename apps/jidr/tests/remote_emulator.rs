//! A real emulator behind a server daemon, driven from a "laptop" through the
//! fake `ssh` that runs the real `jidr daemon dial` (D53, #136): install an
//! APK, `input tap`, an inline screenshot, a screenshot downloaded to a local
//! path and a `pull`, all with `--host`. AVDs live in a temp dir (D38); the
//! SDKs are only read.
#![cfg(all(feature = "emulator", unix))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use jidr_backend::testing::{AvdGuard, kill_orphans, unique_avd};
use jidr_core::{ImageRef, JidrPaths};
use jidr_daemon::{Daemon, DaemonConfig};
use jidr_testkit::{FakeSsh, install_fake_ssh};
use serde_json::{Value, json};

const JIDR: &str = env!("CARGO_BIN_EXE_jidr");
/// Device names start with this, so orphans of killed runs can be found.
const PREFIX: &str = "jdrh";
const PNG_BASE64: &str = "iVBORw0KGgo";
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap())
}

/// `JIDR_TEST_SDK`, else Android Studio's default as the daemon's emulator
/// tests have it (`crates/jidr-daemon/tests/common/emulator.rs`; this file is
/// unix-only, so it has no Windows branch).
fn test_sdk() -> PathBuf {
    std::env::var_os("JIDR_TEST_SDK")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("Library/Android/sdk"))
}

/// `JIDR_TEST_IMAGE`, default API 35 `google_apis` for the host ABI.
fn test_image() -> ImageRef {
    let abi = jidr_sdk::host::host_abi();
    let pkg = std::env::var("JIDR_TEST_IMAGE")
        .unwrap_or_else(|_| format!("system-images;android-35;google_apis;{abi}"));
    ImageRef::parse_package(&pkg).unwrap()
}

/// Where the test image is installed: the test SDK, or else the user's Jidr SDK.
fn image_dir(image: &ImageRef) -> Option<PathBuf> {
    let jidr_sdk = home().join("Library/Application Support/Jidr/sdk");
    [test_sdk(), jidr_sdk]
        .into_iter()
        .map(|root| root.join(image.sysdir()))
        .find(|d| d.join("system.img").is_file())
}

/// Builds the hello app (`jidr-widgets`' tests/fixtures/build-hello-apk.sh).
fn build_hello(dir: &Path) -> PathBuf {
    let out = dir.join("hello.apk");
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/jidr-widgets/tests/fixtures/build-hello-apk.sh");
    let st = Command::new("bash")
        .arg(script)
        .arg(&out)
        .arg("hello")
        .status()
        .unwrap();
    assert!(st.success(), "building the hello app failed");
    out
}

/// The laptop: runs `jidr --json --host rig <args>` with its own `JIDR_HOME`
/// and the fake `ssh`.
struct Laptop {
    home: PathBuf,
    ssh: PathBuf,
}

impl Laptop {
    fn run(&self, args: &[&str]) -> Value {
        let out = Command::new(JIDR)
            .arg("--json")
            .args(args)
            .env("JIDR_HOME", &self.home)
            .env("JIDR_SSH", &self.ssh)
            .env("JIDR_DAEMON_BIN", "/nonexistent/jidr")
            .env_remove("JIDR_HOST")
            .env_remove("JIDR_RESTART_STALE")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let v: Value = serde_json::from_str(stdout.lines().last().unwrap_or("null"))
            .unwrap_or_else(|e| {
                panic!(
                    "{args:?}: bad JSON {stdout:?} ({e}); stderr {}",
                    String::from_utf8_lossy(&out.stderr)
                )
            });
        assert!(
            out.status.success() && v["ok"] == true,
            "{args:?} → {v}; stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
        v["result"].clone()
    }

    /// `jidr --host rig <args>`.
    fn on_rig(&self, args: &[&str]) -> Value {
        let mut all = vec!["--host", "rig"];
        all.extend_from_slice(args);
        self.run(&all)
    }
}

#[test]
fn remote_emulator() {
    kill_orphans(PREFIX);
    let image = test_image();
    let dir = image_dir(&image).unwrap_or_else(|| panic!("{} is not installed", image.package()));
    // Short root: the socket path must stay under 104 bytes.
    let tmp = tempfile::Builder::new()
        .prefix("jd")
        .tempdir_in("/tmp")
        .unwrap();
    let server_home = tmp.path().join("server");
    let paths = JidrPaths::under(&server_home);
    if !dir.starts_with(test_sdk()) {
        let link = paths.sdk().join(image.sysdir());
        let link = PathBuf::from(link.to_string_lossy().trim_end_matches('/'));
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&dir, link).unwrap();
    }

    // The server: an in-process daemon in server mode on the real backend.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let daemon = Daemon::builder(
        DaemonConfig {
            paths: paths.clone(),
            studio_sdk: Some(test_sdk()),
            idle_timeout: None,
            sdk_repo: None,
        },
        Arc::new(jidr_backend::AospBackend::new()),
    )
    .server(true)
    .provider(jidr_widgets::provider())
    .build()
    .unwrap();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let serving = rt.spawn(daemon.serve(async {
        let _ = stop_rx.await;
    }));
    rt.block_on(async {
        while !paths.endpoint().exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });

    // The fake `ssh` runs the real `jidr daemon dial` against the server's home.
    let ssh_home = tmp.path().join("home");
    let ssh = install_fake_ssh(
        &tmp.path().join("bin"),
        FakeSsh::Exec {
            program: Path::new(JIDR),
            args: &["daemon", "dial"],
            env: &[
                ("JIDR_HOME", server_home.to_str().unwrap()),
                ("HOME", ssh_home.to_str().unwrap()),
                ("JIDR_DAEMON_BIN", "/nonexistent/jidr"),
                ("SSH_CLIENT", "10.0.0.2 5000 22"),
                ("SSH_CONNECTION", "10.0.0.2 5000 10.0.0.1 22"),
            ],
        },
    )
    .unwrap();
    let laptop = Laptop {
        home: tmp.path().join("laptop"),
        ssh,
    };
    laptop.run(&["remote", "add", "rig", "ssh://me@rig.example"]);

    // A per-process device name and a guard that kills its emulator however
    // the test ends.
    let name = unique_avd(&format!("{PREFIX}_phone"));
    let created = laptop.on_rig(&[
        "device",
        "create",
        &name,
        "--image",
        &image.package(),
        "--profile",
        "small-phone-5",
        "--root",
        "none",
    ]);
    let _guard = AvdGuard::new(created["avd"].as_str().unwrap_or(&name));
    laptop.on_rig(&["device", "start", &name]);

    // Install: the APK is uploaded to the server and installed from there.
    let apk = build_hello(tmp.path());
    laptop.on_rig(&["install", &name, apk.to_str().unwrap()]);
    laptop.on_rig(&[
        "call",
        "app.launch",
        &json!({ "device": name, "package": "ly.jidr.hello" }).to_string(),
    ]);

    // Input.
    laptop.on_rig(&["input", "tap", &name, "100", "100"]);

    // An inline screenshot comes back in the answer.
    let inline = laptop.on_rig(&[
        "call",
        "media.screenshot",
        &json!({ "device": name, "inline": true, "max_size": 256 }).to_string(),
    ]);
    assert!(
        inline["png"].as_str().unwrap().starts_with(PNG_BASE64),
        "{inline}"
    );

    // A screenshot with a path is downloaded to this machine.
    let shot = tmp.path().join("shot.png");
    laptop.on_rig(&["screenshot", &name, "-o", shot.to_str().unwrap()]);
    assert!(std::fs::read(&shot).unwrap().starts_with(PNG_MAGIC));

    // A pull is downloaded too.
    let hosts = tmp.path().join("hosts");
    laptop.on_rig(&["pull", &name, "/system/etc/hosts", hosts.to_str().unwrap()]);
    assert!(
        std::fs::read_to_string(&hosts)
            .unwrap()
            .contains("localhost"),
        "the pulled file is not the device's hosts file"
    );

    // Clean up: the device and its AVD (in the server's temp home).
    laptop.on_rig(&["device", "stop", &name]);
    laptop.on_rig(&["device", "delete", &name, "--yes"]);
    let _ = stop_tx.send(());
    let _ = rt.block_on(serving);
}
