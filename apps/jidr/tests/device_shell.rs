//! `jidr device shell` on this machine, and the `remote adb` refusals that need
//! no `ssh`: the checks the Unix-only `remote_shell.rs` / `remote_adb.rs` rigs
//! can't give the Windows job. A started `Pixel` whose fake adb (the daemon's
//! Android Studio SDK) answers `shell` and logs its arguments.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::Env;
use jidr_testkit::{install_fake_fn, set_rules};
use serde_json::json;

/// A running `Pixel` whose `adb shell` prints a line, exits with `exit` and
/// logs its arguments; returns the log and the device's adb serial.
fn rig(exit: i32) -> (Env, PathBuf, String) {
    let env = Env::new();
    env.ok(&["device", "create", "Pixel", "--image", "35"]);
    env.ok(&["device", "start", "Pixel"]);
    let serial = env.ok(&["device", "connect-info", "Pixel"])["adb_serial"]
        .as_str()
        .unwrap()
        .to_owned();
    let log = env.home.with_file_name("adb.log");
    set_rules(
        &env.studio().join(format!(
            "platform-tools/adb{}",
            std::env::consts::EXE_SUFFIX
        )),
        &json!([{
            "args": ["shell"], "skip_serial": true, "log_args_to": log,
            "stdout": "phone says hi\n", "exit": exit
        }]),
    )
    .unwrap();
    (env, log, serial)
}

#[test]
fn a_local_device_shell_command_runs_the_daemons_adb_and_prints_like_phone_shell() {
    let (env, log, serial) = rig(0);
    let o = env.jidr(&["device", "shell", "Pixel", "echo", "hi"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "stderr {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "phone says hi\n");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert_eq!(logged.trim_end(), format!("-s {serial} shell echo hi"));

    // `--json` is `phone shell`'s `{stdout, stderr, exit_code}`.
    let v = env.ok(&["device", "shell", "Pixel", "echo", "hi"]);
    assert_eq!(
        v,
        json!({ "stdout": "phone says hi\n", "stderr": "", "exit_code": 0 })
    );
}

#[test]
fn a_failing_local_device_shell_command_is_exit_one_with_its_code_in_the_details() {
    let (env, _, _) = rig(4);
    let o = env.jidr(&["--json", "device", "shell", "Pixel", "false"]);
    let doc: serde_json::Value = serde_json::from_slice(&o.stdout).expect("one JSON document");
    assert_eq!(
        doc["result"],
        json!({ "stdout": "phone says hi\n", "stderr": "", "exit_code": 4 })
    );
    let e = env.fail(&["device", "shell", "Pixel", "false"], 1);
    assert_eq!(e["code"], "unexpected", "{e}");
    assert_eq!(e["data"], json!({ "exit_code": 4 }), "{e}");
}

/// `device shell` and `phone shell` write the command's bytes, UTF-8 or not,
/// while it still runs.
#[test]
fn a_local_shell_copies_raw_bytes_as_they_arrive() {
    const OUT: &[u8] = b"\x7fELF\xff\xfe\x00\r\n";
    const ERR: &[u8] = b"\x80oops\n";
    let (env, _, _) = rig(0);
    let go = env.home.with_file_name("go");
    let marker = go.clone();
    install_fake_fn(
        &env.studio().join("platform-tools"),
        "adb",
        move |call, reply| {
            if call.arg(0) == "devices" {
                reply.out("List of devices attached\nPHONE1 device usb:1-1 model:Pixel_8\n\n");
                return 0;
            }
            if call.arg(1) != "cat blob" {
                return 0;
            }
            reply.out(OUT);
            reply.err(ERR);
            // The command goes on until the test has read the first bytes.
            let deadline = Instant::now() + Duration::from_secs(20);
            while !marker.exists() {
                if Instant::now() > deadline || !reply.wait(Duration::from_millis(20)) {
                    return 9;
                }
            }
            reply.out(b"\xc3");
            0
        },
    )
    .unwrap();

    for args in [
        &["device", "shell", "Pixel", "cat", "blob"][..],
        &["phone", "shell", "PHONE1", "cat", "blob"],
    ] {
        let _ = std::fs::remove_file(&go);
        let mut child = env.spawn(args);
        let mut stdout = child.stdout.take().unwrap();
        let mut first = vec![0; OUT.len()];
        stdout.read_exact(&mut first).unwrap();
        assert_eq!(first, OUT, "{args:?}");
        std::fs::write(&go, b"").unwrap();
        let mut rest = Vec::new();
        stdout.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"\xc3", "{args:?}");
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(0), "{args:?}: {o:?}");
        assert_eq!(o.stderr, ERR, "{args:?}");
    }
}

/// A reader that goes away ends the command (it may never end by itself);
/// only stderr's reader going away doesn't.
#[test]
fn a_local_shell_ends_with_the_reader_of_its_stdout() {
    let (env, _, _) = rig(0);
    let deadline = Instant::now() + Duration::from_secs(30);
    install_fake_fn(
        &env.studio().join("platform-tools"),
        "adb",
        move |call, reply| match call.arg(1) {
            "endless" => {
                while Instant::now() < deadline && reply.wait(Duration::from_millis(20)) {
                    reply.out("line\n");
                }
                9
            }
            "noisy" => {
                reply.err("one\n");
                reply.wait(Duration::from_millis(300));
                reply.err("two\n");
                reply.wait(Duration::from_millis(300));
                reply.out("done\n");
                3
            }
            _ => 0,
        },
    )
    .unwrap();

    let mut child = env.spawn(&["device", "shell", "Pixel", "endless"]);
    let mut first = [0; 5];
    let mut stdout = child.stdout.take().unwrap();
    stdout.read_exact(&mut first).unwrap();
    drop(stdout);
    let o = child.wait_with_output().unwrap();
    assert!(Instant::now() < deadline, "it ran on without a reader");
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    assert!(o.stderr.is_empty(), "{o:?}");

    let mut child = env.spawn(&["device", "shell", "Pixel", "noisy"]);
    drop(child.stderr.take());
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.stdout, b"done\n");
    assert_eq!(o.status.code(), Some(1), "the command's failure is kept");
}

#[test]
fn remote_adb_refuses_this_computers_device_and_an_unsaved_host() {
    let env = Env::new();
    let e = env.fail(&["remote", "adb", "Pixel"], 2);
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("is on this computer; use adb directly"),
        "{e}"
    );
    env.fail(&["--host", "elsewhere", "remote", "adb", "Pixel"], 3);
}

#[test]
fn call_refuses_stream_open() {
    let env = Env::new();
    let e = env.fail(
        &[
            "call",
            "stream.open",
            r#"{"kind":"pipe","target":"adb","device":"Pixel"}"#,
        ],
        2,
    );
    assert_eq!(e["code"], "usage", "{e}");
    assert!(
        e["message"].as_str().unwrap().contains("stream.open"),
        "{e}"
    );
}
