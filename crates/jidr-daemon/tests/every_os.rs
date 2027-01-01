//! Connection rules and the `server.*` refusals (D57) on every OS, over the
//! daemon's own endpoint (a Unix socket, or a named pipe on Windows). The
//! TLS listener itself is tested in `tls.rs` (Unix only).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::Conn;
use jidr_core::JidrResult;
use jidr_core::provider::{CallCtx, CommandProvider, CommandSpec};
use jidr_daemon::testing::TestDaemon;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

async fn local(d: &TestDaemon) -> Conn {
    let mut c = Conn::open(&d.paths.endpoint()).await;
    c.ok(
        "hello",
        json!({ "version": jidr_daemon::VERSION, "client": "t" }),
    )
    .await;
    c
}

/// What a plain daemon says to `server.*`: servers aren't on Windows, and
/// elsewhere they need server mode.
fn refusal() -> &'static str {
    if cfg!(windows) {
        "isn't available on Windows"
    } else {
        "jidr server install"
    }
}

#[tokio::test]
async fn server_listen_is_usage_on_a_plain_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let e = local(&d)
        .await
        .err("server.listen", json!({ "addr": "127.0.0.1:0" }))
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains(refusal()), "{e}");
    assert!(!d.paths.listen_file().exists());
    d.stop().await;
}

#[tokio::test]
async fn a_server_daemon_refuses_server_commands_only_on_windows() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let mut c = local(&d).await;
    if cfg!(windows) {
        for (method, params) in [
            ("server.listen", json!({ "addr": "127.0.0.1:0" })),
            ("server.pair", json!({})),
            ("server.clients", json!({})),
            ("server.revoke", json!({ "name": "laptop" })),
        ] {
            let e = c.err(method, params).await;
            assert_eq!(e["data"]["code"], "usage", "{method}: {e}");
            assert!(
                e["message"]
                    .as_str()
                    .unwrap()
                    .contains("isn't available on Windows"),
                "{method}: {e}"
            );
        }
        assert!(!d.paths.listen_file().exists());
    } else {
        let r = c.ok("server.listen", json!({})).await;
        assert_eq!(r["listening"], false, "{r}");
    }
    d.stop().await;
}

#[tokio::test]
async fn pair_is_usage_on_the_local_endpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let mut c = Conn::open(&d.paths.endpoint()).await;
    let e = c.err("pair", json!({ "secret": "00".repeat(16) })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["data"]["details"]["reason"].is_null(), "{e}");
    // The connection stays open.
    c.ok(
        "hello",
        json!({ "version": jidr_daemon::VERSION, "client": "t" }),
    )
    .await;
    d.stop().await;
}

/// `gate.wait`: waits for a permit, then counts itself done.
struct Gate {
    permits: Arc<Semaphore>,
    started: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoParams {}

#[async_trait::async_trait]
impl CommandProvider for Gate {
    fn name(&self) -> &str {
        "gate"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![CommandSpec::new::<NoParams>(
            "gate.wait",
            "Waits for a permit",
        )]
    }

    async fn call(&self, _: &CallCtx, _: &str, _: Value) -> JidrResult<Value> {
        self.started.fetch_add(1, Ordering::SeqCst);
        // Each permit lets one request through.
        if let Ok(p) = self.permits.acquire().await {
            p.forget();
        }
        self.done.fetch_add(1, Ordering::SeqCst);
        Ok(json!({}))
    }
}

async fn reaches(n: &AtomicUsize, want: usize) {
    for _ in 0..500 {
        if n.load(Ordering::SeqCst) >= want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("stuck at {} of {want}", n.load(Ordering::SeqCst));
}

/// CR-2: a client that closes with requests in flight doesn't cancel them,
/// even when an answer can't be written any more (only a revoke stops a
/// connection's requests, D57).
#[tokio::test]
async fn requests_in_flight_finish_after_the_client_closes() {
    let tmp = tempfile::tempdir().unwrap();
    let gate = Gate {
        permits: Arc::new(Semaphore::new(0)),
        started: Arc::new(AtomicUsize::new(0)),
        done: Arc::new(AtomicUsize::new(0)),
    };
    let (permits, started, done) = (
        gate.permits.clone(),
        gate.started.clone(),
        gate.done.clone(),
    );
    let d = TestDaemon::start_with_providers(tmp.path(), vec![Arc::new(gate)])
        .await
        .unwrap();
    let mut c = local(&d).await;
    for id in [1, 2] {
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": "gate.wait", "params": {} });
        c.send_raw(&req.to_string()).await;
    }
    reaches(&started, 2).await;
    drop(c);

    // The first answer goes to a closed connection: the writer stops.
    permits.add_permits(1);
    reaches(&done, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The second request still runs to the end.
    permits.add_permits(1);
    reaches(&done, 2).await;
    d.stop().await;
}

/// A connection outlives its daemon until its requests have answered. On
/// Windows it is an instance of the pipe, and while one is left the next daemon
/// can't create the pipe: `TestDaemon::stop` waits for it.
#[tokio::test]
async fn a_daemon_restarts_after_a_request_in_flight() {
    let tmp = tempfile::tempdir().unwrap();
    let gate = Gate {
        permits: Arc::new(Semaphore::new(0)),
        started: Arc::new(AtomicUsize::new(0)),
        done: Arc::new(AtomicUsize::new(0)),
    };
    let (permits, started) = (gate.permits.clone(), gate.started.clone());
    let d = TestDaemon::start_with_providers(tmp.path(), vec![Arc::new(gate)])
        .await
        .unwrap();
    let mut c = local(&d).await;
    let req = json!({ "jsonrpc": "2.0", "id": 1, "method": "gate.wait", "params": {} });
    c.send_raw(&req.to_string()).await;
    reaches(&started, 1).await;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        permits.add_permits(1);
    });
    d.stop().await;
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    local(&d).await.ok("daemon.status", json!({})).await;
    d.stop().await;
}
