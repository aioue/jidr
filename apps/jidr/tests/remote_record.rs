//! Commands that follow a job on a remote host through a dropped ssh
//! connection (#170): `phone record`, `audio inject` and `device start
//! --timeout`. The laptop's `jidr` reaches a `TestDaemon` over a fake `ssh`
//! that dies when a test creates its stop file.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use common::Env;
use jidr_core::provider::{CallCtx, CommandProvider, CommandSpec};
use jidr_core::{Endpoint, JidrError, JidrResult};
use jidr_daemon::testing::TestDaemon;
use jidr_testkit::{Call, FakeSsh, Reply, install_fake_fn, install_fake_ssh, set_rules};
use serde_json::{Value, json};

const JIDR: &str = env!("CARGO_BIN_EXE_jidr");
const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;
const PHONE: &str = "R5CT1234ABC";

/// How long anything may take; well under the 2 minutes a call waits for a
/// host that doesn't come back.
const WITHIN: Duration = Duration::from_secs(60);

/// A stand-in for `audio.inject`, which needs an emulator: it plays until
/// `done` exists and answers with the bytes of the file it was given.
struct FakeAudio {
    done: PathBuf,
}

#[async_trait::async_trait]
impl CommandProvider for FakeAudio {
    fn name(&self) -> &str {
        "audio"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new::<Value>("audio.inject", "Plays a file")
                .long_running()
                .path_in("path"),
        ]
    }

    async fn call(&self, ctx: &CallCtx, _: &str, params: Value) -> JidrResult<Value> {
        let played = std::fs::read_to_string(params["path"].as_str().unwrap_or_default())
            .map_err(|e| JidrError::usage(e.to_string()))?;
        ctx.report(None, "Playing");
        while !self.done.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(json!({ "played": played }))
    }
}

/// adb with one phone. `screenrecord` runs from when it creates `recording`
/// until `rec.stop` exists, which `pkill` creates.
fn adb(dir: &Path, call: &Call, reply: &mut Reply) -> i32 {
    match (call.arg(0), call.arg(1)) {
        ("devices", _) => reply.out(format!(
            "List of devices attached\n{PHONE} device usb:1-1 model:Pixel_8 transport_id:3\n\n"
        )),
        ("track-devices", _) => {
            reply.wait(WITHIN);
        }
        ("shell", "screenrecord") => {
            std::fs::write(dir.join("recording"), b"").unwrap();
            while !dir.join("rec.stop").exists() && reply.wait(Duration::from_millis(50)) {}
        }
        ("shell", "pkill -2 screenrecord") => {
            std::fs::write(dir.join("rec.stop"), b"").unwrap();
        }
        ("pull", _) => std::fs::write(call.arg(2), b"fake mp4\n").unwrap(),
        _ => {}
    }
    0
}

struct Rig {
    /// The laptop, which knows the server as `mini`.
    client: Env,
    server: Option<TestDaemon>,
    rt: tokio::runtime::Runtime,
    ssh: PathBuf,
    /// Creating it kills the running `ssh`, which removes it.
    kill: PathBuf,
    tmp: tempfile::TempDir,
}

impl Drop for Rig {
    fn drop(&mut self) {
        // Let the fakes' jobs end, also after a failed assertion.
        let _ = std::fs::write(self.path("rec.stop"), b"");
        let _ = std::fs::write(self.path("audio.done"), b"");
        if let Some(d) = self.server.take() {
            self.rt.block_on(d.stop());
        }
    }
}

fn wait_for(what: &str, check: impl Fn() -> bool) {
    let deadline = Instant::now() + WITHIN;
    while !check() {
        assert!(Instant::now() < deadline, "{what} after {WITHIN:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn rig() -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let audio = FakeAudio {
        done: tmp.path().join("audio.done"),
    };
    let server = rt
        .block_on(TestDaemon::start_with_providers(
            tmp.path(),
            vec![Arc::new(audio)],
        ))
        .unwrap();
    let dir = tmp.path().to_owned();
    install_fake_fn(
        &server.studio.join("platform-tools"),
        "adb",
        move |call, reply| adb(&dir, call, reply),
    )
    .unwrap();
    let Endpoint::Unix(socket) = server.paths.endpoint() else {
        panic!("a Unix socket");
    };
    let kill = tmp.path().join("kill-ssh");
    let ssh = install_fake_ssh(
        &tmp.path().join("bin"),
        FakeSsh::Bridge {
            socket: &socket,
            first_line: Some(DIAL),
            stop_file: Some(&kill),
        },
    )
    .unwrap();
    let mut client = Env::new();
    client.set_env("JIDR_SSH", &ssh);
    client.ok(&["remote", "add", "mini", "ssh://me@mini.example"]);
    Rig {
        client,
        server: Some(server),
        rt,
        ssh,
        kill,
        tmp,
    }
}

impl Rig {
    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    /// Starts `jidr --host mini <args>` in its own process group, which its
    /// `ssh` shares, as at a terminal.
    fn spawn(&self, args: &[&str]) -> Running {
        let mut child = Command::new(JIDR)
            .args(["--host", "mini"])
            .args(args)
            .env("JIDR_HOME", &self.client.home)
            .env("JIDR_SSH", &self.ssh)
            .env("JIDR_DAEMON_BIN", "/nonexistent/jidr")
            .env_remove("JIDR_HOST")
            .env_remove("JIDR_RESTART_STALE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("jidr: {line}");
                let _ = tx.send(line);
            }
        });
        Running { child, lines }
    }

    /// Kills the running `ssh`; the next one connects again.
    fn drop_link(&self) {
        std::fs::write(&self.kill, b"").unwrap();
        wait_for("the ssh gone", || !self.kill.exists());
    }

    /// Kills the running `ssh`, and every later one fails with `stderr`.
    fn cut_link(&self, stderr: &str) {
        set_rules(&self.ssh, &json!([{ "stderr": stderr, "exit": 255 }])).unwrap();
        self.drop_link();
    }

    /// The files left in the server's transfers folder.
    fn left_on_server(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![self.server.as_ref().unwrap().paths.transfers_dir()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let p = entry.path();
                if p.is_dir() { &mut stack } else { &mut found }.push(p);
            }
        }
        found
    }
}

struct Running {
    child: Child,
    lines: mpsc::Receiver<String>,
}

impl Running {
    /// Waits for a line on stderr that contains `text`.
    fn says(&self, text: &str) {
        let deadline = Instant::now() + WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) if line.contains(text) => return,
                Ok(_) => {}
                Err(e) => panic!("jidr never said {text:?}: {e}"),
            }
        }
    }

    /// Ctrl-C at a terminal: the whole process group gets it, `ssh` too.
    fn interrupt(&self) {
        let group = format!("-{}", self.child.id());
        let status = Command::new("kill")
            .args(["-s", "INT", "--", &group])
            .status()
            .unwrap();
        assert!(status.success(), "kill -s INT -- {group}: {status}");
    }

    /// Waits for the process to end: its exit code and stdout.
    fn end(mut self) -> (Option<i32>, String) {
        let deadline = Instant::now() + WITHIN;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "jidr still runs");
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut stdout = String::new();
        let mut pipe = self.child.stdout.take().unwrap();
        pipe.read_to_string(&mut stdout).unwrap();
        (status.code(), stdout)
    }

    /// [`end`](Self::end) of a `--json` command: its exit code and envelope.
    fn end_json(self) -> (Option<i32>, Value) {
        let (code, stdout) = self.end();
        let v = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{stdout:?}: {e}"));
        (code, v)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_recording_outlives_a_dropped_connection_and_is_fetched() {
    let rig = rig();
    let local = rig.path("phone.mp4");
    let running = rig.spawn(&[
        "--json",
        "phone",
        "record",
        PHONE,
        "-o",
        local.to_str().unwrap(),
    ]);
    wait_for("the recording", || rig.path("recording").exists());

    rig.drop_link();
    // It ends on the server while the laptop is away.
    std::fs::write(rig.path("rec.stop"), b"").unwrap();

    let (code, v) = running.end_json();
    assert_eq!(code, Some(0), "{v}");
    assert_eq!(v["result"]["path"], local.to_str().unwrap(), "{v}");
    assert_eq!(std::fs::read(&local).unwrap(), b"fake mp4\n");
    assert_eq!(rig.left_on_server(), Vec::<PathBuf>::new());
}

/// The Ctrl-C ends `ssh` too, so the stop meets a lost connection.
#[test]
fn ctrl_c_stops_and_fetches_the_recording_once_the_link_is_back() {
    let rig = rig();
    let local = rig.path("phone.mp4");
    let running = rig.spawn(&["phone", "record", PHONE, "-o", local.to_str().unwrap()]);
    // Printed while following the job, so Ctrl-C is handled from here on.
    running.says("physical.record Recording");
    wait_for("the recording", || rig.path("recording").exists());

    running.interrupt();

    let (code, stdout) = running.end();
    assert_eq!(code, Some(0), "{stdout}");
    assert!(stdout.contains(local.to_str().unwrap()), "{stdout}");
    assert_eq!(std::fs::read(&local).unwrap(), b"fake mp4\n");
    assert!(rig.path("rec.stop").exists(), "the phone was told to stop");
    assert_eq!(rig.left_on_server(), Vec::<PathBuf>::new());
}

#[test]
fn a_host_that_stays_away_ends_the_recording_with_a_clear_error() {
    let rig = rig();
    let local = rig.path("phone.mp4");
    let running = rig.spawn(&[
        "--json",
        "phone",
        "record",
        PHONE,
        "-o",
        local.to_str().unwrap(),
    ]);
    wait_for("the recording", || rig.path("recording").exists());

    rig.cut_link("me@mini.example: Permission denied (publickey).\n");

    let (code, v) = running.end_json();
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(v["error"]["data"]["ssh"], "auth", "{v}");
    let message = v["error"]["message"].as_str().unwrap();
    let transfers = rig.server.as_ref().unwrap().paths.transfers_dir();
    assert!(
        message.contains("may still be running on the host")
            && message.contains(transfers.to_str().unwrap()),
        "{message}"
    );
    assert!(!local.exists());
}

#[test]
fn audio_inject_outlives_a_dropped_connection() {
    let rig = rig();
    let clip = rig.path("clip.wav");
    std::fs::write(&clip, "la la la").unwrap();
    let running = rig.spawn(&["audio", "inject", "Pixel", clip.to_str().unwrap(), "--json"]);
    wait_for("the audio job", || {
        let jobs = rig.client.ok(&["--host", "mini", "jobs", "list"]);
        jobs.as_array().unwrap().len() == 1
    });

    rig.drop_link();
    std::fs::write(rig.path("audio.done"), b"").unwrap();

    let (code, v) = running.end_json();
    assert_eq!(code, Some(0), "{v}");
    assert_eq!(v["result"]["played"], "la la la", "{v}");
    assert_eq!(rig.left_on_server(), Vec::<PathBuf>::new());
}

/// The wait for a reconnect (2 minutes) doesn't stretch `--timeout`.
#[test]
fn a_boot_timeout_ends_while_the_host_is_away() {
    let rig = rig();
    rig.client.ok(&[
        "--host", "mini", "device", "create", "Pixel", "--image", "35",
    ]);
    let gate = rig.server.as_ref().unwrap().backend.gate_starts();
    let running = rig.spawn(&["--json", "device", "start", "Pixel", "--timeout", "8"]);
    wait_for("the boot job", || {
        let jobs = rig.client.ok(&["--host", "mini", "jobs", "list"]);
        jobs.as_array().unwrap().len() == 1
    });

    rig.cut_link("ssh: connect to host mini.example port 22: Connection refused\n");

    let (code, v) = running.end_json();
    assert_eq!(code, Some(5), "{v}");
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("could not be cancelled"), "{message}");
    gate.add_permits(1);
}
