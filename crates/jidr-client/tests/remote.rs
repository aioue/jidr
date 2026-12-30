//! `Client::connect_host`: the SSH transport through the fake `ssh` (D53).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_client::ssh::SshOptions;
use jidr_core::{Endpoint, ErrorCode, JidrError, JidrPaths};
use jidr_daemon::testing::TestDaemon;
use jidr_testkit::{FakeSsh, install_fake, install_fake_ssh, set_rules};
use serde_json::json;

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

/// A client's own paths with one host, `mini`.
fn client_paths(tmp: &Path) -> JidrPaths {
    let paths = JidrPaths::under(tmp.join("client"));
    let mut hosts = Hosts::default();
    hosts.add("mini", "ssh://me@mini.local:2222").unwrap();
    hosts.save(&paths).unwrap();
    paths
}

fn opts(ssh: PathBuf) -> SshOptions {
    opts_waiting(ssh, Duration::from_secs(60))
}

/// Short reconnect backoff; a call waits `wait` for a reconnect.
fn opts_waiting(ssh: PathBuf, wait: Duration) -> SshOptions {
    SshOptions {
        program: Some(ssh),
        reconnect_start: Some(Duration::from_millis(50)),
        reconnect_max: Some(Duration::from_millis(200)),
        reconnect_wait: Some(wait),
    }
}

/// A daemon, and a client of host `mini` whose fake `ssh` dies when the
/// returned stop file is created.
async fn remote_client(tmp: &Path) -> (TestDaemon, Client, PathBuf) {
    let (d, c, stop, _ssh) = remote_client_waiting(tmp, Duration::from_secs(60)).await;
    (d, c, stop)
}

/// [`remote_client`] with the wait of a call for a reconnect, and the fake
/// `ssh` too (its rules can be replaced).
async fn remote_client_waiting(
    tmp: &Path,
    wait: Duration,
) -> (TestDaemon, Client, PathBuf, PathBuf) {
    let d = TestDaemon::start(tmp).await.unwrap();
    let Endpoint::Unix(socket) = d.paths.endpoint() else {
        panic!("a Unix socket");
    };
    let stop = tmp.join("kill-ssh");
    let ssh = install_fake_ssh(
        &tmp.join("bin"),
        FakeSsh::Bridge {
            socket: &socket,
            first_line: Some(DIAL),
            stop_file: Some(&stop),
        },
    )
    .unwrap();
    let c = Client::connect_host_with(
        &client_paths(tmp),
        "mini",
        "test",
        &opts_waiting(ssh.clone(), wait),
    )
    .await
    .unwrap();
    (d, c, stop, ssh)
}

/// Follows a job with `run`, breaks the connection and makes every later
/// `ssh` fail with `stderr` (exit 255); returns what the follower gets.
async fn follower_after_a_break(stderr: &str, wait: Duration) -> (JidrError, JidrError) {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let (d, c, stop, ssh) = remote_client_waiting(tmp.path(), wait).await;
    let c = std::sync::Arc::new(c);
    c.call("device.create", json!({ "name": "P", "image": "35" }))
        .await
        .unwrap();
    let gate = d.backend.gate_starts();
    let follower = {
        let c = c.clone();
        tokio::spawn(async move {
            c.run("device.start", json!({ "device": "P" }), |_| {})
                .await
        })
    };
    loop {
        let jobs = c.call("jobs.list", json!({})).await.unwrap();
        if jobs.as_array().is_some_and(|l| !l.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    set_rules(&ssh, &json!([{ "stderr": stderr, "exit": 255 }])).unwrap();
    std::fs::write(&stop, b"").unwrap();

    let got = tokio::time::timeout(Duration::from_secs(20), follower)
        .await
        .expect("the follower must not wait for ever")
        .unwrap()
        .unwrap_err();
    let later = c.call("device.list", json!({})).await.unwrap_err();
    gate.add_permits(1);
    drop(c);
    d.stop().await;
    (got, later)
}

fn ssh_kind(e: &JidrError) -> Option<&str> {
    e.data.as_ref().and_then(|d| d["ssh"].as_str())
}

/// Regression: after the key was refused (or the host key changed, or the
/// server was upgraded) the client redialled for ever and a followed job
/// never returned.
#[tokio::test]
async fn a_refused_key_ends_the_reconnecting_and_the_waiting_call_gets_the_error() {
    let (got, later) = follower_after_a_break(
        "me@mini.local: Permission denied (publickey).\n",
        Duration::from_secs(60),
    )
    .await;
    assert_eq!(ssh_kind(&got), Some("auth"), "{got:?}");
    assert_eq!(ssh_kind(&later), Some("auth"), "later calls fail alike");
}

/// A host that stays unreachable is waited for, but not for ever.
#[tokio::test]
async fn an_unreachable_host_is_waited_for_only_so_long() {
    let (got, _later) = follower_after_a_break(
        "ssh: connect to host mini.local port 2222: Connection refused\n",
        Duration::from_millis(600),
    )
    .await;
    assert_eq!(ssh_kind(&got), Some("unreachable"), "{got:?}");
}

/// Kills the fake `ssh` and waits for the client to be connected again.
async fn kill_and_wait(c: &Client, stop: &Path) {
    let mut rx = c.subscribe_reconnects();
    let before = *rx.borrow();
    std::fs::write(stop, b"").unwrap();
    tokio::time::timeout(Duration::from_secs(20), rx.wait_for(|n| *n > before))
        .await
        .expect("the client reconnects")
        .unwrap();
}

#[tokio::test]
async fn a_remote_client_reconnects_and_keeps_its_subscription() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let (d, c, stop) = remote_client(tmp.path()).await;
    let mut events = c.subscribe(&["device.boot"]).await.unwrap();
    assert_eq!(*c.subscribe_reconnects().borrow(), 0);

    kill_and_wait(&c, &stop).await;

    assert_eq!(c.call("device.list", json!({})).await.unwrap(), json!([]));
    assert!(c.daemon().host.is_some());
    c.call("device.create", json!({ "name": "Ev", "image": "35" }))
        .await
        .unwrap();
    c.run("device.start", json!({ "device": "Ev" }), |_| {})
        .await
        .unwrap();
    let stage = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let e = events.recv().await.unwrap();
            if e.topic == "device.boot" {
                return e.data["stage"].clone();
            }
        }
    })
    .await
    .expect("a boot event arrives on the old receiver");
    assert_eq!(stage, json!("spawned"));
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn a_call_in_flight_at_the_kill_is_lost_and_a_followed_job_is_followed_again() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let (d, c, stop) = remote_client(tmp.path()).await;
    let c = std::sync::Arc::new(c);
    c.call("device.create", json!({ "name": "P", "image": "35" }))
        .await
        .unwrap();
    let gate = d.backend.gate_starts();

    // Followed with `run`: it must outlive the break.
    let follower = {
        let c = c.clone();
        tokio::spawn(async move {
            c.run("device.start", json!({ "device": "P" }), |_| {})
                .await
        })
    };
    let job = loop {
        let jobs = c.call("jobs.list", json!({})).await.unwrap();
        if let Some(j) = jobs.as_array().and_then(|l| l.first()) {
            break j["id"].clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    // A call that is waiting on the server when the connection breaks.
    let waiting = {
        let c = c.clone();
        tokio::spawn(async move {
            c.call("jobs.wait", json!({ "job": job, "timeout_s": 30 }))
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;

    kill_and_wait(&c, &stop).await;

    let e = waiting.await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::Unexpected);
    assert!(
        e.message.contains("connection to mini was lost"),
        "{}",
        e.message
    );
    assert!(!follower.is_finished(), "the follower waits for the job");
    gate.add_permits(1);
    tokio::time::timeout(Duration::from_secs(20), follower)
        .await
        .expect("the follower finishes")
        .unwrap()
        .unwrap();
    d.stop().await;
}

/// A daemon that restarted while the connection was down lost its jobs: a
/// follower ends with an error that says so.
#[tokio::test]
async fn a_job_the_server_forgot_during_a_break_ends_the_follower() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let (d, c, stop) = remote_client(tmp.path()).await;
    let gone = uuid::Uuid::new_v4();
    let plain = c.poll_job(gone).await.unwrap_err();
    assert_eq!(plain.message, format!("no job {gone}"));

    kill_and_wait(&c, &stop).await;

    let e = c.poll_job(gone).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(
        e.message.contains("on mini") && e.message.contains("restarted"),
        "{}",
        e.message
    );
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn a_local_client_does_not_reconnect() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    d.stop().await;
    let e = c.call("device.list", json!({})).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Unexpected);
    assert!(!e.message.contains("was lost"), "{}", e.message);
    assert_eq!(*c.subscribe_reconnects().borrow(), 0);
}

#[tokio::test]
async fn connect_host_reaches_the_daemon_through_ssh() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let Endpoint::Unix(socket) = d.paths.endpoint() else {
        panic!("a Unix socket");
    };
    let ssh = install_fake_ssh(
        &tmp.path().join("bin"),
        FakeSsh::Bridge {
            socket: &socket,
            first_line: Some(DIAL),
            stop_file: None,
        },
    )
    .unwrap();
    let paths = client_paths(tmp.path());

    let c = Client::connect_host_with(&paths, "mini", "test", &opts(ssh))
        .await
        .unwrap();
    assert!(c.daemon().host.is_some(), "hello names the server's host");
    assert_eq!(c.call("device.list", json!({})).await.unwrap(), json!([]));

    let control = jidr_client::ssh::control_dir(&paths);
    assert!(control.is_dir(), "the control socket folder is created");
    assert!(control.starts_with(tmp.path()), "and goes with the test");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&control).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn an_unknown_host_is_not_found() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let paths = client_paths(tmp.path());
    let e = Client::connect_host(&paths, "nope", "test")
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn ssh_failures_become_typed_errors() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let paths = client_paths(tmp.path());
    let cases: [(&str, i32, Option<&str>); 13] = [
        ("Host key verification failed.\n", 255, Some("host_key")),
        (
            "@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\nHost key verification failed.\n",
            255,
            Some("host_key"),
        ),
        (
            "me@mini.local: Permission denied (publickey,password).\n",
            255,
            Some("auth"),
        ),
        ("Too many authentication failures\n", 255, Some("auth")),
        ("bash: jidr: command not found\n", 127, Some("no_jidr")),
        ("sh: 1: jidr: not found\n", 127, Some("no_jidr")),
        ("zsh:1: command not found: jidr\n", 127, Some("no_jidr")),
        (
            "ssh: Could not resolve hostname mini.local: nodename nor servname provided\n",
            255,
            Some("unreachable"),
        ),
        (
            "ssh: connect to host mini.local port 2222: Connection refused\n",
            255,
            Some("unreachable"),
        ),
        (
            "ssh: connect to host mini.local port 2222: Connection timed out\n",
            255,
            Some("unreachable"),
        ),
        (
            "ssh: connect to host mini.local port 2222: Operation timed out\n",
            255,
            Some("unreachable"),
        ),
        (
            "ssh: connect to host mini.local port 2222: No route to host\n",
            255,
            Some("unreachable"),
        ),
        ("something nobody planned for\n", 255, None),
    ];
    for (stderr, exit, kind) in cases {
        let ssh = install_fake(
            &tmp.path().join("bin"),
            "ssh",
            &json!([{ "stderr": stderr, "exit": exit }]),
        )
        .unwrap();
        let e = Client::connect_host_with(&paths, "mini", "test", &opts(ssh))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unexpected, "{stderr}");
        let got = e
            .data
            .as_ref()
            .and_then(|d| d.get("ssh"))
            .and_then(|k| k.as_str());
        assert_eq!(got, kind, "{stderr}: {}", e.message);
        if kind.is_some() {
            assert!(e.message.contains("mini"), "{}", e.message);
        } else {
            assert!(e.message.contains("nobody planned"), "{}", e.message);
        }
    }
    let ssh = install_fake(
        &tmp.path().join("bin"),
        "ssh",
        &json!([{ "stderr": "Host key verification failed.\n", "exit": 255 }]),
    )
    .unwrap();
    let e = Client::connect_host_with(&paths, "mini", "test", &opts(ssh))
        .await
        .unwrap_err();
    assert!(
        e.message.contains("ssh -p 2222 me@mini.local"),
        "{}",
        e.message
    );
}

/// A `jidr` from before `daemon dial` fails in its argument parser: `ssh`
/// exits 2. That is "server too old", not an unknown ssh failure.
#[tokio::test]
async fn an_old_jidr_on_the_server_is_a_stale_server_error() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let paths = client_paths(tmp.path());
    let ssh = install_fake(
        &tmp.path().join("bin"),
        "ssh",
        &json!([{
            "stderr": "error: unrecognized subcommand 'dial'\n\nUsage: jidr daemon [OPTIONS]\n",
            "exit": 2,
        }]),
    )
    .unwrap();
    let e = Client::connect_host_with(&paths, "mini", "test", &opts(ssh))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::DaemonStale, "{e:?}");
    let data = e.data.unwrap();
    assert_eq!(data["remote"], true);
    assert_eq!(data["server_too_old"], true);
}

#[tokio::test]
async fn a_missing_ssh_program_is_unexpected() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let paths = client_paths(tmp.path());
    let e = Client::connect_host_with(&paths, "mini", "test", &opts(tmp.path().join("no-ssh")))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Unexpected);
    assert!(e.message.contains("cannot run ssh"), "{}", e.message);
}
