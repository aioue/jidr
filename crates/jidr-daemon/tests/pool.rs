//! Bases, the pool and leases (D42, Phase 13d) on the fake backend.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use chrono::{Duration, Utc};
use common::{Conn, Harness};
use jidr_daemon::testing::TestDaemon;
use serde_json::{Value, json};

/// A lean base `Base` made from a running device.
async fn base(c: &mut Conn) -> Value {
    c.ok(
        "device.create",
        json!({ "name": "Src", "image": "35", "profile": "agent-lean", "root_mode": "adb" }),
    )
    .await;
    c.run("device.start", json!({ "device": "Src" })).await;
    c.run(
        "base.create",
        json!({ "from_device": "Src", "name": "Base" }),
    )
    .await
}

fn avd_dir(h: &Harness, d: &Value) -> std::path::PathBuf {
    h.paths
        .avd_home()
        .join(format!("{}.avd", d["avd"].as_str().unwrap()))
}

#[tokio::test]
async fn pool_base_create_get_and_release() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let b = base(&mut c).await;
    assert_eq!(b["base"], true, "{b}");
    assert_eq!(b["root"]["mode"], "adb", "root travels (D29)");
    assert!(
        avd_dir(&h, &b)
            .join("snapshots/jidr-base/ram.bin")
            .is_file()
    );
    let src = c.ok("device.details", json!({ "device": "Src" })).await;
    assert_eq!(src["device"]["status"]["state"], "stopped");
    // A base is read-only.
    let job = c.ok("device.start", json!({ "device": "Base" })).await;
    let done = c.ok("jobs.wait", json!({ "job": job["job"] })).await;
    assert!(
        done["error"]["message"]
            .as_str()
            .unwrap()
            .contains("pool.get"),
        "{done}"
    );

    let r = c
        .run("pool.get", json!({ "base": "Base", "ttl_s": 600 }))
        .await;
    let d = &r["device"];
    assert_eq!(d["status"]["state"], "running", "{r}");
    assert_eq!(d["agent_owned"], true);
    assert_eq!(d["pool_base"], b["id"]);
    assert!(r["serial"].as_str().unwrap().starts_with("emulator-"));
    assert_eq!(r["lease"]["holder"]["kind"], "ttl");
    let launches = h.backend.launches();
    let opts = &launches.last().unwrap().1;
    assert_eq!(opts.snapshot.as_deref(), Some("jidr-base"));
    assert!(!opts.snapshot_save && !opts.cold_boot);
    let list = c.ok("pool.list", json!({})).await;
    assert_eq!(list[0]["base"], "Base");
    assert_eq!(c.ok("base.list", json!({})).await[0]["leases"], 1);

    // A base with leased clones can't go.
    let e = c.err("base.delete", json!({ "base": "Base" })).await;
    assert_eq!(e["data"]["code"], "busy", "{e}");

    let dir = avd_dir(&h, d);
    assert!(dir.is_dir());
    c.ok("pool.release", json!({ "lease": r["lease"]["id"] }))
        .await;
    assert!(!dir.exists(), "the clone's AVD is deleted");
    assert!(h.backend.running().is_empty());
    let names: Vec<String> = c
        .ok("device.list", json!({}))
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["Src", "Base"]);
    assert_eq!(c.ok("pool.list", json!({})).await, json!([]));
    c.ok("base.delete", json!({ "base": "Base" })).await;
    h.stop().await;
}

#[tokio::test]
async fn pool_ttl_lease_expires_and_renews() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    base(&mut c).await;
    let r = c
        .run("pool.get", json!({ "base": "Base", "ttl_s": 60 }))
        .await;
    let lease = r["lease"]["id"].clone();
    let state = h.daemon.state().clone();
    assert!(
        state
            .reap(Utc::now() + Duration::seconds(30))
            .await
            .is_empty()
    );
    let renewed = c
        .ok("pool.renew", json!({ "lease": lease, "ttl_s": 3600 }))
        .await;
    assert!(renewed["expires_at"].is_string());
    assert!(
        state
            .reap(Utc::now() + Duration::seconds(120))
            .await
            .is_empty(),
        "renewed"
    );
    let reaped = state.reap(Utc::now() + Duration::seconds(3601)).await;
    assert_eq!(reaped.len(), 1);
    assert!(h.backend.running().is_empty());
    assert_eq!(
        c.ok("device.list", json!({}))
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
    h.stop().await;
}

/// A connection lease outlives its connection by 2 minutes, then is reaped.
#[tokio::test]
async fn pool_connection_lease_reaped_after_grace() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    base(&mut c).await;
    let mut agent = h.client().await;
    let r = agent.run("pool.get", json!({ "base": "Base" })).await;
    assert_eq!(r["lease"]["holder"]["kind"], "connection", "{r}");
    assert!(r["lease"]["expires_at"].is_null());
    let state = h.daemon.state().clone();
    assert!(
        state.reap(Utc::now() + Duration::days(1)).await.is_empty(),
        "connected"
    );
    drop(agent);
    // The daemon notices the closed socket.
    for _ in 0..100 {
        if !c.ok("pool.list", json!({})).await[0]["lease"]["expires_at"].is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        state
            .reap(Utc::now() + Duration::seconds(100))
            .await
            .is_empty(),
        "in grace"
    );
    assert_eq!(
        state.reap(Utc::now() + Duration::seconds(121)).await.len(),
        1
    );
    assert_eq!(c.ok("pool.list", json!({})).await, json!([]));
    assert!(h.backend.running().is_empty());
    h.stop().await;
}

/// 8 GB × 75% = 6 GB: one lean clone (4 GB) fits. A second pool.get waits,
/// then fails; one that waits long enough gets the slot when it frees up.
#[tokio::test]
async fn pool_full_waits_then_errors() {
    let h = Harness::start_with_memory(8192).await;
    let mut c = h.client().await;
    base(&mut c).await;
    let first = c
        .run("pool.get", json!({ "base": "Base", "ttl_s": 600 }))
        .await;
    let t = std::time::Instant::now();
    let job = c
        .ok(
            "pool.get",
            json!({ "base": "Base", "ttl_s": 600, "timeout_s": 1 }),
        )
        .await;
    let done = c.ok("jobs.wait", json!({ "job": job["job"] })).await;
    assert!(
        t.elapsed() >= std::time::Duration::from_secs(1),
        "it waited"
    );
    assert_eq!(done["error"]["code"], "resource_exhausted", "{done}");
    assert!(
        done["error"]["message"]
            .as_str()
            .unwrap()
            .contains("pool is full")
    );
    assert_eq!(
        c.ok("pool.list", json!({})).await.as_array().unwrap().len(),
        1
    );
    assert_eq!(
        c.ok("device.list", json!({}))
            .await
            .as_array()
            .unwrap()
            .len(),
        3,
        "the failed clone was cleaned up"
    );

    let job = c
        .ok(
            "pool.get",
            json!({ "base": "Base", "ttl_s": 600, "timeout_s": 20 }),
        )
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    c.ok("pool.release", json!({ "device": first["device"]["name"] }))
        .await;
    let done = c
        .ok("jobs.wait", json!({ "job": job["job"], "timeout_s": 8 }))
        .await;
    assert_eq!(done["state"], "succeeded", "{done}");
    h.stop().await;
}

/// D4: the daemon stays up while leases exist, even with no client.
#[tokio::test]
async fn pool_leases_keep_the_daemon_alive() {
    let h = Harness::start().await;
    {
        let mut c = h.client().await;
        base(&mut c).await;
        let r = c
            .run("pool.get", json!({ "base": "Base", "ttl_s": 600 }))
            .await;
        c.ok("device.stop", json!({ "device": r["device"]["name"] }))
            .await;
    }
    for _ in 0..100 {
        if h.daemon.client_count() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(h.daemon.client_count(), 0);
    assert_eq!(h.daemon.state().running_count(), 0);
    assert!(!h.daemon.is_idle(), "a lease keeps it up");
    h.daemon
        .state()
        .reap(Utc::now() + Duration::seconds(601))
        .await;
    assert!(h.daemon.is_idle());
    h.stop().await;
}

#[tokio::test]
async fn pool_refuses_stopped_sources_and_non_bases() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "Off", "image": "35" }))
        .await;
    let job = c
        .ok("base.create", json!({ "from_device": "Off", "name": "B" }))
        .await;
    let done = c.ok("jobs.wait", json!({ "job": job["job"] })).await;
    assert_eq!(done["error"]["code"], "not_found", "{done}");
    let e = c.err("pool.release", json!({})).await;
    assert_eq!(e["data"]["code"], "usage");
    let job = c.ok("pool.get", json!({ "base": "Off" })).await;
    let done = c.ok("jobs.wait", json!({ "job": job["job"] })).await;
    assert!(
        done["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not a base"),
        "{done}"
    );
    h.stop().await;
}

#[tokio::test]
async fn pool_refuses_a_writable_system_source() {
    use jidr_core::provider::DaemonContext;
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok(
        "device.create",
        json!({ "name": "Rw", "image": "35", "root_mode": "adb" }),
    )
    .await;
    let st = h.daemon.state();
    let d = st.device("Rw").await.unwrap();
    st.update_device(
        d.id,
        Box::new(|d: &mut jidr_core::Device| d.root.writable_system = true),
    )
    .await
    .unwrap();
    c.run("device.start", json!({ "device": "Rw" })).await;
    let job = c
        .ok("base.create", json!({ "from_device": "Rw", "name": "B" }))
        .await;
    let done = c.ok("jobs.wait", json!({ "job": job["job"] })).await;
    assert_eq!(done["error"]["code"], "usage", "{done}");
    assert!(
        done["error"]["message"]
            .as_str()
            .unwrap()
            .contains("writable /system"),
        "{done}"
    );
    h.stop().await;
}

/// Two connections (D53): the lease taken on A survives A's drop when B
/// renews it without `ttl_s`; with `ttl_s` an in-grace lease keeps the TTL
/// behaviour; while A is open, B's renew is `busy`.
#[tokio::test]
async fn pool_lease_is_rebound_by_another_connection_after_a_drop() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    base(&mut c).await;
    let mut a = h.client().await;
    let r = a.run("pool.get", json!({ "base": "Base" })).await;
    let lease = r["lease"]["id"].clone();
    let mut b = h.client().await;
    let busy = b.err("pool.renew", json!({ "lease": lease })).await;
    assert_eq!(busy["data"]["code"], "busy", "{busy}");
    // The holder's own renew is a no-op.
    let own = a.ok("pool.renew", json!({ "lease": lease })).await;
    assert!(own["expires_at"].is_null(), "{own}");
    drop(a);
    for _ in 0..100 {
        if !c.ok("pool.list", json!({})).await[0]["lease"]["expires_at"].is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // `ttl_s` on an in-grace lease: today's behaviour, no re-bind.
    let ttl = b
        .ok("pool.renew", json!({ "lease": lease, "ttl_s": 600 }))
        .await;
    assert_eq!(ttl["holder"]["kind"], "connection", "{ttl}");
    assert!(ttl["expires_at"].is_string(), "{ttl}");
    // Without `ttl_s` it moves to B and has no expiry.
    let rebound = b.ok("pool.renew", json!({ "lease": lease })).await;
    assert!(rebound["expires_at"].is_null(), "{rebound}");
    let state = h.daemon.state().clone();
    assert!(
        state.reap(Utc::now() + Duration::days(1)).await.is_empty(),
        "bound to B: survives the grace period"
    );
    // B closing starts the grace period again.
    drop(b);
    for _ in 0..100 {
        if !c.ok("pool.list", json!({})).await[0]["lease"]["expires_at"].is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        state.reap(Utc::now() + Duration::seconds(121)).await.len(),
        1
    );
    h.stop().await;
}

/// `base.list` reports what a clone is expected to cost (D58): the RAM plus
/// 2048 MB, as `host.budget` counts it.
#[tokio::test]
async fn base_list_expected_mb_is_ram_plus_overhead() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    base(&mut c).await;
    let list = c.ok("base.list", json!({})).await;
    // agent-lean: 2048 MB of RAM, plus 2048 MB for the emulator itself.
    assert_eq!(list[0]["expected_mb"], 4096, "{list}");
    h.stop().await;
}

/// A base made after its source's footprint was measured lists that
/// footprint instead.
#[tokio::test]
async fn base_list_expected_mb_is_the_sources_measured_footprint() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let src = c
        .ok(
            "device.create",
            json!({ "name": "Src", "image": "35", "profile": "agent-lean", "root_mode": "adb" }),
        )
        .await;
    h.backend.set_footprint(src["avd"].as_str().unwrap(), 3000);
    c.run("device.start", json!({ "device": "Src" })).await;
    h.daemon.state().sample_footprints().await;
    // Stopping records the run's peak as the source's footprint.
    c.ok("device.stop", json!({ "device": "Src" })).await;
    // `base.create` needs a running source, and copies the footprint the
    // source's last finished run recorded.
    c.run("device.start", json!({ "device": "Src" })).await;
    c.run(
        "base.create",
        json!({ "from_device": "Src", "name": "Base" }),
    )
    .await;
    let list = c.ok("base.list", json!({})).await;
    assert_eq!(list[0]["expected_mb"], 3000, "{list}");
    h.stop().await;
}

/// Regression: `device.reset` wiped a base's snapshot, and `device.delete`
/// removed a base or a leased clone behind the pool's back.
#[tokio::test]
async fn pool_bases_and_leased_clones_refuse_reset_and_delete() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let b = base(&mut c).await;
    let r = c
        .run("pool.get", json!({ "base": "Base", "ttl_s": 600 }))
        .await;
    let clone = r["device"]["name"].clone();

    let e = c.err("device.reset", json!({ "device": "Base" })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(
        avd_dir(&h, &b)
            .join("snapshots/jidr-base/ram.bin")
            .is_file()
    );
    let e = c.err("device.delete", json!({ "device": "Base" })).await;
    assert!(e["message"].as_str().unwrap().contains("base rm"), "{e}");
    let e = c.err("device.delete", json!({ "device": clone })).await;
    assert!(
        e["message"].as_str().unwrap().contains("pool release"),
        "{e}"
    );

    // The pool's own removal still works.
    c.ok("pool.release", json!({ "device": clone })).await;
    c.ok("base.delete", json!({ "base": "Base" })).await;
    assert_eq!(c.ok("device.list", json!({})).await[0]["name"], "Src");
    h.stop().await;
}

/// A new daemon on the files of a stopped one.
async fn restart(h: Harness) -> (tempfile::TempDir, TestDaemon, Conn) {
    let tmp = h.stop_keeping_files().await;
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let mut c = Conn::open(&d.paths.endpoint()).await;
    c.ok(
        "hello",
        json!({ "version": jidr_daemon::VERSION, "client": "test" }),
    )
    .await;
    (tmp, d, c)
}

/// Regression: after a daemon restart a `--ttl` lease had a new id and
/// ended within the 2 minute grace period.
#[tokio::test]
async fn pool_leases_keep_their_id_and_end_across_a_restart() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    base(&mut c).await;
    let ttl = c
        .run("pool.get", json!({ "base": "Base", "ttl_s": 7200 }))
        .await["lease"]
        .clone();
    // Its connection stays open until the daemon stops.
    let conn = c.run("pool.get", json!({ "base": "Base" })).await["lease"].clone();

    let (_tmp, d, mut c) = restart(h).await;
    let list = c.ok("pool.list", json!({})).await;
    let of = |id: &Value| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|r| r["lease"]["id"] == *id)
            .unwrap_or_else(|| panic!("lease {id} is gone: {list}"))["lease"]
            .clone()
    };
    assert_eq!(of(&ttl["id"])["expires_at"], ttl["expires_at"]);
    assert_eq!(of(&conn["id"])["holder"]["kind"], "ttl");
    let state = d.daemon.state();
    let reaped = state.reap(Utc::now() + Duration::seconds(121)).await;
    assert_eq!(json!(reaped), json!([conn["id"]]), "only the connection's");
    c.ok("pool.renew", json!({ "lease": ttl["id"] })).await;
    d.stop().await;
}

#[tokio::test]
async fn pool_lease_that_expired_while_the_daemon_was_down_is_reaped() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    base(&mut c).await;
    c.run("pool.get", json!({ "base": "Base", "ttl_s": 1 }))
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;

    let (_tmp, d, mut c) = restart(h).await;
    // The reaper's first pass is at start.
    let mut left = 1;
    for _ in 0..500 {
        left = c.ok("pool.list", json!({})).await.as_array().unwrap().len();
        if left == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(left, 0);
    assert_eq!(c.ok("base.list", json!({})).await[0]["leases"], 0);
    d.stop().await;
}
