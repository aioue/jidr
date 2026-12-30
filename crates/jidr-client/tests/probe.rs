//! `probe_host` through the fake `ssh` (D53, #140).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]
// `JIDR_SSH` points the client at the fake `ssh`. The test is a plain
// `#[test]` so it can set it before it builds the runtime and starts the
// daemon (no other thread runs yet), and nextest runs each test in its own
// process.
#![allow(unsafe_code)]

use jidr_client::hosts::Hosts;
use jidr_client::probe::probe_host;
use jidr_core::{Endpoint, ErrorCode, JidrPaths};
use jidr_daemon::testing::TestDaemon;
use jidr_testkit::{FakeSsh, install_fake_ssh};

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

#[test]
fn probe_host_reports_the_host_behind_the_fake_ssh() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    // `TestDaemon::start(root)` serves `root/j`.
    let Endpoint::Unix(socket) = JidrPaths::under(tmp.path().join("j")).endpoint() else {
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
    // SAFETY: no other thread runs yet (the runtime and the daemon start
    // below); see the file's note.
    unsafe { std::env::set_var("JIDR_SSH", &ssh) };

    let rt = tokio::runtime::Runtime::new().unwrap();
    let d = rt.block_on(TestDaemon::start(tmp.path())).unwrap();
    assert_eq!(d.paths.endpoint(), Endpoint::Unix(socket));
    let paths = JidrPaths::under(tmp.path().join("client"));
    let mut hosts = Hosts::default();
    hosts.add("mini", "ssh://me@mini.local").unwrap();
    hosts.save(&paths).unwrap();

    let p = rt.block_on(probe_host(&paths, "mini", "test")).unwrap();
    assert_eq!(p.host, "mini");
    assert_eq!(p.transport, "ssh");
    assert_eq!(p.devices, 0);
    assert_eq!(p.running, 0);
    assert!(p.server.is_some());
    assert!(p.budget.is_some());
    assert_eq!(p.version, env!("CARGO_PKG_VERSION"));

    let err = rt.block_on(probe_host(&paths, "nope", "test")).unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    rt.block_on(d.stop());
}
