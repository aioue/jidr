//! The `jidr` binary against an in-process fake daemon (`TestDaemon`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Env;

const LOG_LINES: usize = 20_000;

/// A running `jidr logcat -f` on a device that logs `line 1` to `line 20000`
/// at once. It has printed the first line, and then nobody read until the pipe
/// was full. Killed when dropped, and after a minute, so no read hangs.
struct LongLog {
    child: std::sync::Arc<std::sync::Mutex<std::process::Child>>,
    stdout: std::io::BufReader<std::process::ChildStdout>,
    _done: std::sync::mpsc::Sender<()>,
}

impl LongLog {
    fn follow(e: &Env) -> Self {
        e.ok(&["device", "create", "P", "--image", "35"]);
        e.ok(&["device", "start", "P"]);
        jidr_testkit::install_fake_fn(&e.studio().join("platform-tools"), "adb", |call, reply| {
            if call.arg(0) == "logcat" {
                let text: String = (1..=LOG_LINES).map(|n| format!("line {n}\n")).collect();
                reply.out(text);
                reply.wait(std::time::Duration::from_secs(60));
            }
            0
        })
        .unwrap();
        let mut child = e.spawn(&["logcat", "P", "-f"]);
        let stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        let child = std::sync::Arc::new(std::sync::Mutex::new(child));
        let (_done, dropped) = std::sync::mpsc::channel::<()>();
        let late = child.clone();
        std::thread::spawn(move || {
            let minute = std::time::Duration::from_secs(60);
            if dropped.recv_timeout(minute) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                let _ = late.lock().unwrap().kill();
            }
        });
        let mut log = Self {
            child,
            stdout,
            _done,
        };
        // A printed line says that Ctrl-C is handled from here on.
        assert_eq!(log.line().as_deref(), Some("line 1"));
        std::thread::sleep(std::time::Duration::from_secs(2));
        log
    }

    fn line(&mut self) -> Option<String> {
        use std::io::BufRead;
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).unwrap();
        (n > 0).then(|| line.trim_end().to_string())
    }

    /// Reads on until the last line or the end, checking that none is missing;
    /// the number of the last one.
    fn read(&mut self) -> usize {
        let mut seen = 1;
        while seen < LOG_LINES {
            let Some(line) = self.line() else { break };
            seen += 1;
            assert_eq!(line, format!("line {seen}"));
        }
        seen
    }
}

impl Drop for LongLog {
    fn drop(&mut self) {
        let mut child = self.child.lock().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Regression: `logcat -f` dropped lines while its reader was slow.
#[test]
fn logcat_follow_loses_no_line_to_a_slow_reader() {
    let e = Env::new();
    assert_eq!(LongLog::follow(&e).read(), LOG_LINES);
}

/// Regression: a Ctrl-C was missed while lines were waiting to be printed.
#[cfg(unix)]
#[test]
fn ctrl_c_ends_logcat_follow_with_lines_still_waiting() {
    let e = Env::new();
    let mut log = LongLog::follow(&e);
    let pid = log.child.lock().unwrap().id().to_string();
    let int = std::process::Command::new("kill")
        .args(["-s", "INT", &pid])
        .status()
        .unwrap();
    assert!(int.success());
    // Nothing reads yet, so the signal is there before the next line is.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let seen = log.read();
    assert!(seen < LOG_LINES, "it printed every line after Ctrl-C");
    let status = log.child.lock().unwrap().wait().unwrap();
    assert!(status.success(), "{status}");
}

/// Regression: `-n` was dropped with `-f`, on a device and on a phone.
#[test]
fn logcat_follow_passes_the_number_of_lines() {
    let e = Env::new();
    e.ok(&["device", "create", "P", "--image", "35"]);
    e.ok(&["device", "start", "P"]);
    let (tx, calls) = std::sync::mpsc::channel();
    jidr_testkit::install_fake_fn(
        &e.studio().join("platform-tools"),
        "adb",
        move |call, reply| {
            match call.arg(0) {
                "devices" => {
                    reply.out("List of devices attached\nPHONE1 device usb:1-1 model:Pixel_8\n\n")
                }
                "logcat" => {
                    let _ = tx.send(call.line());
                }
                _ => {}
            }
            0
        },
    )
    .unwrap();
    for args in [
        &["logcat", "P", "-f", "-n", "3"][..],
        &["phone", "logcat", "PHONE1", "-f", "-n", "3"],
    ] {
        let mut child = e.spawn_quiet(args);
        let line = calls.recv_timeout(std::time::Duration::from_secs(20));
        let _ = child.kill();
        let _ = child.wait();
        let line = line.unwrap();
        assert!(
            line.ends_with("logcat -v threadtime -T 3"),
            "{args:?}: {line}"
        );
    }
}

/// Regression: `logcat -f` hung for good when adb's logcat ended. adb exits 0
/// there on a phone with Android 6 or older.
#[test]
fn logcat_follow_ends_when_the_device_goes() {
    let e = Env::new();
    e.ok(&["device", "create", "P", "--image", "35"]);
    e.ok(&["device", "start", "P"]);
    for (exit, stderr, says) in [
        (1, "gone\n", "the log of P ended: gone"),
        (0, "", "the log of P ended: the device stopped"),
    ] {
        jidr_testkit::set_rules(
            &e.studio().join("platform-tools/adb"),
            &serde_json::json!([
                { "args": ["logcat"], "skip_serial": true, "stdout": "I/fake: hello\n", "stderr": stderr, "exit": exit }
            ]),
        )
        .unwrap();
        let o = e.jidr(&["logcat", "P", "-f"]);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        assert_eq!(o.stdout, b"I/fake: hello\n");
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(stderr.contains(says), "{stderr}");
    }
}

/// Regression: `logcat -f` hung for good when the daemon went away.
#[test]
fn logcat_follow_ends_with_the_daemon() {
    let mut e = Env::new();
    let mut log = LongLog::follow(&e);
    e.stop_daemon();
    log.read();
    let status = log.child.lock().unwrap().wait().unwrap();
    assert_eq!(status.code(), Some(1), "{status}");
}

#[test]
fn device_lifecycle_json() {
    let e = Env::new();
    let d = e.ok(&[
        "device", "create", "Phone", "--image", "35", "--ram", "3072",
    ]);
    assert_eq!(d["name"], "Phone");
    assert_eq!(d["root"]["mode"], "adb");
    assert_eq!(e.ok(&["device", "list"]).as_array().unwrap().len(), 1);
    let started = e.ok(&["device", "start", "Phone"]);
    assert_eq!(started[0]["status"]["state"], "running");
    let ci = e.ok(&["device", "connect-info", "Phone"]);
    assert!(ci["grpc_token"].as_str().unwrap().starts_with("fake-token"));

    let apk = e.home.join("app.apk");
    std::fs::create_dir_all(&e.home).unwrap();
    std::fs::write(&apk, b"apk").unwrap();
    e.ok(&["install", "Phone", apk.to_str().unwrap()]);
    let split = e.home.join("split_en.apk");
    std::fs::write(&split, b"apk").unwrap();
    e.ok(&[
        "install",
        "Phone",
        apk.to_str().unwrap(),
        split.to_str().unwrap(),
        "--grant",
    ]);
    let log = e.ok(&["logcat", "Phone", "-n", "5"]);
    assert!(log["text"].as_str().unwrap().contains("hello"));
    e.ok(&["logcat", "Phone", "--clear"]);

    let details = e.ok(&["device", "details", "Phone"]);
    assert_eq!(details["config"]["hw.ramSize"], "3072");
    e.ok(&["device", "stop", "Phone"]);
    e.ok(&[
        "device", "edit", "Phone", "--rename", "Phone2", "--cpus", "2",
    ]);
    e.ok(&["device", "clone", "Phone2", "Copy"]);
    e.ok(&["device", "reset", "Copy", "--yes"]);
    let deleted = e.ok(&["device", "delete", "--all", "--yes"]);
    assert_eq!(deleted.as_array().unwrap().len(), 2);
    assert_eq!(e.ok(&["device", "list"]), serde_json::json!([]));
}

#[test]
fn exit_codes_are_error_codes() {
    let e = Env::new();
    let err = e.fail(&["device", "start", "nope"], 3);
    assert_eq!(err["code"], "not_found");
    e.fail(&["device", "create", "X", "--image", "29"], 6);
    // `flash` reaches the daemon as `file.flash` (root provider, ADR-0004).
    let err = e.fail(&["flash", "X", "/tmp/a.zip"], 2);
    assert!(
        err["message"].as_str().unwrap().contains("(file.flash)"),
        "{err}"
    );
    // So do the commands of #168 (widgets and root providers).
    for (args, method) in [
        (&["screenshot", "X"][..], "media.screenshot"),
        (&["gps", "set", "X", "-33.86", "151.2"], "gps.set"),
        (&["gps", "route", "X", "/tmp/a.gpx"], "gps.route"),
        (
            &["gps", "route", "X", "/tmp/a.gpx", "--no-wait"],
            "gps.route",
        ),
        (&["gps", "pause", "X"], "gps.route_control"),
        (&["gps", "stop", "X"], "gps.route_stop"),
        (
            &["root", "module", "install", "X", "/tmp/m.zip"],
            "root.module.install",
        ),
    ] {
        let err = e.fail(args, 2);
        let message = err["message"].as_str().unwrap();
        assert!(message.contains(&format!("({method})")), "{args:?}: {err}");
    }
    e.fail(&["call", "device.list", "{not json"], 2);
    let err = e.fail(&["call", "device.start", r#"{"devise":"x"}"#], 2);
    assert!(err["message"].as_str().unwrap().contains("devise"));
    e.ok(&["device", "create", "P", "--image", "35"]);
    // Destructive without --yes, off a terminal.
    e.fail(&["device", "delete", "P"], 2);
    // Root commands aren't registered in this build yet.
    let err = e.fail(&["root", "set", "P", "magisk"], 2);
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("aren't available"),
        "{err}"
    );
    // `root auto-grant` parses and reaches the daemon as `root.auto_grant`.
    let err = e.fail(&["root", "auto-grant", "P", "on"], 2);
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("(root.auto_grant)"),
        "{err}"
    );
    // clap usage errors exit 2 too.
    assert_eq!(e.jidr(&["device", "frobnicate"]).status.code(), Some(2));
}

#[test]
fn busy_and_timeout() {
    let e = Env::new();
    e.ok(&["device", "create", "Slow", "--image", "35"]);
    let gate = e.backend().gate_starts();
    let pending = e.ok(&["device", "start", "Slow", "--no-wait"]);
    let job = pending[0]["job"].as_str().unwrap().to_string();
    let err = e.fail(&["device", "stop", "Slow"], 4);
    assert_eq!(err["data"]["holder"], job);
    e.ok(&["jobs", "cancel", &job]);
    let (code, _) = e.json(&["jobs", "wait", &job]);
    assert_ne!(code, 0, "a cancelled job is not a success");

    // --timeout cancels the boot and exits 5 (boot_timeout).
    let err = e.fail(&["device", "start", "Slow", "--timeout", "1"], 5);
    assert!(err["message"].as_str().unwrap().contains("did not boot"));
    let d = e.ok(&["device", "details", "Slow"]);
    assert_eq!(d["device"]["status"]["state"], "stopped");
    gate.add_permits(10);
    e.ok(&["device", "start", "--all"]);
    assert_eq!(
        e.ok(&["device", "stop", "--all"]).as_array().unwrap().len(),
        1
    );
}

/// What an agent reads is short: `jidr commands` is a line each until few
/// enough are left to show their params, and `--fields` cuts a result.
#[test]
fn answers_can_be_short() {
    let e = Env::new();
    let text = |args: &[&str]| {
        let out = e.jidr(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let all = text(&["commands"]);
    assert!(all.contains("\ndevice.start: "), "{all}");
    assert!(!all.contains("\n  "), "no params yet: {all}");
    let start = text(&["commands", "device.start"]);
    assert!(
        start.starts_with("device.start: ") && start.contains("\n  device string"),
        "{start}"
    );
    let found = e.ok(&["commands", "install", "apk"]);
    let ids: Vec<&str> = found
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"file.install") && ids.len() < 10, "{ids:?}");

    e.ok(&["device", "create", "Phone", "--image", "35"]);
    // No `--json`: `--fields` turns it on.
    assert_eq!(
        text(&["device", "list", "--fields", "name,status.state,nope"]),
        "{\"jidr_json\":1,\"ok\":true,\"result\":[{\"name\":\"Phone\",\"status\":{\"state\":\"stopped\"},\"nope\":null}]}\n"
    );
    let out = e.jidr(&["device", "list", "--nope", "--fields=name"]);
    assert!(out.stdout.starts_with(b"{\"jidr_json\""), "{out:?}");
}

#[test]
fn discovery_commands() {
    let e = Env::new();
    let cmds = e.ok(&["commands"]);
    assert!(
        cmds.as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "device.start")
    );
    assert_eq!(e.ok(&["call", "device.list"]), serde_json::json!([]));
    assert!(!e.ok(&["profile", "list"]).as_array().unwrap().is_empty());
    let imgs = e.ok(&["image", "list", "--installed"]);
    assert!(imgs.as_array().unwrap().iter().any(|i| i["api"] == 35));
    let status = e.ok(&["daemon", "status"]);
    assert_eq!(status["protocol"], "0.1");
    e.ok(&["sdk", "status"]);
    assert_eq!(e.ok(&["jobs", "list"]), serde_json::json!([]));
}

#[test]
fn human_output_and_completions() {
    let e = Env::new();
    let o = e.jidr(&["device", "list"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("No devices"));
    e.ok(&[
        "device",
        "create",
        "Tab",
        "--image",
        "35",
        "--profile",
        "tablet-11",
    ]);
    let o = e.jidr(&["device", "list"]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.starts_with("NAME"), "{text}");
    assert!(
        text.contains("Tab") && text.contains("35:google_apis"),
        "{text}"
    );
    let o = e.jidr(&["device", "start", "nope"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&o.stderr).starts_with("error: "));
    let o = e.jidr(&["completions", "zsh"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("#compdef jidr"));
}

/// Gap B4: `jidr settings` changes the daemon's defaults, and `device create`
/// without `--root` follows them.
#[test]
fn settings_set_the_default_root_mode() {
    let e = Env::new();
    assert_eq!(e.ok(&["settings", "get"])["default_root_mode"], "adb");
    let s = e.ok(&[
        "settings",
        "set",
        "--default-root",
        "none",
        "--quick-boot",
        "false",
    ]);
    assert_eq!(s["default_root_mode"], "none");
    assert_eq!(s["quick_boot"], false);
    let d = e.ok(&["device", "create", "Plain", "--image", "35"]);
    assert_eq!(d["root"]["mode"], "none");
}

/// D42: base → pool get (2 h TTL by default) → ls → release; the budget,
/// hibernate and an over-budget start exit 9 without --force.
#[test]
fn pool_base_budget_and_hibernate() {
    let e = Env::new();
    e.ok(&[
        "device",
        "create",
        "Src",
        "--image",
        "35",
        "--profile",
        "agent-lean",
    ]);
    e.ok(&["device", "start", "Src"]);
    let b = e.ok(&["base", "create", "Src", "Base"]);
    assert_eq!(b["base"], true);
    assert_eq!(e.ok(&["base", "ls"])[0]["name"], "Base");
    let got = e.ok(&["pool", "get", "Base"]);
    assert_eq!(got["lease"]["holder"]["kind"], "ttl", "{got}");
    assert!(got["lease"]["expires_at"].is_string());
    let name = got["device"]["name"].as_str().unwrap().to_string();
    assert_eq!(e.ok(&["pool", "ls"])[0]["device"], name.as_str());
    let lease = got["lease"]["id"].as_str().unwrap().to_string();
    e.ok(&["pool", "renew", &lease, "--ttl", "30m"]);
    e.ok(&["pool", "release", &name]);
    assert_eq!(e.ok(&["pool", "ls"]), serde_json::json!([]));
    e.fail(&["pool", "get", "Base", "--ttl", "soon"], 2);
    e.ok(&["base", "rm", "Base", "--yes"]);

    let b = e.ok(&["budget"]);
    assert!(b["budget_mb"].as_u64().unwrap() > 0, "{b}");
    e.ok(&["device", "start", "Src"]);
    let h = e.ok(&["device", "hibernate", "Src"]);
    assert_eq!(h[0]["status"]["state"], "hibernated", "{h}");
    let s = e.ok(&["device", "start", "Src"]);
    assert_eq!(s[0]["status"]["state"], "running");
}

/// Regression: `start --all` stopped at a base, and `delete --all` took bases
/// and leased clones with it.
#[test]
fn all_leaves_out_bases_and_leased_clones() {
    let e = Env::new();
    e.ok(&["device", "create", "Src", "--image", "35"]);
    e.ok(&["device", "start", "Src"]);
    e.ok(&["base", "create", "Src", "Base"]);
    let clone = e.ok(&["pool", "get", "Base"]);
    let clone = clone["device"]["name"].as_str().unwrap();
    // Listed after the base.
    e.ok(&["device", "create", "Zed", "--image", "35"]);

    let started = e.ok(&["device", "start", "--all"]);
    let names: Vec<_> = started
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Src", "Zed"]);

    let deleted = e.ok(&["device", "delete", "--all", "--yes"]);
    assert_eq!(deleted.as_array().unwrap().len(), 2, "{deleted}");
    let left = e.ok(&["device", "list"]);
    let left: Vec<_> = left
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(left, ["Base", clone]);

    // Nothing left that `--all` takes: it says why, and succeeds.
    let out = e.jidr(&["device", "delete", "--all", "--yes"]);
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("Base (a base)"), "{err}");
    assert!(err.contains("(a leased clone)"), "{err}");
}

#[test]
fn a_closed_stdout_ends_quietly() {
    let e = Env::new();
    e.ok(&["device", "create", "P", "--image", "35"]);
    e.ok(&["device", "start", "P"]);
    for (args, code) in [
        (&["logcat", "P", "-n", "5"][..], 0),
        (&["--json", "device", "list"], 0),
        // A follow loop ends at its first line.
        (&["logcat", "P", "--follow"], 0),
        (&["--json", "logcat", "P", "--follow"], 0),
        (&["completions", "bash"], 0),
        (&["--help"], 0),
        // A failure keeps its exit code.
        (&["--json", "device", "start", "nope"], 3),
        (&["--json", "jobs", "wait"], 2),
    ] {
        let o = e.jidr_closed_stdout(args);
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(code), "{args:?}: {stderr}");
        assert!(!stderr.contains("panicked"), "{args:?}: {stderr}");
    }
    // `2>&1 | head`: messages go nowhere either. A panic would be exit 101.
    for (args, code) in [
        (&["device", "hibernate", "P"][..], 0),
        (&["device", "start", "nope"], 3),
    ] {
        let o = e.jidr_closed(args, true);
        assert_eq!(o.status.code(), Some(code), "{args:?}");
    }
}

#[test]
fn a_usage_error_with_json_is_a_json_document() {
    let e = Env::new();
    let err = e.fail(&["jobs", "wait"], 2);
    assert_eq!(err["code"], "usage", "{err}");
    assert!(err["message"].as_str().unwrap().contains("<JOB>"), "{err}");
    // `--json` after the subcommand counts too.
    let o = e.jidr(&["device", "list", "--nope", "--json"]);
    assert_eq!(o.status.code(), Some(2));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ok"], false, "{v}");
    // Without it, and behind `--`, clap's own message on stderr.
    for args in [
        &["jobs", "wait"][..],
        &["jobs", "wait", "--", "a", "--json"],
    ] {
        let o = e.jidr(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert!(o.stdout.is_empty(), "{args:?}: {o:?}");
    }
    // Help and the version stay text.
    for flag in ["--help", "--version"] {
        let o = e.jidr(&["--json", flag]);
        assert_eq!(o.status.code(), Some(0), "{flag}");
        assert!(!o.stdout.starts_with(b"{"), "{flag}");
    }
    // A `jidr shell` line answers the same way.
    let o = e.jidr_stdin(&["--json", "shell"], "jobs wait\n");
    assert_eq!(o.status.code(), Some(2));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["error"], err);
}
