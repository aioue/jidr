//! `jidr server status` against an in-process daemon, and `server install` and
//! `uninstall` against a temporary home with fake service tools (D53).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};

use common::Env;
use jidr_testkit::install_fake;
use serde_json::json;

const KEYS: [&str; 10] = [
    "daemon",
    "server",
    "hypervisor",
    "xcode",
    "sdk",
    "budget",
    "remote_connections",
    "transfers",
    "gui_session",
    "warnings",
];

#[test]
fn status_json_has_every_key_for_a_plain_daemon() {
    let env = Env::new();
    let r = env.ok(&["server", "status"]);
    for k in KEYS {
        assert!(r.get(k).is_some(), "{k} missing in {r}");
    }
    assert_eq!(r["server"], false);
    assert_eq!(r["remote_connections"], 0);
    assert_eq!(r["transfers"]["bytes"], 0);
    assert_eq!(r["transfers"]["max_bytes"], 8192u64 * 1024 * 1024);
    assert!(r["budget"]["budget_mb"].is_number(), "{r}");
    assert!(
        r["sdk"]["installed_images"].as_array().unwrap().len() >= 2,
        "{r}"
    );
    let warnings = r["warnings"].to_string();
    assert!(warnings.contains("server mode"), "{warnings}");
}

#[test]
fn a_server_daemon_reports_server_mode_in_daemon_status_and_server_status() {
    let env = Env::new_server();
    assert_eq!(env.ok(&["daemon", "status"])["server"], true);
    let r = env.ok(&["server", "status"]);
    assert_eq!(r["server"], true);
    assert!(!r["warnings"].to_string().contains("server mode"), "{r}");
}

#[test]
fn daemon_status_has_the_server_fields() {
    let env = Env::new();
    let s = env.ok(&["daemon", "status"]);
    assert_eq!(s["server"], false);
    assert_eq!(s["remote_connections"], 0);
    assert_eq!(s["transfers"]["bytes"], 0);
    assert!(s["gui_session"].is_null() || s["gui_session"].is_boolean());
    if cfg!(not(target_os = "macos")) {
        assert_eq!(s["gui_session"], json!(null));
    }
}

#[test]
fn status_text_lists_the_checks() {
    let env = Env::new();
    let o = env.jidr(&["server", "status"]);
    let t = String::from_utf8_lossy(&o.stdout);
    for needle in [
        "Daemon:",
        "Server mode: no",
        "Hypervisor",
        "Android SDK:",
        "Remote connections: 0",
        "Transfers folder: 0 MB of 8192 MB",
        "Warning:",
    ] {
        assert!(t.contains(needle), "{needle} in {t}");
    }
}

// ---- `server install` and `uninstall` ----------------------------------

#[cfg(unix)]
const UNIT_GOLDEN: &str = "[Unit]
Description=Jidr daemon (server mode)

[Service]
Type=simple
ExecStart={EXE} daemon --server
Restart=on-failure
RestartSec=5
KillMode=process

[Install]
WantedBy=default.target
";

#[cfg(unix)]
const PLIST_GOLDEN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>ly.jidr.daemon</string>
  <key>ProgramArguments</key>
  <array>
    <string>{EXE}</string>
    <string>daemon</string>
    <string>--server</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>AbandonProcessGroup</key>
  <true/>
  <key>ProcessType</key>
  <string>Interactive</string>
</dict>
</plist>
"#;

/// A temporary home, fake service tools that log their arguments to one file
/// and fake probes, wired into `env` (which runs `jidr` as `os`).
struct Setup {
    _tmp: tempfile::TempDir,
    env: Env,
    home: PathBuf,
    log: PathBuf,
    /// The fake programs by name (`systemctl`, `loginctl`, `launchctl`, …).
    fakes: Vec<(&'static str, PathBuf)>,
}

impl Setup {
    fn new(os: &str) -> Self {
        Self::with_systemctl_exit(os, 0)
    }

    fn with_systemctl_exit(os: &str, systemctl_exit: i32) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let bin = tmp.path().join("bin");
        let log = tmp.path().join("calls.log");
        let logged = |exit: i32| {
            let stderr = if exit == 0 { "" } else { "boom\n" };
            json!([{ "log_args_to": log, "exit": exit, "stderr": stderr }])
        };
        let mut env = Env::new();
        env.set_env("HOME", &home);
        env.set_env("JIDR_SERVER_OS", os);
        let tools = [
            ("systemctl", "JIDR_SYSTEMCTL", logged(systemctl_exit)),
            ("loginctl", "JIDR_LOGINCTL", logged(0)),
            ("launchctl", "JIDR_LAUNCHCTL", logged(0)),
            // Probes (not logged): no kvm group, FileVault on, no automatic login.
            ("id", "JIDR_ID", json!([{ "stdout": "me staff\n" }])),
            (
                "fdesetup",
                "JIDR_FDESETUP",
                json!([{ "stdout": "FileVault is On.\n" }]),
            ),
            (
                "defaults",
                "JIDR_DEFAULTS",
                json!([{ "exit": 1, "stderr": "does not exist\n" }]),
            ),
        ];
        let mut fakes = Vec::new();
        for (name, var, rules) in tools {
            let fake = install_fake(&bin, name, &rules).unwrap();
            env.set_env(var, &fake);
            fakes.push((name, fake));
        }
        Self {
            _tmp: tmp,
            env,
            home,
            log,
            fakes,
        }
    }

    fn fake(&self, name: &str) -> &Path {
        &self.fakes.iter().find(|(n, _)| *n == name).unwrap().1
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// The file with the `jidr` binary's path replaced by `{EXE}`.
#[cfg(unix)]
fn golden_form(file: &Path) -> String {
    let content = std::fs::read_to_string(file).unwrap();
    let exe = Path::new(env!("CARGO_BIN_EXE_jidr"));
    let canonical = std::fs::canonicalize(exe).unwrap();
    content
        .replace(exe.to_string_lossy().as_ref(), "{EXE}")
        .replace(canonical.to_string_lossy().as_ref(), "{EXE}")
}

/// A fake tool whose `fail_args` call fails (exit 1, `boom`) while `flag`
/// exists, and that logs every call to `log`.
fn fail_while(flag: &Path, log: &Path, fail_args: &[&str]) -> serde_json::Value {
    json!([
        { "args": fail_args, "if_exists": flag, "log_args_to": log, "exit": 1, "stderr": "boom\n" },
        { "log_args_to": log, "exit": 0 },
    ])
}

#[cfg(unix)]
#[test]
fn linux_install_then_uninstall_writes_and_removes_the_unit() {
    let s = Setup::new("linux");
    let unit = s.home.join(".config/systemd/user/jidr.service");

    let r = s.env.ok(&["server", "install"]);
    assert_eq!(r["action"], "installed", "{r}");
    assert_eq!(r["platform"], "linux");
    assert_eq!(golden_form(&unit), UNIT_GOLDEN);
    assert_eq!(
        s.calls(),
        [
            "--user daemon-reload",
            "enable-linger",
            "--user enable --now jidr.service",
        ]
    );
    assert!(r["warnings"].to_string().contains("kvm group"), "{r}");

    // A second install changes nothing and says so.
    let again = s.env.ok(&["server", "install"]);
    assert_eq!(again["action"], "unchanged", "{again}");
    assert_eq!(s.calls().len(), 3);
    let text = s.env.jidr(&["server", "install"]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("already installed"), "{text}");
    assert_eq!(s.calls().len(), 3);

    let r = s.env.ok(&["server", "uninstall"]);
    assert_eq!(r["action"], "removed", "{r}");
    assert!(!unit.exists());
    assert_eq!(
        s.calls()[3..],
        ["--user disable --now jidr.service", "--user daemon-reload"]
    );

    // Nothing left to remove.
    let r = s.env.ok(&["server", "uninstall"]);
    assert_eq!(r["action"], "not_installed", "{r}");
    assert_eq!(s.calls().len(), 5);
}

#[cfg(unix)]
#[test]
fn macos_install_then_uninstall_writes_and_removes_the_launch_agent() {
    use std::os::unix::fs::MetadataExt;

    let s = Setup::new("macos");
    let plist = s.home.join("Library/LaunchAgents/ly.jidr.daemon.plist");
    let uid = std::fs::metadata(&s.home).unwrap().uid();

    let r = s.env.ok(&["server", "install"]);
    assert_eq!(r["action"], "installed", "{r}");
    assert_eq!(golden_form(&plist), PLIST_GOLDEN);
    assert_eq!(
        s.calls(),
        [format!("bootstrap gui/{uid} {}", plist.display())]
    );
    let warnings = r["warnings"].to_string();
    assert!(warnings.contains("FileVault is on"), "{warnings}");
    assert!(warnings.contains("Automatic login is off"), "{warnings}");

    let again = s.env.ok(&["server", "install"]);
    assert_eq!(again["action"], "unchanged", "{again}");
    assert_eq!(s.calls().len(), 1);

    let r = s.env.ok(&["server", "uninstall"]);
    assert_eq!(r["action"], "removed", "{r}");
    assert!(!plist.exists());
    assert_eq!(
        s.calls()[1..],
        [format!("bootout gui/{uid}/ly.jidr.daemon")]
    );
}

#[test]
fn a_failing_service_tool_leaves_nothing_installed() {
    let s = Setup::with_systemctl_exit("linux", 1);
    let (code, v) = s.env.json(&["server", "install"]);
    assert_ne!(code, 0, "{v}");
    assert_eq!(v["ok"], false);
    assert!(
        v["error"]["message"].as_str().unwrap().contains("boom"),
        "{v}"
    );
    // A rerun must not take the file for a finished install.
    assert!(!s.home.join(".config/systemd/user/jidr.service").exists());
}

#[test]
fn windows_is_refused_with_a_usage_error() {
    let s = Setup::new("windows");
    for verb in ["install", "uninstall"] {
        let e = s.env.fail(&["server", verb], 2);
        assert!(
            e["message"].as_str().unwrap().contains("Linux and macOS"),
            "{e}"
        );
    }
    assert!(s.calls().is_empty());
}

#[test]
fn install_and_uninstall_refuse_host() {
    let s = Setup::new("linux");
    for verb in ["install", "uninstall"] {
        s.env.fail(&["--host", "mini", "server", verb], 2);
    }
    assert!(s.calls().is_empty());
}

#[test]
fn a_failed_update_restores_the_old_unit_so_a_rerun_starts_the_service() {
    let s = Setup::new("linux");
    let unit = s.home.join(".config/systemd/user/jidr.service");
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    // A unit of another `jidr`, as left by an earlier install.
    let old = "[Unit]\nDescription=old\n";
    std::fs::write(&unit, old).unwrap();

    // `enable --now` fails while the flag exists.
    let flag = s.home.join("fail");
    std::fs::write(&flag, "").unwrap();
    jidr_testkit::set_rules(
        s.fake("systemctl"),
        &fail_while(&flag, &s.log, &["--user", "enable", "*"]),
    )
    .unwrap();
    let (code, v) = s.env.json(&["server", "install"]);
    assert_ne!(code, 0, "{v}");
    assert_eq!(std::fs::read_to_string(&unit).unwrap(), old);

    // The rerun sees a different unit, so it installs and starts it again.
    std::fs::remove_file(&flag).unwrap();
    let r = s.env.ok(&["server", "install"]);
    assert_eq!(r["action"], "updated", "{r}");
    assert!(
        s.calls().iter().any(|c| c == "--user restart jidr.service"),
        "{:?}",
        s.calls()
    );
    assert_ne!(std::fs::read_to_string(&unit).unwrap(), old);
}

#[cfg(unix)]
#[test]
fn a_failed_linger_leaves_no_unit_and_nothing_running() {
    let s = Setup::new("linux");
    let flag = s.home.join("fail");
    std::fs::write(&flag, "").unwrap();
    jidr_testkit::set_rules(
        s.fake("loginctl"),
        &fail_while(&flag, &s.log, &["enable-linger"]),
    )
    .unwrap();
    let (code, v) = s.env.json(&["server", "install"]);
    assert_ne!(code, 0, "{v}");
    assert!(!s.home.join(".config/systemd/user/jidr.service").exists());
    // The unit is never enabled or started.
    assert!(
        !s.calls().iter().any(|c| c.contains("enable --now")),
        "{:?}",
        s.calls()
    );
}

#[cfg(unix)]
#[test]
fn a_mac_update_retries_bootstrap_after_bootout() {
    let s = Setup::new("macos");
    let plist = s.home.join("Library/LaunchAgents/ly.jidr.daemon.plist");
    std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
    std::fs::write(&plist, "old").unwrap();
    // The first `bootstrap` fails (launchd is still unloading), the next works.
    let marker = s.home.join("tried");
    jidr_testkit::set_rules(
        s.fake("launchctl"),
        &json!([
            { "args": ["bootstrap"], "unless_exists": marker, "touch": marker,
              "log_args_to": s.log, "exit": 5, "stderr": "Bootstrap failed: 5\n" },
            { "log_args_to": s.log, "exit": 0 },
        ]),
    )
    .unwrap();
    let r = s.env.ok(&["server", "install"]);
    assert_eq!(r["action"], "updated", "{r}");
    let calls = s.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[0].starts_with("bootout "), "{calls:?}");
    assert!(calls[1].starts_with("bootstrap "), "{calls:?}");
    assert!(calls[2].starts_with("bootstrap "), "{calls:?}");
}

#[cfg(unix)]
#[test]
fn jidr_uninstall_removes_the_server_service_first() {
    let s = Setup::new("linux");
    let unit = s.home.join(".config/systemd/user/jidr.service");
    s.env.ok(&["server", "install"]);
    assert!(unit.is_file());
    let (code, v) = s.env.json(&["uninstall", "--yes"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["result"]["server_service"], json!(unit), "{v}");
    assert!(!unit.exists());
    assert!(
        s.calls()
            .iter()
            .any(|c| c == "--user disable --now jidr.service"),
        "{:?}",
        s.calls()
    );
}
