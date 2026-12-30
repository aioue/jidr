//! `jidr phone shell mini/<serial>` without a command (D53, #136): an
//! interactive shell opens a `physical.shell` pipe on the server instead of
//! being refused; `jidr device shell` on an emulator, on the server itself and
//! through a `shell` pipe (with a command: no PTY). The local `device shell`
//! is in `device_shell.rs`, which also runs on Windows. Two `TestDaemon` homes joined by a fake `ssh` that runs the
//! real `jidr daemon dial`; the server's adb is a fake tool. Stdin is never a
//! terminal here, so there is no PTY and no raw mode (GAPS ST-9).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

mod common;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use common::Env;
use jidr_testkit::{install_fake, set_rules};
use serde_json::{Value, json};

const JIDR: &str = env!("CARGO_BIN_EXE_jidr");
const PHONE: &str = "R5CT1234ABC";
const PHONE_LINE: &str = "List of devices attached\nR5CT1234ABC device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n\n";

struct Rig {
    client: Env,
    server: Env,
    ssh: PathBuf,
    log: PathBuf,
    _tmp: tempfile::TempDir,
}

/// A server with a ready phone and a running emulator `Pixel`, whose
/// `adb shell` prints a line and logs its arguments, and a laptop that knows
/// it as `mini`.
fn rig(exit: i32) -> Rig {
    let server = Env::new();
    let mut client = Env::new();
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let home = server.home.to_str().unwrap().to_owned();
    let ssh_home = server
        .home
        .with_file_name("home")
        .to_str()
        .unwrap()
        .to_owned();
    let ssh = install_fake(
        &tmp.path().join("bin"),
        "ssh",
        &json!([{
            "exec": JIDR,
            "exec_args": ["daemon", "dial"],
            "exec_env": {
                "JIDR_HOME": home,
                "HOME": ssh_home,
                "JIDR_DAEMON_BIN": "/nonexistent/jidr",
                "SSH_CLIENT": "10.0.0.2 5000 22",
                "SSH_CONNECTION": "10.0.0.2 5000 10.0.0.1 22",
            },
        }]),
    )
    .unwrap();
    client.set_env("JIDR_SSH", &ssh);
    client.ok(&["remote", "add", "mini", "ssh://me@mini.example"]);
    let log = tmp.path().join("adb.log");
    set_rules(
        &server.studio().join(format!(
            "platform-tools/adb{}",
            std::env::consts::EXE_SUFFIX
        )),
        &json!([
            { "args": ["devices"], "stdout": PHONE_LINE },
            // The daemon probes every ready phone: not part of the log.
            { "args": ["shell", "getprop"], "skip_serial": true },
            { "args": ["shell", "dumpsys*"], "skip_serial": true },
            {
                "args": ["shell"], "skip_serial": true, "log_args_to": log,
                "stdout": "phone says hi\n", "exit": exit
            },
        ]),
    )
    .unwrap();
    server.ok(&["device", "create", "Pixel", "--image", "35"]);
    server.ok(&["device", "start", "Pixel"]);
    Rig {
        client,
        server,
        ssh,
        log,
        _tmp: tmp,
    }
}

impl Rig {
    /// `jidr <args>` as the laptop runs it, stdin a pipe that holds `stdin`.
    fn run(&self, args: &[&str], stdin: &str) -> std::process::Output {
        let mut child = Command::new(JIDR)
            .args(args)
            .env("JIDR_HOME", &self.client.home)
            .env("JIDR_SSH", &self.ssh)
            .env("JIDR_DAEMON_BIN", "/nonexistent/jidr")
            .env_remove("JIDR_HOST")
            .env_remove("JIDR_RESTART_STALE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

#[test]
fn an_interactive_phone_shell_on_a_host_opens_a_shell_pipe() {
    let rig = rig(0);
    let target = format!("mini/{PHONE}");
    let o = rig.run(&["phone", "shell", &target], "echo hi\n");
    assert_eq!(
        o.status.code(),
        Some(0),
        "stderr {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "phone says hi\n");
    // No command, no PTY flag: adb was started as `-s <serial> shell`.
    let logged = std::fs::read_to_string(&rig.log).unwrap();
    assert_eq!(logged.trim_end(), format!("-s {PHONE} shell"));
    let _ = &rig.server;
}

#[test]
fn the_shells_exit_code_is_the_commands_exit_code() {
    let rig = rig(7);
    let target = format!("mini/{PHONE}");
    let o = rig.run(&["phone", "shell", &target], "");
    assert_eq!(o.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "phone says hi\n");
}

#[test]
fn an_unknown_phone_is_not_found_and_leaves_no_shell() {
    let rig = rig(0);
    let o = rig.run(&["--json", "phone", "shell", "mini/NOPE"], "");
    assert_eq!(o.status.code(), Some(3));
    let v: Value = serde_json::from_str(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .last()
            .unwrap_or("null"),
    )
    .unwrap();
    assert_eq!(v["error"]["code"], "not_found", "{v}");
}

#[test]
fn a_device_shell_command_on_a_host_prints_the_adbs_output_and_a_failure_is_exit_one() {
    let rig = rig(5);
    let serial = rig.server.ok(&["device", "connect-info", "Pixel"])["adb_serial"]
        .as_str()
        .unwrap()
        .to_owned();
    let o = rig.run(&["device", "shell", "mini/Pixel", "echo", "hi"], "");
    // Like `phone shell`: a failing command is `unexpected` (exit 1), not its own code.
    assert_eq!(
        o.status.code(),
        Some(1),
        "stderr {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "phone says hi\n");
    // A command runs with no PTY: `adb -s <serial> shell echo hi`.
    let logged = std::fs::read_to_string(&rig.log).unwrap();
    assert_eq!(logged.trim_end(), format!("-s {serial} shell echo hi"));
}

#[test]
fn device_shell_and_phone_shell_print_the_same_json_and_the_same_failure() {
    let rig = rig(5);
    let phone = format!("mini/{PHONE}");
    let lines = |args: &[&str]| -> (Option<i32>, Vec<Value>) {
        let o = rig.run(args, "");
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        let v = out
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        (o.status.code(), v)
    };
    let (code, device) = lines(&["--json", "device", "shell", "mini/Pixel", "echo", "hi"]);
    let (phone_code, phone) = lines(&["--json", "phone", "shell", &phone, "echo", "hi"]);
    assert_eq!((code, phone_code), (Some(1), Some(1)));
    let want = json!({ "stdout": "phone says hi\n", "stderr": "", "exit_code": 5 });
    assert_eq!(device[0]["result"], want, "{device:?}");
    assert_eq!(phone[0]["result"], want, "{phone:?}");
    // One document each: the error and the result together.
    assert_eq!((device.len(), phone.len()), (1, 1), "{device:?} {phone:?}");
    assert_eq!(device[0]["ok"], false, "{device:?}");
    assert_eq!(device[0]["error"]["code"], "unexpected", "{device:?}");
    assert_eq!(device[0]["error"]["data"], json!({ "exit_code": 5 }));
    assert_eq!(device[0]["error"]["data"], phone[0]["error"]["data"]);
}

#[test]
fn in_jidr_shell_a_remote_command_returns_to_the_repl_and_an_interactive_one_is_refused() {
    let rig = rig(0);
    let o = rig.run(
        &["--json", "shell"],
        "device shell mini/Pixel echo hi\ndevice list\n",
    );
    let stdout = String::from_utf8_lossy(&o.stdout).into_owned();
    let lines: Vec<Value> = stdout
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert_eq!(o.status.code(), Some(0), "{stdout}");
    assert_eq!(lines.len(), 2, "the second line ran: {stdout}");
    assert_eq!(lines[0]["result"]["stdout"], "phone says hi\n", "{stdout}");

    let phone = format!("phone shell mini/{PHONE}\n");
    for script in ["device shell mini/Pixel\n", phone.as_str()] {
        let o = rig.run(&["--json", "shell"], &format!("{script}device list\n"));
        let stdout = String::from_utf8_lossy(&o.stdout).into_owned();
        assert_eq!(o.status.code(), Some(2), "{script}: {stdout}");
        let last: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
        assert_eq!(last["error"]["code"], "usage", "{stdout}");
        assert!(
            last["error"]["message"]
                .as_str()
                .unwrap()
                .contains("inside `jidr shell`"),
            "{stdout}"
        );
    }
}

#[test]
fn an_interactive_device_shell_on_a_host_opens_a_shell_pipe() {
    let rig = rig(0);
    let serial = rig.server.ok(&["device", "connect-info", "Pixel"])["adb_serial"]
        .as_str()
        .unwrap()
        .to_owned();
    let o = rig.run(&["device", "shell", "mini/Pixel"], "echo hi\n");
    assert_eq!(
        o.status.code(),
        Some(0),
        "stderr {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "phone says hi\n");
    let logged = std::fs::read_to_string(&rig.log).unwrap();
    assert_eq!(logged.trim_end(), format!("-s {serial} shell"));
}

#[test]
fn a_device_shell_on_a_stopped_device_is_not_found() {
    let rig = rig(0);
    rig.server.ok(&["device", "stop", "Pixel"]);
    let o = rig.run(&["--json", "device", "shell", "mini/Pixel", "id"], "");
    assert_eq!(o.status.code(), Some(3));
}

#[test]
fn a_hosts_shell_ends_quietly_when_stdout_is_closed() {
    let rig = rig(0);
    let phone = format!("mini/{PHONE}");
    // A command's output, then an interactive shell's (its stdin a pipe).
    for args in [
        &["device", "shell", "mini/Pixel", "echo", "hi"][..],
        &["phone", "shell", &phone],
    ] {
        let o = rig.client.jidr_closed_stdout(args);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {o:?}");
        assert!(o.stderr.is_empty(), "{args:?}: {o:?}");
    }
}
