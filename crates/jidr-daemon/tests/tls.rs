//! The TLS listener of a server daemon (D57): paired keys get a remote,
//! confined connection; unpaired keys get `not_paired` and tight limits.
//! Everything listens on `127.0.0.1` only. Unix only: the listener doesn't
//! run on Windows.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use common::Conn;
use jidr_core::JidrPaths;
use jidr_core::stream::{FrameType, read_frame};
use jidr_daemon::testing::TestDaemon;
use jidr_daemon::tls_listener::TlsLimits;
use jidr_tls::{KeyPair, Pin};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{}}"#;

/// A free port on 127.0.0.1: bound, read, released.
fn reserve_addr() -> SocketAddr {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap()
}

fn paths(root: &Path) -> JidrPaths {
    JidrPaths::under(root.join("j"))
}

/// Writes `listen.json` for a daemon about to start on `root`.
fn listen_at(root: &Path, addr: SocketAddr) {
    let p = paths(root);
    std::fs::create_dir_all(p.tls_dir()).unwrap();
    std::fs::write(
        p.listen_file(),
        json!({ "addr": addr.to_string() }).to_string(),
    )
    .unwrap();
}

/// Waits until the listener accepts TCP, then returns the server key's pin
/// (the key is written before the listener binds).
async fn server_pin(root: &Path, addr: SocketAddr) -> Pin {
    for _ in 0..500 {
        if TcpStream::connect(addr).await.is_ok() {
            return KeyPair::load_or_create(&paths(root).server_key_file())
                .unwrap()
                .pin();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("nothing listens on {addr}");
}

async fn handshake(addr: SocketAddr, key: &KeyPair, server: Pin) -> TlsStream<TcpStream> {
    let config = jidr_tls::client_config(key, server).unwrap();
    let tcp = TcpStream::connect(addr).await.unwrap();
    TlsConnector::from(config)
        .connect(ServerName::try_from("jidr").unwrap(), tcp)
        .await
        .unwrap()
}

async fn tls_conn(addr: SocketAddr, key: &KeyPair, server: Pin) -> Conn {
    let (r, w) = tokio::io::split(handshake(addr, key, server).await);
    Conn::from_parts(Box::new(r), Box::new(w))
}

fn hello() -> Value {
    json!({ "version": "0.0.1-other", "protocol": "0.1", "client": "tls-test" })
}

/// True once the daemon has closed the connection.
async fn closed(c: &mut Conn) -> bool {
    c.read_timeout = Duration::from_secs(5);
    c.try_read().await.is_none()
}

fn not_paired(r: &Value) -> bool {
    r["error"]["data"]["code"] == "usage" && r["error"]["data"]["details"]["reason"] == "not_paired"
}

#[tokio::test]
async fn a_paired_key_is_a_confined_remote_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    let key = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &key.pin(), "laptop").unwrap();
    listen_at(tmp.path(), addr);
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let mut c = tls_conn(addr, &key, pin).await;

    // Matched on protocol, like a `dial` connection.
    let r = c.ok("hello", hello()).await;
    assert_eq!(r["protocol"], "0.1", "{r}");
    assert_eq!(d.daemon.remote_count(), 1);

    let elsewhere = tmp.path().join("app.apk");
    std::fs::write(&elsewhere, b"apk").unwrap();
    let e = c
        .err(
            "file.push",
            json!({ "device": "P", "local": elsewhere.to_str().unwrap() }),
        )
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert_eq!(e["data"]["details"]["reason"], "outside_transfers", "{e}");

    let e = c.err("daemon.shutdown", json!({})).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("remote"), "{e}");

    let audit = std::fs::read_to_string(d.paths.audit_log()).unwrap();
    let line: Value = audit
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|l| l["event"] == "connection")
        .unwrap();
    assert_eq!(line["transport"], "tls", "{line}");
    assert_eq!(line["client_name"], "laptop", "{line}");
    assert_eq!(line["client"], "tls-test", "{line}");
    assert_eq!(line["pin"], key.pin().to_string(), "{line}");
    assert!(
        line["peer"].as_str().unwrap().starts_with("127.0.0.1:"),
        "{line}"
    );

    // A `dial` line on a connection that is already remote closes it.
    c.send_raw(DIAL).await;
    assert!(closed(&mut c).await);

    // The daemon still serves.
    let mut local = Conn::open(&d.paths.endpoint()).await;
    local
        .ok(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "t" }),
        )
        .await;
    d.stop().await;
}

#[tokio::test]
async fn an_unpaired_key_gets_not_paired_and_is_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    listen_at(tmp.path(), addr);
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let key = KeyPair::generate().unwrap();

    for method in ["hello", "daemon.shutdown"] {
        let mut c = tls_conn(addr, &key, pin).await;
        let params = if method == "hello" {
            hello()
        } else {
            json!({})
        };
        let r = c.call(method, params).await;
        assert!(not_paired(&r), "{method}: {r}");
        assert!(closed(&mut c).await, "{method}");
    }
    assert_eq!(d.daemon.remote_count(), 0);

    // Lines of an unpaired connection are capped at 4 KiB.
    let mut c = tls_conn(addr, &key, pin).await;
    let long = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"hello","params":{{"client":"{}"}}}}"#,
        "x".repeat(4200)
    );
    c.send_raw(&long).await;
    let r = c.read().await;
    assert_eq!(r["error"]["message"], "request line too long", "{r}");
    assert!(closed(&mut c).await);

    // `daemon.shutdown` didn't stop the daemon.
    let mut local = Conn::open(&d.paths.endpoint()).await;
    local
        .ok(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "t" }),
        )
        .await;
    d.stop().await;
}

/// Regression: an unpaired connection stayed open after a line that isn't a
/// request, and got an answer for every one it sent.
#[tokio::test]
async fn an_unpaired_connection_is_closed_on_its_first_invalid_line() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    let paired = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &paired.pin(), "laptop").unwrap();
    listen_at(tmp.path(), addr);
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let key = KeyPair::generate().unwrap();

    let invalid = [
        ("x", -32700),
        (r#"{"jsonrpc":"1.0","id":1,"method":"hello"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":1}"#, -32600),
    ];
    for (line, code) in invalid {
        let mut c = tls_conn(addr, &key, pin).await;
        c.send_raw(line).await;
        let r = c.read().await;
        assert_eq!(r["error"]["code"], code, "{line}: {r}");
        assert!(closed(&mut c).await, "{line}");
    }

    // A paired connection stays open.
    let mut c = tls_conn(addr, &paired, pin).await;
    for (line, code) in invalid {
        c.send_raw(line).await;
        let r = c.read().await;
        assert_eq!(r["error"]["code"], code, "{line}: {r}");
    }
    c.ok("hello", hello()).await;
    d.stop().await;
}

#[tokio::test]
async fn an_unpaired_connection_that_sends_nothing_is_closed() {
    let defaults = TlsLimits::default();
    assert_eq!(defaults.pair_timeout, Duration::from_secs(10));
    assert_eq!(defaults.handshake_timeout, Duration::from_secs(10));
    assert_eq!(defaults.handshakes, 8);
    assert_eq!(defaults.unpaired, 8);

    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    listen_at(tmp.path(), addr);
    let limits = TlsLimits {
        pair_timeout: Duration::from_millis(300),
        ..TlsLimits::default()
    };
    let d = TestDaemon::start_in_server_mode_with(tmp.path(), limits)
        .await
        .unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let key = KeyPair::generate().unwrap();

    let started = Instant::now();
    let mut c = tls_conn(addr, &key, pin).await;
    assert!(closed(&mut c).await);
    assert!(started.elapsed() >= Duration::from_millis(300));
    d.stop().await;
}

/// Waits until the daemon serves `n` remote connections (TLS ones count,
/// paired or not, once past the handshake and the unpaired slot).
async fn remote_count_is(d: &TestDaemon, n: usize) {
    for _ in 0..3000 {
        if d.daemon.remote_count() == n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{} remote connections, not {n}", d.daemon.remote_count());
}

/// True when the daemon answers an unpaired connection's `hello` with
/// `not_paired`, rather than closing it at once (no unpaired slot).
async fn served_unpaired(c: &mut Conn) -> bool {
    c.send_raw(
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "hello", "params": hello() }).to_string(),
    )
    .await;
    c.read_timeout = Duration::from_secs(5);
    c.try_read().await.is_some_and(|r| not_paired(&r))
}

/// CR-5: eight unpaired connections take every unpaired slot; a ninth is
/// closed at once, and a paired client still connects.
#[tokio::test]
async fn a_ninth_unpaired_connection_is_closed_and_a_paired_one_still_connects() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    let paired = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &paired.pin(), "laptop").unwrap();
    listen_at(tmp.path(), addr);
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let key = KeyPair::generate().unwrap();

    let mut held = Vec::new();
    for _ in 0..8 {
        held.push(tls_conn(addr, &key, pin).await);
    }
    remote_count_is(&d, 8).await;
    let started = Instant::now();
    let mut ninth = tls_conn(addr, &key, pin).await;
    assert!(closed(&mut ninth).await);
    assert!(started.elapsed() < Duration::from_secs(5), "not at once");

    let mut c = tls_conn(addr, &paired, pin).await;
    c.ok("hello", hello()).await;
    remote_count_is(&d, 9).await;

    // Closing one unpaired connection frees its slot.
    drop(held.pop());
    remote_count_is(&d, 8).await;
    let mut again = tls_conn(addr, &key, pin).await;
    assert!(served_unpaired(&mut again).await);
    drop(held);
    d.stop().await;
}

/// CR-5: handshakes have their own slots, held only while a handshake runs
/// (at most `handshake_timeout`): a paired client waits for one, no more.
#[tokio::test]
async fn stalled_handshakes_only_delay_a_paired_client() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    let paired = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &paired.pin(), "laptop").unwrap();
    listen_at(tmp.path(), addr);
    let limits = TlsLimits {
        handshake_timeout: Duration::from_secs(1),
        ..TlsLimits::default()
    };
    let d = TestDaemon::start_in_server_mode_with(tmp.path(), limits)
        .await
        .unwrap();
    let pin = server_pin(tmp.path(), addr).await;

    // Eight TCP connections that never start a handshake.
    let mut stalled = Vec::new();
    for _ in 0..8 {
        stalled.push(TcpStream::connect(addr).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let c = tokio::spawn(async move {
        let mut c = tls_conn(addr, &paired, pin).await;
        c.ok("hello", hello()).await;
        c
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!c.is_finished(), "the handshake didn't wait for a slot");
    let c = tokio::time::timeout(Duration::from_secs(5), c)
        .await
        .expect("the stalled handshakes kept their slots")
        .unwrap();
    drop((c, stalled));
    d.stop().await;
}

#[tokio::test]
async fn a_daemon_that_is_not_a_server_does_not_listen() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    listen_at(tmp.path(), addr);
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let mut local = Conn::open(&d.paths.endpoint()).await;
    local
        .ok(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "t" }),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(TcpStream::connect(addr).await.is_err());
    assert!(!paths(tmp.path()).server_key_file().exists());
    d.stop().await;
}

async fn local(d: &TestDaemon) -> Conn {
    let mut c = Conn::open(&d.paths.endpoint()).await;
    c.ok(
        "hello",
        json!({ "version": jidr_daemon::VERSION, "client": "t" }),
    )
    .await;
    c
}

fn listen_file(root: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(paths(root).listen_file()).unwrap()).unwrap()
}

/// `server.listen {}` once the listener accepts again.
async fn listening_again(c: &mut Conn) -> Value {
    for _ in 0..500 {
        let r = c.ok("server.listen", json!({})).await;
        if r["listening"] == true {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the listener didn't come back");
}

#[tokio::test]
async fn server_listen_binds_shows_in_status_and_turns_off() {
    let tmp = tempfile::tempdir().unwrap();
    let key = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &key.pin(), "laptop").unwrap();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let mut c = local(&d).await;

    // Off until an address is set.
    let r = c.ok("server.listen", json!({})).await;
    assert_eq!(
        r,
        json!({ "listening": false, "addr": null, "pin": null }),
        "{r}"
    );
    assert_eq!(
        c.ok("daemon.status", json!({})).await["listen"],
        json!(null)
    );

    // Port 0 answers the real port and the server key's pin.
    let r = c
        .ok("server.listen", json!({ "addr": "127.0.0.1:0" }))
        .await;
    assert_eq!(r["listening"], true, "{r}");
    let addr: SocketAddr = r["addr"].as_str().unwrap().parse().unwrap();
    assert_ne!(addr.port(), 0, "{r}");
    let pin = KeyPair::load_or_create(&paths(tmp.path()).server_key_file())
        .unwrap()
        .pin();
    assert_eq!(r["pin"], pin.to_string(), "{r}");
    assert_eq!(
        c.ok("daemon.status", json!({})).await["listen"],
        json!({ "addr": addr.to_string(), "pin": pin.to_string() })
    );
    // For port 0, `listen.json` keeps the port picked (CR-1).
    assert_eq!(listen_file(tmp.path()), json!({ "addr": addr.to_string() }));

    // A paired client connects; it can't change the listener.
    let mut tls = tls_conn(addr, &key, pin).await;
    tls.ok("hello", hello()).await;
    let e = tls.err("server.listen", json!({ "off": true })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("remote"), "{e}");

    // Bad params are `usage`.
    for params in [
        json!({ "addr": "127.0.0.1:0", "off": true }),
        json!({ "addr": "localhost:7444" }),
    ] {
        let e = c.err("server.listen", params.clone()).await;
        assert_eq!(e["data"]["code"], "usage", "{params}: {e}");
    }
    // A bind error is `usage` with the OS message; `listen.json` is
    // unchanged and its listener comes back.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken_addr = taken.local_addr().unwrap();
    let e = c
        .err("server.listen", json!({ "addr": taken_addr.to_string() }))
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(
        e["message"].as_str().unwrap().contains("cannot listen"),
        "{e}"
    );
    drop(taken);
    assert_eq!(listen_file(tmp.path()), json!({ "addr": addr.to_string() }));
    let r = listening_again(&mut c).await;
    assert_eq!(r["addr"], addr.to_string(), "{r}");

    // Off: no new connections, the open one stays.
    let r = c.ok("server.listen", json!({ "off": true })).await;
    assert_eq!(
        r,
        json!({ "listening": false, "addr": null, "pin": null }),
        "{r}"
    );
    assert_eq!(
        c.ok("daemon.status", json!({})).await["listen"],
        json!(null)
    );
    assert_eq!(listen_file(tmp.path()), json!({ "addr": null }));
    assert!(TcpStream::connect(addr).await.is_err());
    tls.ok("daemon.status", json!({})).await;
    d.stop().await;
}

#[tokio::test]
async fn server_listen_comes_back_after_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let r = local(&d)
        .await
        .ok("server.listen", json!({ "addr": addr.to_string() }))
        .await;
    assert_eq!(r["addr"], addr.to_string(), "{r}");
    d.stop().await;
    assert!(TcpStream::connect(addr).await.is_err());

    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let r = listening_again(&mut local(&d).await).await;
    assert_eq!(
        r,
        json!({ "listening": true, "addr": addr.to_string(), "pin": pin.to_string() }),
        "{r}"
    );
    d.stop().await;
}

/// CR-1: a listener asked for port 0 comes back on the port it picked, the
/// one paired clients dial.
#[tokio::test]
async fn a_picked_port_survives_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let r = local(&d)
        .await
        .ok("server.listen", json!({ "addr": "127.0.0.1:0" }))
        .await;
    let addr: SocketAddr = r["addr"].as_str().unwrap().parse().unwrap();
    assert_ne!(addr.port(), 0, "{r}");
    d.stop().await;

    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    server_pin(tmp.path(), addr).await;
    let r = listening_again(&mut local(&d).await).await;
    assert_eq!(r["addr"], addr.to_string(), "{r}");
    d.stop().await;
}

/// Domain P3-1: `listen.json` and `clients.json` get a private `tls` folder,
/// whichever is written first.
#[tokio::test]
async fn the_tls_folder_is_created_private() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let dir = paths(tmp.path()).tls_dir();
    assert!(!dir.exists());
    local(&d)
        .await
        .ok("server.listen", json!({ "off": true }))
        .await;
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    d.stop().await;
}

#[tokio::test]
async fn server_listen_is_usage_on_a_plain_daemon_and_over_dial() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let e = local(&d)
        .await
        .err("server.listen", json!({ "addr": "127.0.0.1:0" }))
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("jidr server install"),
        "{e}"
    );
    d.stop().await;

    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let mut c = Conn::open(&d.paths.endpoint()).await;
    c.send_raw(DIAL).await;
    c.ok("hello", hello()).await;
    let e = c
        .err("server.listen", json!({ "addr": "127.0.0.1:0" }))
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("remote"), "{e}");
    assert!(!paths(tmp.path()).listen_file().exists());
    d.stop().await;
}

/// A server daemon listening on `127.0.0.1:0`, a local connection to it, the
/// bound address and the server key's pin.
async fn pairing_server(root: &Path) -> (TestDaemon, Conn, SocketAddr, Pin) {
    pairing_server_with(root, TlsLimits::default()).await
}

async fn pairing_server_with(
    root: &Path,
    limits: TlsLimits,
) -> (TestDaemon, Conn, SocketAddr, Pin) {
    let d = TestDaemon::start_in_server_mode_with(root, limits)
        .await
        .unwrap();
    let mut c = local(&d).await;
    let r = c
        .ok("server.listen", json!({ "addr": "127.0.0.1:0" }))
        .await;
    let addr = r["addr"].as_str().unwrap().parse().unwrap();
    let pin = Pin::parse(r["pin"].as_str().unwrap()).unwrap();
    (d, c, addr, pin)
}

/// The secret of `server.pair`'s token: its last 32 hex digits.
fn secret(r: &Value) -> String {
    let token = r["token"].as_str().unwrap();
    token.rsplit('.').next().unwrap().to_owned()
}

fn pair_refused(r: &Value) -> bool {
    r["error"]["data"]["code"] == "usage"
        && r["error"]["data"]["details"]["reason"] == "pair_refused"
}

fn audit_lines(d: &TestDaemon, event: &str) -> Vec<Value> {
    std::fs::read_to_string(d.paths.audit_log())
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|l| l["event"] == event)
        .collect()
}

#[tokio::test]
async fn pairing_then_hello_on_the_same_and_a_new_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, mut c, addr, pin) = pairing_server(tmp.path()).await;

    let r = c.ok("server.pair", json!({})).await;
    let token = r["token"].as_str().unwrap();
    assert_eq!(jidr_tls::PairToken::parse(token).unwrap().pin, pin);
    assert_eq!(r["url"], format!("jidr://{addr}"), "{r}");
    assert_eq!(r["pin"], pin.to_string(), "{r}");
    let command = r["command"].as_str().unwrap();
    assert!(command.starts_with("jidr remote add "), "{command}");
    assert!(
        command.ends_with(&format!(" jidr://{addr} --pair {token}")),
        "{command}"
    );
    let expires: chrono::DateTime<chrono::Utc> = r["expires_at"].as_str().unwrap().parse().unwrap();
    let ttl = expires - chrono::Utc::now();
    assert!(ttl > chrono::Duration::seconds(590) && ttl <= chrono::Duration::seconds(600));

    // Pair, then the line cap is gone and `hello` works on the same
    // connection.
    let key = KeyPair::generate().unwrap();
    let mut t = tls_conn(addr, &key, pin).await;
    let paired = t
        .ok("pair", json!({ "secret": secret(&r), "name": "laptop" }))
        .await;
    assert_eq!(paired, json!({ "name": "laptop" }));
    let long = json!({ "version": "x", "protocol": "0.1", "client": "y".repeat(5000) });
    assert_eq!(t.ok("hello", long).await["protocol"], "0.1");
    // Still a remote connection with its rules.
    let e = t.err("daemon.shutdown", json!({})).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    // `pair` on a paired key says so, and the connection stays (CR-4).
    let e = t.err("pair", json!({ "secret": secret(&r) })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert_eq!(e["data"]["details"]["reason"], "already_paired", "{e}");
    t.ok("daemon.status", json!({})).await;

    // A new connection with the same key is paired from the start, before
    // `hello` too.
    let mut again = tls_conn(addr, &key, pin).await;
    let fresh = c.ok("server.pair", json!({})).await;
    let e = again.err("pair", json!({ "secret": secret(&fresh) })).await;
    assert_eq!(e["data"]["details"]["reason"], "already_paired", "{e}");
    again.ok("hello", hello()).await;

    // `clients.json` has the client, mode 0600.
    let file = paths(tmp.path()).paired_clients_file();
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let clients: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(clients["clients"][0]["name"], "laptop", "{clients}");
    assert_eq!(clients["clients"][0]["pin"], key.pin().to_string());

    let line = &audit_lines(&d, "paired")[0];
    assert_eq!(line["name"], "laptop", "{line}");
    assert_eq!(line["pin"], key.pin().to_string(), "{line}");
    assert_eq!(line["transport"], "tls", "{line}");
    assert!(line["peer"].as_str().unwrap().starts_with("127.0.0.1:"));
    let line = audit_lines(&d, "connection")
        .into_iter()
        .find(|l| l["transport"] == "tls")
        .unwrap();
    assert_eq!(line["client_name"], "laptop", "{line}");

    // The used token is refused, and the connection closes.
    let mut other = tls_conn(addr, &KeyPair::generate().unwrap(), pin).await;
    let r2 = other.call("pair", json!({ "secret": secret(&r) })).await;
    assert!(pair_refused(&r2), "{r2}");
    assert!(!r2.to_string().contains(&secret(&r)), "{r2}");
    assert!(closed(&mut other).await);
    let failed = &audit_lines(&d, "pair_failed")[0];
    assert!(failed["peer"].as_str().unwrap().starts_with("127.0.0.1:"));
    let audit = std::fs::read_to_string(d.paths.audit_log()).unwrap();
    assert!(!audit.contains(&secret(&r)), "{audit}");
    d.stop().await;
}

/// Pairs a new key over TLS with `secret` (and the client's `name`): the
/// answer, the connection and the key.
async fn pair_as(
    addr: SocketAddr,
    pin: Pin,
    name: Option<&str>,
    secret: String,
) -> (Value, Conn, KeyPair) {
    let key = KeyPair::generate().unwrap();
    let mut t = tls_conn(addr, &key, pin).await;
    let mut params = json!({ "secret": secret });
    if let Some(n) = name {
        params["name"] = json!(n);
    }
    (t.call("pair", params).await, t, key)
}

#[tokio::test]
async fn pair_names_and_refusals() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, mut c, addr, pin) = pairing_server(tmp.path()).await;

    // The server's name wins over the client's; a taken one gets `-2`.
    for want in ["ci", "ci-2"] {
        let r = c.ok("server.pair", json!({ "name": "ci" })).await;
        let (r, _, _) = pair_as(addr, pin, Some("mine"), secret(&r)).await;
        assert_eq!(r["result"]["name"], want, "{r}");
    }
    // Else the client's, else `client-<8 hex of its pin>`.
    let r = c.ok("server.pair", json!({})).await;
    let (r, _, _) = pair_as(addr, pin, Some("mine"), secret(&r)).await;
    assert_eq!(r["result"]["name"], "mine", "{r}");
    let r = c.ok("server.pair", json!({})).await;
    let (r, _, key) = pair_as(addr, pin, None, secret(&r)).await;
    let hex = key.pin().to_string();
    assert_eq!(
        r["result"]["name"],
        format!("client-{}", &hex["sha256:".len()..][..8]),
        "{r}"
    );

    // A bad client name is `usage` (not a refused secret), closes, and
    // leaves the token for another try.
    let token = c.ok("server.pair", json!({})).await;
    let (r, mut t, _) = pair_as(addr, pin, Some("bad name"), secret(&token)).await;
    assert_eq!(r["error"]["data"]["code"], "usage", "{r}");
    assert!(!pair_refused(&r), "{r}");
    assert!(closed(&mut t).await);
    // A wrong or malformed secret is refused and leaves it too.
    for wrong in ["00".repeat(16), "not hex".into()] {
        let (r, mut t, _) = pair_as(addr, pin, None, wrong).await;
        assert!(pair_refused(&r), "{r}");
        assert!(closed(&mut t).await);
    }
    let (r, _, _) = pair_as(addr, pin, Some("kept"), secret(&token)).await;
    assert_eq!(r["result"]["name"], "kept", "{r}");
    assert_eq!(audit_lines(&d, "pair_failed").len(), 2);

    // A bad `server.pair` name, ttl or address is `usage`.
    for params in [
        json!({ "name": "-x" }),
        json!({ "ttl_s": 59 }),
        json!({ "ttl_s": 3601 }),
        json!({ "address": "0.0.0.0" }),
    ] {
        let e = c.err("server.pair", params.clone()).await;
        assert_eq!(e["data"]["code"], "usage", "{params}: {e}");
    }
    let r = c
        .ok(
            "server.pair",
            json!({ "ttl_s": 60, "address": "mini.example:9000" }),
        )
        .await;
    assert_eq!(r["url"], "jidr://mini.example:9000", "{r}");
    d.stop().await;
}

fn already_paired(r: &Value) -> bool {
    r["error"]["data"]["code"] == "usage"
        && r["error"]["data"]["details"]["reason"] == "already_paired"
}

/// TL-26: a key that is already paired and sends a token's secret spends
/// the token, as a successful `pair` would: nobody else can pair with it
/// later. A wrong secret still answers `already_paired` and spends nothing.
#[tokio::test]
async fn an_already_paired_key_spends_the_token_it_sends() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, mut c, addr, pin) = pairing_server(tmp.path()).await;
    let first = c.ok("server.pair", json!({})).await;
    let (r, mut paired, key) = pair_as(addr, pin, Some("laptop"), secret(&first)).await;
    assert_eq!(r["result"]["name"], "laptop", "{r}");

    // On the connection that paired, and on a new one of the same key
    // (paired from the start), before and after `hello`.
    let mut again = tls_conn(addr, &key, pin).await;
    for (t, hello_first) in [(&mut paired, false), (&mut again, true)] {
        if hello_first {
            t.ok("hello", hello()).await;
        }
        let token = c.ok("server.pair", json!({})).await;
        let r = t.call("pair", json!({ "secret": secret(&token) })).await;
        assert!(already_paired(&r), "{r}");
        // The connection stays open.
        t.ok("hello", hello()).await;
        let (r, mut other, _) = pair_as(addr, pin, Some("thief"), secret(&token)).await;
        assert!(pair_refused(&r), "{r}");
        assert!(closed(&mut other).await);
    }

    // A wrong or malformed secret spends no pending token.
    let token = c.ok("server.pair", json!({})).await;
    for wrong in [
        json!({ "secret": "00".repeat(16) }),
        json!({ "secret": "x" }),
        json!({}),
    ] {
        let r = again.call("pair", wrong.clone()).await;
        assert!(already_paired(&r), "{wrong}: {r}");
    }
    let (r, _, _) = pair_as(addr, pin, Some("box"), secret(&token)).await;
    assert_eq!(r["result"]["name"], "box", "{r}");

    let clients = c.ok("server.clients", json!({})).await;
    let names: Vec<&str> = clients
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 2, "{clients}");
    assert!(
        names.contains(&"laptop") && names.contains(&"box"),
        "{clients}"
    );
    d.stop().await;
}

#[tokio::test]
async fn two_concurrent_pairs_with_one_secret_have_one_winner() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, mut c, addr, pin) = pairing_server(tmp.path()).await;
    let r = c.ok("server.pair", json!({})).await;
    let mut tries = Vec::new();
    for _ in 0..2 {
        let mut t = tls_conn(addr, &KeyPair::generate().unwrap(), pin).await;
        let params = json!({ "secret": secret(&r) });
        tries.push(tokio::spawn(async move { t.call("pair", params).await }));
    }
    let mut answers = Vec::new();
    for t in tries {
        answers.push(t.await.unwrap());
    }
    let won = answers.iter().filter(|a| a.get("result").is_some()).count();
    let refused = answers.iter().filter(|a| pair_refused(a)).count();
    assert_eq!((won, refused), (1, 1), "{answers:?}");
    d.stop().await;
}

/// CR-7: when `clients.json` can't be written the token isn't spent, and
/// the unpaired peer learns nothing of the server's paths.
#[tokio::test]
async fn a_pairing_that_cannot_be_saved_keeps_the_token() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, mut c, addr, pin) = pairing_server(tmp.path()).await;
    let r = c.ok("server.pair", json!({})).await;
    // A folder where the file goes: it can't be read or replaced.
    let file = paths(tmp.path()).paired_clients_file();
    std::fs::create_dir(&file).unwrap();

    let (e, mut t, _) = pair_as(addr, pin, Some("laptop"), secret(&r)).await;
    assert_eq!(e["error"]["data"]["code"], "unexpected", "{e}");
    let text = e.to_string();
    assert!(!text.contains(tmp.path().to_str().unwrap()), "{text}");
    assert!(!text.contains("clients.json"), "{text}");
    assert!(closed(&mut t).await);
    assert!(audit_lines(&d, "pair_failed").is_empty());

    std::fs::remove_dir(&file).unwrap();
    let (r, _, _) = pair_as(addr, pin, Some("laptop"), secret(&r)).await;
    assert_eq!(r["result"]["name"], "laptop", "{r}");
    d.stop().await;
}

#[tokio::test]
async fn a_paired_connection_gives_its_unpaired_slot_back() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, mut c, addr, pin) = pairing_server(tmp.path()).await;
    let r = c.ok("server.pair", json!({})).await;
    let mut held = Vec::new();
    for _ in 0..7 {
        held.push(tls_conn(addr, &KeyPair::generate().unwrap(), pin).await);
    }
    let mut t = tls_conn(addr, &KeyPair::generate().unwrap(), pin).await;
    t.ok("pair", json!({ "secret": secret(&r) })).await;
    remote_count_is(&d, 8).await;
    // Eight connections are open, but only seven are unpaired: a ninth
    // unpaired one gets a slot.
    let mut ninth = tls_conn(addr, &KeyPair::generate().unwrap(), pin).await;
    assert!(
        served_unpaired(&mut ninth).await,
        "the paired connection kept its slot"
    );
    drop(held);
    t.ok("hello", hello()).await;
    d.stop().await;
}

#[tokio::test]
async fn pair_is_usage_on_sockets_and_dial_connections() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, mut c, _, _) = pairing_server(tmp.path()).await;
    let r = c.ok("server.pair", json!({})).await;

    let e = c.err("pair", json!({ "secret": secret(&r) })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["data"]["details"]["reason"].is_null(), "{e}");
    // Before `hello` too, and the connection stays open.
    let mut fresh = Conn::open(&d.paths.endpoint()).await;
    let e = fresh.err("pair", json!({ "secret": secret(&r) })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    fresh
        .ok(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "t" }),
        )
        .await;

    let mut dial = Conn::open(&d.paths.endpoint()).await;
    dial.send_raw(DIAL).await;
    let e = dial.err("pair", json!({ "secret": secret(&r) })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    dial.ok("hello", hello()).await;

    // Remotely, `server.pair` is refused too.
    let e = dial.err("server.pair", json!({})).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("remote"), "{e}");
    d.stop().await;
}

#[tokio::test]
async fn server_pair_is_usage_when_off_or_on_a_wildcard_and_busy_past_eight() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let mut c = local(&d).await;
    let e = c.err("server.pair", json!({})).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("off"), "{e}");

    let r = c.ok("server.listen", json!({ "addr": "0.0.0.0:0" })).await;
    let port = r["addr"]
        .as_str()
        .unwrap()
        .parse::<SocketAddr>()
        .unwrap()
        .port();
    let e = c.err("server.pair", json!({})).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("address"), "{e}");
    let r = c.ok("server.pair", json!({ "address": "fd7a::5" })).await;
    assert_eq!(r["url"], format!("jidr://[fd7a::5]:{port}"), "{r}");

    // Eight pending tokens at most (one is already pending).
    for _ in 0..7 {
        c.ok("server.pair", json!({ "address": "100.64.0.5" }))
            .await;
    }
    let e = c
        .err("server.pair", json!({ "address": "100.64.0.5" }))
        .await;
    assert_eq!(e["data"]["code"], "busy", "{e}");
    d.stop().await;
}

#[tokio::test]
async fn revoke_closes_a_connection_with_a_request_in_flight() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, mut c, addr, pin) = pairing_server(tmp.path()).await;
    let r = c.ok("server.pair", json!({})).await;
    let (r, mut t, key) = pair_as(addr, pin, Some("laptop"), secret(&r)).await;
    assert_eq!(r["result"]["name"], "laptop", "{r}");
    t.ok("hello", hello()).await;

    let clients = c.ok("server.clients", json!({})).await;
    assert_eq!(clients.as_array().unwrap().len(), 1, "{clients}");
    let row = &clients[0];
    assert_eq!(row["name"], "laptop", "{row}");
    assert_eq!(row["pin"], key.pin().to_string(), "{row}");
    assert_eq!(row["connected"], true, "{row}");
    assert!(row["paired_at"].is_string(), "{row}");
    assert!(row["last_seen"].is_string(), "{row}");
    // The first `hello` saved `last_seen`.
    let file = paths(tmp.path()).paired_clients_file();
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert!(saved["clients"][0]["last_seen"].is_string(), "{saved}");

    // A slow request in flight: `jobs.wait` on a start the fake backend
    // holds.
    c.ok("device.create", json!({ "name": "P", "image": "35" }))
        .await;
    let _gate = d.backend.gate_starts();
    let job = c.ok("device.start", json!({ "device": "P" })).await["job"].clone();
    let wait = json!({ "jsonrpc": "2.0", "id": 99, "method": "jobs.wait",
        "params": { "job": job, "timeout_s": 60 } });
    t.send_raw(&wait.to_string()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let started = Instant::now();
    let r = c.ok("server.revoke", json!({ "name": "laptop" })).await;
    assert_eq!(r, json!({ "name": "laptop", "closed": 1 }));
    t.read_timeout = Duration::from_secs(1);
    assert!(t.try_read().await.is_none(), "an answer came instead");
    assert!(started.elapsed() < Duration::from_secs(1));

    assert_eq!(c.ok("server.clients", json!({})).await, json!([]));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["clients"], json!([]), "{saved}");
    let line = &audit_lines(&d, "revoked")[0];
    assert_eq!(line["name"], "laptop", "{line}");
    assert_eq!(line["pin"], key.pin().to_string(), "{line}");
    assert_eq!(line["closed"], 1, "{line}");

    // The key is unpaired: a new connection's `hello` is `not_paired`.
    let mut again = tls_conn(addr, &key, pin).await;
    let r = again.call("hello", hello()).await;
    assert!(not_paired(&r), "{r}");
    assert!(closed(&mut again).await);

    let e = c.err("server.revoke", json!({ "name": "laptop" })).await;
    assert_eq!(e["data"]["code"], "not_found", "{e}");

    c.ok("jobs.cancel", json!({ "job": job })).await;
    c.ok("jobs.wait", json!({ "job": job, "timeout_s": 10 }))
        .await;
    d.stop().await;
}

/// The most any one step may take: only a failing test waits this long.
const WITHIN: Duration = Duration::from_secs(60);

/// More than the socket buffers of both ends take.
const UNREAD: usize = 24 << 20;

/// Sends a request on a connection the test reads itself.
async fn send(s: &mut BufReader<TlsStream<TcpStream>>, method: &str, params: Value) {
    let req = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    s.write_all(format!("{req}\n").as_bytes()).await.unwrap();
    s.flush().await.unwrap();
}

/// Reads the answer to the last request, which must be a result.
async fn answered(s: &mut BufReader<TlsStream<TcpStream>>) {
    let mut line = String::new();
    let read = tokio::time::timeout(WITHIN, s.read_line(&mut line)).await;
    read.expect("an answer").unwrap();
    let r: Value = serde_json::from_str(&line).unwrap();
    assert!(r.get("result").is_some(), "{r}");
}

/// A connection of `key` that has said hello, to read bytes from.
async fn raw_conn(addr: SocketAddr, key: &KeyPair, pin: Pin) -> BufReader<TlsStream<TcpStream>> {
    let mut s = BufReader::new(handshake(addr, key, pin).await);
    send(&mut s, "hello", hello()).await;
    answered(&mut s).await;
    s
}

/// #176: revoking a key ends all it has open. A request in flight is
/// aborted (the adb it waits for is killed), and a shell stream on another
/// connection ends with its PTY.
#[tokio::test]
async fn revoke_aborts_requests_and_ends_an_open_stream_with_its_pty() {
    let tmp = tempfile::tempdir().unwrap();
    let key = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &key.pin(), "laptop").unwrap();
    let (d, mut c, addr, pin) = pairing_server(tmp.path()).await;
    c.ok("device.create", json!({ "name": "P", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "P" })).await;

    // `adb logcat` runs until it is killed, and says so. `adb shell` prints,
    // then reads its terminal: that ends only when the PTY is closed.
    let (tx, mut logcat) = mpsc::unbounded_channel();
    let adb = jidr_testkit::install_fake_fn(
        &d.studio.join("platform-tools"),
        "adb",
        move |_call, reply| {
            let _ = tx.send("started");
            let killed = !reply.wait(10 * WITHIN);
            let _ = tx.send(if killed { "killed" } else { "finished" });
            0
        },
    )
    .unwrap();
    let rules = std::fs::read_to_string(adb.with_file_name("adb.fake.json")).unwrap();
    let mut serve = serde_json::from_str::<Value>(&rules).unwrap()[0].take();
    serve["args"] = json!(["logcat"]);
    serve["skip_serial"] = json!(true);
    let pty_closed = tmp.path().join("pty-closed");
    let shell = json!({
        "args": ["shell"], "skip_serial": true,
        "exec": "/bin/sh",
        "exec_args": ["-c", "echo ready; cat > /dev/null 2>&1; : > \"$PTY_CLOSED\""],
        "exec_env": { "PTY_CLOSED": pty_closed },
    });
    jidr_testkit::set_rules(&adb, &json!([serve, shell])).unwrap();

    let mut stream = raw_conn(addr, &key, pin).await;
    let shell = json!({ "kind": "pipe", "target": "shell", "device": "P" });
    send(&mut stream, "stream.open", shell).await;
    answered(&mut stream).await;
    let mut said = Vec::new();
    while !String::from_utf8_lossy(&said).contains("ready") {
        let f = tokio::time::timeout(WITHIN, read_frame(&mut stream))
            .await
            .expect("the shell's output")
            .unwrap()
            .expect("the stream is open");
        assert_eq!(f.ty, FrameType::Data, "{f:?}");
        said.extend(f.payload);
    }
    let mut t = tls_conn(addr, &key, pin).await;
    t.ok("hello", hello()).await;
    let dump = json!({ "jsonrpc": "2.0", "id": 99, "method": "logcat.dump",
        "params": { "device": "P" } });
    t.send_raw(&dump.to_string()).await;
    let step = tokio::time::timeout(WITHIN, logcat.recv()).await;
    assert_eq!(step.expect("logcat.dump ran adb"), Some("started"));
    assert_eq!(d.daemon.remote_count(), 2);
    assert!(!pty_closed.exists());

    let r = c.ok("server.revoke", json!({ "name": "laptop" })).await;
    assert_eq!(r, json!({ "name": "laptop", "closed": 2 }));
    let step = tokio::time::timeout(WITHIN, logcat.recv()).await;
    assert_eq!(step.expect("the request was aborted"), Some("killed"));
    t.read_timeout = WITHIN;
    assert!(t.try_read().await.is_none(), "an answer came instead");
    // No `close` frame says why: the connection just ends.
    let end = tokio::time::timeout(WITHIN, read_frame(&mut stream))
        .await
        .expect("the stream ended");
    assert!(!matches!(end, Ok(Some(_))), "{end:?}");
    let deadline = Instant::now() + WITHIN;
    while !pty_closed.exists() {
        assert!(Instant::now() < deadline, "the PTY stayed open");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    remote_count_is(&d, 0).await;
    d.stop().await;
}

/// Limits that end a connection after a second of unacknowledged data.
fn one_second_pending() -> TlsLimits {
    TlsLimits {
        pending: Duration::from_secs(1),
        ..TlsLimits::default()
    }
}

/// Regression (#290): with data on its way to a client that was gone, Linux
/// took about 15 minutes to notice. A test can't drop packets, but Linux
/// counts a client that reads nothing the same way.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_client_that_takes_no_data_loses_its_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let key = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &key.pin(), "laptop").unwrap();
    let (d, mut c, addr, pin) = pairing_server_with(tmp.path(), one_second_pending()).await;
    c.ok("device.create", json!({ "name": "P", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "P" })).await;
    jidr_testkit::install_fake_fn(&d.studio.join("platform-tools"), "adb", |_call, reply| {
        reply.out(vec![b'x'; UNREAD]);
        0
    })
    .unwrap();

    let mut t = raw_conn(addr, &key, pin).await;
    send(&mut t, "logcat.dump", json!({ "device": "P" })).await;
    let start = tokio::time::timeout(WITHIN, t.fill_buf()).await;
    assert!(!start.expect("the answer").unwrap().is_empty());
    remote_count_is(&d, 0).await;
    drop(t);
    d.stop().await;
}

/// A stream's output may be paused (`jidr shell ... | less`), so the limit
/// on unacknowledged data must not end it.
#[tokio::test]
async fn a_stream_survives_a_reader_that_pauses() {
    let tmp = tempfile::tempdir().unwrap();
    let key = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &key.pin(), "laptop").unwrap();
    let (d, mut c, addr, pin) = pairing_server_with(tmp.path(), one_second_pending()).await;
    c.ok("device.create", json!({ "name": "P", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "P" })).await;
    let script = format!("head -c {UNREAD} /dev/zero");
    let shell = json!([{
        "args": ["shell"], "skip_serial": true,
        "exec": "/bin/sh", "exec_args": ["-c", script],
    }]);
    jidr_testkit::install_fake(&d.studio.join("platform-tools"), "adb", &shell).unwrap();

    let mut stream = raw_conn(addr, &key, pin).await;
    let shell = json!({ "kind": "pipe", "target": "shell", "device": "P" });
    send(&mut stream, "stream.open", shell).await;
    answered(&mut stream).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let mut read = 0;
    while read < UNREAD {
        let f = tokio::time::timeout(WITHIN, read_frame(&mut stream))
            .await
            .expect("the shell's output")
            .expect("the stream was cut")
            .expect("the stream ended early");
        assert_eq!(f.ty, FrameType::Data, "{f:?}");
        read += f.payload.len();
    }
    assert_eq!(read, UNREAD);
    d.stop().await;
}

/// #176: a revoked peer that stops reading can't keep its connection open:
/// the answer being written gets `UNPAIRED_FLUSH`, then the writer is stopped.
#[tokio::test]
async fn revoke_stops_a_writer_whose_peer_stopped_reading() {
    let tmp = tempfile::tempdir().unwrap();
    let key = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &key.pin(), "laptop").unwrap();
    let (d, mut c, addr, pin) = pairing_server(tmp.path()).await;
    c.read_timeout = WITHIN;
    c.ok("device.create", json!({ "name": "P", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "P" })).await;
    jidr_testkit::install_fake_fn(&d.studio.join("platform-tools"), "adb", |_call, reply| {
        reply.out(vec![b'x'; UNREAD]);
        0
    })
    .unwrap();

    // The start of the answer is here, so the daemon is writing it; the rest
    // is never read.
    let mut t = raw_conn(addr, &key, pin).await;
    send(&mut t, "logcat.dump", json!({ "device": "P" })).await;
    let start = tokio::time::timeout(WITHIN, t.fill_buf()).await;
    assert!(!start.expect("the answer").unwrap().is_empty());

    let r = c.ok("server.revoke", json!({ "name": "laptop" })).await;
    assert_eq!(r["closed"], 1, "{r}");
    remote_count_is(&d, 0).await;
    drop(t);
    d.stop().await;
}

#[tokio::test]
async fn server_clients_and_revoke_are_usage_remotely_and_off_a_server() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let mut c = local(&d).await;
    for (method, params) in [
        ("server.clients", json!({})),
        ("server.revoke", json!({ "name": "laptop" })),
    ] {
        let e = c.err(method, params).await;
        assert_eq!(e["data"]["code"], "usage", "{method}: {e}");
        assert!(
            e["message"]
                .as_str()
                .unwrap()
                .contains("jidr server install"),
            "{method}: {e}"
        );
    }
    d.stop().await;

    let tmp = tempfile::tempdir().unwrap();
    let key = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &key.pin(), "laptop").unwrap();
    let (d, mut c, addr, pin) = pairing_server(tmp.path()).await;
    let mut t = tls_conn(addr, &key, pin).await;
    t.ok("hello", hello()).await;
    let mut dial = Conn::open(&d.paths.endpoint()).await;
    dial.send_raw(DIAL).await;
    dial.ok("hello", hello()).await;
    for remote in [&mut t, &mut dial] {
        for (method, params) in [
            ("server.clients", json!({})),
            ("server.revoke", json!({ "name": "laptop" })),
        ] {
            let e = remote.err(method, params).await;
            assert_eq!(e["data"]["code"], "usage", "{method}: {e}");
            assert!(
                e["message"].as_str().unwrap().contains("remote"),
                "{method}: {e}"
            );
        }
    }
    // Still paired and connected.
    let clients = c.ok("server.clients", json!({})).await;
    assert_eq!(clients[0]["name"], "laptop", "{clients}");
    assert_eq!(clients[0]["connected"], true, "{clients}");
    d.stop().await;
}
