//! `jidr-adb` against a fake `adb` (`jidr-testkit`): argument passing,
//! output parsing and error classification without a real device.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jidr_adb::{Adb, InstallOptions};
use jidr_core::ErrorCode;
use jidr_testkit::{Call, Reply, install_fake_fn};

/// adb as it answers for two emulators: `emulator-9999` doesn't exist and
/// `emulator-5556` can't run adbd as root. Every call lands in `calls.log`.
fn answer(dir: &Path, call: &Call, reply: &mut Reply) -> i32 {
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("calls.log"))
        .unwrap();
    writeln!(log, "{}", call.line()).unwrap();
    let serial = call.serial().unwrap_or_default();
    if serial == "emulator-9999" {
        reply.err("error: device 'emulator-9999' not found\n");
        return 1;
    }
    let (a1, a2) = (call.arg(1), call.arg(2));
    match call.arg(0) {
        "version" => reply.out("Android Debug Bridge version 1.0.41\n"),
        "devices" => {
            reply.out("List of devices attached\nemulator-5554\tdevice\nemulator-5556\toffline\n\n")
        }
        "shell" => match a1 {
            "getprop sys.boot_completed" => reply.out("1\n"),
            "exit 3" => {
                reply.out("partial\n");
                return 3;
            }
            cmd => reply.out(format!("ran: {cmd}\n")),
        },
        "install" | "install-multiple" => {
            let apk = call.rest().last().map(String::as_str).unwrap_or_default();
            reply.out("Performing Streamed Install\n");
            if apk.contains("bad-sig") {
                reply.err(format!("adb: failed to install {apk}: Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: Existing package signatures do not match]\n"));
                return 1;
            }
            if call.rest().iter().any(|a| a.contains("needs-splits")) {
                reply.err(format!("adb: failed to install {apk}: Failure [INSTALL_FAILED_MISSING_SPLIT: Missing split for com.example]\n"));
                return 1;
            }
            reply.out("Success\n");
        }
        "uninstall" => reply.out("Success\n"),
        "push" => reply.out(format!("{a1}: 1 file pushed\n")),
        "pull" => {
            std::fs::write(a2, "").unwrap();
            reply.out(format!("{a1}: 1 file pulled\n"));
        }
        "root" if serial == "emulator-5556" => {
            reply.out("adbd cannot run as root in production builds\n");
            return 1;
        }
        "root" => reply.out("restarting adbd as root\n"),
        "unroot" => reply.out("restarting adbd as non root\n"),
        "connect" => reply.out(format!("connected to {a1}\n")),
        "logcat" => match a1 {
            "-d" => reply.out("D/tag: one\nD/tag: two\n"),
            "-c" => {}
            _ => {
                reply.out("I/live: a\nI/live: b\n");
                reply.wait(Duration::from_secs(30));
            }
        },
        "slow" => {
            reply.wait(Duration::from_secs(10));
        }
        other => {
            reply.err(format!("unknown command {other}\n"));
            return 1;
        }
    }
    0
}

fn fake() -> (tempfile::TempDir, Adb) {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().to_path_buf();
    let bin = install_fake_fn(dir.path(), "adb", move |call, reply| {
        answer(&d, call, reply)
    })
    .unwrap();
    (dir, Adb::new(bin))
}

fn calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn devices_and_version() {
    let (_d, adb) = fake();
    assert!(adb.version().await.unwrap().contains("1.0.41"));
    let devs = adb.devices().await.unwrap();
    assert_eq!(devs.len(), 2);
    assert_eq!(devs[1].state, "offline");
}

#[tokio::test]
async fn shell_passes_serial_and_exit_codes() {
    let (dir, adb) = fake();
    let dev = adb.device("emulator-5554");
    assert_eq!(dev.getprop("sys.boot_completed").await.unwrap(), "1");
    assert_eq!(
        dev.shell_status("exit 3").await.unwrap(),
        (3, "partial\n".into())
    );
    assert_eq!(dev.shell("exit 3").await.unwrap_err().code, ErrorCode::Sdk);
    assert!(
        calls(dir.path())
            .iter()
            .any(|c| c == "-s emulator-5554 shell getprop sys.boot_completed")
    );
}

#[tokio::test]
async fn missing_device_is_not_found() {
    let (_d, adb) = fake();
    let err = adb.device("emulator-9999").shell("id").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound, "{err}");
    let err = adb
        .device("emulator-9999")
        .shell_status("id")
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound, "{err}");
}

#[tokio::test]
async fn install_success_and_signature_mismatch() {
    let (dir, adb) = fake();
    let dev = adb.device("emulator-5554");
    let opts = InstallOptions {
        replace: true,
        grant_permissions: true,
        downgrade: false,
    };
    dev.install(Path::new("/tmp/app.apk"), opts).await.unwrap();
    assert!(
        calls(dir.path())
            .iter()
            .any(|c| c.ends_with("install -r -g /tmp/app.apk"))
    );

    let err = dev
        .install(Path::new("/tmp/bad-sig.apk"), InstallOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Sdk);
    let data = err.data.unwrap();
    assert_eq!(data["reason"], "INSTALL_FAILED_UPDATE_INCOMPATIBLE");
    assert_eq!(data["signature_mismatch"], true);
    assert_eq!(data["detail"], "Existing package signatures do not match");
    assert!(
        err.message.contains("signatures do not match"),
        "{}",
        err.message
    );
    // Not replacing must say so: Android replaces by default.
    assert!(
        calls(dir.path())
            .iter()
            .any(|c| c.ends_with("install -R /tmp/bad-sig.apk"))
    );
    dev.uninstall("com.example").await.unwrap();
}

/// Android 8.1's `pm` has no `-R`: it doesn't replace unless told to.
#[tokio::test]
async fn not_replacing_works_on_an_android_without_the_flag() {
    let dir = tempfile::tempdir().unwrap();
    let bin = install_fake_fn(dir.path(), "adb", |call, reply| {
        let args = call.rest();
        if args.iter().any(|a| a == "-R") {
            reply.err("Exception occurred while executing:\njava.lang.IllegalArgumentException: Unknown option -R\n");
            return 1;
        }
        if args.iter().any(|a| a.contains("installed")) {
            reply.err("adb: failed to install /tmp/installed.apk: Failure [INSTALL_FAILED_ALREADY_EXISTS: Attempt to re-install com.example without first uninstalling.]\n");
            return 1;
        }
        reply.out("Success\n");
        0
    })
    .unwrap();
    let adb = Adb::new(bin);
    let opts = InstallOptions::default();
    adb.install(Path::new("/tmp/new.apk"), opts).await.unwrap();
    let err = adb
        .install(Path::new("/tmp/installed.apk"), opts)
        .await
        .unwrap_err();
    assert_eq!(err.data.unwrap()["reason"], "INSTALL_FAILED_ALREADY_EXISTS");
}

#[tokio::test]
async fn splits_install_in_one_session_after_the_base() {
    let (dir, adb) = fake();
    let dev = adb.device("emulator-5554");
    let opts = InstallOptions {
        replace: true,
        ..Default::default()
    };
    let splits = ["/tmp/config.arm64_v8a.apk", "/tmp/config.en.apk"].map(PathBuf::from);
    dev.install_with_splits(Path::new("/tmp/base.apk"), &splits, opts)
        .await
        .unwrap();
    assert!(calls(dir.path()).iter().any(|c| c.ends_with(
        "install-multiple -r /tmp/base.apk /tmp/config.arm64_v8a.apk /tmp/config.en.apk"
    )));
}

#[tokio::test]
async fn a_base_without_its_splits_says_what_is_missing() {
    let (_dir, adb) = fake();
    let err = adb
        .device("emulator-5554")
        .install(
            Path::new("/tmp/needs-splits.apk"),
            InstallOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Sdk);
    assert!(
        err.message.contains("INSTALL_FAILED_MISSING_SPLIT")
            && err.message.contains("together with its splits"),
        "{err}"
    );
    assert_eq!(err.data.unwrap()["reason"], "INSTALL_FAILED_MISSING_SPLIT");
}

#[tokio::test]
async fn push_pull() {
    let (dir, adb) = fake();
    let dev = adb.device("emulator-5554");
    dev.push(Path::new("/tmp/f.txt"), "/sdcard/Download/")
        .await
        .unwrap();
    let local: PathBuf = dir.path().join("pulled.txt");
    dev.pull("/sdcard/x.txt", &local).await.unwrap();
    assert!(local.exists());
}

#[tokio::test]
async fn root_unroot_and_production_builds() {
    let (_d, adb) = fake();
    adb.device("emulator-5554").root().await.unwrap();
    adb.device("emulator-5554").unroot().await.unwrap();
    let err = adb.device("emulator-5556").root().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::RootFailed, "{err}");
}

#[tokio::test]
async fn logcat_dump_clear_follow() {
    let (_d, adb) = fake();
    let dev = adb.device("emulator-5554");
    assert_eq!(dev.logcat_dump(&[]).await.unwrap().lines().count(), 2);
    dev.logcat_clear().await.unwrap();
    let mut s = dev.logcat_follow(&["-v", "brief"]).unwrap();
    assert_eq!(s.lines.recv().await.unwrap(), "I/live: a");
    assert_eq!(s.lines.recv().await.unwrap(), "I/live: b");
    s.stop().await;
}

/// Regression: the first line that wasn't UTF-8 ended the follow.
#[tokio::test]
async fn logcat_follow_goes_on_after_a_line_that_is_not_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let bin = install_fake_fn(dir.path(), "adb", |_, reply| {
        reply.out(b"I/a: one\nI/a: \xff\xfe\r\n\nI/a: last");
        0
    })
    .unwrap();
    let mut s = Adb::new(bin).logcat_follow(&[]).unwrap();
    let mut lines = Vec::new();
    while let Some(l) = s.lines.recv().await {
        lines.push(l);
    }
    assert_eq!(
        lines,
        ["I/a: one", "I/a: \u{fffd}\u{fffd}", "", "I/a: last"]
    );
}

#[tokio::test]
async fn connect_and_wait_for_device() {
    let (_d, adb) = fake();
    adb.connect("127.0.0.1:5585").await.unwrap();
    adb.device("emulator-5554")
        .wait_for_device(Duration::from_secs(2))
        .await
        .unwrap();
    let err = adb
        .device("emulator-5556")
        .wait_for_device(Duration::from_millis(600))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::BootTimeout);
    assert_eq!(
        adb.wait_for_device(Duration::from_secs(1))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Usage
    );
}

#[tokio::test]
async fn timeouts_and_missing_binary() {
    let (_d, adb) = fake();
    let err = adb
        .with_timeout(Duration::from_millis(300))
        .run(&["slow"])
        .await
        .unwrap_err();
    assert!(err.message.contains("timed out"), "{err}");
    let err = Adb::new("/nonexistent/adb").version().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Sdk);
}

const NULL_ROOT: &str = "ERROR: null root node returned by UiTestAutomationBridge.\n";
const NOT_IDLE: &str = "ERROR: could not get idle state.\n";
const TREE: &str = "<?xml version='1.0'?><hierarchy rotation=\"0\"/>";

/// A device whose first `failures` UI dumps print `error`, and how many dumps
/// it was asked for. As seen on API 33, a failed `uiautomator` exits 0, so `cat`
/// decides: it fails if the command removed the previous dump, else it prints
/// that old tree.
fn fake_ui(failures: usize, error: &'static str) -> (tempfile::TempDir, Adb, Arc<AtomicUsize>) {
    let dir = tempfile::tempdir().unwrap();
    let dumps = Arc::new(AtomicUsize::new(0));
    let count = dumps.clone();
    let bin = install_fake_fn(dir.path(), "adb", move |call, reply| {
        let cmd = call.arg(1);
        assert!(cmd.contains("uiautomator dump '/sdcard/ui.xml'"), "{cmd}");
        if count.fetch_add(1, Ordering::SeqCst) >= failures {
            reply.out(TREE);
            return 0;
        }
        reply.err(error);
        if cmd.starts_with("rm -f '/sdcard/ui.xml' && ") {
            reply.err("cat: /sdcard/ui.xml: No such file or directory\n");
            return 1;
        }
        reply.out("<hierarchy stale=\"true\"/>");
        0
    })
    .unwrap();
    (dir, Adb::new(bin), dumps)
}

#[tokio::test]
async fn ui_dump_waits_for_an_accessibility_root() {
    let (_d, adb, dumps) = fake_ui(2, NULL_ROOT);
    assert_eq!(adb.ui_dump("/sdcard/ui.xml").await.unwrap(), TREE);
    assert_eq!(dumps.load(Ordering::SeqCst), 3);
}

/// Regression (API 37 CI): the launcher animated for over 10 s after Home.
#[tokio::test]
async fn ui_dump_waits_for_a_still_screen() {
    let (_d, adb, dumps) = fake_ui(2, NOT_IDLE);
    assert_eq!(adb.ui_dump("/sdcard/ui.xml").await.unwrap(), TREE);
    assert_eq!(dumps.load(Ordering::SeqCst), 3);

    let (_d, adb, dumps) = fake_ui(usize::MAX, NOT_IDLE);
    let err = adb.ui_dump("/sdcard/ui.xml").await.unwrap_err();
    assert!(err.message.contains("could not get idle state"), "{err}");
    assert_eq!(dumps.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn ui_dump_returns_other_errors_at_once() {
    let (_d, adb, dumps) = fake_ui(1, "Killed\n");
    let err = adb.ui_dump("/sdcard/ui.xml").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Sdk);
    assert!(err.message.contains("Killed"), "{err}");
    assert_eq!(dumps.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn ui_dump_gives_up_with_the_null_root_error() {
    let (_d, adb, dumps) = fake_ui(usize::MAX, NULL_ROOT);
    let err = adb.ui_dump("/sdcard/ui.xml").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Sdk);
    assert!(err.message.contains("null root node"), "{err}");
    assert_eq!(dumps.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn ui_dump_retries_stay_within_the_timeout() {
    // The first dump fails at once; the retry hangs past the timeout.
    let dir = tempfile::tempdir().unwrap();
    let dumps = AtomicUsize::new(0);
    let bin = install_fake_fn(dir.path(), "adb", move |_, reply| {
        if dumps.fetch_add(1, Ordering::SeqCst) > 0 {
            reply.wait(Duration::from_secs(60));
        }
        reply.err(NULL_ROOT);
        1
    })
    .unwrap();
    let adb = Adb::new(bin).with_timeout(Duration::from_secs(5));
    let start = std::time::Instant::now();
    let err = adb.ui_dump("/sdcard/ui.xml").await.unwrap_err();
    assert!(err.message.contains("null root node"), "{err}");
    assert!(start.elapsed() < Duration::from_secs(30));
}

/// A 1080x2400 device whose window manager prints `window` and whose input
/// dispatcher prints `input`; like `grep`, an empty answer exits 1.
async fn size_of(window: &'static str, input: &'static str) -> (u32, u32) {
    let dir = tempfile::tempdir().unwrap();
    let bin = install_fake_fn(dir.path(), "adb", move |call, reply| {
        let cmd = call.arg(1);
        let out = if cmd == "wm size" {
            "Physical size: 1080x2400\n"
        } else if cmd.starts_with("dumpsys window displays") {
            window
        } else {
            assert!(cmd.starts_with("dumpsys input"), "{cmd}");
            input
        };
        reply.out(out);
        i32::from(out.is_empty())
    })
    .unwrap();
    Adb::new(bin).screen_size().await.unwrap()
}

#[tokio::test]
async fn screen_size_takes_the_rotation_from_the_window_manager() {
    // API 37: `dumpsys input` has no `SurfaceOrientation`.
    let turned = "  Display: mDisplayId=0 (organized)\n    mCurrentRotation=ROTATION_90\n";
    assert_eq!(size_of(turned, "").await, (2400, 1080));
}

#[tokio::test]
async fn screen_size_falls_back_to_the_input_dispatcher() {
    let turned = "      SurfaceOrientation: 1\n";
    assert_eq!(size_of("", turned).await, (2400, 1080));
    assert_eq!(size_of("", "").await, (1080, 2400));
}

/// A device that, like Android, kills a `uiautomator` started while another
/// one runs. A dump takes `takes`.
fn fake_slow_ui(takes: Duration) -> (tempfile::TempDir, Adb) {
    let dir = tempfile::tempdir().unwrap();
    let running = std::sync::Mutex::new(std::collections::HashSet::new());
    let bin = install_fake_fn(dir.path(), "adb", move |call, reply| {
        let serial = call.serial().unwrap_or_default().to_string();
        if !running.lock().unwrap().insert(serial.clone()) {
            reply.err("Killed\n");
            return 137;
        }
        reply.wait(takes);
        running.lock().unwrap().remove(&serial);
        reply.out(TREE);
        0
    })
    .unwrap();
    (dir, Adb::new(bin))
}

#[tokio::test]
async fn ui_dumps_of_one_device_take_turns() {
    let (_d, adb) = fake_slow_ui(Duration::from_millis(500));
    let adb = adb.device("emulator-5554");
    let other = adb.clone();
    let (a, b) = tokio::join!(
        adb.ui_dump("/sdcard/ui.xml"),
        other.ui_dump("/sdcard/ui.xml")
    );
    assert_eq!((a.unwrap().as_str(), b.unwrap().as_str()), (TREE, TREE));
}

#[tokio::test]
async fn ui_dump_stops_waiting_for_its_turn_at_the_timeout() {
    let (_d, adb) = fake_slow_ui(Duration::from_secs(8));
    let first = adb.device("emulator-5556");
    let second = first.clone().with_timeout(Duration::from_secs(1));
    let (a, b) = tokio::join!(first.ui_dump("/sdcard/ui.xml"), async {
        // Let the first take its turn.
        tokio::time::sleep(Duration::from_millis(100)).await;
        second.ui_dump("/sdcard/ui.xml").await
    });
    assert_eq!(a.unwrap(), TREE);
    assert_eq!(b.unwrap_err().code, ErrorCode::Busy);
}
