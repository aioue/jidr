//! `jidr sync start` on a remote host (D53, #136): the folder on this
//! machine is mirrored into the host's staging folder while the command
//! runs, `sync list` and `sync stop` reach the host, and Ctrl-C (SIGINT)
//! stops the sync, also when it reaches `ssh` too, as a terminal's does. Two
//! `TestDaemon` homes joined by a fake `ssh` that runs the real `jidr daemon
//! dial`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::Env;
use jidr_testkit::{install_fake, set_rules};
use serde_json::{Value, json};

const JIDR: &str = env!("CARGO_BIN_EXE_jidr");

/// How long a change may take to reach the staging folder.
const WITHIN: Duration = Duration::from_secs(20);

struct Rig {
    /// The laptop.
    client: Env,
    /// The machine `ssh` reaches.
    server: Env,
    ssh: PathBuf,
    tmp: tempfile::TempDir,
}

/// A server with a running `Pixel` whose adb answers every push and shell,
/// and a laptop that knows it as `mini`.
fn rig() -> Rig {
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
    server.ok(&["device", "create", "Pixel", "--image", "35"]);
    server.ok(&["device", "start", "Pixel"]);
    set_rules(
        &server.studio().join(format!(
            "platform-tools/adb{}",
            std::env::consts::EXE_SUFFIX
        )),
        &json!([{ "stdout": "ok\n" }]),
    )
    .unwrap();
    Rig {
        client,
        server,
        ssh,
        tmp,
    }
}

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A folder with two files a sync copies and one it skips.
fn site(root: &Path) -> PathBuf {
    let site = root.join("site");
    write(&site, "index.html", b"<h1>hi</h1>");
    write(&site, "css/a.css", b"body {}");
    write(&site, ".git/HEAD", b"ref: main");
    site
}

/// Waits until `check` holds.
fn wait_for(what: &str, check: impl Fn() -> bool) {
    let deadline = Instant::now() + WITHIN;
    while !check() {
        assert!(Instant::now() < deadline, "{what} after {WITHIN:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Rig {
    /// `jidr --json --host mini sync start Pixel <local>`, left running in
    /// its own process group (which its `ssh` shares, as at a terminal).
    /// Returns once it printed its first line.
    fn spawn_sync(&self, local: &Path) -> Running {
        let mut child = Command::new(JIDR)
            .args(["--json", "--host", "mini", "sync", "start", "Pixel"])
            .arg(local)
            .env("JIDR_HOME", &self.client.home)
            .env("JIDR_SSH", &self.ssh)
            .env("JIDR_DAEMON_BIN", "/nonexistent/jidr")
            .env_remove("JIDR_HOST")
            .env_remove("JIDR_RESTART_STALE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .process_group(0)
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        let line = lines
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or_else(|_| {
                let _ = child.kill();
                panic!("jidr sync start printed nothing in 60 s");
            });
        let v: Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad JSON {line:?} ({e})"));
        assert_eq!(v["ok"], true, "{v}");
        Running {
            child,
            lines,
            result: v["result"].clone(),
        }
    }

    /// `jidr sync list --host mini`.
    fn list(&self) -> Vec<Value> {
        self.client
            .ok(&["sync", "list", "--host", "mini"])
            .as_array()
            .unwrap()
            .clone()
    }
}

/// A running `jidr sync start` and the object it printed.
struct Running {
    child: Child,
    lines: mpsc::Receiver<String>,
    result: Value,
}

impl Running {
    fn staging(&self) -> PathBuf {
        PathBuf::from(self.result["staging"].as_str().unwrap())
    }

    /// Waits for the process to exit; its exit code and the lines it printed
    /// after the first.
    fn wait(mut self) -> (Option<i32>, Vec<Value>) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let code = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status.code();
            }
            assert!(Instant::now() < deadline, "jidr sync start did not exit");
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut rest = Vec::new();
        while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(5)) {
            rest.push(serde_json::from_str(&line).unwrap());
        }
        (code, rest)
    }

    /// Sends Ctrl-C to the whole process group, as a terminal does (so the
    /// fake `ssh` and the `jidr daemon dial` it runs get it too), then waits.
    fn interrupt(mut self) -> (Option<i32>, Vec<Value>) {
        // `-s INT -- -<pgid>`: procps-ng `kill` reads a bare `-<number>` after
        // `-INT` as another signal, not a process group.
        let out = Command::new("kill")
            .args(["-s", "INT", "--", &format!("-{}", self.child.id())])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "kill -s INT -- -{} failed: {} (stderr: {:?}; child already exited: {:?})",
            self.child.id(),
            out.status,
            String::from_utf8_lossy(&out.stderr),
            self.child.try_wait(),
        );
        self.wait()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mirrors_the_folder_into_staging_until_ctrl_c_stops_the_sync() {
    let rig = rig();
    let site = site(rig.tmp.path());
    let running = rig.spawn_sync(&site);

    // One object once the first copy is on the host: the sync as the host
    // lists it, with its staging folder.
    let id = running.result["id"].as_str().unwrap().to_owned();
    assert_eq!(running.result["name"], "Pixel", "{}", running.result);
    assert_eq!(running.result["remote"], "/sdcard/Download/site");
    let staging = running.staging();
    assert_eq!(
        std::fs::read(staging.join("index.html")).unwrap(),
        b"<h1>hi</h1>"
    );
    assert_eq!(
        std::fs::read(staging.join("css/a.css")).unwrap(),
        b"body {}"
    );
    assert!(!staging.join(".git").exists());

    // `sync list` on the host shows it while it runs.
    let list = rig.list();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0]["id"], id.as_str());
    assert_eq!(list[0]["staging"], staging.to_str().unwrap());

    // It keeps running: a new file and a deletion reach the staging folder.
    write(&site, "new.txt", b"new");
    wait_for("new.txt in staging", || {
        std::fs::read(staging.join("new.txt")).is_ok_and(|b| b == b"new")
    });
    std::fs::remove_file(site.join("index.html")).unwrap();
    wait_for("index.html gone from staging", || {
        !staging.join("index.html").exists()
    });

    // Ctrl-C, which also ends `ssh` (P2-1), stops the sync and exits 0;
    // nothing more is printed. The host ends the sync even when the stop
    // couldn't reach it (`client_gone`).
    let (code, rest) = running.interrupt();
    assert_eq!(code, Some(0));
    assert!(rest.is_empty(), "{rest:?}");
    wait_for("the sync gone from the host", || rig.list().is_empty());
    wait_for("the staging folder deleted", || !staging.exists());
}

#[test]
fn a_device_that_stops_on_the_host_ends_the_sync_with_exit_3() {
    let rig = rig();
    let site = site(rig.tmp.path());
    let running = rig.spawn_sync(&site);
    let staging = running.staging();

    rig.server.ok(&["device", "stop", "Pixel"]);
    let (code, rest) = running.wait();
    assert_eq!(code, Some(3));
    assert_eq!(rest.len(), 1, "{rest:?}");
    let e = &rest[0]["error"];
    assert_eq!(e["code"], "not_found", "{e}");
    assert_eq!(e["data"]["reason"], "device_stopped", "{e}");
    assert!(!staging.exists());
}

#[test]
fn no_wait_and_jidr_shell_are_refused_and_stop_reaches_the_host() {
    let rig = rig();
    let site = site(rig.tmp.path());
    let e = rig.client.fail(
        &[
            "--host",
            "mini",
            "sync",
            "start",
            "Pixel",
            site.to_str().unwrap(),
            "--no-wait",
        ],
        2,
    );
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("a remote sync runs while this command runs"),
        "{e}"
    );
    // It runs until Ctrl-C, which `jidr shell` takes for itself: refused there.
    let o = rig.client.jidr_stdin(
        &["--json", "shell"],
        &format!("sync start mini/Pixel {}\n", site.display()),
    );
    let stdout = String::from_utf8_lossy(&o.stdout).into_owned();
    assert_eq!(o.status.code(), Some(2), "{stdout}");
    let last: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(last["error"]["code"], "usage", "{stdout}");
    assert!(
        last["error"]["message"]
            .as_str()
            .unwrap()
            .contains("inside `jidr shell`"),
        "{stdout}"
    );
    assert!(rig.list().is_empty());

    // `sync stop` goes to the host: a sync it doesn't have is not found…
    rig.client
        .fail(&["--host", "mini", "sync", "stop", "abc"], 3);
    // …and one it runs stops, which ends the `sync start` with exit 3.
    let running = rig.spawn_sync(&site);
    let id = running.result["id"].as_str().unwrap().to_owned();
    let stopped = rig.client.ok(&["--host", "mini", "sync", "stop", &id[..8]]);
    assert_eq!(stopped["id"], id.as_str());
    let (code, rest) = running.wait();
    assert_eq!(code, Some(3));
    assert_eq!(rest[0]["error"]["data"]["reason"], "requested", "{rest:?}");
}
