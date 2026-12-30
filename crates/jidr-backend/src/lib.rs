//! Backend trait and the AOSP emulator backend (spawn, discovery, gRPC/console
//! clients, ports, boot wait, crash detection).

pub mod adopt;
pub mod aosp;
pub mod audio;
pub mod console;
pub mod crash;
pub mod discovery;
pub mod fake;
pub mod grpc;
pub mod ports;
pub mod screen;
pub mod testing;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use jidr_core::{Cancel, DeviceRuntime, JidrResult};
use serde::{Deserialize, Serialize};

pub use aosp::AospBackend;
pub use console::Console;
pub use crash::{CrashKind, CrashReport};
pub use ports::{PortAllocator, Ports};
pub use screen::{DeviceInput, FrameStream, InputSink, RawFrame, map_touch};

/// What to launch.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
    /// AVD id.
    pub avd: String,
    /// `ANDROID_AVD_HOME` (Jidr's own AVD home).
    pub avd_home: PathBuf,
    /// `ANDROID_SDK_ROOT`: the SDK holding the system image.
    pub sdk_root: PathBuf,
    /// The system image directory, passed as `-sysdir`. The emulator from
    /// Android Studio's SDK rejects Jidr's private SDK as `ANDROID_SDK_ROOT`
    /// ("Broken AVD system path") when it holds only system images, so the
    /// image is always named explicitly.
    pub sysdir: PathBuf,
    /// The `emulator` binary.
    pub emulator: PathBuf,
    /// The `adb` binary.
    pub adb: PathBuf,
    /// Directory for per-boot emulator logs.
    pub log_dir: PathBuf,
}

/// How to launch. `ramdisk` is the hook the root engine uses for Magisk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOptions {
    /// Extra emulator arguments, appended last.
    pub extra_args: Vec<String>,
    /// `-ramdisk <path>`: boot a patched per-device ramdisk.
    pub ramdisk: Option<PathBuf>,
    /// `-no-snapshot-load`: ignore the quick-boot snapshot.
    pub cold_boot: bool,
    /// `-snapshot <name>`: resume this snapshot instead of the quick-boot one.
    pub snapshot: Option<String>,
    /// `-wipe-data`.
    pub wipe: bool,
    /// `-gpu` mode; `None` = [`default_gpu`], with one [`SOFTWARE_GPU`]
    /// retry when `host` fails to start.
    pub gpu: Option<String>,
    /// `-camera-back`: `emulated`, `virtualscene`, `none` or `webcamN` (R7, D36).
    pub camera_back: Option<String>,
    /// `-camera-front`: same values.
    pub camera_front: Option<String>,
    /// Guest audio to the host; `false` adds `-no-audio`.
    pub audio: bool,
    /// Save the quick-boot snapshot when stopped (D29); `false` adds `-no-snapshot-save`.
    pub snapshot_save: bool,
    /// `-writable-system`: a writable copy of the system image, so `adb
    /// remount` can make `/system` read-write (#25, adb-root devices only).
    pub writable_system: bool,
    pub boot_timeout: Duration,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            extra_args: Vec::new(),
            ramdisk: None,
            camera_back: None,
            camera_front: None,
            cold_boot: false,
            snapshot: None,
            wipe: false,
            gpu: None,
            audio: true,
            snapshot_save: true,
            writable_system: false,
            boot_timeout: Duration::from_secs(300),
        }
    }
}

/// A valid `-camera-back` / `-camera-front` value.
pub fn valid_camera(v: &str) -> bool {
    matches!(v, "emulated" | "virtualscene" | "none")
        || v.strip_prefix("webcam")
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// The software renderer: no GL or Vulkan drivers needed. It replaces
/// `swiftshader_indirect`, deprecated since emulator 36.4.9 (#50).
pub const SOFTWARE_GPU: &str = "swiftshader";

/// The `-gpu` mode used when a launch doesn't pick one: [`gpu_for`] this
/// host, with a display as [`has_display`] reads it from the environment.
pub fn default_gpu() -> &'static str {
    let display = has_display(std::env::consts::OS, |v| std::env::var_os(v));
    gpu_for(std::env::consts::OS, display)
}

/// Whether this host is a desktop with a display, read through `lookup`
/// (the environment, in [`default_gpu`]).
///
/// On Windows that is an interactive session: `SESSIONNAME` is `Console`
/// at the desk and `RDP-Tcp#<n>` over Remote Desktop, and is not set in a
/// service session. `CI` and `GITHUB_ACTIONS` (GitHub sets both on every
/// hosted runner) rule it out whatever `SESSIONNAME` says, so a CI runner
/// never gets `host` by mistake; a value of `0` or `false` (any case) counts
/// as unset. Elsewhere it is `DISPLAY` or
/// `WAYLAND_DISPLAY`.
pub fn has_display(os: &str, lookup: impl Fn(&str) -> Option<OsString>) -> bool {
    let set = |v: &str| lookup(v).is_some_and(|s| !s.is_empty());
    if os == "windows" {
        let ci = |v: &str| {
            lookup(v).is_some_and(|s| {
                let s = s.to_string_lossy();
                let s = s.trim();
                !s.is_empty() && s != "0" && !s.eq_ignore_ascii_case("false")
            })
        };
        set("SESSIONNAME") && !ci("CI") && !ci("GITHUB_ACTIONS")
    } else {
        set("DISPLAY") || set("WAYLAND_DISPLAY")
    }
}

/// `host` on macOS (ADR-0001) and on desktops with a display (Linux, and
/// Windows in an interactive session), where the GPU drivers are real;
/// [`SOFTWARE_GPU`] on headless hosts such as servers and CI. A `host` launch that fails on the GPU is retried once
/// in software (D55).
pub fn gpu_for(os: &str, display: bool) -> &'static str {
    if os == "macos" || display {
        "host"
    } else {
        SOFTWARE_GPU
    }
}

/// Boot progress, reported as it happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BootStage {
    Spawned,
    GrpcReady,
    AdbOnline,
    Booted,
}

impl BootStage {
    /// Rough progress for job reporting.
    pub fn progress(self) -> f32 {
        match self {
            Self::Spawned => 0.1,
            Self::GrpcReady => 0.3,
            Self::AdbOnline => 0.5,
            Self::Booted => 1.0,
        }
    }
}

/// How [`Backend::stop`] ended the instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// It shut down by itself, in time.
    Clean,
    /// It was killed, or ran into its own kill timer: a quick-boot save it
    /// was writing may be unfinished.
    CutShort,
}

/// A running emulator instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InstanceInfo {
    pub avd: String,
    pub pid: u32,
    pub console_port: u16,
    pub adb_port: u16,
    pub grpc_port: u16,
    pub adb_serial: String,
    /// Bearer token for gRPC (`-grpc-use-token`). Never logged.
    pub grpc_token: String,
    pub started_at: DateTime<Utc>,
    /// The emulator's stdout/stderr log for this boot (`None` when adopted).
    pub log_path: Option<PathBuf>,
}

impl InstanceInfo {
    pub fn ports(&self) -> Ports {
        Ports {
            console: self.console_port,
            adb: self.adb_port,
            grpc: self.grpc_port,
        }
    }

    pub fn runtime(&self) -> DeviceRuntime {
        DeviceRuntime {
            pid: self.pid,
            console_port: self.console_port,
            adb_serial: self.adb_serial.clone(),
            grpc_port: self.grpc_port,
            started_at: self.started_at,
        }
    }
}

pub type BootProgress<'a> = &'a (dyn Fn(BootStage) + Send + Sync);

/// A device backend. Object-safe so the daemon can run against a fake.
#[async_trait]
pub trait Backend: Send + Sync + std::fmt::Debug {
    /// Launches and waits until the device has booted.
    async fn start(
        &self,
        spec: &LaunchSpec,
        opts: &LaunchOptions,
        progress: BootProgress<'_>,
        cancel: &Cancel,
    ) -> JidrResult<InstanceInfo>;

    /// Shuts the device down gracefully (saving the quick-boot snapshot when
    /// it was launched with `snapshot_save`), killing it if it hangs.
    async fn stop(&self, instance: &InstanceInfo) -> JidrResult<StopOutcome>;

    /// True if the instance's process is still running.
    async fn is_alive(&self, instance: &InstanceInfo) -> bool;

    /// Emulators still running Jidr AVDs under `avd_home` (daemon restart).
    async fn adopt(&self, avd_home: &Path) -> Vec<InstanceInfo>;

    /// Resolves when the instance crashes (D9: report, never restart).
    async fn wait_for_crash(&self, instance: &InstanceInfo, log_dir: &Path) -> CrashReport;

    /// Saves snapshot `name` of the running instance (`SnapshotService`)
    /// into `<avd_dir>/snapshots/<name>`.
    async fn save_snapshot(
        &self,
        instance: &InstanceInfo,
        name: &str,
        avd_dir: &Path,
    ) -> JidrResult<()>;

    /// Restores snapshot `name` in the running instance.
    async fn load_snapshot(&self, instance: &InstanceInfo, name: &str) -> JidrResult<()>;

    /// Ends the instance without the quick-boot save on exit (hibernate: the
    /// state was just saved under a name). Pauses the VM first, so no guest
    /// write is torn.
    async fn stop_without_save(&self, instance: &InstanceInfo) -> JidrResult<()>;

    /// After the guest was asked to shut down (`svc power shutdown`), waits
    /// up to `within` for it to power off. True once it has; the instance
    /// still has to be ended with [`stop_without_save`](Self::stop_without_save).
    async fn wait_powered_off(&self, instance: &InstanceInfo, within: Duration) -> bool;

    /// True while a client other than the daemon (the player, Android
    /// Studio) holds a gRPC connection to the instance. Idle detection.
    async fn has_clients(&self, _instance: &InstanceInfo) -> bool {
        false
    }

    /// Host memory the instance uses now, in MB (D42 budget). `None` when it
    /// can't be measured.
    async fn footprint_mb(&self, _instance: &InstanceInfo) -> Option<u64> {
        None
    }

    /// The instance's screen as raw frames, scaled into `width` × `height`
    /// with the device's aspect ratio and never above the device's size; 0
    /// for either side is the device's size (#140, D53). Each frame is drawn
    /// upright and carries its rotation. The stream ends when the device
    /// stops; drop it to stop capturing.
    async fn screen_frames(
        &self,
        _instance: &InstanceInfo,
        _width: u32,
        _height: u32,
    ) -> JidrResult<FrameStream> {
        Err(screen::unavailable())
    }

    /// Live input for the instance: touches in panel pixels (see
    /// [`map_touch`]), W3C keys, text and the wheel (#140, D53). Dropping
    /// the sink ends the input channel.
    async fn screen_input(&self, _instance: &InstanceInfo) -> JidrResult<InputSink> {
        Err(screen::unavailable())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_values() {
        for ok in ["emulated", "virtualscene", "none", "webcam0", "webcam12"] {
            assert!(valid_camera(ok), "{ok}");
        }
        for bad in ["webcam", "webcamX", "front", "", "webcam0; rm"] {
            assert!(!valid_camera(bad), "{bad}");
        }
    }

    /// Regression (#50): off macOS the default was `swiftshader_indirect`,
    /// deprecated since emulator 36.4.9, even on desktops with a GPU.
    #[test]
    fn the_default_gpu_is_host_with_a_display_and_software_without() {
        assert_eq!(gpu_for("macos", false), "host");
        assert_eq!(gpu_for("macos", true), "host");
        assert_eq!(gpu_for("linux", true), "host");
        assert_eq!(gpu_for("linux", false), "swiftshader");
        assert_eq!(SOFTWARE_GPU, "swiftshader");
        for os in ["macos", "linux", "windows"] {
            for display in [false, true] {
                assert!(!gpu_for(os, display).contains("indirect"));
            }
        }
        assert!(!default_gpu().contains("indirect"));
    }

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| OsString::from(v))
        }
    }

    fn gpu_in(os: &str, vars: &[(&str, &str)]) -> &'static str {
        gpu_for(os, has_display(os, env(vars)))
    }

    /// D54 / GAPS Q4: an interactive Windows desktop gets the host GPU.
    #[test]
    fn gpu_windows_console_session_is_host() {
        assert_eq!(gpu_in("windows", &[("SESSIONNAME", "Console")]), "host");
    }

    #[test]
    fn gpu_windows_rdp_session_is_host() {
        assert_eq!(gpu_in("windows", &[("SESSIONNAME", "RDP-Tcp#3")]), "host");
    }

    #[test]
    fn gpu_windows_without_a_session_is_software() {
        assert_eq!(gpu_in("windows", &[]), SOFTWARE_GPU);
        assert_eq!(gpu_in("windows", &[("SESSIONNAME", "")]), SOFTWARE_GPU);
        // Unix display variables mean nothing on Windows.
        assert_eq!(gpu_in("windows", &[("DISPLAY", ":0")]), SOFTWARE_GPU);
    }

    /// The CI runner must never get `host`, even if it had a session name.
    #[test]
    fn gpu_windows_ci_is_software_even_with_a_session() {
        for guard in [("CI", "true"), ("GITHUB_ACTIONS", "true")] {
            assert_eq!(
                gpu_in("windows", &[("SESSIONNAME", "Console"), guard]),
                SOFTWARE_GPU
            );
        }
    }

    #[test]
    fn gpu_windows_ci_false_or_zero_is_not_ci() {
        for off in ["false", "FALSE", "0", " false "] {
            for var in ["CI", "GITHUB_ACTIONS"] {
                assert_eq!(
                    gpu_in("windows", &[("SESSIONNAME", "Console"), (var, off)]),
                    "host",
                    "{var}={off}"
                );
            }
        }
    }

    #[test]
    fn gpu_linux_follows_the_display_variables() {
        assert_eq!(gpu_in("linux", &[("DISPLAY", ":0")]), "host");
        assert_eq!(gpu_in("linux", &[("WAYLAND_DISPLAY", "wayland-0")]), "host");
        assert_eq!(gpu_in("linux", &[]), SOFTWARE_GPU);
        assert_eq!(gpu_in("linux", &[("DISPLAY", "")]), SOFTWARE_GPU);
        assert_eq!(gpu_in("linux", &[("SESSIONNAME", "Console")]), SOFTWARE_GPU);
    }

    #[test]
    fn stages_progress_monotonically() {
        let s = [
            BootStage::Spawned,
            BootStage::GrpcReady,
            BootStage::AdbOnline,
            BootStage::Booted,
        ];
        assert!(s.windows(2).all(|w| w[0].progress() < w[1].progress()));
    }
}
