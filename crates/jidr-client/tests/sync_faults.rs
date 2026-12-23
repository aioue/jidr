//! `RemoteSync` against a server that answers badly or late (D53, #176):
//! the review fixes of remote syncs that a real daemon can't show.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod fake_server;

use std::future::Future;
use std::path::{Path, PathBuf};

use fake_server::{Call, FakeServer, WITHIN};
use jidr_client::Client;
use jidr_client::sync::{RemoteSync, Stopped, SyncEvent, SyncOptions};
use jidr_core::sync::MAX_WAIT;
use jidr_core::{ErrorCode, JidrError};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;
use uuid::Uuid;

/// An empty folder to sync.
fn folder(tmp: &Path) -> PathBuf {
    let root = tmp.join("site");
    std::fs::create_dir(&root).unwrap();
    root
}

/// A usable `file.sync.start` answer.
fn sync_info(id: Uuid) -> Value {
    json!({ "id": id, "staging": format!("/srv/transfers/sync/{id}") })
}

/// Starts a sync of `root`, which the server names `id`.
async fn start<'a>(
    server: &mut FakeServer,
    client: &'a Client,
    root: &Path,
    id: Uuid,
    opts: SyncOptions,
) -> RemoteSync<'a> {
    let (sync, ()) = tokio::join!(RemoteSync::start(client, "P", root, opts), async {
        server.next("events.subscribe").await.ok(json!({}));
        server.next("file.sync.start").await.ok(sync_info(id));
    });
    sync.unwrap()
}

/// Breaks the connection; the client's new sync in place of the old one is
/// left to answer.
async fn reconnect(server: &mut FakeServer) -> Call {
    server.hang_up();
    server.next("events.subscribe").await.ok(json!({}));
    server.next("file.sync.start").await
}

/// Runs the sync while `script` does, which it must outlive.
async fn during<T>(sync: &mut RemoteSync<'_>, script: impl Future<Output = T>) -> T {
    tokio::select! {
        biased;
        r = sync.run() => panic!("the sync ended: {r:?}"),
        t = script => t,
    }
}

/// Answers a `transfer.put` of content the server holds; its path.
async fn place(server: &mut FakeServer) -> Value {
    let put = server.next("transfer.put").await;
    let (path, size) = (put.params["path"].clone(), put.params["size"].clone());
    put.ok(json!({ "id": "known", "offset": size, "placed": true }));
    path
}

/// The full copy's events, until it is on the server.
async fn copied(events: &mut UnboundedReceiver<SyncEvent>) -> Vec<SyncEvent> {
    let mut seen = Vec::new();
    while !matches!(seen.last(), Some(SyncEvent::Mirrored { .. })) {
        let ev = tokio::time::timeout(WITHIN, events.recv())
            .await
            .unwrap_or_else(|_| panic!("the copy never ended: {seen:?}"));
        seen.push(ev.expect("the sync is running"));
    }
    seen
}

/// The files a full copy put, by its last event.
fn files_put(copy: &[SyncEvent]) -> u64 {
    match copy.last() {
        Some(SyncEvent::Mirrored { files, .. }) => *files,
        other => panic!("not a whole copy: {other:?}"),
    }
}

/// Regression (CR-6): the server started the new sync but its answer has no
/// staging folder. Nothing would feed that sync, so it is stopped.
#[tokio::test]
async fn a_malformed_answer_to_a_restart_stops_the_new_sync() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut server, client) = FakeServer::start(tmp.path()).await;
    let root = folder(tmp.path());
    let (old, new) = (Uuid::new_v4(), Uuid::new_v4());
    let mut sync = start(&mut server, &client, &root, old, SyncOptions::default()).await;

    let (ended, ()) = tokio::join!(sync.run(), async {
        let again = reconnect(&mut server).await;
        assert_eq!(again.params["replace"], json!(old));
        again.ok(json!({ "id": new }));
        let stop = server.next("file.sync.stop").await;
        assert_eq!(stop.params["id"], json!(new));
        stop.ok(json!({}));
    });
    assert_eq!(ended.unwrap_err().code, ErrorCode::Unexpected);
    let reason = "unknown".to_owned();
    assert_eq!(sync.run().await.unwrap(), Stopped { id: old, reason });
}

/// Why a sync ends when `change` was made to its folder (of at most one
/// file) while the connection was down.
async fn reason_after(change: impl FnOnce(&Path)) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let (mut server, client) = FakeServer::start(tmp.path()).await;
    let root = folder(tmp.path());
    let (old, new) = (Uuid::new_v4(), Uuid::new_v4());
    let opts = SyncOptions {
        max_files: Some(1),
        ..SyncOptions::default()
    };
    let mut sync = start(&mut server, &client, &root, old, opts).await;

    let (ended, ()) = tokio::join!(sync.run(), async {
        let again = reconnect(&mut server).await;
        // The sync waits for this answer, then lists the folder again.
        change(&root);
        again.ok(sync_info(new));
        let stop = server.next("file.sync.stop").await;
        assert_eq!(stop.params["id"], json!(new));
        stop.ok(json!({}));
    });
    assert_eq!(ended.unwrap_err().code, ErrorCode::Usage);
    let stopped = sync.run().await.unwrap();
    assert_eq!(stopped.id, new);
    stopped.reason
}

/// Regression (CR-6): it said `requested`, as if someone had run
/// `jidr sync stop`.
#[tokio::test]
async fn a_folder_that_cannot_be_listed_again_says_why_the_sync_ended() {
    let grown = reason_after(|root| {
        for name in ["a.txt", "b.txt"] {
            std::fs::write(root.join(name), name).unwrap();
        }
    });
    assert_eq!(grown.await, "too_many_files");
    let gone = reason_after(|root| std::fs::remove_dir(root).unwrap());
    assert_eq!(gone.await, "folder_gone");
}

fn hash_mismatch() -> JidrError {
    JidrError::usage("the uploaded bytes don't match the sha256; upload the file again")
        .with_data(json!({ "reason": "hash_mismatch" }))
}

/// Regression (CR-7): no watcher event follows for a file that didn't
/// change, so dropping it silently would lose it.
#[tokio::test]
async fn a_hash_mismatch_of_an_unchanged_file_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut server, client) = FakeServer::start(tmp.path()).await;
    let root = folder(tmp.path());
    std::fs::write(root.join("a.txt"), "the same bytes").unwrap();
    let id = Uuid::new_v4();
    let mut sync = start(&mut server, &client, &root, id, SyncOptions::default()).await;
    let mut events = sync.events();

    let copy = during(&mut sync, async {
        let (put, bytes, finish) = server.upload().await;
        assert_eq!(put["path"], "a.txt");
        assert_eq!(bytes, b"the same bytes");
        finish.err(&hash_mismatch());
        copied(&mut events).await
    })
    .await;
    assert_eq!(files_put(&copy), 0);
    let failed = copy.iter().any(|ev| {
        matches!(ev, SyncEvent::Failed { path, message }
            if path.ends_with("a.txt") && message.contains("sha256"))
    });
    assert!(failed, "{copy:?}");
}

/// CR-7's other half: a file that did change while it was sent goes again
/// in the same copy.
#[tokio::test]
async fn a_hash_mismatch_of_a_changed_file_sends_it_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut server, client) = FakeServer::start(tmp.path()).await;
    let root = folder(tmp.path());
    std::fs::write(root.join("a.txt"), "old bytes").unwrap();
    let id = Uuid::new_v4();
    let mut sync = start(&mut server, &client, &root, id, SyncOptions::default()).await;
    let mut events = sync.events();

    let copy = during(&mut sync, async {
        let (_, bytes, finish) = server.upload().await;
        assert_eq!(bytes, b"old bytes");
        std::fs::write(root.join("a.txt"), "newer bytes").unwrap();
        finish.err(&hash_mismatch());
        let (put, bytes, finish) = server.upload().await;
        assert_eq!(put["path"], "a.txt");
        assert_eq!(bytes, b"newer bytes");
        finish.ok(json!({}));
        copied(&mut events).await
    })
    .await;
    assert_eq!(files_put(&copy), 1, "{copy:?}");
}

/// Regression (CR-11): the folder was listed, then the events subscribed
/// to, then the watcher started, so a file made before the watcher was in
/// neither. The late answer to `events.subscribe` holds that gap open.
#[tokio::test]
async fn a_file_made_while_the_sync_starts_is_in_the_first_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut server, client) = FakeServer::start(tmp.path()).await;
    let root = folder(tmp.path());

    let start = RemoteSync::start(&client, "P", &root, SyncOptions::default());
    let (sync, ()) = tokio::join!(start, async {
        let subscribe = server.next("events.subscribe").await;
        std::fs::write(root.join("late.txt"), "late").unwrap();
        subscribe.ok(json!({}));
        let start = server.next("file.sync.start").await;
        start.ok(sync_info(Uuid::new_v4()));
    });
    let mut sync = sync.unwrap();
    let mut events = sync.events();

    during(&mut sync, async {
        let first = tokio::time::timeout(WITHIN, events.recv()).await.unwrap();
        assert_eq!(first, Some(SyncEvent::Copying { files: 1, bytes: 4 }));
        assert_eq!(place(&mut server).await, "late.txt");
        assert_eq!(files_put(&copied(&mut events).await), 1);
    })
    .await;
}

/// Regression (CR-13): a rescan walks the folder on the blocking pool, not
/// on the runtime. The pool has one thread here and the test holds it, so
/// the rescan can't go on, however small the folder, while the rest of the
/// client still answers.
#[test]
fn a_rescan_stays_off_the_async_runtime() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(rescan_with_the_blocking_pool_held());
}

async fn rescan_with_the_blocking_pool_held() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut server, client) = FakeServer::start(tmp.path()).await;
    let root = folder(tmp.path());
    std::fs::write(root.join("old.txt"), "old").unwrap();
    let id = Uuid::new_v4();
    let mut sync = start(&mut server, &client, &root, id, SyncOptions::default()).await;
    let mut events = sync.events();

    // Cancelled in the middle of a batch, `run` checks the whole folder when
    // it is called again: a rescan without the watcher's help.
    let _unanswered = during(&mut sync, async {
        assert_eq!(place(&mut server).await, "old.txt");
        copied(&mut events).await;
        std::fs::write(root.join("new.txt"), "new").unwrap();
        server.next("transfer.put").await
    })
    .await;
    std::fs::remove_file(root.join("old.txt")).unwrap();

    let (release, released) = std::sync::mpsc::channel::<()>();
    let (holding, held) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let _ = holding.send(());
        let _ = released.recv();
    });
    held.await.unwrap();

    during(&mut sync, async {
        // The rescan is due `MAX_WAIT` after `run` began at the latest, and
        // `during` polls the sync first: past this sleep it has begun. On
        // the runtime it would be over, its `transfer.delete` ahead of the
        // call made here.
        tokio::time::sleep(2 * MAX_WAIT).await;
        let (answer, ()) = tokio::join!(client.call("device.list", json!({})), async {
            server.next("device.list").await.ok(json!([]));
        });
        assert_eq!(answer.unwrap(), json!([]));

        drop(release);
        let delete = server.next("transfer.delete").await;
        let path = delete.params["path"].as_str().unwrap();
        assert_eq!(path, format!("/srv/transfers/sync/{id}/old.txt"));
        delete.ok(json!({}));
        assert_eq!(place(&mut server).await, "new.txt");
    })
    .await;
}
