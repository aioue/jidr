//! The fake `ssh`: the `bridge` rule to a Unix socket and the `exec` rule.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;

use jidr_testkit::{FakeSsh, install_fake, install_fake_ssh};
use serde_json::json;

#[cfg(unix)]
mod bridge {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use super::*;

    /// A daemon stand-in: reads the first line, answers `first:<line>\n`,
    /// then echoes until the client half-closes, then closes.
    fn serve(socket: &Path) {
        let listener = UnixListener::bind(socket).unwrap();
        std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                std::thread::spawn(move || {
                    let mut read = BufReader::new(stream.try_clone().unwrap());
                    let mut write = stream;
                    let mut line = String::new();
                    read.read_line(&mut line).unwrap();
                    write.write_all(format!("first:{line}").as_bytes()).unwrap();
                    let mut rest = Vec::new();
                    read.read_to_end(&mut rest).unwrap();
                    write.write_all(&rest).unwrap();
                });
            }
        });
    }

    #[test]
    fn fake_ssh_bridge_pumps_both_ways() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("d.sock");
        serve(&socket);
        let ssh = install_fake_ssh(
            dir.path(),
            FakeSsh::Bridge {
                socket: &socket,
                first_line: Some(r#"{"method":"dial"}"#),
                stop_file: None,
            },
        )
        .unwrap();
        let mut child = Command::new(&ssh)
            .args(["-T", "host", "jidr daemon dial"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"ping\n").unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "first:{\"method\":\"dial\"}\nping\n"
        );
    }

    #[test]
    fn fake_ssh_bridge_ends_when_the_socket_closes() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("d.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || drop(listener.accept()));
        let ssh = install_fake_ssh(
            dir.path(),
            FakeSsh::Bridge {
                socket: &socket,
                first_line: None,
                stop_file: None,
            },
        )
        .unwrap();
        let mut child = Command::new(&ssh).stdin(Stdio::piped()).spawn().unwrap();
        // stdin stays open (`Child::wait` would close it): the socket closing alone ends the fake.
        let _stdin = child.stdin.take();
        assert_eq!(child.wait().unwrap().code(), Some(0));
    }

    #[test]
    fn fake_ssh_stop_file_kills_one_run() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("d.sock");
        serve(&socket);
        let stop = dir.path().join("stop");
        let ssh = install_fake_ssh(
            dir.path(),
            FakeSsh::Bridge {
                socket: &socket,
                first_line: Some("hi"),
                stop_file: Some(&stop),
            },
        )
        .unwrap();
        let mut first = Command::new(&ssh).stdin(Stdio::piped()).spawn().unwrap();
        // `Child::wait` closes stdin; keep it open so only the stop file ends the run.
        let _first_stdin = first.stdin.take();
        std::thread::sleep(Duration::from_millis(200));
        assert!(first.try_wait().unwrap().is_none(), "still bridging");
        std::fs::write(&stop, "").unwrap();
        let started = Instant::now();
        assert_eq!(first.wait().unwrap().code(), Some(255));
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(!stop.exists(), "the fake removes the stop file");

        // The next run is not killed.
        let mut second = Command::new(&ssh).stdin(Stdio::piped()).spawn().unwrap();
        let _second_stdin = second.stdin.take();
        std::thread::sleep(Duration::from_millis(300));
        assert!(second.try_wait().unwrap().is_none(), "a new run lives");
        // A stop file that is there at the start kills that run at once.
        std::fs::write(&stop, "").unwrap();
        assert_eq!(second.wait().unwrap().code(), Some(255));
    }

    /// The fake dies and its caller sees that, but the daemon's side of the
    /// connection stays open until the daemon closes it.
    #[test]
    fn fake_ssh_half_open_bridge_leaves_the_daemon_side_open() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("d.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let stop = dir.path().join("stop");
        let ssh = install_fake_ssh(
            dir.path(),
            FakeSsh::HalfOpenBridge {
                socket: &socket,
                first_line: Some("hi"),
                stop_file: &stop,
            },
        )
        .unwrap();
        let mut child = Command::new(&ssh)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let _stdin = child.stdin.take();
        let (daemon, _) = listener.accept().unwrap();
        let mut read = BufReader::new(daemon);
        let mut line = String::new();
        read.read_line(&mut line).unwrap();
        assert_eq!(line, "hi\n");

        std::fs::write(&stop, "").unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(255));
        // The caller's end closed: nothing left behind holds its stdout.
        let mut out = Vec::new();
        child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
        assert!(out.is_empty());
        // The daemon's end didn't: a closed socket would read 0 bytes.
        read.get_ref().set_nonblocking(true).unwrap();
        let e = read.read(&mut [0u8; 1]).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock);
    }
}

#[test]
fn fake_ssh_exec_passes_stdio_and_the_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let prog = install_fake(
        dir.path(),
        "prog",
        &json!([
            { "args": ["daemon", "dial"], "stdout": "env={env:FAKE_SSH_X}\n", "stderr": "err\n", "exit": 4 },
            { "stderr": "unexpected arguments\n", "exit": 9 }
        ]),
    )
    .unwrap();
    let ssh = install_fake_ssh(
        dir.path(),
        FakeSsh::Exec {
            program: &prog,
            args: &["daemon", "dial"],
            env: &[("FAKE_SSH_X", "42")],
        },
    )
    .unwrap();
    let out = Command::new(&ssh)
        .args(["-T", "host", "dropped"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "env=42\n");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "err\n");
}

#[test]
fn fake_ssh_can_fail_like_openssh() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = install_fake(
        dir.path(),
        "ssh",
        &json!([{ "stderr": "Permission denied (publickey).\n", "exit": 255 }]),
    )
    .unwrap();
    let out = Command::new(&ssh).output().unwrap();
    assert_eq!(out.status.code(), Some(255));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Permission denied"));
}
