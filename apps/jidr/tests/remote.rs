//! `jidr remote` and `--host` (D53): two `TestDaemon` homes, the "client" and
//! the "server", joined by a fake `ssh` that runs the real `jidr daemon dial`
//! against the server's home.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::PathBuf;

use common::Env;
use jidr_core::JidrPaths;
use jidr_testkit::{install_fake, set_rules};
use serde_json::{Value, json};

const JIDR: &str = env!("CARGO_BIN_EXE_jidr");

struct Hosted {
    /// The machine the user types on; `JIDR_SSH` points at the fake `ssh`.
    client: Env,
    /// The machine `ssh` reaches.
    server: Env,
    ssh: PathBuf,
    _tmp: tempfile::TempDir,
}

/// The fake `ssh` rule that runs the real `jidr daemon dial` on the server's home.
fn exec_rule(home: &str, ssh_home: &str) -> Value {
    json!({
        "exec": JIDR,
        "exec_args": ["daemon", "dial"],
        "exec_env": {
            "JIDR_HOME": home,
            "HOME": ssh_home,
            "JIDR_DAEMON_BIN": "/nonexistent/jidr",
            "SSH_CLIENT": "10.0.0.2 5000 22",
            "SSH_CONNECTION": "10.0.0.2 5000 10.0.0.1 22",
        },
    })
}

fn hosted() -> Hosted {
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
        &json!([exec_rule(&home, &ssh_home)]),
    )
    .unwrap();
    client.set_env("JIDR_SSH", &ssh);
    Hosted {
        client,
        server,
        ssh,
        _tmp: tmp,
    }
}

fn hosted_with_mini() -> Hosted {
    let h = hosted();
    h.client
        .ok(&["remote", "add", "mini", "ssh://me@mini.example"]);
    h
}

fn names(list: &Value) -> Vec<&str> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect()
}

#[test]
fn remote_add_ls_test_and_rm() {
    let h = hosted();
    h.server.ok(&["device", "create", "Pixel", "--image", "35"]);

    let added = h
        .client
        .ok(&["remote", "add", "mini", "ssh://me@mini.example"]);
    assert_eq!(added["host"]["name"], "mini");
    assert_eq!(added["host"]["url"], "ssh://me@mini.example");
    assert_eq!(added["test"]["ssh"], "ok");
    assert_eq!(added["test"]["devices"], 1);
    assert!(added["test"]["version"].is_string(), "{added}");
    assert!(added["test"]["server"]["name"].is_string(), "{added}");

    let list = h.client.ok(&["remote", "ls"]);
    assert_eq!(names(&list), ["mini"]);
    assert!(list[0]["added_at"].is_string());
    let text = String::from_utf8(h.client.jidr(&["remote", "ls"]).stdout).unwrap();
    assert!(
        text.starts_with("NAME") && text.contains("ssh://me@mini.example"),
        "{text}"
    );

    let tested = h.client.ok(&["remote", "test", "mini"]);
    assert_eq!(tested["host"], "mini");
    assert_eq!(tested["devices"], 1);
    assert_eq!(tested["running"], 0);
    let text = String::from_utf8(h.client.jidr(&["remote", "test", "mini"]).stdout).unwrap();
    assert!(
        text.contains("ssh ok") && text.contains("1 devices"),
        "{text}"
    );

    // A second host of the same name, and a bad URL, are usage errors.
    h.client
        .fail(&["remote", "add", "mini", "ssh://me@other"], 2);
    h.client.fail(&["remote", "add", "x", "http://x"], 2);

    h.client.ok(&["remote", "rm", "mini"]);
    assert_eq!(h.client.ok(&["remote", "ls"]), json!([]));
    h.client.fail(&["remote", "rm", "mini"], 3);
    h.client.fail(&["remote", "test", "mini"], 3);
}

#[test]
fn a_host_that_fails_the_test_is_not_saved() {
    let h = hosted();
    set_rules(
        &h.ssh,
        &json!([{ "stderr": "ssh: Could not resolve hostname nowhere.example\n", "exit": 255 }]),
    )
    .unwrap();
    let e = h
        .client
        .fail(&["remote", "add", "gone", "ssh://nowhere.example"], 1);
    assert_eq!(e["data"]["ssh"], "unreachable", "{e}");
    assert!(
        e["message"].as_str().unwrap().contains("was not saved"),
        "{e}"
    );
    assert_eq!(h.client.ok(&["remote", "ls"]), json!([]));
}

#[test]
fn host_flag_and_jidr_host_run_the_command_on_the_server() {
    let mut h = hosted_with_mini();
    h.server.ok(&["device", "create", "Pixel", "--image", "35"]);

    let list = h.client.ok(&["--host", "mini", "device", "list"]);
    assert_eq!(names(&list), ["Pixel"]);
    // The client's own daemon has no devices.
    assert_eq!(h.client.ok(&["device", "list"]), json!([]));

    h.client.set_env("JIDR_HOST", "mini");
    let list = h.client.ok(&["device", "list"]);
    assert_eq!(names(&list), ["Pixel"]);
}

#[test]
fn host_slash_device_reaches_the_server_and_a_plain_name_stays_local() {
    let h = hosted_with_mini();
    h.server.ok(&["device", "create", "Pixel", "--image", "35"]);

    let d = h.client.ok(&["device", "details", "mini/Pixel"]);
    assert_eq!(d["device"]["name"], "Pixel");
    // `Pixel` is looked up on this machine, which has none.
    h.client.fail(&["device", "details", "Pixel"], 3);
    // With the flag, the plain name goes to the host.
    let d = h
        .client
        .ok(&["--host", "mini", "device", "details", "Pixel"]);
    assert_eq!(d["device"]["name"], "Pixel");

    // `jidr call` reads params.device.
    let d = h
        .client
        .ok(&["call", "device.details", r#"{"device":"mini/Pixel"}"#]);
    assert_eq!(d["device"]["name"], "Pixel");
}

#[test]
fn host_colon_device_and_conflicting_hosts_are_usage_errors() {
    let h = hosted_with_mini();
    h.client.ok(&["remote", "add", "lab", "ssh://lab.example"]);
    for args in [
        &["device", "details", "mini:Pixel"][..],
        &["device", "details", "mini/"],
        &["--host", "lab", "device", "details", "mini/Pixel"],
        &["device", "stop", "mini/A", "lab/B"],
        &["device", "stop", "mini/A", "B"],
    ] {
        h.client.fail(args, 2);
    }
    // A host that isn't saved is not found.
    h.client.fail(&["--host", "nope", "device", "list"], 3);
}

#[test]
fn commands_that_act_on_this_machine_refuse_a_host() {
    let h = hosted_with_mini();
    for args in [
        &["--host", "mini", "doctor"][..],
        &["--host", "mini", "uninstall", "--yes"],
        &["--host", "mini", "daemon", "stop"],
        &["--host", "mini", "daemon", "run"],
    ] {
        let e = h.client.fail(args, 2);
        assert!(
            e["message"].as_str().unwrap().contains("--host mini"),
            "{args:?} {e}"
        );
    }
    // The local daemon is still up: nothing acted on this machine.
    h.client.ok(&["daemon", "status"]);
}

/// Unix only: the fake server is a Unix socket the fake `ssh` bridges to.
#[cfg(unix)]
#[test]
fn a_remote_protocol_mismatch_says_which_side_to_upgrade_and_never_restarts() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    use jidr_client::hosts::Hosts;
    use jidr_core::rpc::RpcError;
    use jidr_core::{ErrorCode, JidrError};
    use jidr_testkit::{FakeSsh, install_fake_ssh};

    const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

    let mut h = hosted();
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let socket = tmp.path().join("stale.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        // One connection per attempt: the dial line, then `hello`.
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut r = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                if line.contains("\"hello\"") {
                    let e = JidrError::new(
                        ErrorCode::DaemonStale,
                        "the server speaks protocol 9.9 but this client speaks 0.1; update the older side",
                    )
                    .with_data(json!({ "remote": true }));
                    let reply = json!({
                        "jsonrpc": "2.0", "id": 1, "error": RpcError::from_jidr(&e),
                    });
                    writeln!(stream, "{reply}").unwrap();
                    break;
                }
                line.clear();
            }
        }
    });
    let ssh = install_fake_ssh(
        &tmp.path().join("bin"),
        FakeSsh::Bridge {
            socket: &socket,
            first_line: Some(DIAL),
            stop_file: None,
        },
    )
    .unwrap();
    h.client.set_env("JIDR_SSH", &ssh);
    let mut hosts = Hosts::default();
    hosts.add("old", "ssh://old.example").unwrap();
    hosts.save(&JidrPaths::under(&h.client.home)).unwrap();

    for args in [
        &["--host", "old", "device", "list"][..],
        &["--restart-stale", "--host", "old", "device", "list"],
    ] {
        let out = h.client.jidr(&[&["--json"], args].concat());
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(8), "{v}");
        assert_eq!(v["error"]["code"], "daemon_stale");
        let message = v["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("upgrade jidr on the older side"),
            "{message}"
        );
        assert!(!message.contains("Restart the daemon"), "{message}");
    }
    // Text mode has no restart hint either.
    let out = h.client.jidr(&["--host", "old", "device", "list"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("older side") && !stderr.contains("--restart-stale to replace"),
        "{stderr}"
    );
    // This machine's daemon was not touched.
    h.client.ok(&["daemon", "status"]);
    drop(server);
}

/// A server whose `jidr` has no `daemon dial` (its argument parser exits 2) is
/// "too old": exit 8 and the upgrade advice, not an unknown ssh failure.
#[test]
fn an_old_jidr_on_the_server_says_to_upgrade_and_exits_8() {
    let h = hosted_with_mini();
    set_rules(
        &h.ssh,
        &json!([{
            "stderr": "error: unrecognized subcommand 'dial'\n\nUsage: jidr daemon [OPTIONS]\n",
            "exit": 2,
        }]),
    )
    .unwrap();
    let e = h.client.fail(&["--host", "mini", "device", "list"], 8);
    assert_eq!(e["code"], "daemon_stale", "{e}");
    assert_eq!(e["data"]["server_too_old"], true, "{e}");
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("upgrade jidr on the older side"),
        "{e}"
    );
}

/// Also the regression test for a shell that used a host and never exited on
/// Windows: `jidr_stdin` gives it 60 s.
#[test]
fn the_shell_sends_a_line_to_the_host_it_names() {
    let h = hosted_with_mini();
    h.server.ok(&["device", "create", "Pixel", "--image", "35"]);
    let out = h.client.jidr_stdin(
        &["--json", "shell"],
        "device details mini/Pixel\ndevice list\n",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert_eq!(lines[0]["result"]["device"]["name"], "Pixel", "{stdout}");
    // The second line has no host: this machine's daemon, which has no devices.
    assert_eq!(lines[1]["result"], json!([]), "{stdout}");
}

/// Makes `host` fail like an unreachable machine while every other host
/// still reaches the server: the fake's rules match the destination among the
/// `ssh` arguments.
fn take_down(h: &Hosted, host: &str) {
    let home = h.server.home.to_str().unwrap();
    let ssh_home = h.server.home.with_file_name("home");
    set_rules(
        &h.ssh,
        &json!([
            {
                "arg_equals": host,
                "stderr": format!("ssh: connect to host {host} port 22: Connection refused\n"),
                "exit": 255,
            },
            exec_rule(home, ssh_home.to_str().unwrap()),
        ]),
    )
    .unwrap();
}

#[test]
fn all_hosts_lists_every_host_and_marks_a_down_one() {
    let h = hosted_with_mini();
    h.client
        .ok(&["remote", "add", "down", "ssh://down.example"]);
    take_down(&h, "down.example");
    h.server.ok(&["device", "create", "Pixel", "--image", "35"]);
    h.client.ok(&["device", "create", "Local", "--image", "35"]);

    let v = h.client.ok(&["device", "list", "--all-hosts"]);
    let devices = v["devices"].as_array().unwrap();
    let host_of = |name: &str| {
        devices
            .iter()
            .find(|d| d["name"] == name)
            .map(|d| d["host"].clone())
    };
    assert_eq!(host_of("Local"), Some(Value::Null), "{v}");
    assert_eq!(host_of("Pixel"), Some(json!("mini")), "{v}");
    let unreachable = v["unreachable"].as_array().unwrap();
    assert_eq!(unreachable.len(), 1, "{v}");
    assert_eq!(unreachable[0]["host"], "down");
    assert!(unreachable[0]["error"]["message"].is_string(), "{v}");

    // Text, through the `ls` alias: a HOST column and the host that didn't answer; exit 0.
    let out = h.client.jidr(&["device", "ls", "--all-hosts"]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("HOST"), "{text}");
    assert!(
        text.lines()
            .any(|l| l.starts_with("mini") && l.contains("Pixel")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l.starts_with("local") && l.contains("Local")),
        "{text}"
    );
    assert!(text.contains("down: unreachable"), "{text}");
}

#[test]
fn all_hosts_with_a_host_is_a_usage_error() {
    let mut h = hosted_with_mini();
    h.client
        .fail(&["--host", "mini", "device", "list", "--all-hosts"], 2);
    h.client.set_env("JIDR_HOST", "mini");
    h.client.fail(&["device", "list", "--all-hosts"], 2);
}

#[test]
fn the_shell_uses_a_device_of_a_host() {
    let h = hosted_with_mini();
    h.server.ok(&["device", "create", "Pixel", "--image", "35"]);
    let out = h.client.jidr_stdin(
        &["--json", "shell"],
        "use mini/Pixel\ndevice details\nuse mini/Nope\n",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<Value> = stdout
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert_eq!(lines[0]["result"]["device"], "mini/Pixel", "{stdout}");
    assert_eq!(lines[1]["result"]["device"]["name"], "Pixel", "{stdout}");
    // A device the host doesn't have is refused (not_found, exit 3).
    assert_eq!(lines[2]["error"]["code"], "not_found", "{stdout}");
    assert_eq!(out.status.code(), Some(3), "{stdout}");
}

/// Replaces `env`'s fake `adb` rules with one that logs its arguments and
/// answers `Success`; returns the log.
fn logging_adb(env: &Env, dir: &std::path::Path) -> PathBuf {
    let log = dir.join("adb.log");
    let adb = env
        .studio()
        .join("platform-tools")
        .join(format!("adb{}", std::env::consts::EXE_SUFFIX));
    set_rules(
        &adb,
        &json!([{ "log_args_to": log, "stdout": "Success\n" }]),
    )
    .unwrap();
    log
}

/// Every file under `dir`.
fn files_under(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                found.push(p);
            }
        }
    }
    found
}

#[test]
fn install_on_a_host_uploads_the_apk_and_deletes_it_afterwards() {
    let h = hosted_with_mini();
    let tmp = jidr_testkit::short_tempdir().unwrap();
    h.server.ok(&["device", "create", "Pixel", "--image", "35"]);
    h.server.ok(&["device", "start", "Pixel"]);
    let server_log = logging_adb(&h.server, tmp.path());
    let apk = tmp.path().join("app.apk");
    std::fs::write(&apk, b"apk bytes").unwrap();
    let apk_arg = apk.to_str().unwrap();

    h.client
        .ok(&["--host", "mini", "install", "Pixel", apk_arg]);
    let logged = std::fs::read_to_string(&server_log).unwrap();
    let transfers = JidrPaths::under(&h.server.home).transfers_dir();
    assert!(
        logged.contains(transfers.to_str().unwrap()) && !logged.contains(apk_arg),
        "adb on the server got {logged:?}, wanted a path in {}",
        transfers.display()
    );
    // The upload is gone once the command has ended.
    assert_eq!(files_under(&transfers), Vec::<PathBuf>::new());

    // The same command on this machine's own daemon moves nothing.
    let local_log_dir = jidr_testkit::short_tempdir().unwrap();
    h.client.ok(&["device", "create", "Phone", "--image", "35"]);
    h.client.ok(&["device", "start", "Phone"]);
    let client_log = logging_adb(&h.client, local_log_dir.path());
    h.client.ok(&["install", "Phone", apk_arg]);
    let logged = std::fs::read_to_string(&client_log).unwrap();
    assert!(logged.contains(apk_arg), "{logged:?}");
    assert!(!logged.contains("transfers"), "{logged:?}");
    assert_eq!(
        files_under(&JidrPaths::under(&h.client.home).transfers_dir()),
        Vec::<PathBuf>::new()
    );
}

/// Unix only: Windows can't be a server, and the client splits a server's
/// paths on `/`.
#[cfg(unix)]
#[test]
fn a_file_a_command_writes_on_a_host_is_downloaded_to_the_local_path() {
    let h = hosted_with_mini();
    let tmp = jidr_testkit::short_tempdir().unwrap();
    h.server.ok(&["device", "create", "Pixel", "--image", "35"]);
    let zip = tmp.path().join("logs.zip");

    let done = h.client.ok(&[
        "--host",
        "mini",
        "device",
        "logs",
        "Pixel",
        "--zip",
        zip.to_str().unwrap(),
    ]);
    assert_eq!(done["path"], zip.to_str().unwrap(), "{done}");
    assert!(std::fs::metadata(&zip).unwrap().len() > 0);
    // The server's copy was deleted after the download.
    assert_eq!(
        files_under(&JidrPaths::under(&h.server.home).transfers_dir()),
        Vec::<PathBuf>::new()
    );
}

// `jidr sync` on a host (start, list, stop, `--no-wait`) is in `remote_sync.rs`.
