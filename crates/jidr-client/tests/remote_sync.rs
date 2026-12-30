#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! `RemoteSync` (D53, #136): a local folder mirrored into a remote sync's
//! staging folder through the fake `ssh`, its changes followed, and the sync
//! started again in place of the old one after the connection broke, with
//! what was deleted meanwhile deleted there too.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_client::ssh::SshOptions;
use jidr_client::sync::{RemoteSync, SyncEvent, SyncOptions};
use jidr_core::sync::{Ignore, list_files};
use jidr_core::{Endpoint, JidrPaths};
use jidr_daemon::testing::TestDaemon;
use jidr_testkit::{FakeSsh, install_fake, install_fake_ssh};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

/// How long a change may take to reach the staging folder.
const WITHIN: Duration = Duration::from_secs(60);

/// A daemon with a running device `P`, a client of it through the fake
/// `ssh` of host `mini` (which dies when the returned stop file appears),
/// and a local client of the same daemon.
async fn setup(tmp: &Path) -> (TestDaemon, Client, Client, PathBuf) {
    setup_with(tmp, false).await
}

/// [`setup`]; with `half_open`, the daemon doesn't notice that the `ssh`
/// died.
async fn setup_with(tmp: &Path, half_open: bool) -> (TestDaemon, Client, Client, PathBuf) {
    let d = TestDaemon::start(tmp).await.unwrap();
    // An adb that answers every push and shell.
    install_fake(
        &d.studio.join("platform-tools"),
        "adb",
        &json!([{ "log_args_to": adb_log(tmp), "stdout": "ok\n" }]),
    )
    .unwrap();
    let Endpoint::Unix(socket) = d.paths.endpoint() else {
        panic!("a Unix socket");
    };
    let stop = tmp.join("kill-ssh");
    let shape = if half_open {
        FakeSsh::HalfOpenBridge {
            socket: &socket,
            first_line: Some(DIAL),
            stop_file: &stop,
        }
    } else {
        FakeSsh::Bridge {
            socket: &socket,
            first_line: Some(DIAL),
            stop_file: Some(&stop),
        }
    };
    let ssh = install_fake_ssh(&tmp.join("bin"), shape).unwrap();
    let paths = JidrPaths::under(tmp.join("client"));
    let mut hosts = Hosts::default();
    hosts.add("mini", "ssh://me@mini.local:2222").unwrap();
    hosts.save(&paths).unwrap();
    let opts = SshOptions {
        program: Some(ssh),
        reconnect_start: Some(Duration::from_millis(50)),
        reconnect_max: Some(Duration::from_millis(200)),
        reconnect_wait: Some(Duration::from_secs(60)),
    };
    let remote = Client::connect_host_with(&paths, "mini", "test", &opts)
        .await
        .unwrap();
    let local = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    local
        .call("device.create", json!({ "name": "P", "image": "35" }))
        .await
        .unwrap();
    local
        .run("device.start", json!({ "device": "P" }), |_| {})
        .await
        .unwrap();
    (d, remote, local, stop)
}

/// Where the fake adb writes the arguments of each call.
fn adb_log(tmp: &Path) -> PathBuf {
    tmp.join("adb.log")
}

/// Waits until adb was called with arguments that contain all of `parts`.
async fn adb_ran(tmp: &Path, parts: &[&str]) {
    let deadline = tokio::time::Instant::now() + WITHIN;
    loop {
        let log = std::fs::read_to_string(adb_log(tmp)).unwrap_or_default();
        if log.lines().any(|l| parts.iter().all(|p| l.contains(p))) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no adb call with {parts:?} in:\n{log}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Files [`site`] has that a sync copies.
const SITE_FILES: u64 = 9;

/// A folder with files a sync copies and files it skips (`build` is the
/// test's own skip). One file is bigger than a chunk, and six are empty:
/// more than the 4 uploads a connection may hold open (CR-1).
fn site(tmp: &Path) -> PathBuf {
    let root = tmp.join("site");
    write(&root, "index.html", b"<h1>hi</h1>");
    write(&root, "css/a.css", b"body {}");
    write(&root, ".gitkeep", b"");
    for i in 1..=5 {
        write(&root, &format!("empty/{i}.txt"), b"");
    }
    let big: Vec<u8> = (0..2_500_000u32).map(|i| (i % 251) as u8).collect();
    write(&root, "media/big.bin", &big);
    write(&root, ".git/HEAD", b"ref: main");
    write(&root, "node_modules/x/index.js", b"x");
    write(&root, "build/out.bin", b"out");
    root
}

fn options() -> SyncOptions {
    SyncOptions {
        ignore: vec!["build".into()],
        ..SyncOptions::default()
    }
}

/// The files of `root` that `ignore` doesn't skip, with their bytes.
fn tree(root: &Path, ignore: &Ignore) -> BTreeMap<PathBuf, Vec<u8>> {
    list_files(root, ignore, 1000)
        .unwrap_or_default()
        .into_iter()
        .map(|rel| {
            let bytes = std::fs::read(root.join(&rel)).unwrap_or_default();
            (rel, bytes)
        })
        .collect()
}

/// Waits until the staging folder holds exactly the local folder's synced
/// files (nothing skipped, nothing more).
async fn same(local: &Path, staging: &Path) {
    let want = || tree(local, &Ignore::new(true, &["build".into()]));
    let deadline = tokio::time::Instant::now() + WITHIN;
    loop {
        let got = tree(staging, &Ignore::new(false, &[]));
        if got == want() {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            let names = |t: &BTreeMap<PathBuf, Vec<u8>>| t.keys().cloned().collect::<Vec<_>>();
            panic!(
                "staging has {:?}, the folder {:?}",
                names(&got),
                names(&want())
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The next event `pick` takes, skipping others.
async fn next<T>(
    events: &mut UnboundedReceiver<SyncEvent>,
    mut pick: impl FnMut(&SyncEvent) -> Option<T>,
) -> T {
    tokio::time::timeout(WITHIN, async {
        loop {
            let ev = events.recv().await.expect("the sync is running");
            if let SyncEvent::Failed { path, message } = &ev {
                panic!("{path}: {message}");
            }
            if let Some(t) = pick(&ev) {
                return t;
            }
        }
    })
    .await
    .expect("the event came")
}

/// The full copy's `(files, sent)`.
async fn mirrored(events: &mut UnboundedReceiver<SyncEvent>) -> (u64, u64) {
    next(events, |ev| match ev {
        SyncEvent::Mirrored { files, sent, .. } => Some((*files, *sent)),
        _ => None,
    })
    .await
}

/// Waits for sync `id`'s `file.sync.stopped` and returns its reason.
async fn stopped(
    rx: &mut tokio::sync::broadcast::Receiver<jidr_core::rpc::Event>,
    id: &str,
) -> Value {
    tokio::time::timeout(WITHIN, async {
        loop {
            let ev = rx.recv().await.unwrap();
            if ev.topic == "file.sync.stopped" && ev.data["id"] == id {
                return ev.data["reason"].clone();
            }
        }
    })
    .await
    .expect("file.sync.stopped came")
}

async fn gone(path: &Path) {
    let deadline = tokio::time::Instant::now() + WITHIN;
    while path.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} is still there",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_folder_is_mirrored_its_changes_follow_and_stop_removes_staging() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let (d, remote, local, _stop) = setup(tmp.path()).await;
    let root = site(tmp.path());
    let mut watched = local.subscribe(&["file.sync."]).await.unwrap();

    let mut sync = RemoteSync::start(&remote, "P", &root, options())
        .await
        .unwrap();
    let staging = PathBuf::from(sync.staging());
    let transfers = std::fs::canonicalize(d.paths.transfers_dir()).unwrap();
    assert_eq!(
        staging,
        transfers.join("sync").join(sync.id().to_string()),
        "{:?}",
        sync.info()
    );
    assert_eq!(sync.remote(), "/sdcard/Download/site");
    let id = sync.id().to_string();
    let mut events = sync.events();

    let checks = async {
        let (files, sent) = mirrored(&mut events).await;
        assert_eq!(files, SITE_FILES);
        assert!(sent >= 2_500_000, "every byte was new: {sent}");
        same(&root, &staging).await;
        // Empty files are there too (CR-1).
        assert_eq!(std::fs::read(staging.join("empty/5.txt")).unwrap(), b"");
        assert!(staging.join(".gitkeep").is_file());

        // A new file, an edit and a delete.
        write(&root, "new/page.html", b"new");
        write(&root, "index.html", b"<h1>hello again</h1>");
        std::fs::remove_file(root.join("css/a.css")).unwrap();
        same(&root, &staging).await;

        // A folder renamed away, and a skipped name written.
        std::fs::rename(root.join("new"), root.join("renamed")).unwrap();
        write(&root, "node_modules/y.js", b"y");
        same(&root, &staging).await;
    };
    tokio::select! {
        r = sync.run() => panic!("the sync ended: {r:?}"),
        () = checks => {}
    }

    let info = sync.stop().await.unwrap().expect("the sync was running");
    assert_eq!(info["id"], id.as_str());
    assert_eq!(stopped(&mut watched, &id).await, "requested");
    assert!(!staging.exists());
    drop(remote);
    d.stop().await;
}

#[tokio::test]
async fn a_killed_ssh_leads_to_a_sync_that_replaces_the_old_one() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let (d, remote, local, stop) = setup(tmp.path()).await;
    let root = site(tmp.path());

    let mut sync = RemoteSync::start(&remote, "P", &root, options())
        .await
        .unwrap();
    let first = sync.id();
    let old_staging = PathBuf::from(sync.staging());
    let mut events = sync.events();

    let checks = async {
        mirrored(&mut events).await;
        same(&root, &old_staging).await;
    };
    tokio::select! {
        r = sync.run() => panic!("the sync ended: {r:?}"),
        () = checks => {}
    }

    // The connection breaks while `run` isn't running, and a file and a
    // folder are deleted here meanwhile: only the restart can delete them
    // there (CR-5; a replacing sync keeps the old staging folder's files).
    let mut reconnects = remote.subscribe_reconnects();
    reconnects.borrow_and_update();
    std::fs::write(&stop, b"").unwrap();
    std::fs::remove_file(root.join("index.html")).unwrap();
    std::fs::remove_dir_all(root.join("css")).unwrap();
    tokio::time::timeout(WITHIN, reconnects.changed())
        .await
        .expect("the connection came back")
        .unwrap();

    let checks = async {
        let (id, replaced, staging) = next(&mut events, |ev| match ev {
            SyncEvent::Restarted {
                id,
                replaced,
                staging,
            } => Some((*id, *replaced, PathBuf::from(staging))),
            _ => None,
        })
        .await;
        assert_eq!(replaced, first);
        assert_ne!(id, first);
        // Copied again, but nothing sent: the server had every file.
        let (files, sent) = mirrored(&mut events).await;
        assert_eq!((files, sent), (SITE_FILES - 2, 0));
        same(&root, &staging).await;
        assert!(!staging.join("index.html").exists());
        assert!(!staging.join("css").exists());
        gone(&old_staging).await;
        let list = local.call("file.sync.list", json!({})).await.unwrap();
        let ids: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, [id.to_string()], "{list}");

        // And the watcher goes on into the new staging folder.
        write(&root, "after.txt", b"after the reconnect");
        same(&root, &staging).await;
        id
    };
    let id = tokio::select! {
        r = sync.run() => panic!("the sync ended: {r:?}"),
        id = checks => id,
    };
    assert_eq!(sync.id(), id);
    sync.stop().await.unwrap();
    drop(remote);
    d.stop().await;
}

/// Regression (CR-5), up to the device: a file deleted here while the
/// connection was down goes there too. The daemon still has the old
/// connection when the client is back, as after a network failure, so the
/// new sync adopts the old one's staging folder (`replace`), and deleting
/// the file in it deletes it on the device.
#[tokio::test]
async fn a_file_deleted_while_disconnected_goes_from_the_device_too() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let (d, remote, local, stop) = setup_with(tmp.path(), true).await;
    let root = tmp.path().join("site");
    write(&root, "keep.txt", b"keep");
    write(&root, "gone.txt", b"gone");
    let mut watched = local.subscribe(&["file.sync."]).await.unwrap();

    let mut sync = RemoteSync::start(&remote, "P", &root, options())
        .await
        .unwrap();
    let first = sync.id().to_string();
    let mut events = sync.events();
    tokio::select! {
        r = sync.run() => panic!("the sync ended: {r:?}"),
        () = async {
            mirrored(&mut events).await;
            adb_ran(tmp.path(), &["push", "gone.txt"]).await;
        } => {}
    }

    let mut reconnects = remote.subscribe_reconnects();
    reconnects.borrow_and_update();
    std::fs::write(&stop, b"").unwrap();
    std::fs::remove_file(root.join("gone.txt")).unwrap();
    tokio::time::timeout(WITHIN, reconnects.changed())
        .await
        .expect("the connection came back")
        .unwrap();
    // The daemon didn't end the old sync by itself.
    let list = local.call("file.sync.list", json!({})).await.unwrap();
    assert_eq!(list[0]["id"], first.as_str(), "{list}");

    let staging = tokio::select! {
        r = sync.run() => panic!("the sync ended: {r:?}"),
        staging = async {
            assert_eq!(stopped(&mut watched, &first).await, "requested");
            let staging = next(&mut events, |ev| match ev {
                SyncEvent::Restarted { staging, .. } => Some(PathBuf::from(staging)),
                _ => None,
            })
            .await;
            mirrored(&mut events).await;
            // The script starts with the removal; a push only has a guarded one.
            let removal = "shell set -e; rm -rf '/sdcard/Download/site/gone.txt'";
            adb_ran(tmp.path(), &[removal]).await;
            staging
        } => staging,
    };
    same(&root, &staging).await;
    sync.stop().await.unwrap();
    drop(remote);
    d.stop().await;
}
