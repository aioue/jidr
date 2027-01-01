//! Runs the `jidr` binary against an in-process fake daemon (`TestDaemon`).
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use jidr_daemon::testing::TestDaemon;
use serde_json::Value;

pub struct Env {
    _tmp: tempfile::TempDir,
    rt: tokio::runtime::Runtime,
    daemon: Option<TestDaemon>,
    /// `JIDR_HOME` for the CLI.
    pub home: PathBuf,
    /// Extra environment for every `jidr` this `Env` runs (`set_env`).
    envs: Vec<(String, std::ffi::OsString)>,
}

impl Env {
    pub fn new() -> Self {
        Self::with_server_flag(false)
    }

    /// Like `new`, with a daemon built with the server flag (`jidr daemon --server`).
    pub fn new_server() -> Self {
        Self::with_server_flag(true)
    }

    fn with_server_flag(server: bool) -> Self {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let daemon = rt
            .block_on(async {
                if server {
                    TestDaemon::start_in_server_mode(tmp.path()).await
                } else {
                    TestDaemon::start(tmp.path()).await
                }
            })
            .unwrap();
        let home = tmp.path().join("j");
        Self {
            _tmp: tmp,
            rt,
            daemon: Some(daemon),
            home,
            envs: Vec::new(),
        }
    }

    /// Sets an environment variable for every later `jidr` of this `Env`
    /// (`JIDR_SSH`, `JIDR_HOST`).
    pub fn set_env(&mut self, key: &str, value: impl Into<std::ffi::OsString>) {
        self.envs.retain(|(k, _)| k != key);
        self.envs.push((key.to_owned(), value.into()));
    }

    /// The fake Android Studio SDK of this daemon: its `platform-tools/adb` is
    /// a fake tool whose rules a test can replace (`set_rules`).
    pub fn studio(&self) -> &Path {
        &self.daemon.as_ref().unwrap().studio
    }

    /// Ends the daemon while a `jidr` of this `Env` may still talk to it.
    pub fn stop_daemon(&mut self) {
        if let Some(d) = self.daemon.take() {
            self.rt.block_on(d.stop());
        }
    }

    pub fn backend(&self) -> &jidr_backend::fake::FakeBackend {
        &self.daemon.as_ref().unwrap().backend
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::cargo_bin("jidr").unwrap();
        c.args(args)
            .env("JIDR_HOME", &self.home)
            // Never spawn a real daemon from tests.
            .env("JIDR_DAEMON_BIN", "/nonexistent/jidr")
            .env_remove("JIDR_RESTART_STALE")
            .env_remove("JIDR_HOST")
            .env_remove("JIDR_SSH")
            // `skill` and `uninstall` would write to the developer's own.
            .env_remove("CLAUDE_CONFIG_DIR")
            .timeout(std::time::Duration::from_secs(60));
        for (k, v) in &self.envs {
            c.env(k, v);
        }
        c
    }

    /// Starts `jidr <args>` and reads its stdout line by line while it runs.
    #[cfg(unix)]
    pub fn spawn_lines(&self, args: &[&str]) -> Lines {
        let c = self.command(args);
        let mut std = std::process::Command::new(c.get_program());
        std.args(c.get_args());
        for (k, v) in c.get_envs() {
            match v {
                Some(v) => std.env(k, v),
                None => std.env_remove(k),
            };
        }
        let mut child = std
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stdout).lines() {
                if line.map_or(true, |l| tx.send(l).is_err()) {
                    break;
                }
            }
        });
        Lines { child, lines }
    }

    /// Runs `jidr <args>` with a stdout nobody reads, as after `| head`: a
    /// pipe whose read end is closed before `jidr` starts.
    pub fn jidr_closed_stdout(&self, args: &[&str]) -> std::process::Output {
        self.jidr_closed(args, false)
    }

    /// The same, with stderr closed too when `both` (`jidr … 2>&1 | head`).
    pub fn jidr_closed(&self, args: &[&str], both: bool) -> std::process::Output {
        let c = self.command(args);
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut std = std::process::Command::new(c.get_program());
        std.args(c.get_args()).stdin(std::process::Stdio::null());
        if both {
            std.stderr(writer.try_clone().unwrap());
        } else {
            std.stderr(std::process::Stdio::piped());
        }
        std.stdout(writer);
        for (k, v) in c.get_envs() {
            match v {
                Some(v) => std.env(k, v),
                None => std.env_remove(k),
            };
        }
        let child = std.spawn().unwrap();
        let (tx, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(child.wait_with_output()));
        ended
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_else(|_| panic!("{args:?} didn't end with its stdout closed"))
            .unwrap()
    }

    /// Runs `jidr <args>` with `stdin` piped in (`jidr shell` reads it as a script).
    pub fn jidr_stdin(&self, args: &[&str], stdin: &str) -> std::process::Output {
        self.command(args).write_stdin(stdin).output().unwrap()
    }

    pub fn jidr(&self, args: &[&str]) -> std::process::Output {
        self.command(args).output().unwrap()
    }

    /// Starts `jidr <args>` with its output piped, for a test that reads it
    /// while the command still runs.
    pub fn spawn(&self, args: &[&str]) -> std::process::Child {
        self.spawn_with(args, std::process::Stdio::piped)
    }

    /// Starts `jidr <args>` for a test that ends it; its output is dropped.
    pub fn spawn_quiet(&self, args: &[&str]) -> std::process::Child {
        self.spawn_with(args, std::process::Stdio::null)
    }

    fn spawn_with(
        &self,
        args: &[&str],
        output: fn() -> std::process::Stdio,
    ) -> std::process::Child {
        let c = self.command(args);
        let mut std = std::process::Command::new(c.get_program());
        std.args(c.get_args());
        for (k, v) in c.get_envs() {
            match v {
                Some(v) => std.env(k, v),
                None => std.env_remove(k),
            };
        }
        std.stdin(std::process::Stdio::null())
            .stdout(output())
            .stderr(output())
            .spawn()
            .unwrap()
    }

    fn parse(args: &[&str], o: &std::process::Output) -> (i32, Value) {
        let stdout = String::from_utf8_lossy(&o.stdout);
        let v: Value = serde_json::from_str(stdout.lines().last().unwrap_or("null"))
            .unwrap_or_else(|e| {
                panic!(
                    "{args:?}: bad JSON {stdout:?} ({e}); stderr {}",
                    String::from_utf8_lossy(&o.stderr)
                )
            });
        assert_eq!(
            v["jidr_json"],
            1,
            "{args:?}: stdout {stdout:?} stderr {}",
            String::from_utf8_lossy(&o.stderr)
        );
        (o.status.code().unwrap_or(-1), v)
    }

    /// Runs with --json; returns (exit code, envelope).
    pub fn json(&self, args: &[&str]) -> (i32, Value) {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        Self::parse(args, &self.jidr(&all))
    }

    /// Like `json`, with `HOME` pointed somewhere else.
    pub fn json_with_home(&self, args: &[&str], home: &Path) -> (i32, Value) {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        Self::parse(
            args,
            &self.command(&all).env("HOME", home).output().unwrap(),
        )
    }

    pub fn ok(&self, args: &[&str]) -> Value {
        let (code, v) = self.json(args);
        assert_eq!(code, 0, "{args:?} → {v}");
        assert_eq!(v["ok"], true);
        v["result"].clone()
    }

    pub fn fail(&self, args: &[&str], exit: i32) -> Value {
        let (code, v) = self.json(args);
        assert_eq!(code, exit, "{args:?} → {v}");
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["exit_code"], exit);
        v["error"].clone()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.stop_daemon();
    }
}

/// A running `jidr` ([`Env::spawn_lines`]), killed when dropped.
#[cfg(unix)]
pub struct Lines {
    child: std::process::Child,
    lines: std::sync::mpsc::Receiver<String>,
}

#[cfg(unix)]
impl Lines {
    /// Waits for the next line that contains `text`.
    pub fn says(&self, text: &str) {
        let within = std::time::Duration::from_secs(20);
        loop {
            match self.lines.recv_timeout(within) {
                Ok(line) if line.contains(text) => return,
                Ok(_) => {}
                Err(e) => panic!("jidr never said {text:?}: {e}"),
            }
        }
    }

    /// Ctrl-C.
    pub fn interrupt(&self) {
        let pid = self.child.id().to_string();
        let status = std::process::Command::new("kill")
            .args(["-s", "INT", &pid])
            .status()
            .unwrap();
        assert!(status.success(), "kill -s INT {pid}: {status}");
    }

    pub fn wait(&mut self) -> std::process::ExitStatus {
        self.child.wait().unwrap()
    }
}

#[cfg(unix)]
impl Drop for Lines {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
