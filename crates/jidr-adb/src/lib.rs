//! Async wrapper around the `adb` binary: devices, shell, install, push/pull,
//! logcat, root/unroot, connect. Errors map to Jidr error codes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use jidr_core::process::NoConsole;
use jidr_core::{ErrorCode, JidrError, JidrResult};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};

pub mod physical;

/// Default timeout for one adb invocation.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// `uiautomator dump`'s error while no window has an accessibility root yet,
/// for example just after a switch to the launcher.
const NULL_ROOT: &str = "null root node returned by UiTestAutomationBridge";
/// `uiautomator dump`'s error when the screen wasn't still for 1 s within the
/// 10 s it waits, for example while the launcher animates after Home.
const NOT_IDLE: &str = "could not get idle state";
/// How often [`Adb::ui_dump`] tries again after [`NULL_ROOT`].
const NULL_ROOT_RETRIES: usize = 4;
/// The same after [`NOT_IDLE`]: fewer, as each of those takes over 10 s and a
/// screen that never stops (a video) fails them all.
const NOT_IDLE_RETRIES: usize = 2;
/// The pause before each of those retries.
const DUMP_RETRY_PAUSE: Duration = Duration::from_millis(500);

/// How much of a followed `adb logcat`'s stderr is kept, in bytes.
const STDERR_KEPT: u64 = 4096;

/// One lock per serial for [`Adb::ui_dump`]: a device runs one `uiautomator`
/// at a time and kills the other, and dumps share a file on the device.
/// Process-wide, because every caller builds its own [`Adb`].
static UI_DUMPS: LazyLock<Mutex<HashMap<Option<String>, Turn>>> = LazyLock::new(Mutex::default);
/// Held by the dump whose turn it is.
type Turn = Arc<tokio::sync::Mutex<()>>;

#[derive(Debug, Clone)]
pub struct Adb {
    bin: PathBuf,
    serial: Option<String>,
    timeout: Duration,
}

/// Captured result of one adb run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.status == Some(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DeviceEntry {
    pub serial: String,
    /// `device`, `offline`, `unauthorized`, `recovery`, …
    pub state: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InstallOptions {
    /// `-r`: replace an installed app. When false, `-R` refuses to: Android 9
    /// and later replace by default, so leaving `-r` out isn't enough. Android
    /// 8.1 and older don't know `-R`, and refuse without it.
    pub replace: bool,
    /// `-g`: grant all runtime permissions.
    pub grant_permissions: bool,
    /// `-d`: allow version downgrade.
    pub downgrade: bool,
}

/// Why an install failed, for the UI's signature-mismatch prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InstallFailure {
    /// e.g. `INSTALL_FAILED_UPDATE_INCOMPATIBLE`.
    pub reason: String,
    /// True when uninstalling the existing app would let the install succeed.
    pub signature_mismatch: bool,
    /// Android's explanation after the code, when it gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Adb {
    pub fn new(bin: impl Into<PathBuf>) -> Self {
        Self {
            bin: bin.into(),
            serial: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// The same adb, targeting one device (`-s <serial>`).
    pub fn device(&self, serial: impl Into<String>) -> Self {
        Self {
            serial: Some(serial.into()),
            ..self.clone()
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn serial(&self) -> Option<&str> {
        self.serial.as_deref()
    }

    pub fn bin(&self) -> &Path {
        &self.bin
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.no_console();
        if let Some(s) = &self.serial {
            cmd.arg("-s").arg(s);
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }

    /// Starts adb without waiting for it (`shell screenrecord …`); the
    /// child is killed when dropped.
    pub fn spawn(&self, args: &[&str]) -> JidrResult<Child> {
        self.command(args)
            .spawn()
            .map_err(|e| JidrError::sdk(format!("cannot run adb at {}: {e}", self.bin.display())))
    }

    /// Like [`spawn`](Self::spawn), with a piped stdin to feed a long-lived
    /// guest command (`shell hid -`). Closing it ends the command.
    pub fn spawn_with_stdin(&self, args: &[&str]) -> JidrResult<Child> {
        self.command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|e| JidrError::sdk(format!("cannot run adb at {}: {e}", self.bin.display())))
    }

    /// Runs adb until it exits or the timeout passes.
    async fn wait(&self, args: &[&str]) -> JidrResult<std::process::Output> {
        let child = self.spawn(args)?;
        tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| {
                JidrError::unexpected(format!(
                    "adb {} timed out after {} s",
                    args.join(" "),
                    self.timeout.as_secs()
                ))
            })?
            .map_err(|e| JidrError::unexpected(format!("adb {}: {e}", args.join(" "))))
    }

    /// Runs adb and returns its output, whatever the exit status.
    pub async fn raw(&self, args: &[&str]) -> JidrResult<Output> {
        let out = self.wait(args).await?;
        Ok(Output {
            status: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    /// Runs adb and fails unless it exits 0.
    pub async fn run(&self, args: &[&str]) -> JidrResult<Output> {
        let out = self.raw(args).await?;
        if out.success() {
            Ok(out)
        } else {
            Err(self.classify(args, &out))
        }
    }

    /// Maps adb's error text to a Jidr error code.
    fn classify(&self, args: &[&str], out: &Output) -> JidrError {
        let text = format!("{}{}", out.stderr, out.stdout);
        let msg = text.trim();
        let code = if msg.contains("not found") && msg.contains("device")
            || msg.contains("no devices/emulators found")
        {
            ErrorCode::NotFound
        } else if msg.contains("device offline") || msg.contains("device still authorizing") {
            ErrorCode::Busy
        } else {
            ErrorCode::Sdk
        };
        JidrError::new(code, format!("adb {} failed: {msg}", args.join(" ")))
            .with_data(serde_json::json!({"status": out.status, "serial": self.serial}))
    }

    pub async fn version(&self) -> JidrResult<String> {
        let out = self.run(&["version"]).await?;
        Ok(out.stdout.lines().next().unwrap_or_default().to_string())
    }

    /// `adb devices -l`: serials, states and the `usb:`/`model:` fields.
    pub async fn devices_long(&self) -> JidrResult<Vec<physical::LongEntry>> {
        let out = self.run(&["devices", "-l"]).await?;
        Ok(physical::parse_devices_long(&out.stdout))
    }

    /// Runs adb and returns its stdout as bytes (`exec-out screencap -p`),
    /// failing unless it exits 0.
    pub async fn exec_out(&self, args: &[&str]) -> JidrResult<Vec<u8>> {
        let mut all = vec!["exec-out"];
        all.extend_from_slice(args);
        let out = self.wait(&all).await?;
        if out.status.success() {
            return Ok(out.stdout);
        }
        Err(self.classify(
            &all,
            &Output {
                status: out.status.code(),
                stdout: String::new(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            },
        ))
    }

    /// `adb exec-out screencap -p`: the screen as a PNG.
    pub async fn screencap_png(&self) -> JidrResult<Vec<u8>> {
        let png = self.exec_out(&["screencap", "-p"]).await?;
        if !png.starts_with(b"\x89PNG") {
            return Err(JidrError::unexpected(format!(
                "screencap gave no PNG: {}",
                String::from_utf8_lossy(&png[..png.len().min(200)]).trim()
            )));
        }
        Ok(png)
    }

    /// The screen size in device pixels with the current rotation applied
    /// (`wm size`, then the default display's rotation from the window
    /// manager): the space `input tap` and screenshots use.
    pub async fn screen_size(&self) -> JidrResult<(u32, u32)> {
        Ok(self.screen().await?.0)
    }

    /// [`screen_size`](Self::screen_size) and the rotation it has applied, in
    /// quarter turns (`ROTATION_90` is 1); `None` when Android doesn't say.
    pub async fn screen(&self) -> JidrResult<((u32, u32), Option<u8>)> {
        let wm = self.shell("wm size").await?;
        let (w, h) = parse_wm_size(&wm).ok_or_else(|| {
            JidrError::unexpected(format!("can't read the screen size from {:?}", wm.trim()))
        })?;
        // grep on the device: the whole dump is long.
        let window = self
            .shell("dumpsys window displays | grep -E 'Display: mDisplayId=|mCurrentRotation=|mRotation='")
            .await
            .unwrap_or_default();
        let quarter = match window_rotation(&window) {
            Some(quarter) => Some(quarter),
            // A window manager that doesn't say: the input dispatcher's
            // `SurfaceOrientation` (gone on API 37).
            None => surface_orientation(
                &self
                    .shell("dumpsys input | grep -m1 SurfaceOrientation")
                    .await
                    .unwrap_or_default(),
            ),
        };
        let turned = quarter.is_some_and(|q| q % 2 == 1);
        let size = if turned { (h, w) } else { (w, h) };
        Ok((size, quarter))
    }

    /// The UI hierarchy as uiautomator XML, dumped to `file` on the device
    /// and read back. While no window has an accessibility root yet, or the
    /// screen keeps changing, it tries again a few times, all within this
    /// adb's timeout; any other failure is returned at once. Dumps of one
    /// device take turns: one that waits longer than the timeout for its turn
    /// is `busy`.
    pub async fn ui_dump(&self, file: &str) -> JidrResult<String> {
        let lock = UI_DUMPS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(self.serial.clone())
            .or_default()
            .clone();
        let _turn = tokio::time::timeout(self.timeout, lock.lock())
            .await
            .map_err(|_| {
                JidrError::busy(format!(
                    "another UI dump of this device didn't finish within {} s",
                    self.timeout.as_secs()
                ))
            })?;
        let start = tokio::time::Instant::now();
        let first = match self.ui_dump_once(file).await {
            Err(e) if dump_retries(&e) > 0 => e,
            result => return result,
        };
        let retries = async {
            for _ in 0..dump_retries(&first) {
                tokio::time::sleep(DUMP_RETRY_PAUSE).await;
                match self.ui_dump_once(file).await {
                    Err(e) if dump_retries(&e) > 0 => {}
                    result => return Some(result),
                }
            }
            None
        };
        match tokio::time::timeout_at(start + self.timeout, retries).await {
            Ok(Some(result)) => result,
            Ok(None) | Err(_) => Err(first),
        }
    }

    async fn ui_dump_once(&self, file: &str) -> JidrResult<String> {
        let f = shell_quote(file);
        // uiautomator can exit 0 when it fails, so without the `rm` a
        // failed dump would return the previous one.
        let out = self
            .shell(&format!(
                "rm -f {f} && uiautomator dump {f} >/dev/null && cat {f}"
            ))
            .await?;
        ui_hierarchy(&out).ok_or_else(|| {
            JidrError::unexpected(format!("uiautomator gave no hierarchy: {}", out.trim()))
        })
    }

    /// `adb track-devices -l`: one frame of `devices -l` lines per change,
    /// the first at once. Ends when the adb server goes away; dropping it
    /// kills the process.
    pub fn track_devices(&self) -> JidrResult<TrackStream> {
        let mut child = self
            .command(&["track-devices", "-l"])
            .spawn()
            .map_err(|e| JidrError::sdk(format!("cannot run adb track-devices: {e}")))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| JidrError::unexpected("adb track-devices has no stdout"))?;
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match stdout.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
                let Some(frames) = physical::take_frames(&mut buf) else {
                    break;
                };
                for f in frames {
                    if tx.send(physical::parse_devices_long(&f)).await.is_err() {
                        return;
                    }
                }
            }
        });
        Ok(TrackStream {
            _child: child,
            frames: rx,
        })
    }

    pub async fn devices(&self) -> JidrResult<Vec<DeviceEntry>> {
        let out = self.run(&["devices"]).await?;
        Ok(parse_devices(&out.stdout))
    }

    /// Runs a shell command and returns `(exit code, stdout)`. adb's shell
    /// protocol v2 propagates the remote exit code.
    pub async fn shell_status(&self, cmd: &str) -> JidrResult<(i32, String)> {
        let out = self.raw(&["shell", cmd]).await?;
        if out.status.is_none()
            || out.stderr.contains("error: device")
            || out.stderr.contains("no devices")
        {
            return Err(self.classify(&["shell", cmd], &out));
        }
        Ok((out.status.unwrap_or(-1), out.stdout))
    }

    /// Runs a shell command; non-zero exit is an error.
    pub async fn shell(&self, cmd: &str) -> JidrResult<String> {
        let out = self.run(&["shell", cmd]).await?;
        Ok(out.stdout)
    }

    pub async fn getprop(&self, name: &str) -> JidrResult<String> {
        Ok(self
            .shell(&format!("getprop {name}"))
            .await?
            .trim()
            .to_string())
    }

    /// Installs an APK. A rejected install returns `sdk` with an
    /// [`InstallFailure`] in `data`.
    pub async fn install(&self, apk: &Path, opts: InstallOptions) -> JidrResult<()> {
        self.install_with_splits(apk, &[], opts).await
    }

    /// Installs an app made of a base APK and its split APKs in one session
    /// (`install-multiple`): Android refuses a base that needs splits when it
    /// comes alone. Without splits this is a plain `install`.
    pub async fn install_with_splits(
        &self,
        apk: &Path,
        splits: &[PathBuf],
        opts: InstallOptions,
    ) -> JidrResult<()> {
        let files: Vec<_> = std::iter::once(apk)
            .chain(splits.iter().map(PathBuf::as_path))
            .map(Path::to_string_lossy)
            .collect();
        let mut args = vec![if splits.is_empty() {
            "install"
        } else {
            "install-multiple"
        }];
        args.push(if opts.replace { "-r" } else { "-R" });
        if opts.grant_permissions {
            args.push("-g");
        }
        if opts.downgrade {
            args.push("-d");
        }
        args.extend(files.iter().map(|f| f.as_ref()));
        let mut out = self.raw(&args).await?;
        let printed = |out: &Output| format!("{}\n{}", out.stdout, out.stderr);
        let mut text = printed(&out);
        if !opts.replace && text.contains("Unknown option") && text.contains("-R") {
            // Android 8.1 and older: not replacing is their default.
            args.retain(|a| *a != "-R");
            out = self.raw(&args).await?;
            text = printed(&out);
        }
        if out.success() && text.contains("Success") {
            return Ok(());
        }
        match parse_install_failure(&text) {
            Some(f) => {
                let help = if f.reason == "INSTALL_FAILED_MISSING_SPLIT" {
                    " (the app is made of split APKs: install the base APK together with its splits)"
                } else {
                    ""
                };
                let detail = f
                    .detail
                    .as_ref()
                    .map_or(String::new(), |d| format!(": {d}"));
                Err(
                    JidrError::sdk(format!("install failed: {}{detail}{help}", f.reason))
                        .with_data(serde_json::to_value(&f).unwrap_or_default()),
                )
            }
            None => Err(self.classify(&args, &out)),
        }
    }

    pub async fn uninstall(&self, package: &str) -> JidrResult<()> {
        let out = self.run(&["uninstall", package]).await?;
        if out.stdout.contains("Success") {
            Ok(())
        } else {
            Err(JidrError::sdk(format!(
                "uninstall {package}: {}",
                out.stdout.trim()
            )))
        }
    }

    pub async fn push(&self, local: &Path, remote: &str) -> JidrResult<()> {
        self.run(&["push", &local.to_string_lossy(), remote])
            .await
            .map(|_| ())
    }

    /// Copies several local files or folders into one existing device
    /// folder in one `adb push a b c dir/`, like `cp -r`: a folder lands as
    /// `dir/<its name>`, merged with what is there. `newer_only` (`--sync`)
    /// skips files the device has at least as new; adb keeps modification
    /// times.
    pub async fn push_many(
        &self,
        locals: &[PathBuf],
        remote_dir: &str,
        newer_only: bool,
    ) -> JidrResult<()> {
        let locals: Vec<String> = locals
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let mut args = vec!["push"];
        if newer_only {
            args.push("--sync");
        }
        args.extend(locals.iter().map(String::as_str));
        args.push(remote_dir);
        self.run(&args).await.map(|_| ())
    }

    pub async fn pull(&self, remote: &str, local: &Path) -> JidrResult<()> {
        self.run(&["pull", remote, &local.to_string_lossy()])
            .await
            .map(|_| ())
    }

    /// `logcat -d` with extra filter args.
    pub async fn logcat_dump(&self, args: &[&str]) -> JidrResult<String> {
        let mut all = vec!["logcat", "-d"];
        all.extend_from_slice(args);
        Ok(self.run(&all).await?.stdout)
    }

    pub async fn logcat_clear(&self) -> JidrResult<()> {
        self.run(&["logcat", "-c"]).await.map(|_| ())
    }

    /// Follows logcat; lines arrive on the returned receiver until the child
    /// exits or the receiver is dropped (which kills the child).
    pub fn logcat_follow(&self, args: &[&str]) -> JidrResult<LogcatStream> {
        let mut all = vec!["logcat"];
        all.extend_from_slice(args);
        let mut child = self
            .command(&all)
            .spawn()
            .map_err(|e| JidrError::sdk(format!("cannot run adb logcat: {e}")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| JidrError::unexpected("adb logcat has no stdout"))?;
        let stderr = child.stderr.take();
        let said = tokio::spawn(async move {
            let mut said = Vec::new();
            if let Some(mut e) = stderr {
                // Read to the end, or adb would wait on a full pipe; the
                // start says why it failed.
                let _ = (&mut e).take(STDERR_KEPT).read_to_end(&mut said).await;
                let _ = tokio::io::copy(&mut e, &mut tokio::io::sink()).await;
            }
            String::from_utf8_lossy(&said).trim().to_string()
        });
        let (tx, rx) = tokio::sync::mpsc::channel(1024);
        tokio::spawn(async move {
            // Not `lines()`: it ends at a line that isn't UTF-8, and Android
            // logs whatever bytes an app writes.
            let mut stdout = BufReader::new(stdout);
            let mut line = Vec::new();
            while matches!(stdout.read_until(b'\n', &mut line).await, Ok(n) if n > 0) {
                let end = line.strip_suffix(b"\n").unwrap_or(&line);
                let end = end.strip_suffix(b"\r").unwrap_or(end);
                let text = String::from_utf8_lossy(end).into_owned();
                if tx.send(text).await.is_err() {
                    break;
                }
                line.clear();
            }
        });
        Ok(LogcatStream {
            child,
            lines: rx,
            said,
        })
    }

    /// Flushes the guest's page cache to its disks (`sync`). Run it before
    /// anything that ends the VM without a guest shutdown (the emulator's
    /// `Shutdown` VM state, a kill, a cold boot): writes Android only cached,
    /// such as a `settings put`, are otherwise lost (#79).
    pub async fn sync(&self) -> JidrResult<()> {
        self.shell("sync").await.map(drop)
    }

    /// `adb root`. Images that don't allow it ("production builds") fail
    /// with `root_failed`.
    pub async fn root(&self) -> JidrResult<()> {
        self.adbd_mode("root", "restarting adbd as root", "already running as root")
            .await
    }

    pub async fn unroot(&self) -> JidrResult<()> {
        self.adbd_mode(
            "unroot",
            "restarting adbd as non root",
            "not running as root",
        )
        .await
    }

    async fn adbd_mode(&self, verb: &str, restarted: &str, already: &str) -> JidrResult<()> {
        let out = self.raw(&[verb]).await?;
        let text = format!("{}{}", out.stdout, out.stderr);
        if text.contains(restarted) || text.contains(already) {
            return Ok(());
        }
        if text.contains("cannot run as root") || text.contains("production builds") {
            return Err(JidrError::root_failed(format!(
                "adb {verb}: {}",
                text.trim()
            )));
        }
        if out.success() {
            return Ok(());
        }
        Err(self.classify(&[verb], &out))
    }

    /// `adb connect host:port` (needed past the ~16 instances adb scans, D9).
    pub async fn connect(&self, addr: &str) -> JidrResult<()> {
        let out = self.raw(&["connect", addr]).await?;
        if out.stdout.contains("connected to") {
            Ok(())
        } else {
            Err(JidrError::sdk(format!(
                "adb connect {addr}: {}",
                out.stdout.trim()
            )))
        }
    }

    /// Waits until `adb -s <serial>` reports `device`.
    pub async fn wait_for_device(&self, timeout: Duration) -> JidrResult<()> {
        let serial = self
            .serial
            .clone()
            .ok_or_else(|| JidrError::usage("wait_for_device needs a serial"))?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let base = Adb {
                serial: None,
                ..self.clone()
            };
            if base
                .devices()
                .await?
                .iter()
                .any(|d| d.serial == serial && d.state == "device")
            {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(JidrError::boot_timeout(format!(
                    "{serial} did not come online"
                )));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

/// A running `adb track-devices -l`; dropping it kills the process.
#[derive(Debug)]
pub struct TrackStream {
    _child: Child,
    pub frames: tokio::sync::mpsc::Receiver<Vec<physical::LongEntry>>,
}

/// A running `adb logcat`; dropping it kills the process.
#[derive(Debug)]
pub struct LogcatStream {
    child: Child,
    pub lines: tokio::sync::mpsc::Receiver<String>,
    said: tokio::task::JoinHandle<String>,
}

impl LogcatStream {
    pub async fn stop(mut self) {
        let _ = self.child.kill().await;
    }

    /// Once [`lines`](Self::lines) has ended: adb's exit code (`None` when a
    /// signal killed it) and what it printed on stderr.
    pub async fn end(mut self) -> (Option<i32>, String) {
        let code = self.child.wait().await.ok().and_then(|s| s.code());
        // Bounded: another process may still hold adb's stderr open.
        let said = tokio::time::timeout(Duration::from_secs(1), self.said).await;
        (code, said.ok().and_then(Result::ok).unwrap_or_default())
    }
}

/// Quotes one argument for the device's `sh`.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// `input text '<text>'` for the device shell: spaces become `%s` (how
/// `input text` spells them) and the argument is single-quoted.
///
/// `input text` has no escape for a literal `%s`, so the text is cut between
/// the `%` and the `s` and typed by one `input text` call per piece.
pub fn input_text_command(text: &str) -> String {
    let parts: Vec<&str> = text.split("%s").collect();
    let last = parts.len() - 1;
    parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            let s = if i == 0 { "" } else { "s" };
            let percent = if i == last { "" } else { "%" };
            let arg = format!("{s}{part}{percent}").replace(' ', "%s");
            format!("input text {}", shell_quote(&arg))
        })
        .collect::<Vec<_>>()
        .join(" && ")
}

/// `Physical size: 1080x2400` / `Override size: 720x1600` (override wins).
pub fn parse_wm_size(text: &str) -> Option<(u32, u32)> {
    let pick = |label: &str| {
        text.lines().find_map(|l| {
            let rest = l.trim().strip_prefix(label)?.trim();
            let (w, h) = rest.split_once('x')?;
            Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
        })
    };
    pick("Override size:").or_else(|| pick("Physical size:"))
}

/// `SurfaceOrientation: 1` in `dumpsys input`, in quarter turns.
pub fn surface_orientation(dumpsys_line: &str) -> Option<u8> {
    dumpsys_line
        .split(':')
        .nth(1)
        .and_then(|o| o.trim().parse::<u8>().ok())
        .filter(|o| *o < 4)
}

/// The default display's rotation in quarter turns, from `dumpsys window
/// displays`: `mCurrentRotation=ROTATION_90`, else `mRotation=1`. `None` when
/// display 0 has neither. Other displays have their own rotation.
pub fn window_rotation(dumpsys: &str) -> Option<u8> {
    const DISPLAY: &str = "Display: mDisplayId=";
    let mut lines = dumpsys.lines().map(str::trim);
    lines.find(|l| {
        l.strip_prefix(DISPLAY)
            .is_some_and(|id| id.split_whitespace().next() == Some("0"))
    })?;
    let display: Vec<&str> = lines.take_while(|l| !l.starts_with(DISPLAY)).collect();
    ["mCurrentRotation=", "mRotation="].iter().find_map(|key| {
        display
            .iter()
            .flat_map(|l| l.split_whitespace())
            .find_map(|word| match word.strip_prefix(key)? {
                "0" | "ROTATION_0" => Some(0),
                "1" | "ROTATION_90" => Some(1),
                "2" | "ROTATION_180" => Some(2),
                "3" | "ROTATION_270" => Some(3),
                _ => None,
            })
    })
}

/// How often a UI dump that failed with `e` is worth another try.
fn dump_retries(e: &JidrError) -> usize {
    if e.message.contains(NULL_ROOT) {
        NULL_ROOT_RETRIES
    } else if e.message.contains(NOT_IDLE) {
        NOT_IDLE_RETRIES
    } else {
        0
    }
}

/// The XML in `uiautomator dump … && cat …` output, without the
/// "UI hierchary dumped to" line before it.
pub fn ui_hierarchy(out: &str) -> Option<String> {
    let start = out.find("<?xml").or_else(|| out.find("<hierarchy"))?;
    Some(out[start..].trim().to_string())
}

pub fn parse_devices(text: &str) -> Vec<DeviceEntry> {
    text.lines()
        .skip_while(|l| !l.starts_with("List of devices"))
        .skip(1)
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            Some(DeviceEntry {
                serial: parts.next()?.to_string(),
                state: parts.next()?.to_string(),
            })
        })
        .collect()
}

/// Extracts `Failure [REASON ...]` or `INSTALL_FAILED_…` from install output.
pub fn parse_install_failure(text: &str) -> Option<InstallFailure> {
    let reason = text
        .split(|c: char| c.is_whitespace() || c == '[' || c == ']' || c == ':')
        .find(|w| w.starts_with("INSTALL_FAILED_") || w.starts_with("INSTALL_PARSE_FAILED_"))?
        .to_string();
    let signature_mismatch = matches!(
        reason.as_str(),
        "INSTALL_FAILED_UPDATE_INCOMPATIBLE" | "INSTALL_FAILED_SHARED_USER_INCOMPATIBLE"
    );
    // `Failure [REASON: explanation]`: the explanation may hold brackets or
    // span lines, so it ends at the last `]`.
    let detail = text
        .split_once(&format!("{reason}:"))
        .map(|(_, rest)| rest.rsplit_once(']').map_or(rest, |(d, _)| d).trim())
        .filter(|d| !d.is_empty())
        .map(str::to_string);
    Some(InstallFailure {
        reason,
        signature_mismatch,
        detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wm_size() {
        assert_eq!(
            parse_wm_size("Physical size: 1080x2400\n"),
            Some((1080, 2400))
        );
        assert_eq!(
            parse_wm_size("Physical size: 1080x2400\nOverride size: 720x1600"),
            Some((720, 1600))
        );
        assert_eq!(parse_wm_size("nope"), None);
    }

    #[test]
    fn surface_orientation_in_quarter_turns() {
        for q in 0..4 {
            let line = format!("    SurfaceOrientation: {q}");
            assert_eq!(surface_orientation(&line), Some(q));
        }
        assert_eq!(surface_orientation(""), None);
    }

    #[test]
    fn window_rotation_is_the_default_displays() {
        let dump = |zero: &str, other: &str| {
            format!(
                "  Display: mDisplayId=2 (organized)\n    {other}\n  Display: mDisplayId=0 (organized)\n    {zero}\n  Display: mDisplayId=3\n    {other}\n"
            )
        };
        let turned = "mCurrentRotation=ROTATION_90";
        let upright = "mCurrentRotation=ROTATION_0";
        assert_eq!(window_rotation(&dump(turned, upright)), Some(1));
        assert_eq!(window_rotation(&dump(upright, turned)), Some(0));
        assert_eq!(
            window_rotation(&dump("mCurrentRotation=ROTATION_270", upright)),
            Some(3)
        );
        assert_eq!(
            window_rotation(&dump("mCurrentRotation=ROTATION_180", turned)),
            Some(2)
        );
        let old = "mRotation=1 mDeferredRotationPauseCount=0";
        assert_eq!(window_rotation(&dump(old, upright)), Some(1));
        assert_eq!(window_rotation(&dump("mRotation=0", turned)), Some(0));
        assert_eq!(window_rotation(&dump("mLastRotation=1", turned)), None);
        assert_eq!(window_rotation(""), None);
    }

    #[test]
    fn ui_hierarchy_skips_the_dump_message() {
        let out = "UI hierchary dumped to: /sdcard/x.xml\n<?xml version='1.0'?><hierarchy rotation=\"0\"/>\n";
        assert_eq!(
            ui_hierarchy(out).as_deref(),
            Some("<?xml version='1.0'?><hierarchy rotation=\"0\"/>")
        );
        assert_eq!(
            ui_hierarchy("<hierarchy/>").as_deref(),
            Some("<hierarchy/>")
        );
        assert_eq!(ui_hierarchy("ERROR: could not get idle state."), None);
    }

    #[test]
    fn shell_quote_survives_quotes_and_spaces() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote("$(rm -rf /)"), "'$(rm -rf /)'");
    }

    #[test]
    fn typed_text_keeps_a_literal_percent_s() {
        for (text, command) in [
            ("hi there", "input text 'hi%sthere'"),
            ("", "input text ''"),
            ("100%", "input text '100%'"),
            ("%s", "input text '%' && input text 's'"),
            ("%%s", "input text '%%' && input text 's'"),
            ("a%sb c", "input text 'a%' && input text 'sb%sc'"),
            (
                "it's %s%s",
                r"input text 'it'\''s%s%' && input text 's%' && input text 's'",
            ),
        ] {
            assert_eq!(input_text_command(text), command, "{text:?}");
        }
    }

    #[test]
    fn parses_device_list() {
        let text = "* daemon started successfully\nList of devices attached\nemulator-5554\tdevice\n127.0.0.1:5585\toffline\n\n";
        assert_eq!(
            parse_devices(text),
            vec![
                DeviceEntry {
                    serial: "emulator-5554".into(),
                    state: "device".into()
                },
                DeviceEntry {
                    serial: "127.0.0.1:5585".into(),
                    state: "offline".into()
                },
            ]
        );
        assert!(parse_devices("List of devices attached\n").is_empty());
    }

    #[test]
    fn parses_install_failures() {
        let f = parse_install_failure(
            "Performing Streamed Install\nadb: failed to install x.apk: Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: Existing package com.x signatures do not match]",
        )
        .unwrap();
        assert_eq!(f.reason, "INSTALL_FAILED_UPDATE_INCOMPATIBLE");
        assert!(f.signature_mismatch);
        assert_eq!(
            f.detail.as_deref(),
            Some("Existing package com.x signatures do not match")
        );
        let f = parse_install_failure(
            "Failure [INSTALL_PARSE_FAILED_NO_CERTIFICATES: no certificates [x] in base.apk]\n\n",
        )
        .unwrap();
        assert_eq!(f.detail.as_deref(), Some("no certificates [x] in base.apk"));
        let f = parse_install_failure("Failure [INSTALL_FAILED_VERSION_DOWNGRADE]").unwrap();
        assert!(!f.signature_mismatch);
        assert_eq!(f.detail, None);
        assert!(parse_install_failure("Success").is_none());
    }
}
