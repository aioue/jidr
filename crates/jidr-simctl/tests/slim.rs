#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Slimming against a fake `simctl` that keeps launchd's overrides as files.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use jidr_simctl::{Simctl, slim};
use jidr_testkit::{install_fake, install_fake_fn};
use serde_json::json;

const UDID: &str = "AB23FDD0-7426-4825-836D-D15A7539267D";

/// `spawn <udid> launchctl disable|enable system/<label>` and `print-disabled
/// system`, with launchd's overrides as files in `off/`. `com.apple.flaky`
/// fails once, and the first `print-disabled` answers launchd_sim's "tearing
/// down" error, as right after a reboot.
fn fake(dir: &Path) -> Simctl {
    std::fs::create_dir_all(dir.join("off")).unwrap();
    let d = dir.to_path_buf();
    // The first caller to create `name` gets true (calls run in parallel).
    let first = |d: &Path, name: &str| {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(d.join(name))
            .is_ok()
    };
    let simctl = install_fake_fn(dir, "simctl", move |call, reply| {
        let mut calls = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(d.join("calls"))
            .unwrap();
        calls
            .write_all(format!("{}\n", call.line()).as_bytes())
            .unwrap();
        if call.arg(0) != "spawn" || call.arg(2) != "launchctl" {
            return 64;
        }
        let off = d.join("off");
        match call.arg(3) {
            verb @ ("disable" | "enable") => {
                let label = call.arg(4).strip_prefix("system/").unwrap_or(call.arg(4));
                if label == "com.apple.flaky" && first(&d, "flaked") {
                    reply.err("launchctl failed (code=124)\n");
                    return 1;
                }
                if verb == "disable" {
                    std::fs::write(off.join(label), "").unwrap();
                } else {
                    let _ = std::fs::remove_file(off.join(label));
                }
                reply.err(format!(
                    "Warning: Please switch to user/foreground/{label} service identifier (rdar://78126471)\n"
                ));
                0
            }
            "print-disabled" => {
                if first(&d, "settled") {
                    reply.err("An error was encountered processing the command (domain=com.apple.CoreSimulator.LaunchdSimError, code=124): Domain is tearing down\n");
                    return 124;
                }
                let mut labels: Vec<String> = std::fs::read_dir(&off)
                    .unwrap()
                    .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
                    .collect();
                labels.sort();
                reply.out("\n\tdisabled services = {\n");
                for l in labels {
                    reply.out(format!("\t\t\"{l}\" => disabled\n"));
                }
                reply.out("\t\t\"com.apple.tipsd\" => enabled\n\t}\n");
                0
            }
            _ => 64,
        }
    })
    .unwrap();
    Simctl::new(simctl)
}

#[tokio::test]
async fn slims_reads_back_and_unslims() {
    let dir = tempfile::tempdir().unwrap();
    let simctl = fake(dir.path());

    let before = simctl.disabled_services(UDID).await.unwrap();
    assert!(before.is_empty(), "settles, then reads: {before:?}");

    let (mut off, on) = slim::changes(&before, true);
    off.push("com.apple.flaky");
    let seen = AtomicUsize::new(0);
    simctl
        .set_services(UDID, &off, &on, &|done, total| {
            assert_eq!(total, off.len());
            seen.store(done, Ordering::SeqCst);
        })
        .await
        .unwrap();
    assert_eq!(
        seen.load(Ordering::SeqCst),
        off.len(),
        "the flaky one retried"
    );

    let after = simctl.disabled_services(UDID).await.unwrap();
    assert!(slim::is_slim(&after));
    assert!(!after.contains("com.apple.assetsd"), "kept for add_media");

    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.contains(&format!(
        "spawn {UDID} launchctl disable system/com.apple.searchd"
    )));
    assert!(calls.contains(&format!("spawn {UDID} launchctl print-disabled system")));

    let (off, on) = slim::changes(&after, false);
    assert!(off.is_empty());
    simctl
        .set_services(UDID, &off, &on, &|_, _| {})
        .await
        .unwrap();
    let stock = simctl.disabled_services(UDID).await.unwrap();
    assert_eq!(
        stock.into_iter().collect::<Vec<_>>(),
        ["com.apple.flaky"],
        "unmanaged labels are left alone"
    );
}

#[tokio::test]
async fn a_change_that_keeps_failing_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let script = install_fake(
        dir.path(),
        "simctl",
        &json!([{ "stderr": "Invalid device: x\n", "exit": 2 }]),
    )
    .unwrap();
    let simctl = Simctl::new(script);
    let e = simctl
        .set_services(UDID, &["com.apple.searchd"], &[], &|_, _| {})
        .await
        .unwrap_err();
    assert!(e.message.contains("1 of 1 launchctl changes failed"), "{e}");
    let e = simctl.disabled_services(UDID).await.unwrap_err();
    assert_eq!(e.code, jidr_core::ErrorCode::NotFound, "not retried: {e}");
}
