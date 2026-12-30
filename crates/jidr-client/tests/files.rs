//! `Client::run_with_files` through the fake `ssh` against a `TestDaemon`
//! (D53): `in` files are uploaded and removed, `out` files are downloaded.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_client::ssh::SshOptions;
use jidr_core::{Endpoint, ErrorCode, JidrPaths};
use jidr_daemon::testing::TestDaemon;
use jidr_testkit::{FakeSsh, install_fake_fn, install_fake_ssh};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;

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
    let Endpoint::Unix(socket) = d.paths.endpoint() else {
        panic!("a Unix socket");
    };
    remote_at(tmp, &socket).await
}

/// A client of host `mini`, whose fake `ssh` reaches `socket`.
async fn remote_at(tmp: &Path, socket: &Path) -> Client {
    let paths = JidrPaths::under(tmp.join("client"));
    let mut hosts = Hosts::default();
    hosts.add("mini", "ssh://me@mini.local").unwrap();
    hosts.save(&paths).unwrap();
    let ssh: PathBuf = install_fake_ssh(
        &tmp.join("bin"),
        FakeSsh::Bridge {
            socket,
            first_line: Some(DIAL),
            stop_file: None,
        },
    )
    .unwrap();
    let opts = SshOptions {
        program: Some(ssh),
        reconnect_start: Some(Duration::from_millis(50)),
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
    let tmp = jidr_testkit::short_tempdir().unwrap();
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
async fn split_apks_are_uploaded_with_their_base() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let (d, adb) = daemon(tmp.path(), Vec::new()).await;
    let c = remote(tmp.path(), &d).await;
    let [base, arm, en] = ["base.apk", "split_arm64.apk", "split_en.apk"].map(|name| {
        let p = tmp.path().join(name);
        std::fs::write(&p, name).unwrap();
        p
    });

    c.run_with_files(
        "file.install",
        json!({ "device": "P", "apk": base, "splits": [arm, en] }),
        |_| {},
    )
    .await
    .unwrap();

    let log = adb.log();
    let line = log
        .lines()
        .find(|l| l.contains("install-multiple"))
        .expect(&log);
    let inside = d.paths.transfers_dir();
    assert_eq!(
        line.matches(&*inside.to_string_lossy()).count(),
        3,
        "{line}"
    );
    let at = |name: &str| line.find(name).unwrap();
    assert!(
        at("base.apk") < at("split_arm64.apk") && at("split_arm64.apk") < at("split_en.apk"),
        "{line}"
    );
    assert_eq!(stored(&c).await, 0, "every upload is deleted afterwards");
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn a_file_the_server_already_holds_is_not_sent_again() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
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
    let tmp = jidr_testkit::short_tempdir().unwrap();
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
    let tmp = jidr_testkit::short_tempdir().unwrap();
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
    let tmp = jidr_testkit::short_tempdir().unwrap();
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
    let tmp = jidr_testkit::short_tempdir().unwrap();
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
    let tmp = jidr_testkit::short_tempdir().unwrap();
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
    let tmp = jidr_testkit::short_tempdir().unwrap();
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
    let tmp = jidr_testkit::short_tempdir().unwrap();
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
    let tmp = jidr_testkit::short_tempdir().unwrap();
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

// ---- several chunks in flight (#180) ---------------------------------------

/// The chunk size a [`Link`] makes the daemon ask for, so many chunks are
/// little data.
const CHUNK: usize = 64 * 1024;
const CHUNKS: usize = 24;

/// What a [`Link`] does to the uploads that cross it. Writes are counted
/// from 0, over all its connections.
#[derive(Clone, Default)]
enum Fault {
    #[default]
    None,
    /// An older server: its answers have no `window`.
    NoWindow,
    /// Each pair of writes after the first arrives swapped.
    Swap,
    /// The daemon gets write `.0` from somebody else just before.
    Overtaken(usize),
    /// The connection breaks when write `.0` was sent.
    Cut(usize),
    /// The daemon's `transfers_max_mb` becomes 1 before the first write.
    Full,
}

/// What a [`Link`] saw.
#[derive(Default)]
struct Seen {
    /// The connection and offset of every write sent.
    writes: Vec<(usize, u64)>,
    /// The ids of the writes without an answer yet, and the most there were.
    open: HashSet<u64>,
    most: usize,
    refused: usize,
    connections: usize,
    first_write: Option<Instant>,
    last_answer: Option<Instant>,
}

/// A slow link to a daemon: every line takes `delay` each way, however many
/// are on it.
#[derive(Clone)]
struct Link {
    daemon: PathBuf,
    delay: Duration,
    fault: Fault,
    seen: Arc<Mutex<Seen>>,
}

type Lines = mpsc::UnboundedSender<(Instant, String)>;

impl Link {
    /// Listens on `link.sock` in `tmp` and returns the link and its socket.
    fn start(tmp: &Path, d: &TestDaemon, delay: Duration, fault: Fault) -> (Self, PathBuf) {
        let Endpoint::Unix(daemon) = d.paths.endpoint() else {
            panic!("a Unix socket");
        };
        let socket = tmp.join("link.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let link = Self {
            daemon,
            delay,
            fault,
            seen: Arc::default(),
        };
        let serving = link.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let link = serving.clone();
                tokio::spawn(async move { link.carry(client).await });
            }
        });
        (link, socket)
    }

    /// One connection, until either side closes it or the link cuts it.
    async fn carry(&self, client: UnixStream) {
        let conn = {
            let mut seen = self.seen.lock().unwrap();
            seen.connections += 1;
            seen.connections
        };
        let (from_client, to_client) = client.into_split();
        let (from_daemon, to_daemon) = UnixStream::connect(&self.daemon)
            .await
            .unwrap()
            .into_split();
        let (up, up_lines) = mpsc::unbounded_channel();
        let (down, down_lines) = mpsc::unbounded_channel();
        tokio::select! {
            () = self.requests(conn, from_client, up) => {}
            () = self.answers(from_daemon, down) => {}
            () = Self::deliver(up_lines, to_daemon, |_| {}) => {}
            () = Self::deliver(down_lines, to_client, |line| self.answered(line)) => {}
        }
    }

    /// Writes each line when it is due.
    async fn deliver(
        mut lines: mpsc::UnboundedReceiver<(Instant, String)>,
        mut to: tokio::net::unix::OwnedWriteHalf,
        before: impl Fn(&str),
    ) {
        while let Some((due, line)) = lines.recv().await {
            tokio::time::sleep_until(due.into()).await;
            before(&line);
            if to.write_all(line.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    async fn requests(&self, conn: usize, from: tokio::net::unix::OwnedReadHalf, up: Lines) {
        let mut from = BufReader::new(from).lines();
        let mut kept: Option<String> = None;
        while let Ok(Some(line)) = from.next_line().await {
            let line = line + "\n";
            let mut v: Value = serde_json::from_str(&line).unwrap();
            let mut due = Instant::now() + self.delay;
            if v["method"] != "transfer.write" {
                up.send((due, line)).unwrap();
                continue;
            }
            let n = {
                let mut seen = self.seen.lock().unwrap();
                seen.first_write.get_or_insert_with(Instant::now);
                seen.open.insert(v["id"].as_u64().unwrap());
                seen.most = seen.most.max(seen.open.len());
                let offset = v["params"]["offset"].as_u64().unwrap();
                seen.writes.push((conn, offset));
                seen.writes.len() - 1
            };
            match self.fault {
                Fault::Swap if n % 2 == 1 && n + 1 < CHUNKS => {
                    kept = Some(line);
                    continue;
                }
                Fault::Overtaken(at) if at == n => {
                    v["id"] = json!(1u64 << 40);
                    up.send((due, format!("{v}\n"))).unwrap();
                    due += Duration::from_millis(200);
                }
                Fault::Cut(at) if at == n => return,
                Fault::Full if n == 0 => {
                    let endpoint = Endpoint::Unix(self.daemon.clone());
                    let c = Client::connect(&endpoint, "full").await.unwrap();
                    c.call("settings.set", json!({ "transfers_max_mb": 1 }))
                        .await
                        .unwrap();
                }
                _ => {}
            }
            up.send((due, line)).unwrap();
            if let Some(line) = kept.take() {
                up.send((due, line)).unwrap();
            }
        }
    }

    async fn answers(&self, from: tokio::net::unix::OwnedReadHalf, down: Lines) {
        let mut from = BufReader::new(from).lines();
        while let Ok(Some(line)) = from.next_line().await {
            let mut v: Value = serde_json::from_str(&line).unwrap();
            if let Some(result) = v.get_mut("result").and_then(Value::as_object_mut) {
                if result.contains_key("chunk_size") {
                    result.insert("chunk_size".into(), json!(CHUNK));
                }
                if matches!(self.fault, Fault::NoWindow) {
                    result.remove("window");
                }
            }
            down.send((Instant::now() + self.delay, format!("{v}\n")))
                .unwrap();
        }
    }

    /// Counted before the client has the line, so never too many are open.
    fn answered(&self, line: &str) {
        let v: Value = serde_json::from_str(line).unwrap();
        let mut seen = self.seen.lock().unwrap();
        if v["id"].as_u64().is_some_and(|id| seen.open.remove(&id)) {
            seen.last_answer = Some(Instant::now());
            seen.refused += usize::from(v.get("error").is_some());
        }
    }
}

/// Sends a new file of [`CHUNKS`] chunks over a link, checks the server's
/// copy and returns what the link saw.
async fn send_over(delay: Duration, fault: Fault) -> Seen {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let (link, socket) = Link::start(tmp.path(), &d, delay, fault);
    let c = remote_at(tmp.path(), &socket).await;
    let apk = tmp.path().join("app.apk");
    let content = bytes(CHUNKS * CHUNK - 100);
    std::fs::write(&apk, &content).unwrap();

    let sent = c
        .prepare_files("file.install", json!({ "device": "P", "apk": apk }))
        .await
        .unwrap();

    let there = sent.params()["apk"].as_str().unwrap();
    assert_ne!(there, apk.to_str().unwrap());
    assert!(std::fs::read(there).unwrap() == content, "the file differs");
    drop(c);
    d.stop().await;
    let mut seen = link.seen.lock().unwrap();
    std::mem::take(&mut *seen)
}

/// A one-way delay that dwarfs what handling a chunk takes.
const FAR: Duration = Duration::from_millis(100);
const NEAR: Duration = Duration::from_millis(20);

#[tokio::test]
async fn an_upload_does_not_wait_a_round_trip_per_chunk() {
    let seen = send_over(FAR, Fault::None).await;

    assert_eq!(seen.writes.len(), CHUNKS, "no chunk is sent twice");
    assert_eq!(seen.most, 3, "chunks in flight");
    assert_eq!(seen.refused, 0);
    // One at a time, each chunk costs a round trip at the least.
    let one_by_one = 2 * FAR * CHUNKS as u32;
    let took = seen.last_answer.unwrap() - seen.first_write.unwrap();
    assert!(took < one_by_one * 2 / 3, "{took:?} of {one_by_one:?}");
}

#[tokio::test]
async fn an_older_server_gets_one_chunk_at_a_time() {
    let seen = send_over(NEAR, Fault::NoWindow).await;

    assert_eq!(seen.writes.len(), CHUNKS);
    assert_eq!(seen.most, 1);
    assert_eq!(seen.refused, 0);
}

#[tokio::test]
async fn chunks_that_overtake_each_other_are_not_sent_again() {
    let seen = send_over(NEAR, Fault::Swap).await;

    assert_eq!(seen.writes.len(), CHUNKS);
    assert_eq!(seen.refused, 0);
}

/// Another client uploading the same content (#169) writes a chunk first.
#[tokio::test]
async fn an_upload_goes_on_from_what_the_server_holds() {
    let seen = send_over(NEAR, Fault::Overtaken(5)).await;

    assert_eq!(seen.refused, 1, "the overtaken chunk");
}

#[tokio::test]
async fn a_link_lost_with_chunks_in_flight_resumes() {
    let seen = send_over(NEAR, Fault::Cut(7)).await;

    assert_eq!(seen.connections, 2);
    let (_, resumed) = seen.writes.iter().find(|(conn, _)| *conn == 2).unwrap();
    // Write 7 was only sent once at most two before it had no answer.
    assert!(*resumed >= 5 * CHUNK as u64, "started over at {resumed}");
}

#[tokio::test]
async fn a_failed_chunk_ends_the_upload_with_its_own_error() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let (link, socket) = Link::start(tmp.path(), &d, NEAR, Fault::Full);
    let c = remote_at(tmp.path(), &socket).await;
    let apk = tmp.path().join("app.apk");
    std::fs::write(&apk, bytes(CHUNKS * CHUNK)).unwrap();

    let e = c
        .prepare_files("file.install", json!({ "device": "P", "apk": apk }))
        .await
        .unwrap_err();

    assert_eq!(e.data.unwrap()["reason"], "transfers_full", "{}", e.message);
    assert!(link.seen.lock().unwrap().open.is_empty(), "all answered");
    // The connection is whole.
    c.call("transfer.list", json!({})).await.unwrap();
    drop(c);
    d.stop().await;
}

/// Two uploads and another command share one connection.
#[tokio::test]
async fn uploads_at_once_on_one_connection_are_both_right() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let (link, socket) = Link::start(tmp.path(), &d, NEAR, Fault::None);
    let c = remote_at(tmp.path(), &socket).await;
    let content = [bytes(CHUNKS * CHUNK), bytes(CHUNKS * CHUNK / 2)];
    let files = ["a.apk", "b.apk"].map(|n| tmp.path().join(n));
    for (file, content) in files.iter().zip(&content) {
        std::fs::write(file, content).unwrap();
    }

    let send = |apk: &Path| {
        let params = json!({ "device": "P", "apk": apk });
        c.prepare_files("file.install", params)
    };
    let other = async {
        while link.seen.lock().unwrap().writes.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        c.call("transfer.list", json!({})).await.unwrap();
        link.seen.lock().unwrap().writes.len()
    };
    let (a, b, sent_by_then) = tokio::join!(send(&files[0]), send(&files[1]), other);

    let all = CHUNKS + CHUNKS / 2;
    assert!(
        sent_by_then < all,
        "the other command waited for the uploads"
    );
    for (sent, content) in [a, b].into_iter().zip(&content) {
        let sent = sent.unwrap();
        let there = sent.params()["apk"].as_str().unwrap();
        assert!(&std::fs::read(there).unwrap() == content, "a file differs");
    }
    {
        let seen = link.seen.lock().unwrap();
        assert_eq!((seen.writes.len(), seen.refused), (all, 0));
    }
    drop(c);
    d.stop().await;
}
