//! Resilience on a real emulator: double launch refused, console commands,
//! re-adoption by a fresh backend (daemon restart), crash detection.
#![cfg(feature = "emulator")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use jidr_backend::console::{self, GsmLine};
use jidr_backend::testing::emulator_pids;
use jidr_backend::{AospBackend, Backend, Console, CrashKind, LaunchOptions};
use jidr_core::{Cancel, ErrorCode};
use jidr_sdk::host::process::{Kill, terminate_tree};

#[tokio::test(flavor = "multi_thread")]
async fn double_launch_console_adopt_crash() {
    let f = common::fixture("jidr_resilience");
    let quiet = LaunchOptions {
        audio: false,
        snapshot_save: false,
        ..Default::default()
    };
    let backend = AospBackend::new();
    let inst = backend
        .start(&f.spec, &quiet, &|_| {}, &Cancel::new())
        .await
        .unwrap_or_else(|e| {
            jidr_backend::testing::print_log_tail(e.data.as_ref());
            panic!("boot failed: {e}")
        });

    // Observation aid (#50, D54): the shape of the AVD's lock entries.
    let avd_dir = f.paths.avd_home().join(format!("{}.avd", f.spec.avd));
    for e in std::fs::read_dir(&avd_dir).into_iter().flatten().flatten() {
        if !e.file_name().to_string_lossy().contains(".lock") {
            continue;
        }
        let meta = std::fs::symlink_metadata(e.path()).ok();
        let kind = match meta.as_ref().map(|m| m.file_type()) {
            Some(t) if t.is_symlink() => "symlink",
            Some(t) if t.is_dir() => "dir",
            Some(_) => "file",
            None => "unreadable",
        };
        let size = meta.as_ref().map_or(0, |m| m.len());
        println!("lock entry {:?}: {kind}, {size} bytes", e.file_name());
        if kind == "dir" {
            for inner in std::fs::read_dir(e.path()).into_iter().flatten().flatten() {
                let len = inner.metadata().map_or(0, |m| m.len());
                println!("  inside: {:?} ({len} bytes)", inner.file_name());
            }
        }
    }

    // Cleanup check: a deliberately failing run must not leak its emulator.
    assert!(
        std::env::var_os("JIDR_TEST_FAIL_AFTER_BOOT").is_none(),
        "deliberate failure after boot (JIDR_TEST_FAIL_AFTER_BOOT)"
    );

    // Double launch refused while it runs.
    let err = backend
        .start(&f.spec, &quiet, &|_| {}, &Cancel::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Busy, "{err}");

    // Telnet console.
    let token = console::default_token_path();
    let mut c = Console::connect(inst.console_port, token.as_deref())
        .await
        .unwrap();
    assert_eq!(c.avd_name().await.unwrap(), f.spec.avd);
    c.network_speed("edge").await.unwrap();
    c.network_delay("gprs").await.unwrap();
    c.gsm_signal(10, None).await.unwrap();
    c.gsm_state(GsmLine::Data, "roaming").await.unwrap();
    c.power_ac(false).await.unwrap();
    drop(c);

    // A fresh backend (daemon restart) re-adopts the running emulator.
    let restarted = AospBackend::new();
    let adopted = restarted.adopt_running(&f.paths.avd_home()).await;
    let again = adopted
        .iter()
        .find(|i| i.avd == f.spec.avd && i.grpc_port == inst.grpc_port)
        .expect("instance re-adopted");
    // Regression (#184): on Windows `start` recorded `emulator.exe` and
    // adoption its QEMU child, so the pid changed with every daemon restart.
    assert_eq!(again.pid, inst.pid, "same pid after a daemon restart");
    assert_eq!(again.grpc_port, inst.grpc_port);
    assert_eq!(again.grpc_token, inst.grpc_token);
    assert_eq!(again.adb_serial, inst.adb_serial);
    assert!(restarted.is_alive(again).await);
    // It is the process that holds the guest's memory, not a launcher of a
    // few MB.
    let mb = backend.footprint_mb(&inst).await;
    assert!(mb.is_some_and(|mb| mb > 300), "footprint: {mb:?} MB");

    // Crash: kill the whole tree behind the backend's back.
    let crash_dir = f.paths.device_logs(&f.spec.avd);
    let watcher = {
        let (inst, dir) = (inst.clone(), crash_dir.clone());
        tokio::spawn(async move { backend.crash_watch(&inst, &dir).await })
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    terminate_tree(inst.pid, Kill::Hard);
    let report = tokio::time::timeout(Duration::from_secs(30), watcher)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.kind, CrashKind::Exited);
    assert_eq!(report.pid, inst.pid);
    let log = report.log.expect("crash log saved");
    let text = std::fs::read_to_string(&log).unwrap();
    // A Unix signal has no exit code; a terminated Windows process has the
    // one its killer chose, but the launcher (whose exit is watched) may pass
    // on another.
    if cfg!(windows) {
        assert!(
            text.contains("reason: emulator was killed")
                || text.contains("reason: emulator exited with status"),
            "{text}"
        );
    } else {
        assert!(text.contains("reason: emulator was killed"), "{text}");
    }
    assert!(text.contains("--- emulator log ---"));
    println!("crash report: {} ({})", report.reason, log.display());

    // The adopted path (no exit watcher) also notices the death.
    let adopted_report = tokio::time::timeout(
        Duration::from_secs(30),
        restarted.crash_watch(again, &crash_dir),
    )
    .await
    .unwrap();
    assert_eq!(adopted_report.kind, CrashKind::Exited);
    // The launcher (Windows) went with its QEMU.
    assert_eq!(emulator_pids(&f.spec.avd), Vec::<u32>::new());

    f.avds.delete(&f.spec.avd).unwrap();
}
