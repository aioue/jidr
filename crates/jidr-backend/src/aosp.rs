//! The AOSP emulator backend: spawn headless with gRPC, wait for boot, stop.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::pin::pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use jidr_adb::Adb;
use jidr_core::process::NoConsole;
use jidr_core::{Cancel, ErrorCode, JidrError, JidrResult, ResultExt};
use jidr_proto::control::{VmRunState, vm_run_state::RunState};
use jidr_sdk::host::process::{self, Kill};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

use crate::grpc;
use crate::ports::{PortAllocator, Ports};
use crate::screen::{self, FrameStream, InputSink};
use crate::{
    Backend, BootProgress, BootStage, InstanceInfo, LaunchOptions, LaunchSpec, SOFTWARE_GPU,
    StopOutcome, default_gpu,
};

/// How long the emulator gets to write its discovery file.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a graceful shutdown (which saves the quick-boot snapshot) may take.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a gRPC call made while stopping may take to answer. A frozen
/// emulator still accepts connections and never answers (D9,
/// `Unresponsive`), and the kill that ends it only comes after these calls.
/// Longer than the heartbeat's 5 s, for a busy host.
const GRPC_CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one "has it booted" call may take: cancel and the boot timeout
/// are only checked between calls.
const BOOT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a booted device may take to finish its first-boot setup. Images
/// that never say they did are used as they are after that.
const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long writing a snapshot may take once the emulator has answered:
/// generous, as it writes all of guest RAM to a possibly slow disk.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(300);
/// The emulator has its own kill timer of `SHUTDOWN_TIMEOUT` (see `launch`),
/// and can exit "by itself" mid-save when it runs out. A stop that took this
/// close to the timeout counts as cut short.
const KILL_TIMER_MARGIN: Duration = Duration::from_secs(5);
/// The snapshot the emulator loads on a quick boot.
const QUICK_BOOT_SNAPSHOT: &str = "default_boot";

/// How `stop` ends the emulator.
#[derive(Debug, PartialEq, Eq)]
enum StopPlan {
    /// The quick-boot snapshot is already saved: end the emulator without its
    /// save-on-exit so it can't overwrite it.
    SaveThenKill,
    /// Ask the emulator to shut down and save on exit.
    Graceful,
}

/// Whether `stop` saves the quick-boot snapshot over gRPC first (Windows only).
fn quick_boot_save_over_grpc(os: &str) -> bool {
    os == "windows"
}

/// Features turned off on `os` with `-feature -A,-B`.
///
/// Windows: the SDK's `advancedFeatures.ini` ships `QuickbootFileBacked = on`,
/// which maps guest RAM to `default_boot/ram.img`. Killing the emulator leaves
/// that file dirty (`ram.img.dirty`), and the next start fails with "Failed to
/// load snapshot" and cold boots (W10b round 4). Named snapshots aren't
/// file-backed and load fine, so the quick-boot snapshot is made a plain one.
fn disabled_features(os: &str) -> &'static [&'static str] {
    if os == "windows" {
        &["QuickbootFileBacked"]
    } else {
        &[]
    }
}

/// `extra` with `os`'s disabled features folded into its `-feature` list
/// (the emulator takes one comma-separated list), or a new `-feature` pair.
fn merge_features(os: &str, extra: &[String]) -> Vec<String> {
    let mut args = extra.to_vec();
    let mut off: Vec<String> = disabled_features(os)
        .iter()
        .map(|f| format!("-{f}"))
        .collect();
    if off.is_empty() {
        return args;
    }
    match args.iter().position(|a| a == "-feature") {
        Some(i) if i + 1 < args.len() => {
            let present: Vec<&str> = args[i + 1].split(',').collect();
            off.retain(|f| !present.contains(&f.as_str()));
            if !off.is_empty() {
                args[i + 1] = format!("{},{}", args[i + 1], off.join(","));
            }
        }
        _ => args.extend(["-feature".into(), off.join(",")]),
    }
    args
}

/// Whether a graceful stop that took `took` may have cut the save off.
fn stop_outcome(exited: bool, took: Duration) -> StopOutcome {
    if exited && took + KILL_TIMER_MARGIN < SHUTDOWN_TIMEOUT {
        StopOutcome::Clean
    } else {
        StopOutcome::CutShort
    }
}

/// The explicit save only replaces the graceful stop when it worked.
fn stop_plan(os: &str, saved: bool) -> StopPlan {
    if quick_boot_save_over_grpc(os) && saved {
        StopPlan::SaveThenKill
    } else {
        StopPlan::Graceful
    }
}
/// Once the guest powers off, the emulator keeps running: it starts a
/// quick-boot save (VM state `SAVE_VM`) that never finishes, and may stop
/// answering gRPC (and its console) altogether. Either counts as off; for
/// the latter, this many unanswered probes in a row, each given
/// `POWER_OFF_PROBE`.
const POWER_OFF_MISSES: u32 = 3;
const POWER_OFF_PROBE: Duration = Duration::from_secs(2);
/// How long the console `kill` may take to connect, and each kill to end
/// the emulator.
const CONSOLE_TIMEOUT: Duration = Duration::from_secs(5);
const KILL_WAIT: Duration = Duration::from_secs(10);

/// Exit status of an emulator we spawned: `None` while running.
pub type ExitWatch = watch::Receiver<Option<Option<i32>>>;

/// An emulator this process spawned.
#[derive(Debug, Clone)]
struct Spawned {
    /// The process we started. On macOS and Linux it becomes the emulator;
    /// on Windows it is `emulator.exe`, which runs QEMU as a child
    /// (ADR-0005, spike 2).
    launcher: u32,
    /// The launcher's exit: the only status we can wait for.
    exit: ExitWatch,
}

#[derive(Debug, Default)]
pub struct AospBackend {
    ports: PortAllocator,
    /// The emulators this process spawned, by `InstanceInfo::pid` (by the
    /// launcher's pid until the boot completes).
    exits: Arc<Mutex<HashMap<u32, Spawned>>>,
    /// AVDs being launched right now (before the emulator holds its lock).
    launching: Arc<Mutex<HashSet<std::path::PathBuf>>>,
    /// Snapshots being saved or restored, by `InstanceInfo::pid`.
    busy: Arc<Mutex<Vec<u32>>>,
}

#[derive(Debug, Clone, Copy)]
enum SnapshotCall {
    Save,
    Load,
}

/// A snapshot being saved or restored: until it is dropped, the crash
/// watcher doesn't count missed heartbeats of the emulator.
pub(crate) struct Busy {
    pid: u32,
    all: Arc<Mutex<Vec<u32>>>,
}

impl Drop for Busy {
    fn drop(&mut self) {
        let mut all = self.all.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = all.iter().position(|p| *p == self.pid) {
            all.swap_remove(i);
        }
    }
}

impl AospBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ports(&self) -> &PortAllocator {
        &self.ports
    }

    /// Watches the exit of a spawned emulator (crash detection), by its
    /// `InstanceInfo::pid`.
    pub fn exit_watch(&self, pid: u32) -> Option<ExitWatch> {
        self.spawned(pid).map(|s| s.exit)
    }

    /// Marks the emulator `pid` as busy with a snapshot.
    pub(crate) fn busy(&self, pid: u32) -> Busy {
        self.busy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pid);
        Busy {
            pid,
            all: self.busy.clone(),
        }
    }

    pub(crate) fn is_busy(&self, pid: u32) -> bool {
        self.busy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&pid)
    }

    fn spawned(&self, pid: u32) -> Option<Spawned> {
        self.exits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
            .cloned()
    }

    /// Watches `child`'s exit, under its own pid until [`Self::record_as`].
    fn track(&self, mut child: Child) -> JidrResult<(u32, ExitWatch)> {
        let launcher = child
            .id()
            .ok_or_else(|| JidrError::unexpected("emulator exited before it had a pid"))?;
        let (tx, exit) = watch::channel(None);
        tokio::spawn(async move {
            let code = child.wait().await.ok().and_then(|s| s.code());
            let _ = tx.send(Some(code));
        });
        self.exits.lock().unwrap_or_else(|e| e.into_inner()).insert(
            launcher,
            Spawned {
                launcher,
                exit: exit.clone(),
            },
        );
        Ok((launcher, exit))
    }

    /// Files the emulator spawned as `launcher` under `pid`, the process its
    /// discovery file names. A restarted daemon only knows that one, so it is
    /// the pid an instance has from the start (#184).
    fn record_as(&self, launcher: u32, pid: u32) {
        let mut exits = self.exits.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = exits.remove(&launcher) {
            exits.insert(pid, s);
        }
    }

    /// Every process to end with `instance`, parents first: its tree, under
    /// the launcher's when that is a separate process still running.
    async fn instance_tree(&self, instance: &InstanceInfo) -> Vec<u32> {
        let mut pids = match self.spawned(instance.pid) {
            Some(s) if s.launcher != instance.pid && s.exit.borrow().is_none() => {
                process_tree(s.launcher).await
            }
            _ => Vec::new(),
        };
        if !pids.contains(&instance.pid) {
            pids.extend(process_tree(instance.pid).await);
        }
        pids
    }

    /// Waits up to `within` for `instance` to end: `Some` with its exit
    /// status (`None` when unknown) once it has. A launcher that outlives its
    /// QEMU gets `within` once more to report the status.
    pub(crate) async fn exited_within(
        &self,
        instance: &InstanceInfo,
        within: Duration,
    ) -> Option<Option<i32>> {
        let Some(mut s) = self.spawned(instance.pid) else {
            sleep(within).await;
            return (!process_alive(instance.pid).await).then_some(None);
        };
        if let Some(code) = exit_status(&mut s.exit, within).await {
            return Some(code);
        }
        if s.launcher == instance.pid || process_alive(instance.pid).await {
            return None;
        }
        if let Some(code) = exit_status(&mut s.exit, within).await {
            return Some(code);
        }
        (!process_alive(instance.pid).await).then_some(None)
    }

    /// The emulator command line (without the binary).
    pub fn args(spec: &LaunchSpec, opts: &LaunchOptions, ports: Ports) -> Vec<String> {
        Self::args_for_os(spec, opts, ports, std::env::consts::OS)
    }

    fn args_for_os(spec: &LaunchSpec, opts: &LaunchOptions, ports: Ports, os: &str) -> Vec<String> {
        let mut a: Vec<String> = [
            "-avd",
            &spec.avd,
            "-no-window",
            "-no-boot-anim",
            "-grpc-use-token",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        a.splice(
            2..2,
            ["-sysdir".into(), spec.sysdir.to_string_lossy().into_owned()],
        );
        a.extend(["-grpc".into(), ports.grpc.to_string()]);
        a.extend(["-port".into(), ports.console.to_string()]);
        a.extend([
            "-gpu".into(),
            opts.gpu.clone().unwrap_or_else(|| default_gpu().into()),
        ]);
        if opts.cold_boot {
            a.push("-no-snapshot-load".into());
        } else if let Some(name) = &opts.snapshot {
            a.extend(["-snapshot".into(), name.clone()]);
        }
        if !opts.snapshot_save {
            a.push("-no-snapshot-save".into());
        }
        if opts.wipe {
            a.push("-wipe-data".into());
        }
        if !opts.audio {
            a.push("-no-audio".into());
        }
        for (flag, cam) in [
            ("-camera-back", &opts.camera_back),
            ("-camera-front", &opts.camera_front),
        ] {
            if let Some(c) = cam {
                a.extend([flag.to_string(), c.clone()]);
            }
        }
        if let Some(r) = &opts.ramdisk {
            a.extend(["-ramdisk".into(), r.to_string_lossy().into_owned()]);
        }
        if opts.writable_system {
            a.push("-writable-system".into());
        }
        a.extend(merge_features(os, &opts.extra_args));
        a
    }

    /// Launches with `opts.gpu`, or `default` when it's unset. A defaulted
    /// `host` that exits on a GL or Vulkan error gets one more try with
    /// [`SOFTWARE_GPU`] (D55): desktops with broken or missing drivers,
    /// remote desktops.
    async fn start_with_gpu(
        &self,
        spec: &LaunchSpec,
        opts: &LaunchOptions,
        default: &str,
        progress: BootProgress<'_>,
        cancel: &Cancel,
    ) -> JidrResult<InstanceInfo> {
        let first = LaunchOptions {
            gpu: Some(opts.gpu.clone().unwrap_or_else(|| default.into())),
            ..opts.clone()
        };
        let result = self
            .launch_on_free_ports(spec, &first, progress, cancel)
            .await;
        match result {
            Err(e) if opts.gpu.is_none() && default == "host" && gpu_failed(&e) => {
                tracing::warn!(
                    avd = %spec.avd,
                    "the emulator failed on the host GPU; retrying with -gpu {SOFTWARE_GPU}: {}",
                    e.message
                );
                let software = LaunchOptions {
                    gpu: Some(SOFTWARE_GPU.into()),
                    ..opts.clone()
                };
                self.launch_on_free_ports(spec, &software, progress, cancel)
                    .await
            }
            r => r,
        }
    }

    async fn launch_on_free_ports(
        &self,
        spec: &LaunchSpec,
        opts: &LaunchOptions,
        progress: BootProgress<'_>,
        cancel: &Cancel,
    ) -> JidrResult<InstanceInfo> {
        let mut in_use = HashSet::new();
        for d in crate::discovery::scan() {
            if let Some(p) = d.ports()
                && process_alive(d.pid).await
            {
                in_use.extend([p.console, p.adb]);
            }
        }
        let ports = self.ports.allocate_avoiding(&in_use)?;
        let r = self.launch(spec, opts, ports, progress, cancel).await;
        if r.is_err() {
            self.ports.release(ports);
        }
        r
    }

    async fn launch(
        &self,
        spec: &LaunchSpec,
        opts: &LaunchOptions,
        ports: Ports,
        progress: BootProgress<'_>,
        cancel: &Cancel,
    ) -> JidrResult<InstanceInfo> {
        std::fs::create_dir_all(&spec.log_dir).ctx(
            ErrorCode::Sdk,
            format!("creating {}", spec.log_dir.display()),
        )?;
        let log_path = spec.log_dir.join(format!(
            "emulator-{}.log",
            Utc::now().format("%Y%m%d-%H%M%S")
        ));
        let log = std::fs::File::create(&log_path)
            .ctx(ErrorCode::Sdk, format!("creating {}", log_path.display()))?;
        let log_err = log
            .try_clone()
            .ctx(ErrorCode::Sdk, "duplicating log handle")?;
        let args = Self::args(spec, opts, ports);
        tracing::info!(avd = %spec.avd, ?ports, "starting emulator: {}", args.join(" "));
        let child = Command::new(&spec.emulator)
            .no_console()
            .args(&args)
            .env("ANDROID_AVD_HOME", &spec.avd_home)
            .env("ANDROID_SDK_ROOT", &spec.sdk_root)
            // The emulator kills itself 20 s into a shutdown by default,
            // mid-way through writing the quick-boot snapshot (an empty
            // `ram.bin`, Phase 13c). Give it as long as `stop` waits.
            .env(
                "ANDROID_EMULATOR_WAIT_TIME_BEFORE_KILL",
                SHUTDOWN_TIMEOUT.as_secs().to_string(),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .spawn()
            .map_err(|e| JidrError::sdk(format!("cannot run {}: {e}", spec.emulator.display())))?;
        let (launcher, exit) = self.track(child)?;
        progress(BootStage::Spawned);

        let result = self
            .wait_boot(
                spec, opts, ports, launcher, &log_path, &exit, progress, cancel,
            )
            .await;
        match &result {
            Ok(instance) => self.record_as(launcher, instance.pid),
            Err(_) => {
                // The tree: on Windows nothing takes QEMU down with its launcher.
                kill_tree(launcher).await;
                self.exits
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&launcher);
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn wait_boot(
        &self,
        spec: &LaunchSpec,
        opts: &LaunchOptions,
        ports: Ports,
        launcher: u32,
        log_path: &Path,
        exit: &ExitWatch,
        progress: BootProgress<'_>,
        cancel: &Cancel,
    ) -> JidrResult<InstanceInfo> {
        let started = Instant::now();
        let check = |stage: &str| -> JidrResult<()> {
            cancel.check()?;
            if let Some(code) = *exit.borrow() {
                let tail = log_tail(log_path, 20);
                let code = code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".into());
                let message = if mentions_kvm(&tail) {
                    let (needs, advice) = hypervisor_advice(&spec.emulator);
                    format!(
                        "emulator exited ({code}) while {stage}: it needs {needs}. {advice}; see {}",
                        log_path.display()
                    )
                } else {
                    format!(
                        "emulator exited ({code}) while {stage}; see {}",
                        log_path.display()
                    )
                };
                return Err(JidrError::sdk(message)
                    .with_data(serde_json::json!({"log": log_path, "tail": tail})));
            }
            if started.elapsed() > opts.boot_timeout {
                return Err(JidrError::boot_timeout(format!(
                    "{} did not boot within {} s ({stage}); see {}",
                    spec.avd,
                    opts.boot_timeout.as_secs(),
                    log_path.display()
                ))
                .with_data(serde_json::json!({"log": log_path})));
            }
            Ok(())
        };

        // 1. Discovery file → gRPC token, and the pid a restarted daemon will
        // find (on Windows the launcher's QEMU child).
        let disc_deadline = Instant::now() + DISCOVERY_TIMEOUT;
        let (token, ports, pid) = loop {
            check("starting")?;
            if let Some(d) = crate::discovery::find(launcher, ports.grpc)
                && let Some(t) = d.grpc_token()
            {
                // Trust the ports the emulator actually bound: if another
                // process took our console port first, the emulator falls
                // back to a different one.
                let actual = d.ports().unwrap_or(ports);
                if actual != ports {
                    tracing::warn!(
                        ?ports,
                        ?actual,
                        "emulator bound different ports than requested"
                    );
                    // (If the boot then fails, the actual pair stays reserved
                    // until restart; allocation skips it, nothing breaks.)
                    self.ports().release(ports);
                    self.ports().claim(actual);
                }
                break (t.to_string(), actual, d.pid);
            }
            if Instant::now() > disc_deadline {
                return Err(JidrError::sdk(format!(
                    "emulator wrote no discovery file within {} s; see {}",
                    DISCOVERY_TIMEOUT.as_secs(),
                    log_path.display()
                )));
            }
            sleep(Duration::from_millis(250)).await;
        };
        let (mut controller, _) = loop {
            check("connecting gRPC")?;
            if let Ok(c) = grpc::connect_port(ports.grpc, &token).await {
                break c;
            }
            sleep(Duration::from_millis(500)).await;
        };
        progress(BootStage::GrpcReady);

        // 2. adb.
        let serial = ports.adb_serial();
        let adb = Adb::new(&spec.adb)
            .device(&serial)
            .with_timeout(Duration::from_secs(30));
        loop {
            check("waiting for adb")?;
            if !ports.auto_discovered() {
                let _ = Adb::new(&spec.adb).connect(&serial).await;
            }
            if adb.wait_for_device(Duration::from_secs(2)).await.is_ok() {
                break;
            }
        }
        progress(BootStage::AdbOnline);

        // 3. Boot completed: the emulator's own flag and the guest property.
        loop {
            check("booting")?;
            let booted = match timeout(BOOT_PROBE_TIMEOUT, controller.get_status(())).await {
                Err(_) => false,
                Ok(Ok(s)) => s.get_ref().booted,
                // A wrong token never fixes itself: fail now, not at the timeout.
                Ok(Err(s))
                    if s.code() == tonic::Code::Unauthenticated
                        || s.code() == tonic::Code::PermissionDenied =>
                {
                    return Err(grpc::status_error("emulator rejected the gRPC token", s));
                }
                Ok(Err(_)) => false,
            };
            if booted && adb.getprop("sys.boot_completed").await.ok().as_deref() == Some("1") {
                break;
            }
            sleep(Duration::from_secs(1)).await;
        }
        let setup_time = SETUP_TIMEOUT.min(opts.boot_timeout.saturating_sub(started.elapsed()));
        if !wait_set_up(&adb, setup_time, || check("setting up")).await? {
            tracing::warn!(avd = %spec.avd, "Android didn't report its setup as finished");
        }
        progress(BootStage::Booted);
        tracing::info!(avd = %spec.avd, pid, secs = started.elapsed().as_secs_f32(), "booted");

        Ok(InstanceInfo {
            avd: spec.avd.clone(),
            pid,
            console_port: ports.console,
            adb_port: ports.adb,
            grpc_port: ports.grpc,
            adb_serial: serial,
            grpc_token: token,
            started_at: Utc::now(),
            log_path: Some(log_path.to_path_buf()),
        })
    }

    async fn wait_exit(&self, instance: &InstanceInfo, within: Duration) -> bool {
        if let Some(mut rx) = self.exit_watch(instance.pid) {
            return timeout(within, rx.wait_for(Option::is_some)).await.is_ok();
        }
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if !process_alive(instance.pid).await {
                return true;
            }
            sleep(Duration::from_millis(250)).await;
        }
        false
    }

    /// `stop`, with how long the shutdown request may take to be refused
    /// (`answer`) and the emulator to save and exit (`within`).
    async fn stop_within(
        &self,
        instance: &InstanceInfo,
        answer: Duration,
        within: Duration,
    ) -> JidrResult<StopOutcome> {
        // W10b on windows-2025: the emulator's own save-on-exit left a
        // `default_boot` the next start couldn't load (and took 125 s). D29
        // still wants the quick-boot snapshot saved, so on Windows save it over
        // gRPC (as hibernate does) and end the emulator without its save.
        let saved = quick_boot_save_over_grpc(std::env::consts::OS)
            && self
                .save_snapshot(instance, QUICK_BOOT_SNAPSHOT, Path::new(""))
                .await
                .is_ok();
        if stop_plan(std::env::consts::OS, saved) == StopPlan::SaveThenKill {
            self.stop_without_save(instance).await?;
            return Ok(StopOutcome::Clean);
        }
        // On Windows `instance.pid` is QEMU, the child of a launcher and with
        // children of its own: the stop isn't done until all of them are gone.
        // Record them before the shutdown request, since any may exit early.
        let tree = self.instance_tree(instance).await;
        let began = Instant::now();
        let deadline = began + within;
        let down = self.shut_down(instance, answer, within).await;
        let exited = down
            && wait_all_gone(
                &tree,
                deadline.saturating_duration_since(Instant::now()),
                process_alive,
            )
            .await;
        let outcome = stop_outcome(exited, began.elapsed());
        if !exited {
            // Then the console's `kill`, which ends QEMU from the inside
            // (Windows has no SIGTERM), then the process tree.
            let console = console_kill(instance).await;
            tracing::warn!(
                pid = instance.pid,
                console,
                "emulator did not shut down; killing"
            );
            if !(console
                && self.wait_exit(instance, KILL_WAIT).await
                && wait_all_gone(&tree, KILL_WAIT, process_alive).await)
            {
                kill_all(instance.pid, &tree).await;
                self.wait_exit(instance, KILL_WAIT).await;
                wait_all_gone(&tree, KILL_WAIT, process_alive).await;
            }
        }
        if !instance.ports().auto_discovered() {
            // The adb binary isn't known here; the daemon disconnects TCP serials.
            tracing::debug!(serial = %instance.adb_serial, "tcp adb serial left for the daemon to disconnect");
        }
        self.exits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&instance.pid);
        self.ports.release(instance.ports());
        Ok(outcome)
    }

    /// Asks the emulator to shut down and waits for it to exit, for at most
    /// `within`. False if it didn't, at once when it refuses. An emulator
    /// that doesn't answer isn't one that refuses: on a busy host it may be
    /// saving the quick-boot snapshot already, and a kill would cut that off.
    async fn shut_down(&self, instance: &InstanceInfo, answer: Duration, within: Duration) -> bool {
        let ask = set_vm_state(instance, RunState::Shutdown);
        tokio::select! {
            biased;
            exited = self.wait_exit(instance, within) => exited,
            () = refusal(ask, answer) => false,
        }
    }

    /// Saves or restores snapshot `name`, in bounded time. The crash watcher
    /// leaves the emulator alone meanwhile.
    async fn snapshot_call(
        &self,
        instance: &InstanceInfo,
        call: SnapshotCall,
        name: &str,
    ) -> JidrResult<()> {
        let (mut controller, mut snaps) = grpc::connect(instance).await?;
        // This takes long enough that a frozen emulator would only be found
        // out minutes later: ask it something quick first.
        timeout(GRPC_CALL_TIMEOUT, controller.get_status(()))
            .await
            .map_err(|_| no_answer("getStatus"))?
            .map_err(|s| grpc::status_error("getStatus", s))?;
        // It may not answer heartbeats while it writes or reads guest RAM.
        let busy = self.busy(instance.pid);
        let package = jidr_proto::control::SnapshotPackage {
            snapshot_id: name.to_string(),
            ..Default::default()
        };
        let (method, doing) = match call {
            SnapshotCall::Save => ("SaveSnapshot", "saving"),
            SnapshotCall::Load => ("LoadSnapshot", "restoring"),
        };
        let answer = timeout(SNAPSHOT_TIMEOUT, async {
            match call {
                SnapshotCall::Save => snaps.save_snapshot(package).await,
                SnapshotCall::Load => snaps.load_snapshot(package).await,
            }
        })
        .await;
        let Ok(answer) = answer else {
            // It may still be at it: give it as long again before missed
            // heartbeats count, since a kill now would lose the save.
            tokio::spawn(async move {
                sleep(SNAPSHOT_TIMEOUT).await;
                drop(busy);
            });
            return Err(no_answer(method));
        };
        let r = answer
            .map_err(|s| grpc::status_error(method, s))?
            .into_inner();
        if !r.success {
            return Err(JidrError::sdk(format!(
                "{doing} snapshot {name}: {}",
                String::from_utf8_lossy(&r.err).trim()
            )));
        }
        Ok(())
    }
}

#[async_trait]
impl Backend for AospBackend {
    async fn start(
        &self,
        spec: &LaunchSpec,
        opts: &LaunchOptions,
        progress: BootProgress<'_>,
        cancel: &Cancel,
    ) -> JidrResult<InstanceInfo> {
        // Refuse an AVD that is already running: started by Android Studio,
        // another Jidr, or a launch still in progress here.
        if jidr_sdk::AvdManager::new(&spec.avd_home).is_running(&spec.avd) {
            return Err(JidrError::busy(format!(
                "{} is already running in another emulator (Android Studio or another Jidr)",
                spec.avd
            )));
        }
        let key = spec.avd_home.join(&spec.avd);
        if !self
            .launching
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone())
        {
            return Err(JidrError::busy(format!("{} is already starting", spec.avd)));
        }
        let result = self
            .start_with_gpu(spec, opts, default_gpu(), progress, cancel)
            .await;
        self.launching
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        result
    }

    async fn stop(&self, instance: &InstanceInfo) -> JidrResult<StopOutcome> {
        self.stop_within(instance, GRPC_CALL_TIMEOUT, SHUTDOWN_TIMEOUT)
            .await
    }

    async fn is_alive(&self, instance: &InstanceInfo) -> bool {
        if let Some(s) = self.spawned(instance.pid) {
            let running = s.exit.borrow().is_none();
            if !running || s.launcher == instance.pid {
                return running;
            }
        }
        process_alive(instance.pid).await
    }

    async fn adopt(&self, avd_home: &Path) -> Vec<InstanceInfo> {
        self.adopt_running(avd_home).await
    }

    async fn wait_for_crash(&self, instance: &InstanceInfo, log_dir: &Path) -> crate::CrashReport {
        self.crash_watch(instance, log_dir).await
    }

    async fn save_snapshot(
        &self,
        instance: &InstanceInfo,
        name: &str,
        _avd_dir: &Path,
    ) -> JidrResult<()> {
        self.snapshot_call(instance, SnapshotCall::Save, name).await
    }

    async fn load_snapshot(&self, instance: &InstanceInfo, name: &str) -> JidrResult<()> {
        self.snapshot_call(instance, SnapshotCall::Load, name).await
    }

    async fn stop_without_save(&self, instance: &InstanceInfo) -> JidrResult<()> {
        // Only tidier: the kill comes either way.
        let pause = set_vm_state(instance, RunState::Paused);
        let _ = timeout(GRPC_CALL_TIMEOUT, pause).await;
        // QEMU before its launcher: killing only the launcher would orphan it.
        let tree = self.instance_tree(instance).await;
        kill_all(instance.pid, &tree).await;
        self.wait_exit(instance, Duration::from_secs(10)).await;
        wait_all_gone(&tree, KILL_WAIT, process_alive).await;
        self.exits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&instance.pid);
        self.ports.release(instance.ports());
        Ok(())
    }

    async fn wait_powered_off(&self, instance: &InstanceInfo, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        let mut controller = None;
        let mut misses = 0;
        while Instant::now() < deadline {
            if !self.is_alive(instance).await {
                return true;
            }
            if controller.is_none() {
                controller = grpc::connect(instance).await.ok().map(|(c, _)| c);
            }
            let state = match controller.as_mut() {
                Some(c) => match timeout(POWER_OFF_PROBE, c.get_vm_state(())).await {
                    Ok(Ok(r)) => Some(r.get_ref().state()),
                    _ => None,
                },
                None => None,
            };
            match state {
                Some(RunState::Running | RunState::RestoreVm) => misses = 0,
                Some(_) => return true,
                None => {
                    misses += 1;
                    if misses >= POWER_OFF_MISSES {
                        return true;
                    }
                }
            }
            sleep(Duration::from_secs(1)).await;
        }
        false
    }

    async fn has_clients(&self, instance: &InstanceInfo) -> bool {
        let port = instance.grpc_port;
        let own = process::tree(instance.pid);
        let me = std::process::id();
        if cfg!(windows) {
            let out = Command::new("netstat")
                .no_console()
                .args(["-ano", "-p", "TCP"])
                .output()
                .await;
            let mut exclude = own;
            exclude.push(me);
            return out
                .map(|o| netstat_has_clients(&String::from_utf8_lossy(&o.stdout), port, &exclude))
                .unwrap_or(false);
        }
        let out = Command::new("lsof")
            .no_console()
            .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:ESTABLISHED", "-Fp"])
            .output()
            .await;
        out.map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|l| l.strip_prefix('p')?.parse::<u32>().ok())
                .any(|p| p != me && !own.contains(&p))
        })
        .unwrap_or(false)
    }

    async fn footprint_mb(&self, instance: &InstanceInfo) -> Option<u64> {
        let pid = instance.pid;
        tokio::task::spawn_blocking(move || process::footprint_mb(pid))
            .await
            .ok()
            .flatten()
    }

    async fn screen_frames(
        &self,
        instance: &InstanceInfo,
        width: u32,
        height: u32,
    ) -> JidrResult<FrameStream> {
        let (controller, _) = grpc::connect(instance).await?;
        screen::grpc_frames(controller, width, height).await
    }

    async fn screen_input(&self, instance: &InstanceInfo) -> JidrResult<InputSink> {
        let (controller, _) = grpc::connect(instance).await?;
        Ok(screen::grpc_input(controller))
    }
}

/// What the emulator lacks and how to get it, once its log says it stopped
/// for lack of hardware virtualization.
fn hypervisor_advice(emulator: &Path) -> (&'static str, String) {
    if cfg!(windows) {
        let advice = jidr_sdk::host::whpx_problem(Some(emulator))
            .unwrap_or_else(jidr_sdk::host::whpx_advice);
        ("the Windows Hypervisor Platform", advice)
    } else {
        let advice = jidr_sdk::host::kvm_problem()
            .unwrap_or_else(|| "check that /dev/kvm exists and that this user can open it".into());
        ("KVM", advice)
    }
}

/// True when the emulator's log says it stopped for lack of KVM (or, on
/// Windows, of WHPX: "requires hardware acceleration"), e.g.
/// "/dev/kvm is not found" or "This user doesn't have permissions to use KVM".
fn mentions_kvm(tail: &[String]) -> bool {
    tail.iter().any(|l| {
        let l = l.to_ascii_lowercase();
        l.contains("/dev/kvm")
            || (l.contains("kvm") && l.contains("permission"))
            || l.contains("requires hardware acceleration")
    })
}

/// True when a failed start was the emulator exiting on its GPU (and not
/// on KVM), judged from the log tail the error carries.
fn gpu_failed(e: &JidrError) -> bool {
    let tail: Vec<String> = e
        .data
        .as_ref()
        .and_then(|d| d.get("tail"))
        .and_then(|t| t.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|l| l.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    !mentions_kvm(&tail) && mentions_gpu(&tail)
}

/// True when the emulator's log says the host GPU failed, e.g. "Could not
/// initialize OpenglES emulation", "Failed to initialize EGL", "libGL
/// error" or "vkCreateInstance failed".
fn mentions_gpu(tail: &[String]) -> bool {
    tail.iter().any(|l| {
        let l = l.to_ascii_lowercase();
        [
            "opengl",
            "egl",
            "glx",
            "libgl",
            "vulkan",
            "vkcreate",
            "emulated framebuffer",
        ]
        .iter()
        .any(|w| l.contains(w))
    })
}

/// The status `exit` reports within `within`; `None` if nothing exited.
async fn exit_status(exit: &mut ExitWatch, within: Duration) -> Option<Option<i32>> {
    let state = timeout(within, exit.wait_for(Option::is_some)).await;
    state.ok()?.ok().and_then(|s| *s)
}

/// True while `pid` runs; the check runs off the async runtime.
pub async fn process_alive(pid: u32) -> bool {
    tokio::task::spawn_blocking(move || process::alive(pid))
        .await
        .unwrap_or(false)
}

/// `pid` and its descendants; just `[pid]` if the lookup fails.
async fn process_tree(pid: u32) -> Vec<u32> {
    tokio::task::spawn_blocking(move || process::tree(pid))
        .await
        .unwrap_or_else(|_| vec![pid])
}

/// Asks the emulator to change the VM's state; false when it refused or
/// can't be reached. Waits as long as the emulator takes to answer.
async fn set_vm_state(instance: &InstanceInfo, state: RunState) -> bool {
    let Ok((mut c, _)) = grpc::connect(instance).await else {
        return false;
    };
    c.set_vm_state(VmRunState {
        state: state as i32,
    })
    .await
    .is_ok()
}

/// Ends when `ask`, a request to shut down, is refused within `answer`; never
/// when it is accepted or not answered by then. An unanswered request stays
/// open, so that a slow emulator still gets it, but how it ends then says
/// nothing: the connection also breaks when the emulator exits.
async fn refusal(ask: impl Future<Output = bool>, answer: Duration) {
    let mut ask = pin!(ask);
    match timeout(answer, &mut ask).await {
        Ok(false) => return,
        Ok(true) => {}
        Err(_) => {
            ask.await;
        }
    }
    std::future::pending::<()>().await;
}

fn no_answer(what: &str) -> JidrError {
    JidrError::sdk(format!("{what}: the emulator didn't answer"))
}

/// Kills `pid`'s children, then `pid`.
async fn kill_tree(pid: u32) {
    let _ = tokio::task::spawn_blocking(move || process::terminate_tree(pid, Kill::Hard)).await;
}

/// Kills `pid`'s children, then `pid`, then any process of `tree` still
/// alive (QEMU's launcher, or children that outlived their parent).
async fn kill_all(pid: u32, tree: &[u32]) {
    let tree = tree.to_vec();
    let _ = tokio::task::spawn_blocking(move || {
        process::terminate_tree(pid, Kill::Hard);
        for p in tree.into_iter().rev() {
            if process::alive(p) {
                process::terminate_tree(p, Kill::Hard);
            }
        }
    })
    .await;
}

/// Waits until none of `pids` is alive; false if some still are after
/// `within`. `alive` says whether a pid still runs.
async fn wait_all_gone<F, Fut>(pids: &[u32], within: Duration, alive: F) -> bool
where
    F: Fn(u32) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + within;
    loop {
        let mut any = false;
        for &p in pids {
            if alive(p).await {
                any = true;
                break;
            }
        }
        if !any {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// Sends `kill` to the emulator's console; true if it was sent.
async fn console_kill(instance: &InstanceInfo) -> bool {
    let token = crate::console::default_token_path();
    let attempt = async {
        crate::console::Console::connect(instance.console_port, token.as_deref())
            .await?
            .kill()
            .await
    };
    matches!(timeout(CONSOLE_TIMEOUT, attempt).await, Ok(Ok(())))
}

/// True when `netstat -ano -p TCP` output (Windows) shows a client of
/// `port`: a TCP connection with `port` at either end, owned by a pid that
/// isn't 0 (a closed socket) or in `exclude` (the daemon, the emulator's
/// tree). Windows translates the state column ("HERGESTELLT"), so it's only
/// used to skip the English states that aren't a live connection; the pid
/// and the ports decide.
pub fn netstat_has_clients(text: &str, port: u16, exclude: &[u32]) -> bool {
    const NOT_LIVE: [&str; 9] = [
        "LISTENING",
        "SYN_SENT",
        "FIN_WAIT_1",
        "FIN_WAIT_2",
        "CLOSE_WAIT",
        "CLOSING",
        "LAST_ACK",
        "TIME_WAIT",
        "CLOSED",
    ];
    let port_of = |endpoint: &str| {
        endpoint
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
    };
    text.lines().any(|line| {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let &[proto, local, foreign, state, pid] = cols.as_slice() else {
            return false;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            return false;
        };
        proto.eq_ignore_ascii_case("TCP")
            && !NOT_LIVE.contains(&state)
            && port_of(foreign) != Some(0)
            && pid != 0
            && !exclude.contains(&pid)
            && (port_of(local) == Some(port) || port_of(foreign) == Some(port))
    })
}

/// The last `n` lines of a log file, for error reports.
pub fn log_tail(path: &Path, n: usize) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|t| {
            let lines: Vec<&str> = t.lines().collect();
            lines[lines.len().saturating_sub(n)..]
                .iter()
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Is the first-boot setup done, and the home app the user's launcher?
const SETUP_STATE: &str = "settings get global device_provisioned; \
    cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.HOME";

/// Reads [`SETUP_STATE`]'s output. Until the user is unlocked the home app is
/// `FallbackHome`, then the emulator images' own setup activity
/// (`com.android.sdksetup`, `com.google.android.googlesdksetup`), which
/// disables itself when it is done.
fn is_set_up(state: &str) -> bool {
    state.lines().next().map(str::trim) == Some("1")
        && !["/.FallbackHome", "sdksetup/"]
            .iter()
            .any(|home| state.contains(home))
}

/// Waits until Android has finished its first-boot setup, for at most
/// `within`; `false` when it didn't. It goes on after `sys.boot_completed`,
/// and an app started before it ends loses the front to the launcher (API 35)
/// or gets it back when Home is pressed (API 33).
async fn wait_set_up(
    adb: &Adb,
    within: Duration,
    check: impl Fn() -> JidrResult<()>,
) -> JidrResult<bool> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        check()?;
        let state = adb.shell_status(SETUP_STATE).await;
        if state.is_ok_and(|(_, out)| is_set_up(&out)) {
            return Ok(true);
        }
        sleep(Duration::from_millis(500)).await;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jidr_testkit::{install_fake, install_fake_fn};
    use serde_json::json;
    use std::path::PathBuf;

    const PRIORITY: &str = "priority=0 preferredOrder=0 match=0x108000 isDefault=true\n";
    const LAUNCHER: &str = "com.google.android.apps.nexuslauncher/.NexusLauncherActivity\n";

    #[test]
    fn setup_is_done_when_the_home_app_is_a_launcher() {
        let state = |set: &str, home: &str| is_set_up(&format!("{set}\n{PRIORITY}{home}"));
        assert!(state("1", LAUNCHER));
        assert!(!state("0", LAUNCHER));
        assert!(!state("null", LAUNCHER));
        for home in [
            "com.android.settings/.FallbackHome\n",
            "com.google.android.sdksetup/.DefaultActivity\n",
            "com.google.android.googlesdksetup/.DefaultActivity\n",
        ] {
            assert!(!state("1", home), "{home}");
        }
        assert!(!is_set_up(""));
    }

    /// An adb whose device is still setting up for the first `busy` reads.
    fn adb_set_up_after(busy: usize) -> (tempfile::TempDir, Adb) {
        let dir = tempfile::tempdir().unwrap();
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let bin = install_fake_fn(dir.path(), "adb", move |call, reply| {
            assert_eq!(call.arg(1), SETUP_STATE);
            let read = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            reply.out(if read < busy { "0\n" } else { "1\n" });
            reply.out(LAUNCHER);
            0
        })
        .unwrap();
        (dir, Adb::new(bin))
    }

    /// Regression (API 33 and 35 CI): `device.start` returned while the setup
    /// went on, and the app started next didn't keep, or didn't leave, the front.
    #[tokio::test]
    async fn a_boot_waits_for_androids_setup() {
        let long = Duration::from_secs(20);
        let (_d, adb) = adb_set_up_after(2);
        assert!(wait_set_up(&adb, long, || Ok(())).await.unwrap());

        let (_d, adb) = adb_set_up_after(usize::MAX);
        let short = Duration::from_millis(100);
        assert!(!wait_set_up(&adb, short, || Ok(())).await.unwrap());
        let stopped = || Err(JidrError::sdk("emulator exited"));
        assert!(wait_set_up(&adb, long, stopped).await.is_err());
    }

    #[test]
    fn stop_saves_quick_boot_over_grpc_only_on_windows() {
        // W10b: Windows' save-on-exit left an unloadable default_boot.
        assert!(quick_boot_save_over_grpc("windows"));
        assert!(!quick_boot_save_over_grpc("macos"));
        assert!(!quick_boot_save_over_grpc("linux"));
        assert_eq!(stop_plan("windows", true), StopPlan::SaveThenKill);
        assert_eq!(stop_plan("windows", false), StopPlan::Graceful);
        assert_eq!(stop_plan("macos", true), StopPlan::Graceful);
        assert_eq!(stop_plan("linux", false), StopPlan::Graceful);
    }

    /// Regression: the emulator's own kill timer ends a long save too.
    #[test]
    fn a_stop_near_the_timeout_counts_as_cut_short() {
        let quick = Duration::from_secs(9);
        assert_eq!(stop_outcome(true, quick), StopOutcome::Clean);
        assert_eq!(stop_outcome(false, quick), StopOutcome::CutShort);
        assert_eq!(stop_outcome(true, SHUTDOWN_TIMEOUT), StopOutcome::CutShort);
        let just_before = SHUTDOWN_TIMEOUT - Duration::from_secs(1);
        assert_eq!(stop_outcome(true, just_before), StopOutcome::CutShort);
    }

    #[test]
    fn windows_turns_off_file_backed_quick_boot() {
        let ports = Ports {
            console: 5556,
            adb: 5557,
            grpc: 9000,
        };
        let line = |os: &str, extra: &[&str]| {
            let opts = LaunchOptions {
                extra_args: extra.iter().map(|s| s.to_string()).collect(),
                ..LaunchOptions::default()
            };
            AospBackend::args_for_os(&spec(), &opts, ports, os).join(" ")
        };
        assert!(line("windows", &[]).ends_with("-feature -QuickbootFileBacked"));
        assert!(!line("macos", &[]).contains("-feature"));
        assert!(!line("linux", &[]).contains("-feature"));
        // One list, not a second `-feature` (regression: root modes pass one).
        let root = ["-feature", "-SystemAsRoot"];
        let w = line("windows", &root);
        assert!(
            w.ends_with("-feature -SystemAsRoot,-QuickbootFileBacked"),
            "{w}"
        );
        assert_eq!(w.matches("-feature").count(), 1, "{w}");
        assert!(line("macos", &root).ends_with("-feature -SystemAsRoot"));
        // Already off: not repeated.
        let twice = ["-feature", "-QuickbootFileBacked"];
        assert!(line("windows", &twice).ends_with("-feature -QuickbootFileBacked"));
    }

    fn spec() -> LaunchSpec {
        LaunchSpec {
            avd: "dev1".into(),
            avd_home: PathBuf::from("/avd"),
            sdk_root: PathBuf::from("/sdk"),
            sysdir: PathBuf::from("/jidr/sdk/system-images/android-35/google_apis/arm64-v8a"),
            emulator: PathBuf::from("/sdk/emulator/emulator"),
            adb: PathBuf::from("/sdk/platform-tools/adb"),
            log_dir: PathBuf::from("/logs"),
        }
    }

    /// The launcher (pid 1) is gone but its QEMU child (pid 2) lives on:
    /// the stop must keep waiting until the child is gone too.
    #[tokio::test]
    async fn wait_all_gone_waits_for_a_child_outliving_the_launcher() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let child_alive = Arc::new(AtomicBool::new(true));
        let flag = child_alive.clone();
        let alive = move |pid: u32| {
            let flag = flag.clone();
            async move { pid == 2 && flag.load(Ordering::SeqCst) }
        };
        // Still alive after the wait: reported as not gone.
        assert!(!wait_all_gone(&[1, 2], Duration::from_millis(250), &alive).await);
        // The child exits while we wait: reported as gone.
        let flag = child_alive.clone();
        tokio::spawn(async move {
            sleep(Duration::from_millis(300)).await;
            flag.store(false, Ordering::SeqCst);
        });
        assert!(wait_all_gone(&[1, 2], Duration::from_secs(10), &alive).await);
    }

    #[tokio::test]
    async fn wait_all_gone_returns_at_once_when_nothing_runs() {
        assert!(wait_all_gone(&[1, 2], Duration::ZERO, |_| async { false }).await);
        assert!(wait_all_gone(&[], Duration::ZERO, |_| async { true }).await);
    }

    /// Windows' two processes, on any OS: a tracked launcher acting out
    /// `launcher_rule`, and its QEMU, which the instance is recorded as.
    /// Returns the instance and the launcher's pid.
    fn launcher_and_qemu(
        backend: &AospBackend,
        dir: &Path,
        launcher_rule: serde_json::Value,
    ) -> (InstanceInfo, u32) {
        let spawn = |name: &str, rule: serde_json::Value| {
            let exe = install_fake(dir, name, &json!([rule])).unwrap();
            Command::new(exe).stdin(Stdio::null()).spawn().unwrap()
        };
        let (launcher, _) = backend.track(spawn("emulator", launcher_rule)).unwrap();
        let mut qemu = spawn("qemu", json!({ "sleep_ms": 30_000 }));
        let pid = qemu.id().unwrap();
        // Reaped once it dies, so that it doesn't look alive on Unix.
        tokio::spawn(async move { qemu.wait().await });
        backend.record_as(launcher, pid);
        let instance = InstanceInfo {
            avd: "dev1".into(),
            pid,
            console_port: 1,
            adb_port: 2,
            grpc_port: 3,
            adb_serial: "127.0.0.1:2".into(),
            grpc_token: "tok".into(),
            started_at: Utc::now(),
            log_path: None,
        };
        (instance, launcher)
    }

    async fn end(pid: u32) {
        kill_tree(pid).await;
        assert!(wait_all_gone(&[pid], KILL_WAIT, process_alive).await);
    }

    /// Regression (#184): the instance is recorded as QEMU, but only its
    /// launcher has an exit status we can read. A crash reports both.
    #[tokio::test]
    async fn a_crash_of_qemu_carries_its_launchers_status() {
        let dir = tempfile::tempdir().unwrap();
        let backend = AospBackend::new();
        let (instance, launcher) = launcher_and_qemu(
            &backend,
            dir.path(),
            json!({ "sleep_ms": 4_000, "exit": 3 }),
        );
        assert!(backend.exit_watch(instance.pid).is_some());
        assert!(backend.exit_watch(launcher).is_none(), "filed once");
        assert!(backend.is_alive(&instance).await);

        end(instance.pid).await;
        let report = backend.crash_watch(&instance, dir.path()).await;
        assert_eq!(report.kind, crate::CrashKind::Exited);
        assert_eq!(report.pid, instance.pid);
        assert_eq!(report.exit_code, Some(3), "{}", report.reason);
    }

    /// Regression (#184): a launcher that hangs around must not hide that
    /// the process we recorded is gone.
    #[tokio::test]
    async fn a_dead_qemu_is_noticed_while_its_launcher_lingers() {
        let dir = tempfile::tempdir().unwrap();
        let backend = AospBackend::new();
        let (instance, launcher) =
            launcher_and_qemu(&backend, dir.path(), json!({ "sleep_ms": 30_000 }));
        let soon = Duration::from_millis(200);
        assert_eq!(backend.exited_within(&instance, soon).await, None);

        end(instance.pid).await;
        assert!(!backend.is_alive(&instance).await);
        assert_eq!(backend.exited_within(&instance, soon).await, Some(None));
        end(launcher).await;
    }

    /// Regression (#184): the launcher isn't in the recorded process's tree,
    /// yet stopping ends it too.
    #[tokio::test]
    async fn stopping_ends_qemu_and_its_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let backend = AospBackend::new();
        let (instance, launcher) =
            launcher_and_qemu(&backend, dir.path(), json!({ "sleep_ms": 30_000 }));
        let tree = backend.instance_tree(&instance).await;
        assert!(
            tree.contains(&launcher) && tree.contains(&instance.pid),
            "{tree:?}"
        );

        backend.stop_without_save(&instance).await.unwrap();
        assert!(!process_alive(instance.pid).await);
        assert!(!process_alive(launcher).await);
        assert!(backend.exit_watch(instance.pid).is_none());
    }

    /// The port of a gRPC server that accepts and never answers, as a
    /// frozen emulator's does (`kill -STOP`).
    fn frozen_port() -> (std::net::TcpListener, u16) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    /// A hung emulator is still ended: the gRPC calls before the kill are
    /// bounded.
    #[tokio::test]
    async fn stopping_a_frozen_emulator_goes_on_to_the_kill() {
        for save in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let backend = AospBackend::new();
            let (mut instance, launcher) =
                launcher_and_qemu(&backend, dir.path(), json!({ "sleep_ms": 30_000 }));
            let (_grpc, grpc_port) = frozen_port();
            let (_console, console_port) = frozen_port();
            instance.grpc_port = grpc_port;
            instance.console_port = console_port;

            let stop = async {
                if save {
                    let (answer, within) = (Duration::from_millis(200), Duration::from_secs(2));
                    let outcome = backend.stop_within(&instance, answer, within).await?;
                    assert_eq!(outcome, StopOutcome::CutShort);
                    Ok(())
                } else {
                    backend.stop_without_save(&instance).await
                }
            };
            timeout(Duration::from_secs(60), stop)
                .await
                .expect("stop waited for the frozen emulator")
                .unwrap();
            assert!(!process_alive(instance.pid).await);
            end(launcher).await;
        }
    }

    /// A shutdown request without an answer in time isn't a refusal: the
    /// emulator may be saving, so it still gets its time to exit.
    #[tokio::test]
    async fn an_emulator_slow_to_answer_the_shutdown_is_not_killed() {
        let dir = tempfile::tempdir().unwrap();
        let backend = AospBackend::new();
        let (mut instance, launcher) =
            launcher_and_qemu(&backend, dir.path(), json!({ "sleep_ms": 30_000 }));
        let (_grpc, grpc_port) = frozen_port();
        instance.grpc_port = grpc_port;

        let within = Duration::from_secs(30);
        let down = backend.shut_down(&instance, Duration::from_millis(100), within);
        let saved = async {
            sleep(Duration::from_secs(2)).await;
            let killed = !process_alive(instance.pid).await;
            end(instance.pid).await;
            end(launcher).await;
            killed
        };
        let (exited, killed) = tokio::join!(down, saved);
        assert!(exited && !killed, "exited: {exited}, killed: {killed}");
    }

    /// Only a prompt refusal ends the wait for the exit. An accepted request
    /// must not be polled again: that panicked, and `device.stop` with it.
    #[tokio::test]
    async fn only_a_prompt_refusal_ends_the_wait_for_the_exit() {
        let second = Duration::from_secs(1);
        let within = |ask, answer| timeout(Duration::from_millis(300), refusal(ask, answer));
        let ask = |after_ms, accepted| async move {
            sleep(Duration::from_millis(after_ms)).await;
            accepted
        };
        assert!(within(ask(0, false), second).await.is_ok());
        assert!(within(ask(0, true), second).await.is_err());
        // Late answers, either way.
        let soon = Duration::from_millis(20);
        assert!(within(ask(100, true), soon).await.is_err());
        assert!(within(ask(100, false), soon).await.is_err());
    }

    /// One that can't be asked is killed without the wait.
    #[tokio::test]
    async fn an_emulator_that_refuses_the_shutdown_is_not_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let backend = AospBackend::new();
        let (mut instance, launcher) =
            launcher_and_qemu(&backend, dir.path(), json!({ "sleep_ms": 30_000 }));
        let (closed, port) = frozen_port();
        drop(closed);
        instance.grpc_port = port;
        let down = backend.shut_down(&instance, GRPC_CALL_TIMEOUT, SHUTDOWN_TIMEOUT);
        assert_eq!(timeout(Duration::from_secs(20), down).await, Ok(false));
        end(instance.pid).await;
        end(launcher).await;
    }

    #[tokio::test]
    async fn saving_a_frozen_emulator_fails_instead_of_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let backend = AospBackend::new();
        let (mut instance, launcher) =
            launcher_and_qemu(&backend, dir.path(), json!({ "sleep_ms": 30_000 }));
        let (_grpc, grpc_port) = frozen_port();
        instance.grpc_port = grpc_port;

        let e = timeout(
            Duration::from_secs(60),
            backend.save_snapshot(&instance, "s", dir.path()),
        )
        .await
        .expect("the save waited for the frozen emulator")
        .unwrap_err();
        assert!(e.message.contains("didn't answer"), "{e}");
        end(instance.pid).await;
        end(launcher).await;
    }

    #[test]
    fn args_cover_every_option() {
        let ports = Ports {
            console: 5556,
            adb: 5557,
            grpc: 9000,
        };
        let base =
            AospBackend::args_for_os(&spec(), &LaunchOptions::default(), ports, "linux").join(" ");
        assert!(base.starts_with(
            "-avd dev1 -sysdir /jidr/sdk/system-images/android-35/google_apis/arm64-v8a -no-window -no-boot-anim -grpc-use-token -grpc 9000 -port 5556 -gpu "
        ));
        assert!(!base.contains("-no-snapshot"), "D29: quick boot by default");
        assert!(!base.contains("-no-audio"));
        assert!(
            !base.contains("-writable-system"),
            "#25: /system is read-only unless asked"
        );

        let opts = LaunchOptions {
            extra_args: vec!["-feature".into(), "-SystemAsRoot".into()],
            ramdisk: Some(PathBuf::from("/avd/dev1.avd/jidr/ramdisk.magisk-27.img")),
            cold_boot: true,
            snapshot: None,
            wipe: true,
            gpu: Some("swiftshader".into()),
            audio: false,
            snapshot_save: false,
            writable_system: true,
            boot_timeout: Duration::from_secs(1),
            camera_back: Some("webcam0".into()),
            camera_front: Some("emulated".into()),
        };
        let all = AospBackend::args_for_os(&spec(), &opts, ports, "linux").join(" ");
        for want in [
            "-gpu swiftshader",
            "-no-snapshot-load",
            "-no-snapshot-save",
            "-wipe-data",
            "-no-audio",
            "-ramdisk /avd/dev1.avd/jidr/ramdisk.magisk-27.img",
            "-camera-back webcam0",
            "-camera-front emulated",
            "-writable-system",
        ] {
            assert!(all.contains(want), "missing {want}: {all}");
        }
        assert!(all.ends_with("-feature -SystemAsRoot"), "extra args last");
        assert!(!all.contains("-snapshot "), "a cold boot never resumes");

        let resume = LaunchOptions {
            snapshot: Some("jidr-base".into()),
            snapshot_save: false,
            ..LaunchOptions::default()
        };
        let r = AospBackend::args(&spec(), &resume, ports).join(" ");
        assert!(
            r.contains("-snapshot jidr-base") && r.contains("-no-snapshot-save"),
            "{r}"
        );
    }

    #[test]
    fn log_tail_returns_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("l.log");
        std::fs::write(&p, "a\nb\nc\nd\n").unwrap();
        assert_eq!(log_tail(&p, 2), vec!["c", "d"]);
        assert!(log_tail(&dir.path().join("missing"), 2).is_empty());
    }

    /// A fake `emulator` that exits immediately: start fails fast with the
    /// log path, and the ports go back to the pool.
    #[tokio::test]
    async fn early_exit_is_reported_with_log() {
        let dir = tempfile::tempdir().unwrap();
        let emu = install_fake(
            dir.path(),
            "emulator",
            &json!([{ "stderr": "FATAL: no such AVD\n", "exit": 1 }]),
        )
        .unwrap();
        let s = LaunchSpec {
            emulator: emu,
            log_dir: dir.path().join("logs"),
            ..spec()
        };
        let backend = AospBackend::new();
        let stages = Mutex::new(Vec::new());
        let err = backend
            .start(
                &s,
                &LaunchOptions::default(),
                &|st| stages.lock().unwrap().push(st),
                &Cancel::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Sdk, "{err}");
        assert!(err.message.contains("exited"), "{err}");
        let tail = err.data.unwrap()["tail"].clone();
        assert!(tail.to_string().contains("no such AVD"), "{tail}");
        assert_eq!(*stages.lock().unwrap(), vec![BootStage::Spawned]);
        assert!(backend.exits.lock().unwrap().is_empty(), "nothing tracked");
    }

    /// Linux without KVM, Windows without the Windows Hypervisor Platform
    /// (#50): the emulator quits at once, and start says what it needs
    /// instead of only "exited".
    #[tokio::test]
    async fn a_kvm_failure_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let emu = install_fake(
            dir.path(),
            "emulator",
            &json!([{
                "stderr": "ERROR | x86_64 emulation currently requires hardware acceleration!\n\
                           CPU acceleration status: /dev/kvm is not found: VT feature disabled in BIOS/UEFI\n",
                "exit": 1
            }]),
        )
        .unwrap();
        let s = LaunchSpec {
            emulator: emu,
            log_dir: dir.path().join("logs"),
            ..spec()
        };
        let err = AospBackend::new()
            .start(&s, &LaunchOptions::default(), &|_| {}, &Cancel::new())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Sdk, "{err}");
        if cfg!(windows) {
            assert!(
                err.message
                    .contains("it needs the Windows Hypervisor Platform"),
                "{err}"
            );
            assert!(
                err.message.contains("\"Windows Hypervisor Platform\""),
                "{err}"
            );
        } else {
            assert!(err.message.contains("it needs KVM"), "{err}");
            assert!(err.message.contains("/dev/kvm"), "{err}");
        }
        assert!(!mentions_kvm(&["FATAL: no such AVD".to_string()]));
        assert!(mentions_kvm(&[
            "This user doesn't have permissions to use KVM".to_string()
        ]));
    }

    /// A fake `emulator` that dies on the host GPU and fails differently in
    /// software. Every launch's arguments go to `args.log`, one line each.
    fn gpu_fake(dir: &Path) -> LaunchSpec {
        let log = dir.join("args.log");
        // `args` builds the command line in a fixed order: `-gpu` comes
        // after `-avd`, `-sysdir`, the window flags and the two ports.
        let emu = install_fake(
            dir,
            "emulator",
            &json!([
                {
                    "args": ["-avd", "*", "-sysdir", "*", "-no-window", "-no-boot-anim",
                             "-grpc-use-token", "-grpc", "*", "-port", "*", "-gpu", "host"],
                    "log_args_to": log,
                    "stderr": "emulator: ERROR: Could not initialize OpenglES emulation\n",
                    "exit": 1
                },
                { "log_args_to": log, "stderr": "FATAL: no such AVD\n", "exit": 1 }
            ]),
        )
        .unwrap();
        LaunchSpec {
            emulator: emu,
            log_dir: dir.join("logs"),
            ..spec()
        }
    }

    /// The `-gpu` value of each launch the fake saw, in order.
    fn gpus(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("args.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                it.by_ref().find(|a| *a == "-gpu")?;
                it.next().map(str::to_string)
            })
            .collect()
    }

    /// D55: a defaulted `host` that fails on the GPU is retried once with
    /// `swiftshader`; a GPU the caller chose is not.
    #[tokio::test]
    async fn a_host_gpu_failure_retries_in_software() {
        let dir = tempfile::tempdir().unwrap();
        let s = gpu_fake(dir.path());
        let backend = AospBackend::new();
        let err = backend
            .start_with_gpu(
                &s,
                &LaunchOptions::default(),
                "host",
                &|_| {},
                &Cancel::new(),
            )
            .await
            .unwrap_err();
        let tail = err.data.unwrap()["tail"].to_string();
        assert!(tail.contains("no such AVD"), "{tail}");
        assert_eq!(gpus(dir.path()), ["host", "swiftshader"]);

        let chosen = LaunchOptions {
            gpu: Some("host".into()),
            ..LaunchOptions::default()
        };
        let err = backend
            .start_with_gpu(&s, &chosen, "host", &|_| {}, &Cancel::new())
            .await
            .unwrap_err();
        let tail = err.data.unwrap()["tail"].to_string();
        assert!(
            tail.contains("OpenglES"),
            "no retry for a chosen GPU: {tail}"
        );
        assert_eq!(gpus(dir.path()), ["host", "swiftshader", "host"]);

        let headless = backend
            .start_with_gpu(
                &s,
                &LaunchOptions::default(),
                "swiftshader",
                &|_| {},
                &Cancel::new(),
            )
            .await
            .unwrap_err();
        assert!(!headless.message.contains("OpenglES"));
        assert_eq!(
            gpus(dir.path()),
            ["host", "swiftshader", "host", "swiftshader"]
        );
    }

    #[test]
    fn gpu_failures_are_told_apart_from_kvm_ones() {
        let lines = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(mentions_gpu(&lines(&["Failed to initialize EGL display"])));
        assert!(mentions_gpu(&lines(&["vkCreateInstance failed: -9"])));
        assert!(mentions_gpu(&lines(&[
            "libGL error: failed to load driver: iris"
        ])));
        assert!(!mentions_gpu(&lines(&["FATAL: no such AVD"])));
        let kvm = JidrError::sdk("exited").with_data(serde_json::json!({
            "tail": ["/dev/kvm is not found", "Could not initialize OpenglES emulation"]
        }));
        assert!(!gpu_failed(&kvm), "a KVM failure isn't retried in software");
        let gpu = JidrError::sdk("exited").with_data(serde_json::json!({
            "tail": ["Could not initialize OpenglES emulation"]
        }));
        assert!(gpu_failed(&gpu));
        assert!(!gpu_failed(&JidrError::sdk("no tail")));
    }

    /// Regression (Phase 13c): the emulator's default 20 s kill timer cut the
    /// quick-boot save short; the launch must raise it.
    #[tokio::test]
    async fn launch_gives_the_exit_save_time() {
        let dir = tempfile::tempdir().unwrap();
        let emu = install_fake(
            dir.path(),
            "emulator",
            &json!([{ "stderr": "wait={env:ANDROID_EMULATOR_WAIT_TIME_BEFORE_KILL}\n", "exit": 1 }]),
        )
        .unwrap();
        let s = LaunchSpec {
            emulator: emu,
            log_dir: dir.path().join("logs"),
            ..spec()
        };
        let err = AospBackend::new()
            .start(&s, &LaunchOptions::default(), &|_| {}, &Cancel::new())
            .await
            .unwrap_err();
        let tail = err.data.unwrap()["tail"].to_string();
        assert!(
            tail.contains(&format!("wait={}", SHUTDOWN_TIMEOUT.as_secs())),
            "{tail}"
        );
    }

    #[tokio::test]
    async fn cancel_stops_a_boot() {
        let dir = tempfile::tempdir().unwrap();
        let emu = install_fake(dir.path(), "emulator", &json!([{ "sleep_ms": 30_000 }])).unwrap();
        let s = LaunchSpec {
            emulator: emu,
            log_dir: dir.path().join("logs"),
            ..spec()
        };
        let backend = AospBackend::new();
        let cancel = Cancel::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            sleep(Duration::from_millis(300)).await;
            c2.cancel();
        });
        let err = backend
            .start(&s, &LaunchOptions::default(), &|_| {}, &cancel)
            .await
            .unwrap_err();
        assert!(jidr_core::cancel::is_cancelled(&err), "{err}");
    }

    /// `netstat -ano -p TCP` on Windows: the daemon (pid 100) and a player
    /// (pid 300) talk to the emulator's gRPC port 8554 (emulator pid 200).
    const NETSTAT: &str = "
Active Connections

  Proto  Local Address          Foreign Address        State           PID
  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       1000
  TCP    127.0.0.1:8554         0.0.0.0:0              LISTENING       200
  TCP    127.0.0.1:8554         127.0.0.1:50001        ESTABLISHED     200
  TCP    127.0.0.1:50001        127.0.0.1:8554         ESTABLISHED     100
  TCP    127.0.0.1:8554         127.0.0.1:50002        ESTABLISHED     200
  TCP    127.0.0.1:50002        127.0.0.1:8554         ESTABLISHED     300
  TCP    127.0.0.1:50003        127.0.0.1:8554         TIME_WAIT       0
  TCP    [::1]:5037             [::]:0                 LISTENING       400
";

    #[test]
    fn netstat_finds_other_clients() {
        assert!(
            netstat_has_clients(NETSTAT, 8554, &[100, 200]),
            "the player"
        );
        assert!(!netstat_has_clients(NETSTAT, 8554, &[100, 200, 300]));
        assert!(!netstat_has_clients(NETSTAT, 9000, &[100, 200]));
        assert!(!netstat_has_clients("", 8554, &[]));
    }

    /// German Windows: the state words are translated, the pid decides.
    #[test]
    fn netstat_doesnt_need_english_states() {
        let de = NETSTAT
            .replace("ESTABLISHED", "HERGESTELLT")
            .replace("LISTENING", "ABHÖREN")
            .replace("TIME_WAIT", "WARTEND");
        assert!(netstat_has_clients(&de, 8554, &[100, 200]));
        assert!(!netstat_has_clients(&de, 8554, &[100, 200, 300]));
        let only_listening =
            "  TCP    127.0.0.1:8554         0.0.0.0:0              ABHÖREN         999\n";
        assert!(
            !netstat_has_clients(only_listening, 8554, &[]),
            "a listening socket isn't a client"
        );
    }
}
