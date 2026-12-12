//! `Client::run_with_files` through the fake `ssh` against a `TestDaemon`
//! (D53): `in` files are uploaded and removed, `out` files are downloaded.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_client::ssh::SshOptions;
use jidr_core::{Endpoint, ErrorCode, JidrPaths};
use jidr_daemon::testing::TestDaemon;
use jidr_testkit::{FakeSsh, install_fake_fn, install_fake_ssh};
use serde_json::json;

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

/// What the fake `adb` saw: every call, and the bytes of the last `push`.
#[derive(Default)]
struct Adb {
    calls: Mutex<Vec<String>>,
    pushed: Mutex<Vec<u8>>,
}

impl Adb {
    fn log(&self) -> String {
        self.calls.lock().unwrap().join("\n")
    }
}

/// `n` bytes that a missing or doubled chunk would change.
fn bytes(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
}

/// A daemon with a running device `P` whose `adb` is fake: `pull` writes
/// `pulled`, `push` keeps the file it was given, everything else succeeds.
async fn daemon(tmp: &Path, pulled: Vec<u8>) -> (TestDaemon, Arc<Adb>) {
    let d = TestDaemon::start(tmp).await.unwrap();
    let local = Client::connect(&d.paths.endpoint(), "setup").await.unwrap();
    local
        .call("device.create", json!({ "name": "P", "image": "35" }))
        .await
        .unwrap();
    local
        .run("device.start", json!({ "device": "P" }), |_| {})
        .await
        .unwrap();
    let adb = Arc::new(Adb::default());
    let seen = adb.clone();
    install_fake_fn(
        &d.studio.join("platform-tools"),
        "adb",
        move |call, reply| {
            seen.calls.lock().unwrap().push(call.line());
            match call.arg(0) {
                "pull" => std::fs::write(call.arg(2), &pulled).unwrap(),
                "push" => *seen.pushed.lock().unwrap() = std::fs::read(call.arg(1)).unwrap(),
                // As the real one: an APK that isn't there fails.
                "install" if !Path::new(call.rest().last().unwrap()).is_file() => {
                    reply.err("adb: failed to stat: No such file or directory\n");
                    return 1;
                }
                _ => {}
            }
            reply.out("Success\n");
            0
        },
    )
    .unwrap();
    (d, adb)
}

/// A client of host `mini`, whose fake `ssh` reaches `d`.
async fn remote(tmp: &Path, d: &TestDaemon) -> Client {
    let paths = JidrPaths::under(tmp.join("client"));
    let mut hosts = Hosts::default();
    hosts.add("mini", "ssh://me@mini.local").unwrap();
    hosts.save(&paths).unwrap();
    let Endpoint::Unix(socket) = d.paths.endpoint() else {
        panic!("a Unix socket");
    };
    let ssh: PathBuf = install_fake_ssh(
        &tmp.join("bin"),
        FakeSsh::Bridge {
            socket: &socket,
            first_line: Some(DIAL),
            stop_file: None,
        },
    )
    .unwrap();
    let opts = SshOptions {
        program: Some(ssh),
        ..Default::default()
    };
    Client::connect_host_with(&paths, "mini", "test", &opts)
        .await
        .unwrap()
}

/// Files of the daemon's transfers folder, none when it is empty or missing.
async fn stored(c: &Client) -> usize {
    let list = c.call("transfer.list", json!({})).await.unwrap();
    list["files"].as_array().unwrap().len() + list["uploads"].as_array().unwrap().len()
}

#[tokio::test]
async fn an_in_file_is_uploaded_to_the_transfers_folder_and_deleted_after() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, adb) = daemon(tmp.path(), Vec::new()).await;
    let c = remote(tmp.path(), &d).await;
    assert!(c.is_remote());
    let apk = tmp.path().join("app.apk");
    let content = bytes(1_500_000);
    std::fs::write(&apk, &content).unwrap();

    c.run_with_files("file.install", json!({ "device": "P", "apk": apk }), |_| {})
        .await
        .unwrap();

    let log = adb.log();
    let line = log.lines().find(|l| l.contains("install")).expect(&log);
    let inside = d.paths.transfers_dir();
    assert!(line.contains(&*inside.to_string_lossy()), "{line}");
    assert!(line.contains("app.apk") && !line.contains(&*apk.to_string_lossy()));
    assert_eq!(
        stored(&c).await,
        0,
        "the upload is deleted after the command"
    );
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn a_file_the_server_already_holds_is_not_sent_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, _adb) = daemon(tmp.path(), Vec::new()).await;
    let c = remote(tmp.path(), &d).await;
    let apk = tmp.path().join("app.apk");
    std::fs::write(&apk, bytes(3000)).unwrap();
    let sha = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(std::fs::read(&apk).unwrap()))
    };
    let held = c
        .call(
            "transfer.upload",
            json!({ "name": "app.apk", "size": 3000, "sha256": sha }),
        )
        .await
        .unwrap();
    c.call(
        "transfer.write",
        json!({ "id": held["id"], "offset": 0, "data": base64_of(&std::fs::read(&apk).unwrap()) }),
    )
    .await
    .unwrap();
    c.call("transfer.finish", json!({ "id": held["id"] }))
        .await
        .unwrap();
    // The helper's own upload of that hash finds it: no byte is written, and
    // the command still runs on it.
    c.run_with_files("file.install", json!({ "device": "P", "apk": apk }), |_| {})
        .await
        .unwrap();
    // Regression: a file the server already held may be in use by another
    // client's command, so it is left to the server's expiry.
    assert_eq!(stored(&c).await, 1);
    drop(c);
    d.stop().await;
}

/// Regression (#169): two clients sending the same new file at once share
/// one copy on the server, and the first to finish deleted it under the
/// second, whose command then failed.
#[tokio::test]
async fn two_clients_sending_the_same_file_at_once_both_run() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, _adb) = daemon(tmp.path(), Vec::new()).await;
    let a = remote(tmp.path(), &d).await;
    let second = tmp.path().join("second");
    std::fs::create_dir_all(&second).unwrap();
    let b = remote(&second, &d).await;
    let apk = tmp.path().join("app.apk");
    std::fs::write(&apk, bytes(3000)).unwrap();
    let params = json!({ "device": "P", "apk": apk });

    // Both are sent before either command runs.
    let sent_a = a
        .prepare_files("file.install", params.clone())
        .await
        .unwrap();
    let sent_b = b.prepare_files("file.install", params).await.unwrap();
    assert_eq!(
        sent_a.params()["apk"],
        sent_b.params()["apk"],
        "one copy on the server"
    );
    let done = a
        .run("file.install", sent_a.params().clone(), |_| {})
        .await
        .unwrap();
    sent_a.finish(&a, done).await.unwrap();
    // a is done with its copy; b's is still there.
    let done = b
        .run("file.install", sent_b.params().clone(), |_| {})
        .await
        .unwrap();
    sent_b.finish(&b, done).await.unwrap();

    // b leaves the copy it found (another client's) to the server, which
    // removes it once b is gone.
    drop(b);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while stored(&a).await > 0 {
        assert!(std::time::Instant::now() < deadline, "the copy stayed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    drop(a);
    d.stop().await;
}

fn base64_of(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(data)
}

#[tokio::test]
async fn an_out_file_lands_at_the_local_path_and_is_gone_from_the_server() {
    let tmp = tempfile::tempdir().unwrap();
    let content = bytes(2_500_000);
    let (d, adb) = daemon(tmp.path(), content.clone()).await;
    let c = remote(tmp.path(), &d).await;
    let local = tmp.path().join("out/pulled.bin");

    let result = c
        .run_with_files(
            "file.pull",
            json!({ "device": "P", "remote": "/sdcard/x.bin", "local": local }),
            |_| {},
        )
        .await
        .unwrap();

    assert_eq!(std::fs::read(&local).unwrap(), content);
    assert_eq!(result["local"], json!(local));
    let log = adb.log();
    let line = log.lines().find(|l| l.contains("pull")).expect(&log);
    assert!(line.contains(&*d.paths.transfers_dir().to_string_lossy()));
    assert_eq!(stored(&c).await, 0);
    let root = std::fs::read_dir(d.paths.transfers_dir()).unwrap().count();
    assert_eq!(root, 0, "no file is left in the transfers folder");
    drop(c);
    d.stop().await;
}

/// Regression: a folder given to `push` used to arrive on the device as a
/// zip. Only a command that takes a folder (`simulator.install`, its
/// `pathNote` is `may_be_folder`) gets one zipped; the zip itself is covered
/// by the unit tests of `files.rs`.
#[tokio::test]
async fn a_folder_given_to_push_is_refused_not_zipped() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, adb) = daemon(tmp.path(), Vec::new()).await;
    let c = remote(tmp.path(), &d).await;
    let app = tmp.path().join("Foo.app");
    std::fs::create_dir_all(app.join("sub")).unwrap();
    std::fs::write(app.join("a.txt"), b"alpha").unwrap();

    let e = c
        .run_with_files(
            "file.push",
            json!({ "device": "P", "local": app, "remote": "/sdcard/Download/" }),
            |_| {},
        )
        .await
        .unwrap_err();

    assert_eq!(e.code, ErrorCode::Usage);
    assert!(e.message.contains("not supported yet"), "{}", e.message);
    assert!(!adb.log().contains("push"), "{}", adb.log());
    assert_eq!(stored(&c).await, 0);
    drop(c);
    d.stop().await;
}

/// Regression: `pull` into an existing folder failed on a host (and then
/// deleted the file it had pulled).
#[tokio::test]
async fn pull_into_a_folder_saves_the_device_files_name_there() {
    let tmp = tempfile::tempdir().unwrap();
    let content = bytes(3000);
    let (d, _adb) = daemon(tmp.path(), content.clone()).await;
    let c = remote(tmp.path(), &d).await;
    let folder = tmp.path().join("out");
    std::fs::create_dir(&folder).unwrap();

    c.run_with_files(
        "file.pull",
        json!({ "device": "P", "remote": "/sdcard/x.bin", "local": folder }),
        |_| {},
    )
    .await
    .unwrap();

    assert_eq!(std::fs::read(folder.join("x.bin")).unwrap(), content);
    assert_eq!(stored(&c).await, 0);
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn pulling_a_device_folder_is_refused_before_it_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, adb) = daemon(tmp.path(), Vec::new()).await;
    let c = remote(tmp.path(), &d).await;

    let e = c
        .run_with_files(
            "file.pull",
            json!({ "device": "P", "remote": "/sdcard/DCIM/", "local": tmp.path().join("o") }),
            |_| {},
        )
        .await
        .unwrap_err();

    assert_eq!(e.code, ErrorCode::Usage);
    assert!(!adb.log().contains("pull"), "{}", adb.log());
    drop(c);
    d.stop().await;
}

/// Regression: a download that failed deleted the server's only copy of the
/// output (a recording that took minutes).
#[tokio::test]
async fn an_output_that_could_not_be_downloaded_stays_on_the_server() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, _adb) = daemon(tmp.path(), bytes(2000)).await;
    let c = remote(tmp.path(), &d).await;
    // A file where the folder of the output would have to be.
    let blocker = tmp.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();

    let e = c
        .run_with_files(
            "file.pull",
            json!({ "device": "P", "remote": "/sdcard/x", "local": blocker.join("x.bin") }),
            |_| {},
        )
        .await
        .unwrap_err();

    assert!(
        e.message.contains("still on the server at"),
        "{}",
        e.message
    );
    assert!(
        e.message
            .contains(&*d.paths.transfers_dir().to_string_lossy()),
        "{}",
        e.message
    );
    assert_eq!(stored(&c).await, 1, "the pulled file was kept");
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn a_prepared_command_is_finished_by_the_caller() {
    let tmp = tempfile::tempdir().unwrap();
    let content = bytes(4096);
    let (d, _adb) = daemon(tmp.path(), content.clone()).await;
    let c = remote(tmp.path(), &d).await;
    let local = tmp.path().join("pulled.bin");

    let prepared = c
        .prepare_files(
            "file.pull",
            json!({ "device": "P", "remote": "/sdcard/x", "local": local }),
        )
        .await
        .unwrap();
    assert_ne!(prepared.params()["local"], json!(local));
    let result = c
        .call("file.pull", prepared.params().clone())
        .await
        .unwrap();
    let result = prepared.finish(&c, result).await.unwrap();

    assert_eq!(result["local"], json!(local));
    assert_eq!(std::fs::read(&local).unwrap(), content);
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn a_local_client_makes_plain_calls_and_no_transfer() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, adb) = daemon(tmp.path(), Vec::new()).await;
    let c = Client::connect(&d.paths.endpoint(), "local").await.unwrap();
    assert!(!c.is_remote());
    let apk = tmp.path().join("app.apk");
    std::fs::write(&apk, b"apk").unwrap();

    c.run_with_files("file.install", json!({ "device": "P", "apk": apk }), |_| {})
        .await
        .unwrap();

    let log = adb.log();
    assert!(log.contains(&*apk.to_string_lossy()), "{log}");
    assert!(
        !d.paths.transfers_dir().exists(),
        "no transfer.* call was made"
    );
    drop(c);
    d.stop().await;
}
