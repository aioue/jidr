//! `jidr daemon stop` against the real daemon in its own process: it waits
//! for that process to exit, which `common::Env`'s in-process daemon never
//! does.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Regression (W9, Q19): `daemon stop` returned once the endpoint closed,
/// while the daemon's process still ran, so the MSI's uninstall found
/// jidr.exe in use. The daemon here is this test's child and isn't reaped
/// until after the stop, like one the desktop app started.
#[test]
fn daemon_stop_returns_after_the_daemons_process_has_exited() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("j");
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_jidr"))
        .arg("daemon")
        .env("JIDR_HOME", &home)
        .env("HOME", tmp.path().join("home"))
        .env_remove("JIDR_HOST")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let endpoint = jidr_core::JidrPaths::under(&home).endpoint();
    let end = Instant::now() + Duration::from_secs(20);
    while !endpoint.exists() {
        if Instant::now() > end || daemon.try_wait().unwrap().is_some() {
            let _ = daemon.kill();
            panic!("the daemon did not start");
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let stop = || {
        let o = Command::new(env!("CARGO_BIN_EXE_jidr"))
            .args(["--json", "daemon", "stop"])
            .env("JIDR_HOME", &home)
            .env_remove("JIDR_HOST")
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        v["result"]["stopped"].clone()
    };
    let stopped = stop();
    let exited = daemon.try_wait().unwrap();
    if exited.is_none() {
        let _ = daemon.kill();
    }
    assert_eq!(stopped, true);
    assert!(
        exited.is_some(),
        "the daemon still ran when `daemon stop` returned"
    );
    assert_eq!(stop(), false, "nothing left to stop");
}
