//! Remote syncs (D53, #136): `file.sync.start` without `local` on a `dial`
//! connection syncs a staging folder in the transfers folder, which belongs
//! to that connection and goes away with the sync. The transfers folder
//! keeps staging apart: no expiry, no listing, reserved for outputs, deleted
//! in only by its owner, and removed at daemon start. `transfer.put` fills
//! a staging folder at relative paths, placing each file in one rename.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::Engine;
use common::{Conn, Harness};
use jidr_testkit::install_fake;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// A connection that sent `dial` and then `hello`, from ssh client 10.0.0.2.
async fn remote(h: &Harness) -> Conn {
    remote_from(h, "10.0.0.2").await
}

/// A connection that sent `dial` from ssh client `address`, then `hello`.
async fn remote_from(h: &Harness, address: &str) -> Conn {
    let dial = json!({
        "jsonrpc": "2.0",
        "method": "dial",
        "params": {
            "ssh_client": format!("{address} 5000 22"),
            "ssh_connection": format!("{address} 5000 10.0.0.1 22"),
        },
    });
    let mut c = h.conn().await;
    c.send_raw(&dial.to_string()).await;
    let r = c
        .call(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "protocol": "0.1", "client": "test" }),
        )
        .await;
    assert!(r.get("result").is_some(), "{r}");
    c
}

/// Replaces the fake SDK's adb with one that logs its arguments.
fn logging_adb(h: &Harness) -> PathBuf {
    let log = h.tmp.path().join("adb.log");
    install_fake(
        &h.tmp.path().join("studio/platform-tools"),
        "adb",
        &json!([{ "log_args_to": log, "stdout": "ok\n" }]),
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

/// Reads events until `pick` returns something, for at most 15 s.
async fn wait_for<T>(sub: &mut Conn, mut pick: impl FnMut(&str, &Value) -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let v = sub.read().await;
            if v["method"] == "event"
                && let Some(t) = pick(
                    v["params"]["topic"].as_str().unwrap_or_default(),
                    &v["params"]["data"],
                )
            {
                return t;
            }
        }
    })
    .await
    .expect("event never came")
}

async fn synced(sub: &mut Conn, id: &Value, ok: impl Fn(&Value) -> bool) -> Value {
    wait_for(sub, |topic, d| {
        (topic == "file.sync.synced" && &d["id"] == id && ok(d)).then(|| d.clone())
    })
    .await
}

/// Waits for sync `id`'s `file.sync.stopped` and returns its reason.
async fn stopped(sub: &mut Conn, id: &Value) -> Value {
    wait_for(sub, |topic, d| {
        (topic == "file.sync.stopped" && &d["id"] == id).then(|| d["reason"].clone())
    })
    .await
}

/// A remote sync's staging folder, checked to be `<transfers>/sync/<id>`.
fn staging_of(h: &Harness, s: &Value) -> PathBuf {
    let root = std::fs::canonicalize(h.paths.transfers_dir()).unwrap();
    let staging = PathBuf::from(s["staging"].as_str().expect("a staging folder"));
    assert_eq!(
        staging,
        root.join("sync").join(s["id"].as_str().unwrap()),
        "{s}"
    );
    assert_eq!(s["local"], s["staging"], "{s}");
    assert!(staging.is_dir(), "{s}");
    staging
}

async fn subscribed(h: &Harness) -> Conn {
    let mut sub = h.client().await;
    sub.ok("events.subscribe", json!({ "topics": ["file.sync."] }))
        .await;
    sub
}

#[tokio::test]
async fn a_remote_sync_pushes_its_staging_folder_and_ends_with_its_connection() {
    let h = Harness::start().await;
    let log = logging_adb(&h);
    let mut local = h.client().await;
    let mut sub = subscribed(&h).await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;

    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/site" }),
        )
        .await;
    let id = s["id"].clone();
    let staging = staging_of(&h, &s);
    assert_eq!(s["remote"], "/sdcard/Download/site");
    synced(&mut sub, &id, |_| true).await;

    // A file the client puts into staging reaches the device.
    std::fs::write(staging.join("index.html"), "<h1>hi</h1>").unwrap();
    synced(&mut sub, &id, |d| d["pushed"] == 1).await;
    let l = adb_log(&log);
    assert!(
        l.contains(&format!(
            "push {} /sdcard/Download/site/",
            staging.join("index.html").display()
        )),
        "{l}"
    );

    // Listed with its staging folder; a local sync has none.
    let list = local.ok("file.sync.list", json!({})).await;
    assert_eq!(list[0]["staging"], s["staging"], "{list}");

    drop(c);
    assert_eq!(stopped(&mut sub, &id).await, "client_gone");
    assert!(!staging.exists());
    assert_eq!(local.ok("file.sync.list", json!({})).await, json!([]));
    h.stop().await;
}

#[tokio::test]
async fn stop_and_replace_end_a_remote_sync_and_delete_its_staging() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    let mut sub = subscribed(&h).await;
    running_device(&mut local, "P").await;
    let mut first = remote(&h).await;
    let params = json!({ "device": "P", "remote": "/sdcard/Download/site" });

    // `file.sync.stop`, from any connection.
    let s = first.ok("file.sync.start", params.clone()).await;
    let staging = staging_of(&h, &s);
    local.ok("file.sync.stop", json!({ "id": s["id"] })).await;
    assert_eq!(stopped(&mut sub, &s["id"]).await, "requested");
    assert!(!staging.exists());

    // A reconnected client replaces its old sync while the old connection
    // is still open.
    let old = first.ok("file.sync.start", params.clone()).await;
    let old_staging = staging_of(&h, &old);
    let mut second = remote(&h).await;
    let mut again = params.clone();
    again["replace"] = old["id"].clone();
    let new = second.ok("file.sync.start", again).await;
    assert_eq!(stopped(&mut sub, &old["id"]).await, "requested");
    assert!(!old_staging.exists());
    let new_staging = staging_of(&h, &new);

    // The old connection closing leaves the new sync alone.
    drop(first);
    let list = local.ok("file.sync.list", json!({})).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["id"], new["id"], "{list}");
    assert!(new_staging.is_dir());

    // An id that names no sync is ignored.
    let other = second
        .ok(
            "file.sync.start",
            json!({
                "device": "P",
                "remote": "/sdcard/Download/other",
                "replace": "00000000-0000-4000-8000-000000000000",
            }),
        )
        .await;
    staging_of(&h, &other);

    // A sync of a local folder can't be replaced.
    let dir = h.tmp.path().join("mine");
    std::fs::create_dir_all(&dir).unwrap();
    let mine = local
        .ok("file.sync.start", json!({ "device": "P", "local": dir }))
        .await;
    let e = second
        .err(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/x", "replace": mine["id"] }),
        )
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(
        e["message"].as_str().unwrap().contains("not a remote sync"),
        "{e}"
    );
    h.stop().await;
}

/// ST-22: only the client that started a remote sync (the same ssh address
/// or TLS key, on any of its connections) replaces it, and only on the same
/// device. Anything else is `usage`, says nothing of whose sync it is, and
/// leaves the sync and its staging folder alone.
#[tokio::test]
async fn only_the_same_client_replaces_a_remote_sync_on_its_device() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    running_device(&mut local, "Q").await;
    let mut owner = remote_from(&h, "10.0.0.2").await;
    let params = json!({ "device": "P", "remote": "/sdcard/Download/site" });
    let s = owner.ok("file.sync.start", params.clone()).await;
    let staging = staging_of(&h, &s);
    std::fs::write(staging.join("mine.txt"), "mine").unwrap();

    let mut stranger = remote_from(&h, "10.0.0.3").await;
    let mut taking = params.clone();
    taking["replace"] = s["id"].clone();
    let mut same_client = remote_from(&h, "10.0.0.2").await;
    let mut other_device = taking.clone();
    other_device["device"] = json!("Q");
    for (conn, params) in [(&mut stranger, &taking), (&mut same_client, &other_device)] {
        let e = conn.err("file.sync.start", params.clone()).await;
        assert_eq!(e["data"]["code"], "usage", "{e}");
        let message = e["message"].as_str().unwrap();
        assert!(message.contains("only the client that started it"), "{e}");
        assert!(!e.to_string().contains("10.0.0.2"), "{e}");
        assert!(!e.to_string().contains(&*staging.to_string_lossy()), "{e}");
    }
    let list = local.ok("file.sync.list", json!({})).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["id"], s["id"], "{list}");
    assert_eq!(std::fs::read(staging.join("mine.txt")).unwrap(), b"mine");

    // The same client, reconnected, on the same device: replaced, files kept.
    let new = same_client.ok("file.sync.start", taking).await;
    let new_staging = staging_of(&h, &new);
    assert_eq!(
        std::fs::read(new_staging.join("mine.txt")).unwrap(),
        b"mine"
    );
    assert!(!staging.exists());
    drop(owner);
    h.stop().await;
}

#[tokio::test]
async fn local_and_remote_are_each_required_where_they_apply() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;
    let dir = h.tmp.path().join("mine");
    std::fs::create_dir_all(&dir).unwrap();

    // A local connection still names its folder.
    let e = local.err("file.sync.start", json!({ "device": "P" })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("local"), "{e}");
    // `replace` is for remote syncs only.
    let e = local
        .err(
            "file.sync.start",
            json!({ "device": "P", "local": dir, "replace": "00000000-0000-4000-8000-000000000000" }),
        )
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");

    // A remote connection names the device folder instead.
    let e = c.err("file.sync.start", json!({ "device": "P" })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("remote"), "{e}");
    // A `local: null` is the same as none.
    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "local": null, "remote": "/sdcard/Download/site" }),
        )
        .await;
    staging_of(&h, &s);
    // Nothing was left behind by the refused calls.
    let staged = std::fs::read_dir(h.paths.transfers_dir().join("sync"))
        .unwrap()
        .count();
    assert_eq!(staged, 1);
    h.stop().await;
}

/// Sets `path`'s modification time two days back.
fn age(path: &Path) {
    let two_days = SystemTime::now() - Duration::from_secs(2 * 24 * 3600);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(two_days)
        .unwrap();
}

/// Waits up to 15 s for the fake adb's log to contain `text`.
async fn logged(log: &Path, text: &str) {
    for _ in 0..150 {
        if adb_log(log).contains(text) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("adb never logged {text:?}: {}", adb_log(log));
}

#[tokio::test]
async fn staging_files_outlive_the_expiry_pass_and_stay_out_of_transfer_list() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    let mut sub = subscribed(&h).await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;
    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/site" }),
        )
        .await;
    let id = s["id"].clone();
    let staging = staging_of(&h, &s);
    synced(&mut sub, &id, |_| true).await;

    // A staging file two days old stays while its sync runs; an output at
    // the folder's root of the same age goes.
    std::fs::create_dir_all(staging.join("a")).unwrap();
    let file = staging.join("a").join("old.txt");
    std::fs::write(&file, "old").unwrap();
    let dir = h.paths.transfers_dir();
    let out = dir.join("shot.png");
    std::fs::write(&out, "png").unwrap();
    age(&file);
    age(&out);
    let removed = jidr_daemon::transfers::expire(&dir, SystemTime::now());
    assert_eq!(removed, 1);
    assert!(file.is_file());
    assert!(!out.exists());

    // `transfer.list` shows the root's files, never staging.
    std::fs::write(dir.join("kept.png"), "png").unwrap();
    let list = c.ok("transfer.list", json!({})).await;
    let files = list["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{list}");
    assert_eq!(files[0]["name"], "kept.png", "{list}");

    let syncs = local.ok("file.sync.list", json!({})).await;
    assert_eq!(syncs[0]["id"], id, "{syncs}");
    h.stop().await;
}

#[tokio::test]
async fn an_output_path_in_staging_is_reserved() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    // A loaded machine (another build holding it) can be slow to answer.
    local.read_timeout = Duration::from_secs(60);
    local
        .ok("device.create", json!({ "name": "P", "image": "35" }))
        .await;
    // `jobs.wait` with a `timeout_s`, so no single read waits on the boot.
    local
        .run_long("device.start", json!({ "device": "P" }))
        .await;
    let mut c = remote(&h).await;
    c.read_timeout = Duration::from_secs(60);
    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/site" }),
        )
        .await;
    let staging = staging_of(&h, &s);
    let sync_dir = h.paths.transfers_dir().join("sync");
    for out in [
        staging.join("x.png"),
        staging.clone(),
        sync_dir.clone(),
        sync_dir.join("other").join("x.png"),
        // `sync` in another case is the same folder on APFS or NTFS.
        h.paths.transfers_dir().join("SYNC").join("x.png"),
    ] {
        let r = c
            .call(
                "file.pull",
                json!({ "device": "P", "remote": "/sdcard/x", "local": out }),
            )
            .await;
        assert_eq!(r["error"]["data"]["code"], "usage", "{r}");
        assert_eq!(r["error"]["data"]["details"]["reason"], "reserved", "{r}");
        assert_eq!(r["error"]["data"]["details"]["param"], "local", "{r}");
    }
    h.stop().await;
}

#[tokio::test]
async fn leftover_staging_folders_are_removed_at_daemon_start() {
    let tmp = tempfile::tempdir().unwrap();
    let d = jidr_daemon::testing::TestDaemon::start(tmp.path())
        .await
        .unwrap();
    let dir = d.paths.transfers_dir();
    d.stop().await;

    // What a daemon that died with a remote sync running leaves behind.
    let leftover = dir.join("sync").join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(leftover.join("a")).unwrap();
    std::fs::write(leftover.join("a").join("b.txt"), "b").unwrap();
    let upload = dir.join("a".repeat(64)).join("app.apk");
    std::fs::create_dir_all(upload.parent().unwrap()).unwrap();
    std::fs::write(&upload, "apk").unwrap();

    let d = jidr_daemon::testing::TestDaemon::start(tmp.path())
        .await
        .unwrap();
    // Answered only once the daemon serves, after the cleanup.
    let mut c = common::Conn::open(&d.paths.endpoint()).await;
    c.ok(
        "hello",
        json!({ "version": jidr_daemon::VERSION, "client": "t" }),
    )
    .await;
    assert!(!dir.join("sync").exists());
    assert!(upload.is_file());
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn only_the_owning_connection_deletes_in_its_staging() {
    let h = Harness::start().await;
    let log = logging_adb(&h);
    let mut local = h.client().await;
    let mut sub = subscribed(&h).await;
    running_device(&mut local, "P").await;
    let mut owner = remote(&h).await;
    let mut other = remote(&h).await;
    let s = owner
        .ok(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/site" }),
        )
        .await;
    let id = s["id"].clone();
    let staging = staging_of(&h, &s);
    synced(&mut sub, &id, |_| true).await;
    std::fs::create_dir_all(staging.join("a")).unwrap();
    std::fs::write(staging.join("a").join("b.txt"), "b").unwrap();
    std::fs::write(staging.join("top.txt"), "t").unwrap();

    // Another remote connection, or a local one, can't.
    for c in [&mut other, &mut local] {
        let e = c
            .err(
                "transfer.delete",
                json!({ "path": staging.join("top.txt") }),
            )
            .await;
        assert_eq!(e["data"]["code"], "usage", "{e}");
        assert!(
            e["message"]
                .as_str()
                .unwrap()
                .contains("only the connection"),
            "{e}"
        );
    }
    assert!(staging.join("top.txt").is_file());

    // Not `sync/` itself, the staging folder itself, or a folder under
    // `sync/` that belongs to no running sync, even for the owner.
    let sync_dir = staging.parent().unwrap().to_path_buf();
    let stray = sync_dir.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&stray).unwrap();
    std::fs::write(stray.join("x.txt"), "x").unwrap();
    for path in [sync_dir.clone(), staging.clone(), stray.join("x.txt")] {
        let e = owner.err("transfer.delete", json!({ "path": path })).await;
        assert_eq!(e["data"]["code"], "usage", "{e}");
    }
    assert!(stray.join("x.txt").is_file());

    // The owner deletes its files; an emptied folder and the staging folder
    // stay, and the sync keeps running.
    owner
        .ok(
            "transfer.delete",
            json!({ "path": staging.join("a").join("b.txt") }),
        )
        .await;
    assert!(staging.join("a").is_dir());
    owner
        .ok(
            "transfer.delete",
            json!({ "path": staging.join("top.txt") }),
        )
        .await;
    owner
        .ok("transfer.delete", json!({ "path": staging.join("a") }))
        .await;
    assert!(staging.is_dir());
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
    std::fs::write(staging.join("new.txt"), "n").unwrap();
    logged(&log, &staging.join("new.txt").display().to_string()).await;
    let syncs = local.ok("file.sync.list", json!({})).await;
    assert_eq!(syncs[0]["id"], id, "{syncs}");
    h.stop().await;
}

// ---- the audit log ----------------------------------------------------------

/// The audit log's `transfer.delete` lines.
fn delete_lines(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|l| l["method"] == "transfer.delete")
        .collect()
}

/// Writes `n` files into `staging` and deletes each over `c`.
async fn delete_files(c: &mut Conn, staging: &Path, n: usize) {
    let dir = staging.join("build");
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..n {
        let file = dir.join(format!("{i}.o"));
        std::fs::write(&file, "o").unwrap();
        c.ok("transfer.delete", json!({ "path": file })).await;
        assert!(!file.exists());
    }
}

/// #182: a sync's deletes in its own staging folder share a line; any other
/// `transfer.delete` still has its own.
#[tokio::test]
async fn many_staging_deletes_share_an_audit_line_and_no_other_delete_does() {
    let h = Harness::start().await;
    logging_adb(&h);
    let audit = h.paths.audit_log();
    let mut local = h.client().await;
    let (mut owner, sync, staging) = with_sync(&h, &mut local).await;
    let mut other = remote(&h).await;

    delete_files(&mut owner, &staging, 200).await;
    // Files already gone are the same mirroring (a client that reconnects
    // deletes what went meanwhile).
    for i in 0..50 {
        let path = staging.join("away").join(format!("{i}.o"));
        let e = owner.err("transfer.delete", json!({ "path": path })).await;
        assert_eq!(e["data"]["code"], "not_found", "{e}");
    }
    // The first at once, like any destructive command; the rest are counted.
    let lines = delete_lines(&audit);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].get("count").is_none(), "{lines:?}");

    // While that group is open: a file outside staging, the staging folder
    // itself, a path that climbs out with `..`, bad params, and another
    // connection in this staging folder.
    let root = std::fs::canonicalize(h.paths.transfers_dir()).unwrap();
    let outside = root.join("out.png");
    std::fs::write(&outside, "png").unwrap();
    owner
        .ok("transfer.delete", json!({ "path": outside }))
        .await;
    assert!(!outside.exists());
    let keep = root.join("keep.png");
    std::fs::write(&keep, "png").unwrap();
    std::fs::write(staging.join("mine.txt"), "m").unwrap();
    // As text: joining `..` to a `\\?\` path resolves it on Windows.
    let climbing = ["..", "..", "keep.png"]
        .iter()
        .fold(staging.display().to_string(), |path, part| {
            format!("{path}{}{part}", std::path::MAIN_SEPARATOR)
        });
    let mut refused = 0;
    for params in [
        json!({ "path": staging }),
        json!({ "path": climbing }),
        json!({ "path": staging.join("mine.txt"), "force": true }),
    ] {
        owner.err("transfer.delete", params).await;
        refused += 1;
    }
    for path in [staging.join("mine.txt"), staging.join("gone.txt")] {
        other.err("transfer.delete", json!({ "path": path })).await;
        refused += 1;
    }
    // Links out of staging: refused outside the transfers folder, and the
    // target's own rules inside it.
    #[cfg(unix)]
    {
        let secret = h.tmp.path().join("secret.txt");
        std::fs::write(&secret, "s").unwrap();
        std::os::unix::fs::symlink(&secret, staging.join("out")).unwrap();
        std::os::unix::fs::symlink(h.tmp.path().join("nowhere"), staging.join("dangling")).unwrap();
        for link in ["out", "dangling"] {
            owner
                .err("transfer.delete", json!({ "path": staging.join(link) }))
                .await;
            refused += 1;
        }
        assert!(secret.is_file());
        std::os::unix::fs::symlink(&keep, staging.join("keep")).unwrap();
        owner
            .ok("transfer.delete", json!({ "path": staging.join("keep") }))
            .await;
        assert!(!keep.exists());
        refused += 1;
    }
    assert!(staging.join("mine.txt").is_file());
    let lines = delete_lines(&audit);
    assert_eq!(lines.len(), 2 + refused, "{lines:?}");
    assert!(lines.iter().all(|l| l.get("count").is_none()), "{lines:?}");

    // The sync's end writes the group: who, what and how many.
    owner.ok("file.sync.stop", json!({ "id": sync })).await;
    let lines = delete_lines(&audit);
    assert_eq!(lines.len(), 3 + refused, "{lines:?}");
    let group = &lines[lines.len() - 1];
    assert_eq!(group["event"], "command", "{group}");
    assert_eq!(group["sync"], sync, "{group}");
    assert_eq!(group["count"], 249, "{group}");
    assert_eq!(group["client"], "test", "{group}");
    assert_eq!(group["transport"], "ssh", "{group}");
    assert_eq!(group["connection"], lines[0]["connection"], "{group}");
    assert!(group["since"].is_string(), "{group}");
    h.stop().await;
}

/// #182: what was only counted is written when the connection drops or the
/// daemon stops.
#[tokio::test]
async fn counted_staging_deletes_are_written_when_the_client_or_the_daemon_goes() {
    let h = Harness::start().await;
    logging_adb(&h);
    let audit = h.paths.audit_log();
    let mut local = h.client().await;
    let mut sub = subscribed(&h).await;
    let (mut c, sync, staging) = with_sync(&h, &mut local).await;
    delete_files(&mut c, &staging, 5).await;
    assert_eq!(delete_lines(&audit).len(), 1);
    drop(c);
    assert_eq!(stopped(&mut sub, &sync).await, "client_gone");
    let lines = delete_lines(&audit);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["sync"], sync);
    assert_eq!(lines[1]["count"], 4);

    let mut c = remote(&h).await;
    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/site" }),
        )
        .await;
    delete_files(&mut c, &staging_of(&h, &s), 7).await;
    assert_eq!(delete_lines(&audit).len(), 3);
    let _files = h.stop_keeping_files().await;
    let lines = delete_lines(&audit);
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(lines[3]["sync"], s["id"]);
    assert_eq!(lines[3]["count"], 6);
    drop(c);
}

// ---- transfer.put ---------------------------------------------------------

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn put_params(sync: &Value, path: &str, bytes: &[u8]) -> Value {
    json!({ "sync": sync, "path": path, "size": bytes.len(), "sha256": sha(bytes) })
}

/// Writes `bytes` from the put's offset on, in chunks of `chunk`.
async fn send(c: &mut Conn, up: &Value, bytes: &[u8], chunk: usize) {
    let mut at = up["offset"].as_u64().unwrap() as usize;
    for part in bytes[at..].chunks(chunk) {
        let r = c
            .ok(
                "transfer.write",
                json!({ "id": up["id"], "offset": at, "data": b64(part) }),
            )
            .await;
        at += part.len();
        assert_eq!(r["offset"], at);
    }
}

/// No `.part` file anywhere under `dir` (a staging folder, or the whole
/// transfers folder once no upload is open).
fn no_part_in(dir: &Path) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let path = e.path();
        if path.is_dir() {
            no_part_in(&path);
        } else {
            let name = e.file_name().to_string_lossy().into_owned();
            assert!(!name.ends_with(".part"), "{} is left", path.display());
        }
    }
}

/// A remote connection with a remote sync running: the connection, the
/// sync's id and its staging folder.
async fn with_sync(h: &Harness, local: &mut Conn) -> (Conn, Value, PathBuf) {
    running_device(local, "P").await;
    let mut c = remote(h).await;
    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/site" }),
        )
        .await;
    let staging = staging_of(h, &s);
    (c, s["id"].clone(), staging)
}

#[tokio::test]
async fn a_chunked_put_lands_in_staging_and_reaches_the_device() {
    let h = Harness::start().await;
    let log = logging_adb(&h);
    let mut local = h.client().await;
    let (mut c, sync, staging) = with_sync(&h, &mut local).await;
    let bytes: Vec<u8> = (0..2500u32).map(|i| (i % 251) as u8).collect();
    let dest = staging.join("a").join("b.txt");

    let up = c
        .ok("transfer.put", put_params(&sync, "a/b.txt", &bytes))
        .await;
    assert_eq!(up["offset"], 0, "{up}");
    assert_eq!(up["chunk_size"], 1024 * 1024);
    assert_eq!(up["path"], dest.to_str().unwrap(), "{up}");
    // Half written: nothing in staging yet, and no part there.
    let mut half = up.clone();
    send(&mut c, &up, &bytes[..1200], 600).await;
    half["offset"] = json!(1200);
    assert!(!dest.exists());
    no_part_in(&staging);
    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["uploads"][0]["path"], up["path"], "{list}");
    assert_eq!(list["uploads"][0]["offset"], 1200, "{list}");
    send(&mut c, &half, &bytes, 600).await;
    no_part_in(&staging);

    let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(done["path"], up["path"], "{done}");
    assert_eq!(done["size"], 2500);
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    no_part_in(&staging);
    // The content is kept for later puts, and no part is left behind.
    let dir = h.paths.transfers_dir();
    assert_eq!(
        std::fs::read(dir.join(sha(&bytes)).join("b.txt")).unwrap(),
        bytes
    );
    no_part_in(&dir);

    // The sync pushes it.
    logged(&log, &staging.join("a").display().to_string()).await;
    h.stop().await;
}

#[tokio::test]
async fn four_puts_of_one_content_to_four_paths_all_finish_intact() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    let (mut c, sync, staging) = with_sync(&h, &mut local).await;
    let bytes: Vec<u8> = (0..3000u32).map(|i| (i % 7) as u8).collect();
    let paths = ["x/1.txt", "x/2.txt", "y/1.txt", "3.txt"];

    let mut ups = Vec::new();
    for p in paths {
        let up = c.ok("transfer.put", put_params(&sync, p, &bytes)).await;
        assert_eq!(up["offset"], 0, "{up}");
        ups.push(up);
    }
    let mut ids: Vec<&str> = ups.iter().map(|u| u["id"].as_str().unwrap()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 4);
    // A fifth open upload on the connection is over the cap.
    let e = c
        .err("transfer.put", put_params(&sync, "5.txt", b"other"))
        .await;
    assert_eq!(e["data"]["details"]["reason"], "too_many_uploads", "{e}");

    // Chunks of the four interleaved.
    for (n, chunk) in bytes.chunks(1000).enumerate() {
        for up in &ups {
            c.ok(
                "transfer.write",
                json!({ "id": up["id"], "offset": n * 1000, "data": b64(chunk) }),
            )
            .await;
        }
        no_part_in(&staging);
    }
    for (up, p) in ups.iter().zip(paths) {
        let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
        let dest = staging.join(p);
        assert_eq!(done["path"], dest.to_str().unwrap(), "{done}");
        assert_eq!(std::fs::read(&dest).unwrap(), bytes, "{p}");
    }
    for p in paths {
        assert_eq!(std::fs::read(staging.join(p)).unwrap(), bytes, "{p}");
    }
    no_part_in(&staging);
    h.stop().await;
}

#[tokio::test]
async fn a_put_of_known_content_is_placed_at_once() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    let (mut c, sync, staging) = with_sync(&h, &mut local).await;
    let bytes = b"<h1>hello</h1>".to_vec();
    let up = c
        .ok("transfer.put", put_params(&sync, "index.html", &bytes))
        .await;
    assert_eq!(up["placed"], false, "{up}");
    send(&mut c, &up, &bytes, 1000).await;
    c.ok("transfer.finish", json!({ "id": up["id"] })).await;

    // Another path, same content: in place before any write, and nothing
    // to finish (the id names no open upload).
    let again = c
        .ok("transfer.put", put_params(&sync, "copy/index.html", &bytes))
        .await;
    assert_eq!(again["offset"], bytes.len(), "{again}");
    assert_eq!(again["placed"], true, "{again}");
    let dest = staging.join("copy").join("index.html");
    assert_eq!(again["path"], dest.to_str().unwrap(), "{again}");
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    let e = c.err("transfer.finish", json!({ "id": again["id"] })).await;
    assert_eq!(e["data"]["code"], "not_found", "{e}");
    // Nothing is left open.
    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["uploads"], json!([]), "{list}");
    // The same content to the same path again: the file there is already a
    // link to the kept content, and no temporary file is left behind.
    let same = c
        .ok("transfer.put", put_params(&sync, "index.html", &bytes))
        .await;
    assert_eq!(same["offset"], bytes.len(), "{same}");
    assert_eq!(same["placed"], true, "{same}");
    assert_eq!(std::fs::read(staging.join("index.html")).unwrap(), bytes);
    no_part_in(&h.paths.transfers_dir());

    // Over an existing file, and after the staging folder that had it is gone.
    std::fs::write(staging.join("old.html"), "old").unwrap();
    let over = c
        .ok("transfer.put", put_params(&sync, "old.html", &bytes))
        .await;
    assert_eq!(over["offset"], bytes.len(), "{over}");
    assert_eq!(over["placed"], true, "{over}");
    assert_eq!(std::fs::read(staging.join("old.html")).unwrap(), bytes);
    c.ok("file.sync.stop", json!({ "id": sync })).await;
    assert!(!staging.exists());
    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/site" }),
        )
        .await;
    let staging = staging_of(&h, &s);
    let later = c
        .ok("transfer.put", put_params(&s["id"], "index.html", &bytes))
        .await;
    assert_eq!(later["offset"], bytes.len(), "{later}");
    assert_eq!(later["placed"], true, "{later}");
    assert_eq!(std::fs::read(staging.join("index.html")).unwrap(), bytes);
    no_part_in(&staging);
    h.stop().await;
}

#[tokio::test]
async fn put_refuses_paths_that_leave_staging_and_syncs_of_others() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    let (mut c, sync, staging) = with_sync(&h, &mut local).await;
    let bytes = b"x".to_vec();
    for path in [
        "",
        "..",
        "../x.txt",
        "a/../../x.txt",
        "/etc/passwd",
        "./a.txt",
        "a//b.txt",
        "a/",
        "a\\b.txt",
        "C:\\x.txt",
        "C:x.txt",
        "NUL",
        "con.txt",
        "a/b.",
    ] {
        let e = c.err("transfer.put", put_params(&sync, path, &bytes)).await;
        assert_eq!(e["data"]["code"], "usage", "{path:?}: {e}");
    }
    let long = "a/".repeat(2100) + "b";
    let e = c
        .err("transfer.put", put_params(&sync, &long, &bytes))
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");

    // Another remote connection's sync, or a local connection.
    let mut other = remote(&h).await;
    for conn in [&mut other, &mut local] {
        let e = conn
            .err("transfer.put", put_params(&sync, "a.txt", &bytes))
            .await;
        assert_eq!(e["data"]["code"], "usage", "{e}");
        assert!(
            e["message"]
                .as_str()
                .unwrap()
                .contains("another connection"),
            "{e}"
        );
    }
    // A sync that doesn't exist.
    let e = c
        .err(
            "transfer.put",
            put_params(&json!(uuid::Uuid::new_v4().to_string()), "a.txt", &bytes),
        )
        .await;
    assert_eq!(e["data"]["code"], "not_found", "{e}");
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
    h.stop().await;
}

#[tokio::test]
async fn a_put_whose_sync_ends_fails_cleanly() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    let (mut c, sync, staging) = with_sync(&h, &mut local).await;
    let bytes: Vec<u8> = (0..2000u32).map(|i| (i % 13) as u8).collect();
    let up = c
        .ok("transfer.put", put_params(&sync, "a/b.bin", &bytes))
        .await;
    send(&mut c, &up, &bytes, 1000).await;
    let part = h
        .paths
        .transfers_dir()
        .join(format!("{}.part", up["id"].as_str().unwrap()));
    assert!(part.is_file());

    local.ok("file.sync.stop", json!({ "id": sync })).await;
    // The sync's end took its open put with it.
    assert!(!part.exists());
    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["uploads"], json!([]), "{list}");
    let e = c.err("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(e["data"]["code"], "not_found", "{e}");
    assert!(!staging.exists());
    let e = c.err("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(e["data"]["code"], "not_found", "{e}");
    h.stop().await;
}

#[tokio::test]
async fn empty_files_are_placed_at_once_and_reach_the_device() {
    let h = Harness::start().await;
    let log = logging_adb(&h);
    let mut local = h.client().await;
    let (mut c, sync, staging) = with_sync(&h, &mut local).await;

    // Five on one connection: none holds an open upload.
    for n in 0..5 {
        let path = format!("e/{n}.keep");
        let up = c.ok("transfer.put", put_params(&sync, &path, b"")).await;
        assert_eq!(up["placed"], true, "{up}");
        assert_eq!(up["offset"], 0, "{up}");
        let dest = staging.join("e").join(format!("{n}.keep"));
        assert_eq!(up["path"], dest.to_str().unwrap(), "{up}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"");
    }
    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["uploads"], json!([]), "{list}");
    no_part_in(&h.paths.transfers_dir());

    // A wrong sha256 for no bytes is refused at once.
    let mut bad = put_params(&sync, "bad.keep", b"");
    bad["sha256"] = json!(sha(b"x"));
    let e = c.err("transfer.put", bad).await;
    assert_eq!(e["data"]["details"]["reason"], "hash_mismatch", "{e}");
    assert!(!staging.join("bad.keep").exists());

    // The sync pushes them.
    logged(&log, &staging.join("e").display().to_string()).await;
    h.stop().await;
}

#[tokio::test]
async fn placed_puts_leave_the_upload_table_alone() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    let (mut c, sync, staging) = with_sync(&h, &mut local).await;
    let bytes = b"known".to_vec();
    let up = c
        .ok("transfer.put", put_params(&sync, "k.txt", &bytes))
        .await;
    send(&mut c, &up, &bytes, 1000).await;
    c.ok("transfer.finish", json!({ "id": up["id"] })).await;

    // Five known puts in a row: no `too_many_uploads`.
    for n in 0..5 {
        let up = c
            .ok(
                "transfer.put",
                put_params(&sync, &format!("k{n}.txt"), &bytes),
            )
            .await;
        assert_eq!(up["placed"], true, "{up}");
        assert_eq!(
            std::fs::read(staging.join(format!("k{n}.txt"))).unwrap(),
            bytes
        );
    }
    // The table is as it was: four new uploads still open, a fifth doesn't.
    for n in 0..4 {
        let other = format!("new {n}");
        let up = c
            .ok(
                "transfer.put",
                put_params(&sync, &format!("n{n}.txt"), other.as_bytes()),
            )
            .await;
        assert_eq!(up["placed"], false, "{up}");
    }
    let e = c
        .err("transfer.put", put_params(&sync, "n4.txt", b"new 4"))
        .await;
    assert_eq!(e["data"]["details"]["reason"], "too_many_uploads", "{e}");
    h.stop().await;
}

#[tokio::test]
async fn a_closed_connection_takes_its_open_puts_with_its_sync() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    let mut sub = subscribed(&h).await;
    let (mut c, sync, _staging) = with_sync(&h, &mut local).await;
    let bytes: Vec<u8> = (0..2000u32).map(|i| (i % 17) as u8).collect();
    let up = c
        .ok("transfer.put", put_params(&sync, "big.bin", &bytes))
        .await;
    send(&mut c, &up, &bytes[..1000], 1000).await;
    let part = h
        .paths
        .transfers_dir()
        .join(format!("{}.part", up["id"].as_str().unwrap()));
    assert!(part.is_file());

    drop(c);
    assert_eq!(stopped(&mut sub, &sync).await, "client_gone");
    assert!(!part.exists());
    let list = local.ok("transfer.list", json!({})).await;
    assert_eq!(list["uploads"], json!([]), "{list}");
    h.stop().await;
}

#[tokio::test]
async fn only_the_connection_that_put_writes_and_finishes_it() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    let (mut c, sync, staging) = with_sync(&h, &mut local).await;
    let bytes = b"mine".to_vec();
    let up = c
        .ok("transfer.put", put_params(&sync, "m.txt", &bytes))
        .await;

    let mut other = remote(&h).await;
    for conn in [&mut other, &mut local] {
        let e = conn
            .err(
                "transfer.write",
                json!({ "id": up["id"], "offset": 0, "data": b64(&bytes) }),
            )
            .await;
        assert_eq!(e["data"]["code"], "usage", "{e}");
        let e = conn.err("transfer.finish", json!({ "id": up["id"] })).await;
        assert_eq!(e["data"]["code"], "usage", "{e}");
    }
    // The owner's put is untouched.
    send(&mut c, &up, &bytes, 1000).await;
    c.ok("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(std::fs::read(staging.join("m.txt")).unwrap(), bytes);
    h.stop().await;
}

#[tokio::test]
async fn replace_adopts_the_old_staging_folder() {
    let h = Harness::start().await;
    let log = logging_adb(&h);
    let mut local = h.client().await;
    let mut sub = subscribed(&h).await;
    let (mut first, old, old_staging) = with_sync(&h, &mut local).await;
    synced(&mut sub, &old, |_| true).await;
    let bytes = b"kept".to_vec();
    let up = first
        .ok("transfer.put", put_params(&old, "a/kept.txt", &bytes))
        .await;
    send(&mut first, &up, &bytes, 1000).await;
    first.ok("transfer.finish", json!({ "id": up["id"] })).await;
    let gone = old_staging.join("a").join("gone.txt");
    std::fs::write(&gone, "gone").unwrap();

    // A reconnected client replaces its sync: the files stay, under the
    // new sync's staging folder.
    let mut second = remote(&h).await;
    let new = second
        .ok(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/site", "replace": old }),
        )
        .await;
    assert_eq!(stopped(&mut sub, &old).await, "requested");
    assert!(!old_staging.exists());
    let staging = staging_of(&h, &new);
    assert_eq!(
        std::fs::read(staging.join("a").join("kept.txt")).unwrap(),
        bytes
    );
    assert!(staging.join("a").join("gone.txt").is_file());
    synced(&mut sub, &new["id"], |_| true).await;

    // The new connection deletes what went while it was away; the device
    // follows (the log is cleared first: earlier batches name that path too).
    std::fs::write(&log, "").unwrap();
    second
        .ok(
            "transfer.delete",
            json!({ "path": staging.join("a").join("gone.txt") }),
        )
        .await;
    assert!(!staging.join("a").join("gone.txt").exists());
    logged(&log, "/sdcard/Download/site/a/gone.txt").await;
    // The old connection can't put into the new sync, nor delete in it.
    let e = first
        .err("transfer.put", put_params(&new["id"], "x.txt", b"x"))
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    h.stop().await;
}
