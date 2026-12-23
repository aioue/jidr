//! Path confinement on remote connections (D53, decision 3): a `dial`-marked
//! connection names only files in the transfers folder while `remote_paths`
//! is `confined`; local connections are unchanged.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};

use common::{Conn, Harness};
use jidr_testkit::{Call, Reply, install_fake_fn};
use serde_json::{Value, json};

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

/// A connection that sent `dial` and then `hello`.
async fn remote(h: &Harness) -> Conn {
    let mut c = h.conn().await;
    c.send_raw(DIAL).await;
    let r = c
        .call(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "protocol": "0.1", "client": "test" }),
        )
        .await;
    assert!(r.get("result").is_some(), "{r}");
    c
}

/// Replaces the fake adb's rules with one that logs its arguments.
fn logging_adb(h: &Harness) -> PathBuf {
    let log = h.tmp.path().join("adb.log");
    let adb = h
        .tmp
        .path()
        .join("studio/platform-tools")
        .join(format!("adb{}", std::env::consts::EXE_SUFFIX));
    jidr_testkit::set_rules(
        &adb,
        &json!([{ "log_args_to": log, "stdout": "Success\n" }]),
    )
    .unwrap();
    log
}

fn adb_log(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

async fn running_device(c: &mut Conn, name: &str) {
    c.ok("device.create", json!({ "name": name, "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": name })).await;
}

/// A file in the transfers folder, as an upload would leave it.
fn stored(h: &Harness, name: &str) -> PathBuf {
    let dir = h.paths.transfers_dir().join("abc123");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, b"apk").unwrap();
    p
}

fn outside(e: &Value, param: &str) -> bool {
    e["data"]["code"] == "usage"
        && e["data"]["details"]["reason"] == "outside_transfers"
        && e["data"]["details"]["param"] == param
}

#[tokio::test]
async fn an_apk_outside_the_folder_is_refused_and_one_inside_reaches_adb() {
    let h = Harness::start().await;
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let log = logging_adb(&h);
    let mut c = remote(&h).await;

    let elsewhere = h.tmp.path().join("app.apk");
    std::fs::write(&elsewhere, b"apk").unwrap();
    let r = c
        .call("file.install", json!({ "device": "P", "apk": elsewhere }))
        .await;
    assert!(outside(&r["error"], "apk"), "{r}");
    assert!(!adb_log(&log).contains("install"));

    let inside = stored(&h, "app.apk");
    c.ok("file.install", json!({ "device": "P", "apk": inside }))
        .await;
    let l = adb_log(&log);
    assert!(l.contains("install") && l.contains("app.apk"), "{l}");

    // The same outside path on a local connection works as before.
    local
        .ok("file.install", json!({ "device": "P", "apk": elsewhere }))
        .await;
    h.stop().await;
}

#[tokio::test]
async fn every_split_apk_must_be_inside_the_folder_too() {
    let h = Harness::start().await;
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let log = logging_adb(&h);
    let mut c = remote(&h).await;

    let base = stored(&h, "base.apk");
    let inside = stored(&h, "split_en.apk");
    let elsewhere = h.tmp.path().join("split_arm64.apk");
    std::fs::write(&elsewhere, b"apk").unwrap();
    let r = c
        .call(
            "file.install",
            json!({ "device": "P", "apk": base, "splits": [inside, elsewhere] }),
        )
        .await;
    assert!(outside(&r["error"], "splits"), "{r}");
    assert!(!adb_log(&log).contains("install"));

    c.ok(
        "file.install",
        json!({ "device": "P", "apk": base, "splits": [inside] }),
    )
    .await;
    let l = adb_log(&log);
    assert!(
        l.contains("install-multiple") && l.contains("split_en.apk"),
        "{l}"
    );
    h.stop().await;
}

#[tokio::test]
async fn parent_components_and_relative_paths_are_refused() {
    let h = Harness::start().await;
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;
    let inside = stored(&h, "app.apk");
    let dotted = h.paths.transfers_dir().join("..").join("x.apk");
    let deep = inside.parent().unwrap().join("..").join("..").join("..");
    for apk in [
        dotted.display().to_string(),
        "app.apk".to_string(),
        deep.join("x").display().to_string(),
    ] {
        let r = c
            .call("file.install", json!({ "device": "P", "apk": apk }))
            .await;
        assert!(outside(&r["error"], "apk"), "{apk}: {r}");
    }
    h.stop().await;
}

#[tokio::test]
async fn an_out_path_is_checked_through_its_parent() {
    let h = Harness::start().await;
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;
    stored(&h, "keep");

    let bad = h.tmp.path().join("shot.png");
    let r = c
        .call(
            "file.pull",
            json!({ "device": "P", "remote": "/sdcard/x", "local": bad }),
        )
        .await;
    assert!(outside(&r["error"], "local"), "{r}");

    // Not there yet, but its parent is inside: the check passes (the
    // provider may still fail on the fake device, never with this reason).
    let fresh = h.paths.transfers_dir().join("abc123").join("new.bin");
    let r = c
        .call(
            "file.pull",
            json!({ "device": "P", "remote": "/sdcard/x", "local": fresh }),
        )
        .await;
    assert!(!outside(&r["error"], "local"), "{r}");
    h.stop().await;
}

#[tokio::test]
async fn settings_set_cannot_lift_confinement_from_a_remote_connection() {
    let h = Harness::start().await;
    let mut c = remote(&h).await;
    for p in [
        json!({ "remote_paths": "trusted" }),
        json!({ "transfers_max_mb": 10 }),
    ] {
        let r = c.call("settings.set", p).await;
        assert_eq!(r["error"]["data"]["code"], "usage", "{r}");
    }
    let s = c.ok("settings.get", json!({})).await;
    assert_eq!(s["remote_paths"], "confined");
    c.ok("settings.set", json!({ "quick_boot": false })).await;

    let mut local = h.client().await;
    let s = local
        .ok("settings.set", json!({ "remote_paths": "trusted" }))
        .await;
    assert_eq!(s["remote_paths"], "trusted");
    h.stop().await;
}

#[tokio::test]
async fn trusted_accepts_any_path_on_a_remote_connection() {
    let h = Harness::start().await;
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let log = logging_adb(&h);
    local
        .ok("settings.set", json!({ "remote_paths": "trusted" }))
        .await;
    let mut c = remote(&h).await;
    let elsewhere = h.tmp.path().join("app.apk");
    std::fs::write(&elsewhere, b"apk").unwrap();
    c.ok("file.install", json!({ "device": "P", "apk": elsewhere }))
        .await;
    assert!(adb_log(&log).contains("install"));
    h.stop().await;
}

#[tokio::test]
async fn file_sync_start_is_refused_on_a_remote_connection() {
    let h = Harness::start().await;
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;
    let dir = h.paths.transfers_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let r = c
        .call("file.sync.start", json!({ "device": "P", "local": dir }))
        .await;
    assert_eq!(r["error"]["data"]["code"], "usage", "{r}");
    assert!(
        r["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not available on remote hosts"),
        "{r}"
    );
    h.stop().await;
}

/// adb with one ready phone that answers a screenshot.
fn phone_adb(h: &Harness) {
    let dir = h.tmp.path().join("studio/platform-tools");
    install_fake_fn(&dir, "adb", |call: &Call, reply: &mut Reply| {
        match (call.arg(0), call.arg(1)) {
            ("devices", _) => reply.out(
                "List of devices attached\nR5CT1234ABC device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n\n",
            ),
            ("exec-out", _) => reply.out(
                b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x04\x38\x00\x00\x09\x60rest",
            ),
            ("shell", "getprop") => reply.out("[ro.product.model]: [Pixel 8]\n"),
            ("shell", cmd) => reply.out(format!("ran: {cmd}\n")),
            _ => {}
        }
        0
    })
    .unwrap();
}

#[tokio::test]
async fn a_remote_output_with_no_path_lands_in_the_transfers_folder() {
    let h = Harness::start().await;
    phone_adb(&h);
    let mut c = remote(&h).await;
    let dir = h.paths.transfers_dir();
    assert!(
        !dir.exists(),
        "the first upload makes the folder, not this test"
    );

    let shot = c
        .ok("physical.screenshot", json!({ "device": "R5CT1234ABC" }))
        .await;
    let path = PathBuf::from(shot["path"].as_str().unwrap());
    assert!(path.starts_with(&dir), "{shot}");
    assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));

    // `inline` still answers in the reply and writes nothing.
    let inline = c
        .ok(
            "physical.screenshot",
            json!({ "device": "R5CT1234ABC", "inline": true }),
        )
        .await;
    assert!(inline.get("path").is_none(), "{inline}");

    h.stop().await;
}

#[tokio::test]
async fn an_out_path_can_not_name_a_hash_folder_or_a_part_file() {
    let h = Harness::start().await;
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;
    let hash = "a".repeat(64);
    let dir = h.paths.transfers_dir();
    for local_path in [
        dir.join(&hash).join("x.apk"),
        dir.join(&hash),
        dir.join(format!("{hash}.part")),
        dir.join("any.part"),
    ] {
        let r = c
            .call(
                "file.pull",
                json!({ "device": "P", "remote": "/sdcard/x", "local": local_path }),
            )
            .await;
        assert_eq!(r["error"]["data"]["code"], "usage", "{r}");
        assert_eq!(r["error"]["data"]["details"]["reason"], "reserved", "{r}");
        assert_eq!(r["error"]["data"]["details"]["param"], "local", "{r}");
    }
    // An ordinary name at the folder's root passes the check.
    let r = c
        .call(
            "file.pull",
            json!({ "device": "P", "remote": "/sdcard/x", "local": dir.join("shot.png") }),
        )
        .await;
    assert!(!outside(&r["error"], "local"), "{r}");
    assert_ne!(r["error"]["data"]["details"]["reason"], "reserved", "{r}");
    h.stop().await;
}

#[tokio::test]
async fn an_explicit_output_in_the_folder_passes_before_the_folder_exists() {
    let h = Harness::start().await;
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;
    let dir = h.paths.transfers_dir();
    assert!(!dir.exists());
    let r = c
        .call(
            "file.pull",
            json!({ "device": "P", "remote": "/sdcard/x", "local": dir.join("shot.png") }),
        )
        .await;
    assert!(!outside(&r["error"], "local"), "{r}");
    // A path beside the folder is still outside.
    let r = c
        .call(
            "file.pull",
            json!({ "device": "P", "remote": "/sdcard/x", "local": format!("{}-evil/x", dir.display()) }),
        )
        .await;
    assert!(outside(&r["error"], "local"), "{r}");
    h.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_dangling_link_in_the_folder_is_outside() {
    let h = Harness::start().await;
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;
    let dir = h.paths.transfers_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let nowhere = h.tmp.path().join("nowhere");
    let file_link = dir.join("dangling");
    let dir_link = dir.join("dangling-dir");
    std::os::unix::fs::symlink(nowhere.join("x"), &file_link).unwrap();
    std::os::unix::fs::symlink(&nowhere, &dir_link).unwrap();
    for local_path in [file_link, dir_link.join("x")] {
        let r = c
            .call(
                "file.pull",
                json!({ "device": "P", "remote": "/sdcard/x", "local": local_path }),
            )
            .await;
        assert!(
            outside(&r["error"], "local"),
            "{}: {r}",
            local_path.display()
        );
    }
    assert!(!nowhere.exists());
    h.stop().await;
}

#[tokio::test]
async fn a_default_output_at_the_folder_root_is_listed_read_and_deleted() {
    let h = Harness::start().await;
    phone_adb(&h);
    let mut c = remote(&h).await;
    let shot = c
        .ok("physical.screenshot", json!({ "device": "R5CT1234ABC" }))
        .await;
    let path = shot["path"].as_str().unwrap().to_string();

    let list = c.ok("transfer.list", json!({})).await;
    let entry = list["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == path.as_str())
        .unwrap_or_else(|| panic!("{path} not listed: {list}"));
    assert!(entry["sha256"].is_null(), "{entry}");
    assert!(entry["size"].as_u64().unwrap() > 0);

    let read = c.ok("transfer.read", json!({ "path": path })).await;
    assert_eq!(read["eof"], true);
    c.ok("transfer.delete", json!({ "path": path })).await;
    assert!(!Path::new(&path).exists());
    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["files"], json!([]));
    h.stop().await;
}
