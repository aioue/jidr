//! Hibernate and auto-hibernate (D42, Phase 13c) on the fake backend.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use common::Harness;
use jidr_core::provider::{CallCtx, CommandProvider, CommandSpec, DeviceParams};
use jidr_core::{JidrError, JidrResult};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

/// A long-running command on a device, like a recording: it runs until
/// `end` gets a permit (`test.fail` then fails) or the job is cancelled.
struct LongJob {
    end: Arc<Semaphore>,
}

#[async_trait]
impl CommandProvider for LongJob {
    fn name(&self) -> &str {
        "test"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new::<DeviceParams>("test.record", "Run until told").long_running(),
            CommandSpec::new::<DeviceParams>("test.fail", "Fail when told").long_running(),
        ]
    }

    async fn call(&self, ctx: &CallCtx, method: &str, _: Value) -> JidrResult<Value> {
        loop {
            ctx.cancel.check()?;
            if let Ok(Ok(permit)) =
                tokio::time::timeout(Duration::from_millis(10), self.end.acquire()).await
            {
                permit.forget();
                break;
            }
        }
        match method {
            "test.fail" => Err(JidrError::unexpected("failed")),
            _ => Ok(Value::Null),
        }
    }
}

#[tokio::test]
async fn hibernate_saves_stops_and_resumes() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let d = c
        .ok(
            "device.create",
            json!({ "name": "H", "image": "35", "root_mode": "adb" }),
        )
        .await;
    let avd = d["avd"].as_str().unwrap().to_string();
    c.run("device.start", json!({ "device": "H" })).await;
    let d = c.run("device.hibernate", json!({ "device": "H" })).await;
    assert_eq!(d["status"]["state"], "hibernated", "{d}");
    assert_eq!(d["launch"]["resume_snapshot"], "jidr-hibernate");
    assert!(d["runtime"].is_null());
    assert_eq!(
        h.backend.saves(),
        vec![(avd.clone(), "jidr-hibernate".to_string())]
    );
    assert_eq!(h.backend.unsaved_stops(), vec![avd.clone()], "no exit save");
    assert!(h.backend.running().is_empty(), "frees all its RAM");
    assert_eq!(c.ok("host.budget", json!({})).await["used_mb"], 0);

    // The root tag travels with the snapshot (D29).
    let dir = c.ok("device.details", json!({ "device": "H" })).await["avd_dir"]
        .as_str()
        .unwrap()
        .to_string();
    let tags: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(std::path::Path::new(&dir).join("jidr/snapshots.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(tags["jidr-hibernate"]["root_mode"], "adb");

    // Stop leaves it hibernated; start resumes the snapshot once.
    let s = c.ok("device.stop", json!({ "device": "H" })).await;
    assert_eq!(s["status"]["state"], "hibernated");
    let d = c.run("device.start", json!({ "device": "H" })).await;
    assert_eq!(d["status"]["state"], "running");
    let opts = &h.backend.launches()[1].1;
    assert_eq!(opts.snapshot.as_deref(), Some("jidr-hibernate"));
    assert!(!opts.cold_boot);
    assert!(d["launch"].get("resume_snapshot").is_none());

    // The resumed run has no exit save: stop saves quick-boot state itself,
    // so the next start quick-boots.
    c.ok("device.stop", json!({ "device": "H" })).await;
    assert_eq!(
        h.backend.saves().last().unwrap(),
        &(avd.clone(), "default_boot".to_string())
    );
    c.run("device.start", json!({ "device": "H" })).await;
    let launches = h.backend.launches();
    let third = &launches[2].1;
    assert!(third.snapshot.is_none() && third.snapshot_save && !third.cold_boot);
    // A normal run's stop leaves it to the emulator's own exit save.
    let n = h.backend.saves().len();
    c.ok("device.stop", json!({ "device": "H" })).await;
    assert_eq!(h.backend.saves().len(), n);
    h.stop().await;
}

#[tokio::test]
async fn hibernate_keeps_running_when_the_save_is_empty() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "E", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "E" })).await;
    h.backend.fail_saves();
    let job = c.ok("device.hibernate", json!({ "device": "E" })).await;
    let done = c.ok("jobs.wait", json!({ "job": job["job"] })).await;
    assert_eq!(done["state"], "failed");
    assert_eq!(done["error"]["code"], "sdk");
    assert!(
        done["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ram.bin"),
        "{done}"
    );
    let d = c.ok("device.details", json!({ "device": "E" })).await["device"].clone();
    assert_eq!(
        d["status"]["state"], "running",
        "never stopped on a bad save"
    );
    assert!(h.backend.unsaved_stops().is_empty());
    // Not running: not_found.
    c.ok("device.stop", json!({ "device": "E" })).await;
    let job = c.ok("device.hibernate", json!({ "device": "E" })).await;
    let done = c.ok("jobs.wait", json!({ "job": job["job"] })).await;
    assert_eq!(done["error"]["code"], "not_found");
    h.stop().await;
}

#[tokio::test]
async fn hibernate_is_cleared_by_reset_and_root_changes() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "R", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "R" })).await;
    c.run("device.hibernate", json!({ "device": "R" })).await;
    let d = c.ok("device.reset", json!({ "device": "R" })).await;
    assert_eq!(d["status"]["state"], "stopped");
    assert!(d["launch"].get("resume_snapshot").is_none());
    c.run("device.start", json!({ "device": "R" })).await;
    let opts = &h.backend.launches()[1].1;
    assert!(opts.cold_boot && opts.snapshot.is_none());
    h.stop().await;
}

/// The idle timer: off by default, global or per device, a player counts
/// as activity, commands reset it.
#[tokio::test]
async fn hibernate_auto_after_idle_minutes() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let a = c
        .ok("device.create", json!({ "name": "A", "image": "35" }))
        .await;
    c.ok("device.create", json!({ "name": "B", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "A" })).await;
    c.run("device.start", json!({ "device": "B" })).await;
    let state = h.daemon.state().clone();
    let later = |m: u64| Instant::now() + Duration::from_secs(m * 60 + 1);

    assert!(
        state.auto_hibernate(later(600)).await.is_empty(),
        "off by default"
    );
    c.ok("settings.set", json!({ "auto_hibernate_minutes": 10 }))
        .await;
    c.ok(
        "device.edit",
        json!({ "device": "B", "auto_hibernate_minutes": 0 }),
    )
    .await;
    assert!(
        state.auto_hibernate(later(5)).await.is_empty(),
        "not idle long enough"
    );

    // A player attached to A keeps it awake.
    let avd_a = a["avd"].as_str().unwrap();
    h.backend.set_clients(avd_a, true);
    assert!(state.auto_hibernate(later(11)).await.is_empty());
    h.backend.set_clients(avd_a, false);
    let done = state.auto_hibernate(later(22)).await;
    assert_eq!(done.len(), 1, "only A; B opted out");
    let list = c.ok("device.list", json!({})).await;
    let st = |n: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == n)
            .unwrap()["status"]["state"]
            .clone()
    };
    assert_eq!(st("A"), "hibernated");
    assert_eq!(st("B"), "running");

    // A command naming a device is activity; null follows the setting again.
    c.ok(
        "device.edit",
        json!({ "device": "B", "auto_hibernate_minutes": null }),
    )
    .await;
    c.ok("device.details", json!({ "device": "B" })).await;
    assert!(
        state
            .auto_hibernate(Instant::now() + Duration::from_secs(60))
            .await
            .is_empty()
    );
    assert_eq!(state.auto_hibernate(later(10)).await.len(), 1);
    h.stop().await;
}

/// A full budget names the longest-idle running devices to hibernate.
#[tokio::test]
async fn hibernate_candidates_in_resource_exhausted() {
    let h = Harness::start_with_memory(8192).await;
    let mut c = h.client().await;
    for n in ["Idle", "New"] {
        c.ok(
            "device.create",
            json!({ "name": n, "image": "35", "profile": "agent-lean" }),
        )
        .await;
    }
    c.run("device.start", json!({ "device": "Idle" })).await;
    let job = c.ok("device.start", json!({ "device": "New" })).await;
    let done = c.ok("jobs.wait", json!({ "job": job["job"] })).await;
    let cands = &done["error"]["data"]["hibernate_candidates"];
    assert_eq!(cands[0]["name"], "Idle", "{done}");
    h.stop().await;
}

/// Regression: an emulator killed while saving left a half-written
/// `default_boot`, and the stop reported nothing.
#[tokio::test]
async fn a_cut_short_stop_drops_the_unfinished_quick_boot_state() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "K", "image": "35" }))
        .await;
    let dir = c.ok("device.details", json!({ "device": "K" })).await["avd_dir"]
        .as_str()
        .unwrap()
        .to_string();
    let snapshots = std::path::Path::new(&dir).join("snapshots");
    let named = snapshots.join("Logged_in");
    std::fs::create_dir_all(&named).unwrap();
    std::fs::write(named.join("ram.bin"), b"").unwrap();

    c.run("device.start", json!({ "device": "K" })).await;
    let s = c.ok("device.stop", json!({ "device": "K" })).await;
    assert!(s.get("state_saved").is_none(), "{s}");

    c.run("device.start", json!({ "device": "K" })).await;
    h.backend.cut_short_stops(std::path::Path::new(&dir));
    let s = c.ok("device.stop", json!({ "device": "K" })).await;
    assert_eq!(s["status"]["state"], "stopped");
    assert_eq!(s["state_saved"], false, "{s}");
    assert!(!snapshots.join("default_boot").exists());
    assert!(named.join("ram.bin").is_file(), "named snapshots stay");
    h.stop().await;
}

/// An unfinished state that can't be removed isn't loaded by the next start.
#[cfg(unix)]
#[tokio::test]
async fn an_unfinished_state_that_stays_forces_a_cold_boot() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "K", "image": "35" }))
        .await;
    let details = c.ok("device.details", json!({ "device": "K" })).await;
    let dir = std::path::PathBuf::from(details["avd_dir"].as_str().unwrap());
    let snapshots = dir.join("snapshots");
    std::fs::create_dir_all(snapshots.join("default_boot")).unwrap();
    let mode = |m| std::fs::set_permissions(&snapshots, PermissionsExt::from_mode(m)).unwrap();

    c.run("device.start", json!({ "device": "K" })).await;
    h.backend.cut_short_stops(&dir);
    mode(0o555);
    let s = c.ok("device.stop", json!({ "device": "K" })).await;
    let left = snapshots.join("default_boot").exists();
    mode(0o755);
    assert_eq!(s["state_saved"], false, "{s}");
    // Root ignores the permission.
    if left {
        c.run("device.start", json!({ "device": "K" })).await;
        assert!(h.backend.launches().last().unwrap().1.cold_boot);
    }
    h.stop().await;
}

/// Regression: a resumed run has no exit save, and the daemon forgot that it
/// had to save the quick-boot state after a restart or a failed stop.
#[tokio::test]
async fn hibernate_resume_still_saves_after_a_restart_or_a_failed_stop() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let d = c
        .ok("device.create", json!({ "name": "S", "image": "35" }))
        .await;
    let avd = d["avd"].as_str().unwrap().to_string();
    c.run("device.start", json!({ "device": "S" })).await;
    c.run("device.hibernate", json!({ "device": "S" })).await;
    c.run("device.start", json!({ "device": "S" })).await;
    let quick_boot = (avd.clone(), "default_boot".to_string());

    let h = h.restart().await;
    let mut c = h.client().await;
    h.backend
        .fail_next_stop(jidr_core::JidrError::unexpected("won't stop"));
    c.err("device.stop", json!({ "device": "S" })).await;
    assert_eq!(h.backend.saves().last().unwrap(), &quick_boot);
    let n = h.backend.saves().len();
    c.ok("device.stop", json!({ "device": "S" })).await;
    assert_eq!(h.backend.saves().len(), n + 1, "the retry saves again");
    assert_eq!(h.backend.saves().last().unwrap(), &quick_boot);

    // A normal boot afterwards leaves the save to the emulator.
    c.run("device.start", json!({ "device": "S" })).await;
    c.ok("device.stop", json!({ "device": "S" })).await;
    assert_eq!(h.backend.saves().len(), n + 1);
    h.stop().await;
}

/// Regression: when the daemon ended during a resume, the next one adopted the
/// device but kept the snapshot to resume, so a later start undid the run.
#[tokio::test]
async fn hibernate_resume_cut_off_by_a_restart_is_not_repeated() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "A", "image": "35" }))
        .await;
    let d = c.run("device.start", json!({ "device": "A" })).await;
    let id = d["id"].as_str().unwrap().parse().unwrap();
    // What a daemon that ends before the boot completes leaves on disk.
    h.daemon
        .state()
        .with_store(|s| {
            s.update(id, |d| {
                d.launch.resume_snapshot = Some("jidr-hibernate".into());
                d.launch.resumed = true;
            })
        })
        .unwrap();

    let h = h.restart().await;
    let mut c = h.client().await;
    c.ok("device.stop", json!({ "device": "A" })).await;
    c.run("device.start", json!({ "device": "A" })).await;
    let launches = h.backend.launches();
    assert_eq!(launches.last().unwrap().1.snapshot, None);
    h.stop().await;
}

/// Regression: an emulator launched just before the daemon ended wasn't found
/// by the next one: stop did nothing and start said it was already running.
#[tokio::test]
async fn an_emulator_found_late_can_be_stopped_and_started() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "O", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "O" })).await;
    // The running emulator's own lock, here with a process that lives.
    let dir = c.ok("device.details", json!({ "device": "O" })).await["avd_dir"]
        .as_str()
        .unwrap()
        .to_string();
    let held = std::path::Path::new(&dir).join("hardware-qemu.ini.lock");
    std::fs::write(&held, std::process::id().to_string()).unwrap();

    h.backend.miss_next_adopt();
    let h = h.restart().await;
    let mut c = h.client().await;
    let list = c.ok("device.list", json!({})).await;
    assert_eq!(list[0]["status"]["state"], "stopped", "missed at first");
    let d = c.run("device.start", json!({ "device": "O" })).await;
    assert_eq!(d["status"]["state"], "running");
    assert_eq!(h.backend.launches().len(), 1, "no second emulator");

    h.backend.miss_next_adopt();
    let h = h.restart().await;
    let mut c = h.client().await;
    assert_eq!(h.backend.running().len(), 1);
    c.ok("device.stop", json!({ "device": "O" })).await;
    assert!(h.backend.running().is_empty(), "stop ends it");
    std::fs::remove_file(&held).unwrap();
    h.stop().await;
}

/// Regression: the saved record said `stopped`.
#[tokio::test]
async fn hibernate_status_survives_a_daemon_restart() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "P", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "P" })).await;
    c.run("device.hibernate", json!({ "device": "P" })).await;
    let h = h.restart().await;
    let mut c = h.client().await;
    let list = c.ok("device.list", json!({})).await;
    assert_eq!(list[0]["status"]["state"], "hibernated", "{list}");
    h.stop().await;
}

/// Regression: a job outlived the idle limit and its device was hibernated
/// under it. The guard is released however the job ends.
#[tokio::test]
async fn hibernate_auto_waits_for_running_jobs() {
    let end = Arc::new(Semaphore::new(0));
    let h = Harness::start_with_providers(vec![Arc::new(LongJob { end: end.clone() })]).await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "J", "image": "35" }))
        .await;
    c.ok("settings.set", json!({ "auto_hibernate_minutes": 10 }))
        .await;
    let state = h.daemon.state().clone();
    let later = || Instant::now() + Duration::from_secs(11 * 60);

    for (method, outcome) in [
        ("test.record", "succeeded"),
        ("test.fail", "failed"),
        ("test.record", "cancelled"),
    ] {
        c.run("device.start", json!({ "device": "J" })).await;
        let job = c.ok(method, json!({ "device": "J" })).await["job"].clone();
        assert!(state.auto_hibernate(later()).await.is_empty(), "{outcome}");
        if outcome == "cancelled" {
            c.ok("jobs.cancel", json!({ "job": job })).await;
        } else {
            end.add_permits(1);
        }
        assert_eq!(c.wait_job(&job).await["state"], outcome);
        assert_eq!(state.auto_hibernate(later()).await.len(), 1, "{outcome}");
    }
    h.stop().await;
}

/// Regression: a followed logcat didn't count as use either.
#[tokio::test]
async fn hibernate_auto_waits_for_a_followed_logcat() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "L", "image": "35" }))
        .await;
    c.ok("settings.set", json!({ "auto_hibernate_minutes": 10 }))
        .await;
    c.run("device.start", json!({ "device": "L" })).await;
    jidr_testkit::set_rules(
        &h.tmp
            .path()
            .join("studio/platform-tools/adb")
            .with_extension(std::env::consts::EXE_EXTENSION),
        &json!([
            { "args": ["logcat"], "skip_serial": true, "sleep_ms": 60_000 },
            { "stdout": "ok\n" }
        ]),
    )
    .unwrap();
    let state = h.daemon.state().clone();
    let later = || Instant::now() + Duration::from_secs(11 * 60);

    let mut follower = h.client().await;
    follower.ok("logcat.follow", json!({ "device": "L" })).await;
    assert!(state.auto_hibernate(later()).await.is_empty());

    drop(follower);
    // The daemon sees the closed connection a moment later.
    let mut done = Vec::new();
    for _ in 0..500 {
        done = state.auto_hibernate(later()).await;
        if !done.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(done.len(), 1);
    h.stop().await;
}
