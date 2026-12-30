//! Commands that move files or follow a job on a remote host, also through a
//! dropped ssh connection (#170): `phone record`, `audio inject`, `device
//! start --timeout`, `gps route`, `screenshot` and `root module install`
//! (#168), and `logcat -f`. The laptop's `jidr` reaches a `TestDaemon` over a fake `ssh`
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
use jidr_core::provider::{CallCtx, CommandProvider, CommandSpec, DeviceParams, parse_params};
use jidr_core::{Endpoint, JidrError, JidrResult};
use jidr_daemon::testing::TestDaemon;
use jidr_testkit::{Call, FakeSsh, Reply, install_fake_fn, install_fake_ssh, set_rules};
use jidr_widgets::gps;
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

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake";

/// Stand-ins for the commands of #168, which need an emulator, with the real
/// ones' specs and param types. A route plays until `gps.route_stop` or
/// `route.done`; every call is logged as `<method> <params>` in `calls`.
struct FakeDevice {
    dir: PathBuf,
}

#[async_trait::async_trait]
impl CommandProvider for FakeDevice {
    fn name(&self) -> &str {
        "fake-device"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        let root = jidr_root::provider().commands();
        jidr_widgets::gps::specs()
            .into_iter()
            .chain(jidr_widgets::media::specs())
            .chain(root)
            .filter(|s| {
                s.id.starts_with("gps.")
                    || ["media.screenshot", "root.module.install"].contains(&s.id.as_str())
            })
            .collect()
    }

    async fn call(&self, ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value> {
        use std::io::Write as _;
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("calls"))
            .unwrap();
        writeln!(log, "{method} {params}").unwrap();
        let read = |p: &Path| {
            std::fs::read_to_string(p).map_err(|e| JidrError::usage(format!("{p:?}: {e}")))
        };
        match method {
            "gps.set" => {
                let p: gps::SetParams = parse_params(params)?;
                Ok(json!({ "latitude": p.latitude, "longitude": p.longitude }))
            }
            "gps.route" => {
                let p: gps::RouteParams = parse_params(params)?;
                let track = read(&p.path)?;
                // Still reading a long track, until a stop has come too early.
                while self.dir.join("route.slow").exists() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                ctx.report(None, "Playing");
                let stop = self.dir.join("route.stop");
                while !stop.exists() && !self.dir.join("route.done").exists() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let done = if stop.exists() { 4_100.0 } else { 10_800.0 };
                Ok(json!({ "distance_m": done, "total_m": 10_800.0, "laps": 0, "track": track }))
            }
            "gps.route_control" => {
                let p: gps::ControlParams = parse_params(params)?;
                Ok(json!({ "speed": p.speed.unwrap_or(1.0), "paused": p.paused == Some(true) }))
            }
            "gps.route_stop" => {
                let _: DeviceParams = parse_params(params)?;
                // Too early: there is no route to stop yet.
                if std::fs::remove_file(self.dir.join("route.slow")).is_ok() {
                    return Ok(json!({ "stopped": false }));
                }
                std::fs::write(self.dir.join("route.stop"), b"").unwrap();
                Ok(json!({ "stopped": true }))
            }
            "media.screenshot" => {
                let p: jidr_widgets::media::ShotParams = parse_params(params)?;
                let path = p.path.ok_or_else(|| JidrError::usage("no path"))?;
                std::fs::write(&path, PNG).unwrap();
                Ok(json!({ "path": path, "width": 1080, "height": 2400 }))
            }
            "root.module.install" => {
                let p: jidr_root::ModuleInstallParams = parse_params(params)?;
                ctx.report(None, "Rebooting");
                let id = read(&p.path)?;
                Ok(
                    json!({ "installed": true, "module": { "id": id, "version": "v2" }, "note": null }),
                )
            }
            _ => Err(JidrError::usage(format!("unknown method {method}"))),
        }
    }
}

/// adb with one phone. `screenrecord` runs from when it creates `recording`
/// until `rec.stop` exists, which `pkill` creates.
fn adb(dir: &Path, call: &Call, reply: &mut Reply) -> i32 {
    match (call.arg(0), call.arg(1)) {
        ("devices", _) if dir.join("unplugged").exists() => {
            reply.out("List of devices attached\n\n");
        }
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
        // Each follow logs its arguments, then runs until its reader is gone.
        ("logcat", _) => {
            let args = call.args.join(" ");
            let (_, args) = args.split_once("logcat ").unwrap();
            reply.out(format!("follow {args}\n"));
            reply.wait(WITHIN);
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
        let _ = std::fs::write(self.path("route.done"), b"");
        let _ = std::fs::remove_file(self.path("route.slow"));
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

/// A stand-in for `media.record`, which needs an emulator: it writes the
/// recording at once.
struct FakeMovie;

#[async_trait::async_trait]
impl CommandProvider for FakeMovie {
    fn name(&self) -> &str {
        "movie"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new::<Value>("media.record", "Records")
                .long_running()
                .path_out("path"),
        ]
    }

    async fn call(&self, _: &CallCtx, _: &str, params: Value) -> JidrResult<Value> {
        let path = params["path"].as_str().unwrap_or_default();
        std::fs::write(path, "new mp4").map_err(|e| JidrError::usage(e.to_string()))?;
        Ok(json!({ "path": path, "seconds": 1.0 }))
    }
}

fn rig() -> Rig {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let audio = FakeAudio {
        done: tmp.path().join("audio.done"),
    };
    let device = FakeDevice {
        dir: tmp.path().to_owned(),
    };
    let server = rt
        .block_on(TestDaemon::start_with_providers(
            tmp.path(),
            vec![Arc::new(audio), Arc::new(device), Arc::new(FakeMovie)],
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

    /// Runs `jidr <args>` on the server itself, with no host involved.
    fn on_server(&self, args: &[&str]) -> std::process::Output {
        Command::new(JIDR)
            .args(args)
            .env("JIDR_HOME", self.path("j"))
            .env("JIDR_DAEMON_BIN", "/nonexistent/jidr")
            .env_remove("JIDR_HOST")
            .env_remove("JIDR_RESTART_STALE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// The params of the last call of `method` that reached the server.
    fn last_call(&self, method: &str) -> Value {
        let calls = std::fs::read_to_string(self.path("calls")).unwrap_or_default();
        let line = calls
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix(&format!("{method} ")))
            .unwrap_or_else(|| panic!("no {method} in {calls}"));
        serde_json::from_str(line).unwrap()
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

    /// Its stdout, line by line as it comes.
    fn stdout_lines(&mut self) -> mpsc::Receiver<String> {
        let stdout = self.child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        lines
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

/// As on this machine, `record -o` doesn't replace an existing file.
#[test]
fn a_recording_on_a_host_does_not_overwrite_a_local_file() {
    let rig = rig();
    let local = rig.path("demo.mp4");
    std::fs::write(&local, "old").unwrap();
    let running = rig.spawn(&["--json", "record", "Pixel", "-o", local.to_str().unwrap()]);

    let (code, v) = running.end_json();
    assert_eq!(code, Some(2), "{v}");
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.ends_with("demo.mp4 already exists"), "{message}");
    assert_eq!(std::fs::read(&local).unwrap(), b"old");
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

/// Runs `args` on the server itself: exit 0, and stdout.
fn local_text(rig: &Rig, args: &[&str]) -> String {
    let out = rig.on_server(args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{args:?}: {stderr}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_screenshot_is_saved_here_and_downloaded_from_a_host() {
    let rig = rig();
    let local = rig.path("local.png");
    let text = local_text(
        &rig,
        &["screenshot", "Pixel", "-o", local.to_str().unwrap()],
    );
    assert_eq!(text.trim(), format!("Saved {}.", local.display()));
    assert_eq!(std::fs::read(&local).unwrap(), PNG);

    // `host/device` and `--host` both download the server's file.
    let shot = rig.path("shot.png");
    let shot_arg = shot.to_str().unwrap();
    for args in [
        &["screenshot", "mini/Pixel", "--output", shot_arg][..],
        &["--host", "mini", "screenshot", "Pixel", "-o", shot_arg],
    ] {
        let v = rig.client.ok(args);
        assert_eq!(v["path"], shot_arg, "{v}");
        assert_eq!(std::fs::read(&shot).unwrap(), PNG);
        std::fs::remove_file(&shot).unwrap();
        let sent = rig.last_call("media.screenshot");
        assert_eq!(sent["device"], "Pixel", "{sent}");
        assert_ne!(sent["path"], shot_arg, "a path in the transfers folder");
    }
    assert_eq!(rig.left_on_server(), Vec::<PathBuf>::new());
}

#[test]
fn a_root_module_is_installed_here_and_uploaded_to_a_host() {
    let rig = rig();
    // The command locks its device, so the daemon has to know it.
    local_text(&rig, &["device", "create", "Pixel", "--image", "35"]);
    let zip = rig.path("module.zip");
    std::fs::write(&zip, "zygisk_lsposed").unwrap();
    let zip_arg = zip.to_str().unwrap();

    let text = local_text(&rig, &["root", "module", "install", "Pixel", zip_arg]);
    assert!(
        text.starts_with("Installed the Magisk module zygisk_lsposed v2 on Pixel;"),
        "{text}"
    );
    assert_eq!(rig.last_call("root.module.install")["path"], zip_arg);

    let v = rig
        .client
        .ok(&["root", "module", "install", "mini/Pixel", zip_arg]);
    assert_eq!(v["module"]["id"], "zygisk_lsposed", "{v}");
    let sent = rig.last_call("root.module.install");
    assert_eq!(sent["device"], "Pixel", "{sent}");
    assert_ne!(sent["path"], zip_arg, "a path in the transfers folder");
    assert_eq!(rig.left_on_server(), Vec::<PathBuf>::new());
}

#[test]
fn a_location_is_set_and_a_route_is_controlled() {
    let rig = rig();
    let text = local_text(&rig, &["gps", "set", "Pixel", "-33.86", "151.2"]);
    assert_eq!(text.trim(), "Location set to -33.86, 151.2.");

    rig.client.ok(&[
        "gps",
        "set",
        "mini/Pixel",
        "32.9",
        "13.1",
        "--altitude",
        "80",
    ]);
    assert_eq!(
        rig.last_call("gps.set"),
        json!({ "device": "Pixel", "latitude": 32.9, "longitude": 13.1, "altitude": 80.0 })
    );

    for (args, sent) in [
        (
            &["gps", "pause", "mini/Pixel"][..],
            json!({ "paused": true }),
        ),
        (&["gps", "resume", "mini/Pixel"], json!({ "paused": false })),
        (
            &["gps", "speed", "mini/Pixel", "4"],
            json!({ "speed": 4.0 }),
        ),
    ] {
        rig.client.ok(args);
        let mut want = sent;
        want["device"] = json!("Pixel");
        assert_eq!(rig.last_call("gps.route_control"), want, "{args:?}");
    }
    assert_eq!(
        rig.client.ok(&["gps", "stop", "mini/Pixel"])["stopped"],
        true
    );
}

#[test]
fn a_route_outlives_a_dropped_connection() {
    let rig = rig();
    let gpx = rig.path("run.gpx");
    std::fs::write(&gpx, "<gpx/>").unwrap();
    let gpx_arg = gpx.to_str().unwrap();
    let running = rig.spawn(&["--json", "gps", "route", "Pixel", gpx_arg, "--speed", "2"]);
    wait_for("the route", || rig.path("calls").exists());

    rig.drop_link();
    std::fs::write(rig.path("route.done"), b"").unwrap();

    let (code, v) = running.end_json();
    assert_eq!(code, Some(0), "{v}");
    assert_eq!(v["result"]["track"], "<gpx/>", "{v}");
    let sent = rig.last_call("gps.route");
    assert_eq!(
        (&sent["speed"], &sent["loop"]),
        (&json!(2.0), &json!(false))
    );
    assert_eq!(rig.left_on_server(), Vec::<PathBuf>::new());
}

/// The Ctrl-C ends `ssh` too, so the stop meets a lost connection.
#[test]
fn ctrl_c_stops_the_route_on_the_host() {
    let rig = rig();
    let kml = rig.path("run.kml");
    std::fs::write(&kml, "<kml/>").unwrap();
    let running = rig.spawn(&["gps", "route", "Pixel", kml.to_str().unwrap(), "--loop"]);
    // Printed while following the job, so Ctrl-C is handled from here on.
    running.says("gps.route Playing");

    running.interrupt();

    let (code, stdout) = running.end();
    assert_eq!(code, Some(0), "{stdout}");
    assert_eq!(stdout.trim(), "The route stopped at 4.1 of 10.8 km.");
    assert!(
        rig.path("route.stop").exists(),
        "the route was told to stop"
    );
    assert_eq!(rig.left_on_server(), Vec::<PathBuf>::new());
}

/// Regression: `jidr shell` took the Ctrl-C and left the route playing.
#[test]
fn ctrl_c_in_jidr_shell_stops_the_route_too() {
    let rig = rig();
    let kml = rig.path("run.kml");
    std::fs::write(&kml, "<kml/>").unwrap();
    let script = rig.path("route.jidr");
    let line = format!("gps route mini/Pixel '{}' --loop\n", kml.display());
    std::fs::write(&script, line).unwrap();
    let running = rig.spawn(&["shell", script.to_str().unwrap()]);
    running.says("gps.route Playing");

    running.interrupt();

    let (code, stdout) = running.end();
    assert_eq!(code, Some(0), "{stdout}");
    assert_eq!(stdout.trim(), "The route stopped at 4.1 of 10.8 km.");
}

/// A Ctrl-C right after the start comes before the route can be stopped: it
/// is stopped as soon as it can be.
#[test]
fn ctrl_c_stops_a_route_that_is_still_being_read() {
    let rig = rig();
    let kml = rig.path("run.kml");
    std::fs::write(&kml, "<kml/>").unwrap();
    std::fs::write(rig.path("route.slow"), b"").unwrap();
    let running = rig.spawn(&["gps", "route", "Pixel", kml.to_str().unwrap(), "--loop"]);
    running.says("Playing the route on Pixel");

    running.interrupt();

    let (code, stdout) = running.end();
    assert_eq!(code, Some(0), "{stdout}");
    assert_eq!(stdout.trim(), "The route stopped at 4.1 of 10.8 km.");
}

#[test]
fn a_route_without_waiting_prints_its_job() {
    let rig = rig();
    let gpx = rig.path("run.gpx");
    std::fs::write(&gpx, "<gpx/>").unwrap();
    let args = ["gps", "route", "Pixel", gpx.to_str().unwrap(), "--no-wait"];
    let text = local_text(&rig, &args);
    assert!(
        text.starts_with("Route job ") && text.contains("`jidr gps stop Pixel`"),
        "{text}"
    );
}

/// Regression: after a dropped connection `logcat -f` ran on and never printed
/// another line, because the follow had ended with the old connection.
#[test]
fn a_followed_log_goes_on_after_a_dropped_connection() {
    let rig = rig();
    let mut running = rig.spawn(&["phone", "logcat", PHONE, "-f", "-n", "5"]);
    let lines = running.stdout_lines();
    assert_eq!(
        lines.recv_timeout(WITHIN).as_deref(),
        Ok("follow -v threadtime -T 5")
    );

    // Twice: every reconnect needs it.
    for _ in 0..2 {
        rig.drop_link();
        // Only the last line again, not the five or the whole buffer.
        assert_eq!(
            lines.recv_timeout(WITHIN).as_deref(),
            Ok("follow -v threadtime -T 1")
        );
        running.says("may be missing");
    }

    running.interrupt();
    let status = running.child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
}

/// The phone is unplugged while the host is away: an error, not silence.
#[test]
fn a_followed_log_ends_when_the_phone_is_gone_after_a_reconnect() {
    let rig = rig();
    let mut running = rig.spawn(&["--json", "phone", "logcat", PHONE, "-f"]);
    let lines = running.stdout_lines();
    lines.recv_timeout(WITHIN).unwrap();

    std::fs::write(rig.path("unplugged"), b"").unwrap();
    rig.drop_link();

    let last = lines.recv_timeout(WITHIN).unwrap();
    let v: Value = serde_json::from_str(&last).unwrap();
    assert_eq!(v["error"]["code"], "not_found", "{v}");
    let status = running.child.wait().unwrap();
    assert_eq!(status.code(), Some(3));
}
