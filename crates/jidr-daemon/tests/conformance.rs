//! Protocol conformance over a real Unix socket (fake backend, no emulator).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use common::Harness;
use serde_json::json;

#[tokio::test]
async fn bad_json_is_parse_error() {
    let h = Harness::start().await;
    let mut c = h.conn().await;
    c.send_raw("{not json").await;
    let r = c.read().await;
    assert_eq!(r["error"]["code"], -32700);
    assert_eq!(r["id"], serde_json::Value::Null);
    // The connection survives.
    c.send_raw(r#"{"jsonrpc":"1.0","id":7,"method":"hello"}"#)
        .await;
    let r = c.read().await;
    assert_eq!(r["error"]["code"], -32600);
    assert_eq!(r["id"], 7);
    h.stop().await;
}

#[tokio::test]
async fn hello_is_required_and_stale_clients_are_refused() {
    let h = Harness::start().await;
    let mut c = h.conn().await;
    assert_eq!(c.err("device.list", json!({})).await["code"], -32600);
    let e = c.err("hello", json!({ "version": "0.0.0-old" })).await;
    assert_eq!(e["code"], -32008);
    assert_eq!(e["data"]["code"], "daemon_stale");
    assert_eq!(e["data"]["exit_code"], 8);
    assert_eq!(e["data"]["details"]["daemon_version"], jidr_daemon::VERSION);
    let ok = c
        .ok("hello", json!({ "version": jidr_daemon::VERSION }))
        .await;
    assert_eq!(ok["protocol"], "0.1");
    c.ok("device.list", json!({})).await;
    h.stop().await;
}

#[tokio::test]
async fn unknown_method_and_params() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    assert_eq!(c.err("device.explode", json!({})).await["code"], -32601);
    let e = c
        .err("device.create", json!({ "nmae": "x", "image": "35" }))
        .await;
    assert_eq!(e["code"], -32602);
    assert!(e["message"].as_str().unwrap().contains("nmae"), "{e}");
    let e = c
        .err("device.start", json!({ "device": "p", "cold_boot": "yes" }))
        .await;
    assert_eq!(e["code"], -32602, "type errors are usage errors too: {e}");
    let e = c.err("hello", json!({ "version": "x", "extra": 1 })).await;
    assert!(e["message"].as_str().unwrap().contains("extra"), "{e}");
    h.stop().await;
}

#[tokio::test]
async fn commands_list_describes_every_command() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let list = c.ok("commands.list", json!({})).await;
    let list = list.as_array().unwrap();
    let start = list.iter().find(|s| s["id"] == "device.start").unwrap();
    assert_eq!(start["longRunning"], true);
    assert_eq!(start["locksDevice"], true);
    assert_eq!(start["params"]["properties"]["device"]["type"], "string");
    let delete = list.iter().find(|s| s["id"] == "device.delete").unwrap();
    assert_eq!(delete["destructive"], true);
    for s in list {
        assert!(!s["label"].as_str().unwrap().is_empty(), "{s}");
        assert_eq!(s["params"]["type"], "object", "{s}");
    }
    h.stop().await;
}

#[tokio::test]
async fn device_lifecycle() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let d = c
        .ok(
            "device.create",
            json!({ "name": "Phone A", "image": "35:google_apis", "ram_mb": 3072 }),
        )
        .await;
    assert_eq!(d["root"]["mode"], "adb", "D7: adb where allowed");
    assert_eq!(d["avd"], "Phone_A");
    let e = c
        .err("device.create", json!({ "name": "phone a", "image": "35" }))
        .await;
    assert_eq!(e["data"]["code"], "usage");
    let e = c
        .err(
            "device.create",
            json!({ "name": "PS", "image": "35:google_apis_playstore", "root_mode": "adb" }),
        )
        .await;
    assert_eq!(e["data"]["code"], "usage");
    let ps = c
        .ok(
            "device.create",
            json!({ "name": "PS", "image": "35:google_apis_playstore" }),
        )
        .await;
    assert_eq!(ps["root"]["mode"], "none");
    let e = c
        .err("device.create", json!({ "name": "B", "image": "29" }))
        .await;
    assert_eq!(e["data"]["code"], "sdk", "image not installed: {e}");

    let details = c.ok("device.details", json!({ "device": "Phone A" })).await;
    assert_eq!(details["config"]["hw.ramSize"], "3072");

    let e = c
        .err("device.connect_info", json!({ "device": "Phone A" }))
        .await;
    assert_eq!(e["data"]["code"], "not_found");
    let started = c.run("device.start", json!({ "device": "Phone A" })).await;
    assert_eq!(started["status"]["state"], "running");
    let ci = c
        .ok("device.connect_info", json!({ "device": "Phone A" }))
        .await;
    assert!(ci["grpc_token"].as_str().unwrap().starts_with("fake-token"));
    assert!(
        ci["grpc_endpoint"]
            .as_str()
            .unwrap()
            .starts_with("127.0.0.1:")
    );

    // adb-backed commands go through the fake adb.
    let apk = h.tmp.path().join("app.apk");
    std::fs::write(&apk, b"apk").unwrap();
    c.ok("file.install", json!({ "device": "Phone A", "apk": apk }))
        .await;
    let gone = h.tmp.path().join("split_gone.apk");
    let e = c
        .err(
            "file.install",
            json!({ "device": "Phone A", "apk": apk, "splits": [gone] }),
        )
        .await;
    assert_eq!(e["data"]["code"], "usage");
    assert!(
        e["message"].as_str().unwrap().contains("split_gone.apk"),
        "{e}"
    );
    let log = c
        .ok("logcat.dump", json!({ "device": "Phone A", "lines": 10 }))
        .await;
    assert!(log["text"].as_str().unwrap().contains("hello"));

    let e = c
        .err(
            "device.edit",
            json!({ "device": "Phone A", "ram_mb": 4096 }),
        )
        .await;
    assert_eq!(
        e["data"]["code"], "busy",
        "hardware edits need a stopped device"
    );
    c.ok("device.stop", json!({ "device": "Phone A" })).await;
    c.ok(
        "device.edit",
        json!({ "device": "Phone A", "ram_mb": 4096, "name": "Phone B" }),
    )
    .await;
    let copy = c
        .ok(
            "device.clone",
            json!({ "device": "Phone B", "name": "Phone C" }),
        )
        .await;
    assert_eq!(copy["launch"]["force_cold_boot"], true);
    c.run("device.start", json!({ "device": "Phone C" })).await;
    let launches = h.backend.launches();
    assert!(
        launches.last().unwrap().1.cold_boot,
        "a clone's first boot is cold"
    );
    c.ok("device.reset", json!({ "device": "Phone C" })).await;
    c.ok("device.delete", json!({ "device": "Phone C" })).await;
    c.ok("device.delete", json!({ "device": "Phone B" })).await;
    c.ok("device.delete", json!({ "device": "PS" })).await;
    assert_eq!(c.ok("device.list", json!({})).await, json!([]));
    assert!(h.backend.running().is_empty());
    h.stop().await;
}

#[tokio::test]
async fn busy_lock_names_the_holder() {
    let h = Harness::start().await;
    let mut a = h.client().await;
    let mut b = h.client().await;
    a.ok("device.create", json!({ "name": "Slow", "image": "35" }))
        .await;
    let gate = h.backend.gate_starts();
    // A starts: the job holds the lock while the backend blocks.
    let started = a.ok("device.start", json!({ "device": "Slow" })).await;
    assert_eq!(started["pending"], true);
    let job = started["job"].clone();
    let e = b.err("device.stop", json!({ "device": "Slow" })).await;
    assert_eq!(e["code"], -32004);
    assert_eq!(e["data"]["code"], "busy");
    assert_eq!(e["data"]["details"]["op"], "device.start");
    assert_eq!(e["data"]["details"]["holder"], job, "the holder is the job");
    // Reads don't take the lock.
    b.ok("device.details", json!({ "device": "Slow" })).await;
    gate.add_permits(1);
    let done = a.ok("jobs.wait", json!({ "job": job })).await;
    assert_eq!(done["state"], "succeeded");
    assert_eq!(done["result"]["status"]["state"], "running");
    b.ok("device.stop", json!({ "device": "Slow" })).await;
    h.stop().await;
}

#[tokio::test]
async fn crash_is_reported_not_restarted() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "Crashy", "image": "35" }))
        .await;
    let d = c.run("device.start", json!({ "device": "Crashy" })).await;
    let pid = d["runtime"]["pid"].as_u64().unwrap() as u32;
    h.backend.crash(pid);
    let mut state = json!(null);
    for _ in 0..100 {
        let list = c.ok("device.list", json!({})).await;
        state = list[0]["status"].clone();
        if state["state"] == "crashed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state["state"], "crashed", "{state}");
    assert_eq!(state["reason"], "fake crash");
    assert_eq!(h.backend.launches().len(), 1, "D9: no auto-restart");
    // A crashed device can be started again.
    c.run("device.start", json!({ "device": "Crashy" })).await;
    h.stop().await;
}

/// An emulator that stopped answering is ended without asking it to shut
/// down, which it couldn't.
#[tokio::test]
async fn a_hung_emulator_is_ended_without_a_save() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "Hung", "image": "35" }))
        .await;
    let d = c.run("device.start", json!({ "device": "Hung" })).await;
    h.backend.hang(d["runtime"]["pid"].as_u64().unwrap() as u32);
    let mut state = json!(null);
    for _ in 0..100 {
        state = c.ok("device.list", json!({})).await[0]["status"].clone();
        if state["state"] == "crashed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state["state"], "crashed", "{state}");
    assert_eq!(h.backend.unsaved_stops().len(), 1);
    h.stop().await;
}

#[tokio::test]
async fn endpoint_is_private_and_single_instance() {
    let h = Harness::start().await;
    let endpoint = h.paths.endpoint();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let jidr_core::Endpoint::Unix(path) = &endpoint else {
            panic!("a Unix socket on Unix: {endpoint}");
        };
        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let err = jidr_daemon::server::bind(&endpoint).unwrap_err();
    assert_eq!(err.code, jidr_core::ErrorCode::Busy);
    assert!(endpoint.is_listening());
    h.stop().await;
    assert!(!endpoint.exists(), "endpoint gone on shutdown");
    assert!(!endpoint.is_listening());
}

/// D54: two data directories (`JIDR_HOME`s) get two endpoints, so two test
/// daemons never meet.
#[tokio::test]
async fn each_data_dir_has_its_own_endpoint() {
    let a = Harness::start().await;
    let b = Harness::start().await;
    assert_ne!(a.paths.endpoint(), b.paths.endpoint());
    assert!(a.paths.endpoint().is_listening() && b.paths.endpoint().is_listening());
    a.stop().await;
    b.stop().await;
}

/// D54, ADR-0005: the pipe admits only the user running the daemon. The
/// default pipe DACL would also give Everyone and the anonymous account read
/// access.
#[cfg(windows)]
#[tokio::test]
async fn the_pipe_admits_only_the_current_user() {
    use jidr_daemon::transport::{Listener, pipe_security};
    let tmp = tempfile::tempdir().unwrap();
    let endpoint = jidr_core::JidrPaths::under(tmp.path()).endpoint();
    let listener = Listener::bind(&endpoint).unwrap();
    let sid = pipe_security::current_user_sid().unwrap();
    let dacl = listener.pipe_dacl().unwrap();
    assert!(
        dacl.starts_with("D:P"),
        "protected, nothing inherited: {dacl}"
    );
    assert_eq!(dacl.matches("(A;").count(), 1, "one allow entry: {dacl}");
    assert!(
        allow_entry_grants_full_access_to(&dacl, &sid),
        "the allow entry gives the current user full access: {dacl}"
    );
}

/// Whether the one `(A;…)` entry of an SDDL DACL grants `FA` (full access) to
/// `sid`. SDDL rendering abbreviates well-known SIDs, so a machine or domain
/// account with RID 500 (the built-in Administrator, which the GitHub runner
/// uses) shows up as `LA`.
fn allow_entry_grants_full_access_to(dacl: &str, sid: &str) -> bool {
    let Some(start) = dacl.find("(A;") else {
        return false;
    };
    let entry = &dacl[start + 1..];
    let entry = entry.split(')').next().unwrap_or_default();
    let fields: Vec<&str> = entry.split(';').collect();
    let (Some(rights), Some(trustee)) = (fields.get(2), fields.last()) else {
        return false;
    };
    let is_admin_account = sid.starts_with("S-1-5-21-") && sid.ends_with("-500");
    *rights == "FA" && (*trustee == sid || (is_admin_account && *trustee == "LA"))
}

#[test]
fn the_dacl_trustee_matches_the_sid_or_its_sddl_alias() {
    let admin = "S-1-5-21-1-2-3-500";
    let user = "S-1-5-21-1-2-3-1001";
    assert!(allow_entry_grants_full_access_to("D:P(A;;FA;;;LA)", admin));
    assert!(!allow_entry_grants_full_access_to("D:P(A;;FA;;;LA)", user));
    assert!(allow_entry_grants_full_access_to(
        &format!("D:P(A;;FA;;;{user})"),
        user
    ));
    assert!(!allow_entry_grants_full_access_to(
        &format!("D:P(A;;FA;;;{admin})"),
        user
    ));
    assert!(!allow_entry_grants_full_access_to(
        &format!("D:P(A;;GR;;;{user})"),
        user
    ));
}

/// Regression guard: a client that connects while the daemon is between pipe
/// instances is retried, not refused, so many clients at once all get in.
#[tokio::test]
async fn many_clients_connect_at_once() {
    let h = Harness::start().await;
    let mut tasks = Vec::new();
    for _ in 0..32 {
        let endpoint = h.paths.endpoint();
        tasks.push(tokio::spawn(async move {
            jidr_client::Client::connect(&endpoint, "test")
                .await
                .map(|_| ())
        }));
    }
    for t in tasks {
        t.await.unwrap().unwrap();
    }
    h.stop().await;
}

/// Regression (9e manual check, 2026-10-16): with the emulator from Android
/// Studio's SDK and the image only in Jidr's private SDK, the emulator
/// rejected the private SDK as `ANDROID_SDK_ROOT` ("Broken AVD system path")
/// and exited. The launch names the image directory as `-sysdir`.
#[tokio::test]
async fn a_private_sdk_image_launches_with_its_sysdir() {
    let h = Harness::start().await;
    let image = jidr_core::ImageRef::new(34, "google_apis", jidr_sdk::host::host_abi());
    let dir = h.paths.sdk().join(image.sysdir());
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["source.properties", "system.img", "ramdisk.img"] {
        std::fs::write(dir.join(f), b"x").unwrap();
    }
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "Private", "image": "34" }))
        .await;
    c.run("device.start", json!({ "device": "Private" })).await;
    let spec = h.backend.specs().pop().unwrap();
    assert_eq!(spec.sdk_root, h.paths.sdk());
    assert_eq!(spec.sysdir, dir);
    h.stop().await;
}

/// #123: Android 17 is `android-37.0` in Google's listings. `--image 37`
/// finds it, `36.1` names Android 16 QPR2, and both launch from their own
/// folder.
#[tokio::test]
async fn minor_version_images_create_and_launch() {
    let h = Harness::start().await;
    let host = jidr_sdk::host::host_abi();
    let mut c = h.client().await;
    for (version, selector, name) in [("37.0", "37", "Seventeen"), ("36.1", "36.1", "QPR")] {
        let image = jidr_core::ImageRef::with_version(version, "google_apis", host).unwrap();
        let dir = h.paths.sdk().join(image.sysdir());
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["source.properties", "system.img", "ramdisk.img"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let d = c
            .ok("device.create", json!({ "name": name, "image": selector }))
            .await;
        assert_eq!(
            serde_json::from_value::<jidr_core::ImageRef>(d["image"].clone()).unwrap(),
            image
        );
        c.run("device.start", json!({ "device": name })).await;
        assert_eq!(h.backend.specs().pop().unwrap().sysdir, dir);
    }
    let list = c.ok("image.list", json!({})).await;
    let versions: Vec<String> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            serde_json::from_value::<jidr_core::ImageRef>(i.clone())
                .unwrap()
                .version()
        })
        .collect();
    assert!(versions.contains(&"37.0".to_string()), "{versions:?}");
    assert!(versions.contains(&"36.1".to_string()), "{versions:?}");
    h.stop().await;
}

/// Gap B4: settings live in the daemon (`settings.json`), so `device.create`
/// without `root_mode` and the quick-boot launch flag follow them for every
/// client.
#[tokio::test]
async fn settings_drive_create_and_quick_boot() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let s = c.ok("settings.get", json!({})).await;
    assert_eq!(
        s,
        json!({ "default_root_mode": "adb", "quick_boot": true, "budget_percent": 75, "auto_hibernate_minutes": 0, "remote_paths": "confined", "transfers_max_mb": 8192 })
    );
    // Default adb, but Play Store images refuse adb root: none.
    let ps = c
        .ok(
            "device.create",
            json!({ "name": "PS", "image": "35:google_apis_playstore" }),
        )
        .await;
    assert_eq!(ps["root"]["mode"], "none");

    let s = c
        .ok(
            "settings.set",
            json!({ "default_root_mode": "none", "quick_boot": false }),
        )
        .await;
    assert_eq!(
        s,
        json!({ "default_root_mode": "none", "quick_boot": false, "budget_percent": 75, "auto_hibernate_minutes": 0, "remote_paths": "confined", "transfers_max_mb": 8192 })
    );
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(h.paths.settings_file()).unwrap()).unwrap();
    assert_eq!(saved, s);
    // Only the given fields change.
    let s = c.ok("settings.set", json!({ "quick_boot": true })).await;
    assert_eq!(s["default_root_mode"], "none");
    c.ok("settings.set", json!({ "quick_boot": false })).await;
    // D53: the remote-path settings are stored; bad values are `usage`.
    let s = c
        .ok(
            "settings.set",
            json!({ "remote_paths": "trusted", "transfers_max_mb": 100 }),
        )
        .await;
    assert_eq!(s["remote_paths"], "trusted");
    assert_eq!(s["transfers_max_mb"], 100);
    assert_eq!(
        c.err("settings.set", json!({ "remote_paths": "open" }))
            .await["code"],
        -32602
    );
    assert_eq!(
        c.err("settings.set", json!({ "transfers_max_mb": 0 }))
            .await["code"],
        -32602
    );
    c.ok(
        "settings.set",
        json!({ "remote_paths": "confined", "transfers_max_mb": 8192 }),
    )
    .await;
    assert_eq!(
        c.err("settings.set", json!({ "quick": true })).await["code"],
        -32602
    );

    let d = c
        .ok("device.create", json!({ "name": "Plain", "image": "35" }))
        .await;
    assert_eq!(d["root"]["mode"], "none");
    c.run("device.start", json!({ "device": "Plain" })).await;
    let (_, opts) = h.backend.launches().pop().unwrap();
    assert!(!opts.snapshot_save, "quick_boot off: -no-snapshot-save");

    // G14: device.details carries the image's pristine ramdisk hash.
    let det = c.ok("device.details", json!({ "device": "Plain" })).await;
    assert_eq!(
        det["pristine_ramdisk_sha256"],
        "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"
    );
    h.stop().await;
}
