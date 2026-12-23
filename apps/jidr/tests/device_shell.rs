//! `jidr device shell` on this machine, and the `remote adb` refusals that need
//! no `ssh`: the checks the Unix-only `remote_shell.rs` / `remote_adb.rs` rigs
//! can't give the Windows job. A started `Pixel` whose fake adb (the daemon's
//! Android Studio SDK) answers `shell` and logs its arguments.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::PathBuf;

use common::Env;
use jidr_testkit::set_rules;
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
