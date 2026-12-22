//! `jidr daemon dial` (D53): the byte bridge to the local daemon, with piped stdio.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::Env;
use serde_json::{Value, json};

/// `jidr [--json] daemon dial` with piped stdio, `home` as `JIDR_HOME` and an empty `HOME`.
fn command(home: &Path, json_flag: bool) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_jidr"));
    if json_flag {
        c.arg("--json");
    }
    c.args(["daemon", "dial"])
        .env("JIDR_HOME", home)
        .env("HOME", home.with_file_name("home"))
        // Never spawn a real daemon from tests.
        .env("JIDR_DAEMON_BIN", "/nonexistent/jidr")
        .env("SSH_CLIENT", "10.0.0.2 5000 22")
        .env("SSH_CONNECTION", "10.0.0.2 5000 10.0.0.1 22")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

/// The exit code once the child has exited, at most 10 s.
fn exit_code(child: &mut Child) -> i32 {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().unwrap_or(-1);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    panic!("jidr daemon dial did not exit");
}

#[test]
fn a_hello_from_another_release_is_answered_so_the_connection_is_remote() {
    let env = Env::new();
    let mut child = command(&env.home, false).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let hello = json!({
        "jsonrpc": "2.0", "id": 1, "method": "hello",
        "params": { "version": "0.0.1-other", "client": "dial-test", "protocol": "0.1" },
    });
    writeln!(stdin, "{hello}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["result"]["protocol"], "0.1", "{reply}");

    drop(stdin);
    assert_eq!(exit_code(&mut child), 0);
}

/// Regression: the daemon `dial` starts inherited `JIDR_HOST` from the `ssh`
/// session, `jidr daemon` took it for `--host` and refused to run, so a
/// server that sets it could never start its daemon.
#[test]
fn a_jidr_host_in_the_environment_does_not_stop_the_daemon_dial_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("j");
    // One of the tests that start the real daemon (in an ssh session `dial`
    // starts its own `jidr`), in its own home; it is stopped below.
    let mut child = command(&home, false)
        .env("JIDR_HOST", "mini")
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let hello = json!({
        "jsonrpc": "2.0", "id": 1, "method": "hello",
        "params": { "version": "0.0.1-other", "client": "dial-test", "protocol": "0.1" },
    });
    writeln!(stdin, "{hello}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let reply: Result<Value, _> = serde_json::from_str(&line);

    let stopped = Command::new(env!("CARGO_BIN_EXE_jidr"))
        .args(["daemon", "stop"])
        .env("JIDR_HOME", &home)
        .env_remove("JIDR_HOST")
        .output()
        .unwrap();
    drop(stdin);
    let code = exit_code(&mut child);
    let out = child.wait_with_output().unwrap();
    let reply = reply.unwrap_or_else(|e| {
        panic!(
            "no hello reply ({e}); stderr {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert_eq!(reply["result"]["protocol"], "0.1", "{reply}");
    assert!(stopped.status.success(), "{stopped:?}");
    assert_eq!(code, 0);
}

#[test]
fn closing_stdin_ends_the_process_with_exit_0() {
    let env = Env::new();
    let mut child = command(&env.home, false).spawn().unwrap();
    drop(child.stdin.take());
    assert_eq!(exit_code(&mut child), 0);
}

/// `command` outside an `ssh` session, where `dial` honours program
/// overrides such as `JIDR_DAEMON_BIN` and `JIDR_LAUNCHCTL` (RF29).
fn local_command(home: &Path, json_flag: bool) -> Command {
    let mut c = command(home, json_flag);
    c.env_remove("SSH_CLIENT").env_remove("SSH_CONNECTION");
    c
}

#[test]
fn no_daemon_that_cannot_start_is_a_typed_error_on_stderr_only() {
    let tmp = tempfile::tempdir().unwrap();
    let mut child = local_command(&tmp.path().join("j"), true).spawn().unwrap();
    let code = exit_code(&mut child);
    let out = child.wait_with_output().unwrap();
    assert_ne!(code, 0);
    assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with("error: cannot start the daemon"),
        "{stderr}"
    );
}

/// With the server's LaunchAgent installed, a missing daemon is started through
/// `launchctl kickstart` and `dial` does not spawn one itself.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_server_starts_the_daemon_through_launchctl() {
    use std::os::unix::fs::MetadataExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let agents = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("ly.jidr.daemon.plist"), "<plist/>").unwrap();
    let log = tmp.path().join("launchctl.log");
    let fake = jidr_testkit::install_fake(
        &tmp.path().join("bin"),
        "launchctl",
        &json!([{ "log_args_to": log, "stdout": "" }]),
    )
    .unwrap();

    // Outside an ssh session: in one, `JIDR_LAUNCHCTL` is ignored and the
    // real `launchctl` would run.
    let mut child = local_command(&tmp.path().join("j"), false)
        .env("JIDR_LAUNCHCTL", &fake)
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while !log.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    let out = child.wait_with_output().unwrap();

    let uid = std::fs::metadata(&home).unwrap().uid();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().trim(),
        format!("kickstart gui/{uid}/ly.jidr.daemon")
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("cannot start the daemon"), "{stderr}");
}

/// What launchctl says about an agent that isn't loaded.
#[cfg(target_os = "macos")]
const NOT_LOADED: &str = "Could not find service \"ly.jidr.daemon\" in domain for user gui: 501";

/// A home with the server's LaunchAgent plist, and a fake `launchctl` in
/// `<tmp>/bin` that logs its arguments to `<tmp>/launchctl.log` and fails as
/// launchd does when nobody is logged in.
#[cfg(target_os = "macos")]
fn agent_that_is_not_loaded(tmp: &Path) -> std::path::PathBuf {
    let agents = tmp.join("home/Library/LaunchAgents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("ly.jidr.daemon.plist"), "<plist/>").unwrap();
    jidr_testkit::install_fake(
        &tmp.join("bin"),
        "launchctl",
        &json!([{ "log_args_to": tmp.join("launchctl.log"), "stderr": NOT_LOADED, "exit": 113 }]),
    )
    .unwrap()
}

/// Says `hello` through `dial`, then stops the daemon in `home` before
/// anything is checked. Returns the first line of stdout and the output.
#[cfg(target_os = "macos")]
fn hello_then_stop(mut dial: Command, home: &Path) -> (String, std::process::Output) {
    let mut child = dial.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let hello = json!({
        "jsonrpc": "2.0", "id": 1, "method": "hello",
        "params": { "version": "0.0.1-other", "client": "dial-test", "protocol": "0.1" },
    });
    let _ = writeln!(stdin, "{hello}");
    let mut line = String::new();
    let _ = stdout.read_line(&mut line);
    let stopped = Command::new(env!("CARGO_BIN_EXE_jidr"))
        .args(["daemon", "stop"])
        .env("JIDR_HOME", home)
        .env_remove("JIDR_HOST")
        .output()
        .unwrap();
    drop(stdin);
    exit_code(&mut child);
    let out = child.wait_with_output().unwrap();
    assert!(stopped.status.success(), "{stopped:?}");
    (line, out)
}

/// The daemon answered, stdout began with its reply, and stderr has the
/// warning with launchctl's reason.
#[cfg(target_os = "macos")]
fn assert_fell_back(line: &str, out: &std::process::Output) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let reply: Value = serde_json::from_str(line)
        .unwrap_or_else(|e| panic!("no hello reply ({e}): {line:?}; stderr {stderr}"));
    assert_eq!(reply["result"]["protocol"], "0.1", "{reply}");
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.starts_with("warning: launchctl kickstart"),
        "{stderr}"
    );
    assert!(stderr.contains(NOT_LOADED), "{stderr}");
    assert!(stderr.contains("simulators may not work"), "{stderr}");
}

/// Regression (#186): with the LaunchAgent installed but not loaded (nobody
/// is logged in), `dial` gave up, so the server couldn't be reached at all.
#[cfg(target_os = "macos")]
#[test]
fn a_failed_kickstart_falls_back_to_a_detached_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("j");
    let launchctl = agent_that_is_not_loaded(tmp.path());
    let mut dial = local_command(&home, false);
    dial.env("JIDR_LAUNCHCTL", &launchctl)
        .env("JIDR_DAEMON_BIN", env!("CARGO_BIN_EXE_jidr"));
    let (line, out) = hello_then_stop(dial, &home);
    assert_fell_back(&line, &out);
}

/// The fallback keeps RF29: in an ssh session it starts this `jidr`, not the
/// program `JIDR_DAEMON_BIN` names. `JIDR_LAUNCHCTL` is ignored there, so the
/// fake `launchctl` comes first on `PATH`; the real one never runs.
#[cfg(target_os = "macos")]
#[test]
fn in_an_ssh_session_the_fallback_ignores_program_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("j");
    let bin = agent_that_is_not_loaded(tmp.path())
        .parent()
        .unwrap()
        .to_path_buf();
    let ran = tmp.path().join("chosen.log");
    let chosen = jidr_testkit::install_fake(
        &tmp.path().join("chosen"),
        "chosen",
        &json!([{ "log_args_to": ran, "stdout": "" }]),
    )
    .unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path)));
    let mut dial = command(&home, false);
    dial.env("PATH", path.unwrap())
        .env("JIDR_LAUNCHCTL", &chosen)
        .env("JIDR_DAEMON_BIN", &chosen);
    let (line, out) = hello_then_stop(dial, &home);
    assert_fell_back(&line, &out);
    assert!(!ran.exists(), "dial ran a program the environment named");
    let calls = std::fs::read_to_string(tmp.path().join("launchctl.log")).unwrap();
    assert!(calls.starts_with("kickstart gui/"), "{calls}");
}

/// When the detached daemon can't start either, the error names both causes.
#[cfg(target_os = "macos")]
#[test]
fn a_failed_kickstart_and_a_failed_fallback_are_both_named() {
    let tmp = tempfile::tempdir().unwrap();
    let launchctl = agent_that_is_not_loaded(tmp.path());
    // `JIDR_DAEMON_BIN` names a program that doesn't exist.
    let mut child = local_command(&tmp.path().join("j"), false)
        .env("JIDR_LAUNCHCTL", &launchctl)
        .spawn()
        .unwrap();
    let code = exit_code(&mut child);
    let out = child.wait_with_output().unwrap();
    assert_ne!(code, 0);
    assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let error = stderr
        .lines()
        .find(|l| l.starts_with("error: "))
        .unwrap_or_else(|| panic!("no error line: {stderr}"));
    assert!(error.contains("cannot start the daemon"), "{error}");
    assert!(error.contains(NOT_LOADED), "{error}");
}

/// RF29: with `AcceptEnv JIDR_*` a client's environment reaches `dial`. In an
/// ssh session `dial` ignores `JIDR_DAEMON_BIN` (it starts the daemon from
/// its own `jidr`), and the daemon it starts gets no `JIDR_*` but
/// `JIDR_HOME`.
#[test]
fn in_an_ssh_session_dial_ignores_program_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("j");
    let ran = tmp.path().join("chosen.log");
    let chosen = jidr_testkit::install_fake(
        &tmp.path().join("bin"),
        "chosen",
        &json!([{ "log_args_to": ran, "stdout": "" }]),
    )
    .unwrap();
    // `command` sets `SSH_CLIENT` and `SSH_CONNECTION`. The one daemon this
    // test starts is in its own home and is stopped below.
    let mut child = command(&home, false)
        .env("JIDR_DAEMON_BIN", &chosen)
        .env("JIDR_SIMCTL", &chosen)
        .env("JIDR_HELPER_DIR", tmp.path().join("bin"))
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let hello = json!({
        "jsonrpc": "2.0", "id": 1, "method": "hello",
        "params": { "version": "0.0.1-other", "client": "dial-test", "protocol": "0.1" },
    });
    writeln!(stdin, "{hello}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let reply: Result<Value, _> = serde_json::from_str(&line);
    #[cfg(target_os = "linux")]
    let daemon_env = reply
        .as_ref()
        .ok()
        .and_then(|r| r["result"]["pid"].as_u64())
        .and_then(|pid| std::fs::read(format!("/proc/{pid}/environ")).ok());

    let stopped = Command::new(env!("CARGO_BIN_EXE_jidr"))
        .args(["daemon", "stop"])
        .env("JIDR_HOME", &home)
        .env_remove("JIDR_HOST")
        .output()
        .unwrap();
    drop(stdin);
    let code = exit_code(&mut child);
    let out = child.wait_with_output().unwrap();
    let reply = reply.unwrap_or_else(|e| {
        panic!(
            "no hello reply ({e}); stderr {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert_eq!(reply["result"]["protocol"], "0.1", "{reply}");
    assert!(!ran.exists(), "dial ran the program JIDR_DAEMON_BIN named");
    assert!(stopped.status.success(), "{stopped:?}");
    assert_eq!(code, 0);
    #[cfg(target_os = "linux")]
    {
        let env = daemon_env.expect("the daemon's environment");
        let names: Vec<String> = env
            .split(|b| *b == 0)
            .filter_map(|kv| std::str::from_utf8(kv).ok())
            .filter_map(|kv| kv.split_once('=').map(|(k, _)| k.to_owned()))
            .filter(|k| k.starts_with("JIDR_"))
            .collect();
        assert_eq!(names, ["JIDR_HOME"], "the daemon's JIDR_* variables");
    }
}
