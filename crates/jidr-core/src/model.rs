//! The Jidr domain model, shared by the daemon, the clients and the providers.

use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A hardware profile: what the device looks like (D24: generic names).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HardwareProfile {
    /// Stable id, e.g. `phone-6.1-fhd`.
    pub id: String,
    /// Display name, e.g. `Phone 6.1″ FHD+`.
    pub name: String,
    #[serde(default)]
    pub form_factor: FormFactor,
    pub width: u32,
    pub height: u32,
    pub density: u32,
    pub ram_mb: u32,
    pub cpus: u32,
    /// Data partition size in MB.
    #[serde(default = "default_data_mb")]
    pub data_mb: u32,
    /// Extra `config.ini` keys applied at creation.
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    /// Requested build props (🔎 research: not applied in the MVP).
    #[serde(default)]
    pub build_props: BTreeMap<String, String>,
    /// Guest audio to the host; devices created from the profile start with
    /// `-no-audio` when `false`.
    #[serde(default = "yes")]
    pub audio: bool,
    /// `-camera-back` for devices created from the profile (`none` saves RAM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_back: Option<String>,
    /// `-camera-front`, same values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_front: Option<String>,
}

fn default_data_mb() -> u32 {
    6144
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FormFactor {
    #[default]
    Phone,
    Tablet,
    Foldable,
}

/// Identifies a system image: `system-images;android-35;google_apis;arm64-v8a`.
///
/// Since Android 16 QPR2 Google names images with a minor API version
/// (`android-36.1`, `android-37.0`) and previews with a suffix
/// (`android-37.2-beta3`); `minor` and `suffix` keep that part so the package
/// and folder names round-trip exactly (#123). `android-36` and `android-36.0`
/// are distinct packages.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct ImageRef {
    /// The API level (`android-37.1` → 37): what `api >= N` checks compare.
    pub api: u32,
    /// The minor API version: `android-36.1` → 1, `android-37.0` → 0, `android-35` → none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minor: Option<u32>,
    /// What follows the version after a `-`: `beta3` (a preview) or `ext19`
    /// (an SDK-extension build).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    /// `default`, `google_apis`, `google_apis_playstore`, `google_apis_ps16k`, `aosp_atd`, …
    pub tag: String,
    pub abi: String,
}

impl ImageRef {
    /// A release without a minor version: `android-<api>`.
    pub fn new(api: u32, tag: impl Into<String>, abi: impl Into<String>) -> Self {
        Self {
            api,
            minor: None,
            suffix: None,
            tag: tag.into(),
            abi: abi.into(),
        }
    }

    /// Builds from the version part of a package (`35`, `36.1`,
    /// `37.2-beta3`), a tag and an ABI. `None` when the version isn't one.
    pub fn with_version(version: &str, tag: &str, abi: &str) -> Option<Self> {
        let (number, suffix) = match version.split_once('-') {
            Some((n, s)) if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric()) => {
                (n, Some(s.to_string()))
            }
            Some(_) => return None,
            None => (version, None),
        };
        let (api, minor) = match number.split_once('.') {
            Some((a, m)) => (canonical_u32(a)?, Some(canonical_u32(m)?)),
            None => (canonical_u32(number)?, None),
        };
        if tag.is_empty() || abi.is_empty() {
            return None;
        }
        Some(Self {
            api,
            minor,
            suffix,
            tag: tag.to_string(),
            abi: abi.to_string(),
        })
    }

    /// The version as Google writes it after `android-`: `35`, `36.1`, `37.2-beta3`.
    pub fn version(&self) -> String {
        let minor = self.minor.map(|m| format!(".{m}")).unwrap_or_default();
        let suffix = self
            .suffix
            .as_ref()
            .map(|s| format!("-{s}"))
            .unwrap_or_default();
        format!("{}{minor}{suffix}", self.api)
    }

    /// The SDK package path.
    pub fn package(&self) -> String {
        format!(
            "system-images;android-{};{};{}",
            self.version(),
            self.tag,
            self.abi
        )
    }

    /// Directory relative to the SDK root, as `image.sysdir.1` wants it.
    pub fn sysdir(&self) -> String {
        format!(
            "system-images/android-{}/{}/{}/",
            self.version(),
            self.tag,
            self.abi
        )
    }

    /// Parses `system-images;android-35;google_apis;arm64-v8a`.
    pub fn parse_package(package: &str) -> Option<Self> {
        let mut parts = package.split(';');
        if parts.next()? != "system-images" {
            return None;
        }
        let version = parts.next()?.strip_prefix("android-")?;
        let tag = parts.next()?;
        let abi = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        Self::with_version(version, tag, abi)
    }

    /// Parses `system-images/android-35/google_apis/arm64-v8a/` (the trailing
    /// `/` is optional), the inverse of [`ImageRef::sysdir`].
    pub fn parse_sysdir(sysdir: &str) -> Option<Self> {
        let parts: Vec<&str> = sysdir.trim_end_matches('/').split('/').collect();
        match parts.as_slice() {
            ["system-images", version, tag, abi] => {
                Self::with_version(version.strip_prefix("android-")?, tag, abi)
            }
            _ => None,
        }
    }

    /// For a bare API level (`android-37`), the same image named the way Google
    /// names base releases since Android 17 (`android-37.0`), so a selector
    /// like `37` still finds it.
    pub fn base_release(&self) -> Option<Self> {
        (self.minor.is_none() && self.suffix.is_none()).then(|| Self {
            minor: Some(0),
            ..self.clone()
        })
    }

    /// How well Jidr supports the image (D23): its API level's support, except
    /// that previews (`-betaN`) and SDK-extension builds (`-extN`) aren't offered.
    pub fn support(&self) -> Support {
        if self.suffix.is_some() {
            Support::Unsupported
        } else {
            Support::for_api(self.api)
        }
    }

    /// A 16 KB page-size image (`google_apis_ps16k`, …).
    pub fn is_16k(&self) -> bool {
        self.tag.ends_with("_ps16k")
    }

    /// Images where `adb root` works (plan: default, google_apis, atd).
    pub fn allows_adb_root(&self) -> bool {
        !self.tag.contains("playstore")
    }
}

/// A `u32` written the one way `to_string` writes it (no sign, no leading
/// zeros), so a parsed name formats back to itself.
fn canonical_u32(s: &str) -> Option<u32> {
    let n: u32 = s.parse().ok()?;
    (n.to_string() == s).then_some(n)
}

/// How well an API level is supported (D23).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    Supported,
    BestEffort,
    Unsupported,
}

impl Support {
    pub fn for_api(api: u32) -> Self {
        match api {
            29..=37 => Self::Supported,
            28 => Self::BestEffort,
            _ => Self::Unsupported,
        }
    }
}

/// A system image in the catalog, installed or not.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SystemImage {
    #[serde(flatten)]
    pub image: ImageRef,
    pub display: String,
    pub revision: String,
    pub support: Support,
    /// Download size in bytes (0 if unknown).
    pub size: u64,
    /// The license id the user must accept before install.
    pub license: Option<String>,
    /// Where it is installed, if it is.
    pub installed_in: Option<PathBuf>,
    /// SHA-256 of the pristine `ramdisk.img` (filled by the root engine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pristine_ramdisk_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RootMode {
    #[default]
    None,
    Adb,
    Magisk,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RootHealth {
    #[default]
    Unverified,
    Ok,
    Failed,
}

/// A device's root state (plan, "Root engine").
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RootState {
    pub mode: RootMode,
    #[serde(default)]
    pub writable_system: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magisk_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patched_ramdisk_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub health: RootHealth,
    /// D22: opt-in "auto-grant all" for apps on Magisk devices.
    #[serde(default)]
    pub auto_grant_all: bool,
}

/// What DNS queries go through on a device (#17).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DnsMode {
    /// Untouched.
    #[default]
    Normal,
    /// Each query is delayed by `dns_delay_ms` (Genymotion's "bad DNS"
    /// profile is 3000 ms).
    Slow,
    /// Every query is dropped: no answers, so lookups time out.
    Fail,
}

/// Network conditions set inside the guest by the rooted on-device helper
/// (#17, D44): kept on the device and re-applied after every boot, so they
/// survive cold boots.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NetworkShaping {
    /// Percent of outgoing packets dropped.
    #[serde(default)]
    pub loss_pct: f64,
    #[serde(default)]
    pub dns: DnsMode,
    /// The delay of each DNS query when `dns` is `slow`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_delay_ms: Option<u32>,
}

impl NetworkShaping {
    /// No loss and normal DNS: nothing to re-apply.
    pub fn is_off(&self) -> bool {
        self.loss_pct == 0.0 && self.dns == DnsMode::Normal
    }
}

/// Lifecycle status of a device.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum DeviceStatus {
    #[default]
    Stopped,
    Starting,
    Booting,
    Running,
    Stopping,
    /// Stopped after saving its whole state (D42): the next start resumes
    /// where it was, in seconds. Uses no host RAM.
    Hibernated,
    /// The emulator exited or stopped answering (D9: no auto-restart).
    Crashed {
        reason: String,
        log: Option<PathBuf>,
    },
}

impl DeviceStatus {
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Booting | Self::Running | Self::Stopping
        )
    }
}

/// Live connection details of a running device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeviceRuntime {
    pub pid: u32,
    pub console_port: u16,
    pub adb_serial: String,
    pub grpc_port: u16,
    pub started_at: DateTime<Utc>,
}

/// A Jidr device: an AVD plus Jidr's metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Device {
    pub id: Uuid,
    /// Unique, user-facing name.
    pub name: String,
    /// The AVD id in Jidr's AVD home.
    pub avd: String,
    pub profile: String,
    pub image: ImageRef,
    /// SDK whose image this device boots (the private SDK, or the Studio SDK read-only).
    pub sdk_root: PathBuf,
    #[serde(default)]
    pub root: RootState,
    /// D5: an agent may run destructive commands on it without `--allow-destructive`.
    #[serde(default)]
    pub agent_owned: bool,
    pub created_at: DateTime<Utc>,
    /// Persistent launch settings applied on every start.
    #[serde(default)]
    pub launch: LaunchPrefs,
    #[serde(default)]
    pub status: DeviceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<DeviceRuntime>,
    /// Peak host memory of the device's last run in MB, measured by the
    /// daemon (D42 cost model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footprint_mb: Option<u32>,
    /// Hibernate after this many idle minutes; `0` = never, `None` = the
    /// `auto_hibernate_minutes` setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_hibernate_minutes: Option<u32>,
    /// A read-only base that pool clones are made from (D42): never started
    /// itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub base: bool,
    /// The base this throwaway pool clone was made from (`pool.get`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_base: Option<Uuid>,
    /// Packet loss and bad DNS (`network.shaping.set`), re-applied after
    /// every boot; absent when off.
    #[serde(default, skip_serializing_if = "NetworkShaping::is_off")]
    pub network_shaping: NetworkShaping,
}

/// Per-device launch settings. The root engine sets `ramdisk` (Magisk) and
/// `force_cold_boot` (root changes force a cold boot, D29).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchPrefs {
    /// `-ramdisk <path>`: a patched per-device ramdisk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramdisk: Option<PathBuf>,
    /// Extra emulator arguments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    /// `-gpu` override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<String>,
    /// The next start ignores the quick-boot snapshot; cleared after a boot.
    #[serde(default)]
    pub force_cold_boot: bool,
    /// `-camera-back`: `emulated`, `virtualscene`, `none` or `webcamN` (R7, D36).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_back: Option<String>,
    /// `-camera-front`: same values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_front: Option<String>,
    /// Guest audio; `Some(false)` adds `-no-audio` (lean profile). `None` = on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<bool>,
    /// The next start resumes this snapshot (`-snapshot <id>`, D42): a clone's
    /// kept snapshot. Cleared after that boot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_snapshot: Option<String>,
    /// The last boot resumed a named snapshot, without the emulator's exit
    /// save, so `device.stop` saves the quick-boot state itself. Stored so
    /// that a daemon restart or a failed stop doesn't lose it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resumed: bool,
}

/// How to reach a running device directly (the player streams frames from
/// the emulator itself, not through the daemon).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConnectInfo {
    pub device: Uuid,
    /// `127.0.0.1:<port>`.
    pub grpc_endpoint: String,
    pub grpc_port: u16,
    /// Bearer token for `authorization: Bearer <token>`.
    pub grpc_token: String,
    pub adb_serial: String,
    pub adb_path: PathBuf,
    pub console_port: u16,
}

/// An emulator snapshot, tagged with the root mode it was taken under (D29).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Snapshot {
    pub name: String,
    pub root_mode: RootMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magisk_version: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// Bytes done and expected of a job's current download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct JobBytes {
    pub done: u64,
    pub total: u64,
}

/// How far a remote connection's paths reach (D53): only the transfers folder
/// (`confined`), or any path the daemon's user can access (`trusted`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemotePaths {
    #[default]
    Confined,
    Trusted,
}

/// Daemon-wide settings (gap B4), kept in `settings.json` so the CLI, the GUI
/// and agents agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Settings {
    /// Root mode for `device.create` without `root_mode` (D7: Shell where the
    /// image allows adb root, otherwise None).
    pub default_root_mode: RootMode,
    /// Save a quick-boot snapshot when a device stops (D29). Applies from the
    /// device's next start.
    pub quick_boot: bool,
    /// Share of host RAM running devices may use, in percent (D42).
    pub budget_percent: u8,
    /// Hibernate running devices idle this many minutes (no Jidr command for
    /// them and no player attached); `0` = off (the default).
    pub auto_hibernate_minutes: u32,
    /// Which paths remote connections may name (D53).
    pub remote_paths: RemotePaths,
    /// Largest size of the transfers folder in MB, finished files and open
    /// uploads together (D53).
    pub transfers_max_mb: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_root_mode: RootMode::Adb,
            quick_boot: true,
            budget_percent: 75,
            auto_hibernate_minutes: 0,
            remote_paths: RemotePaths::Confined,
            transfers_max_mb: 8192,
        }
    }
}

/// A long-running operation (image download, boot, Magisk patch).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Job {
    pub id: Uuid,
    /// The command that started it, e.g. `device.start`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<Uuid>,
    /// 0.0 ..= 1.0, or `None` when indeterminate.
    pub progress: Option<f32>,
    /// Human-readable current step.
    #[serde(default)]
    pub message: String,
    /// Bytes done of the current download, while there is one (gap B5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<JobBytes>,
    pub state: JobState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<crate::JidrError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_ref_package_round_trip() {
        let r = ImageRef::parse_package("system-images;android-35;google_apis;arm64-v8a").unwrap();
        assert_eq!(r.api, 35);
        assert_eq!(
            r.package(),
            "system-images;android-35;google_apis;arm64-v8a"
        );
        assert_eq!(
            r.sysdir(),
            "system-images/android-35/google_apis/arm64-v8a/"
        );
        assert!(ImageRef::parse_package("platforms;android-35").is_none());
        assert!(ImageRef::parse_package("system-images;android-x;a;b").is_none());
        assert!(ImageRef::parse_package("system-images;android-35;a;b;c").is_none());
    }

    /// Regression (#123): minor versions and previews used to fail to parse,
    /// which hid Android 16 QPR2 (`36.1`) and Android 17 (`37.0`).
    #[test]
    fn image_ref_minor_versions_and_previews_round_trip() {
        for (version, api, minor, suffix) in [
            ("36", 36, None, None),
            ("36.1", 36, Some(1), None),
            ("37.0", 37, Some(0), None),
            ("37.1", 37, Some(1), None),
            ("37.2", 37, Some(2), None),
            ("37.2-beta3", 37, Some(2), Some("beta3")),
            ("36-ext19", 36, None, Some("ext19")),
        ] {
            for tag in ["google_apis", "google_apis_playstore_ps16k"] {
                let package = format!("system-images;android-{version};{tag};arm64-v8a");
                let r = ImageRef::parse_package(&package).unwrap();
                assert_eq!(
                    (r.api, r.minor, r.suffix.as_deref()),
                    (api, minor, suffix),
                    "{package}"
                );
                assert_eq!(r.version(), version);
                assert_eq!(r.package(), package);
                let sysdir = format!("system-images/android-{version}/{tag}/arm64-v8a/");
                assert_eq!(r.sysdir(), sysdir);
                assert_eq!(ImageRef::parse_sysdir(&sysdir), Some(r.clone()));
                assert_eq!(
                    ImageRef::parse_sysdir(sysdir.trim_end_matches('/')),
                    Some(r)
                );
            }
        }
        // `android-36` and `android-36.0` are different packages.
        assert_ne!(
            ImageRef::parse_package("system-images;android-36;google_apis;arm64-v8a"),
            ImageRef::parse_package("system-images;android-36.0;google_apis;arm64-v8a")
        );
        for bad in [
            "37.", ".1", "37.x", "+37", "037", "37.01", "37-", "37-be-ta", "37.1.2", "37-be.ta",
            "Baklava",
        ] {
            assert!(
                ImageRef::with_version(bad, "google_apis", "arm64-v8a").is_none(),
                "{bad}"
            );
        }
        assert!(ImageRef::parse_sysdir("system-images/android-37.0/google_apis").is_none());
        assert!(ImageRef::with_version("37.0", "", "arm64-v8a").is_none());
    }

    #[test]
    fn image_ref_json_omits_absent_minor_and_suffix() {
        let old = serde_json::json!({"api": 35, "tag": "google_apis", "abi": "arm64-v8a"});
        let r: ImageRef = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(r, ImageRef::new(35, "google_apis", "arm64-v8a"));
        assert_eq!(serde_json::to_value(&r).unwrap(), old);
        let r = ImageRef::parse_package("system-images;android-37.2-beta3;google_apis;arm64-v8a")
            .unwrap();
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(
            (v["api"].as_u64(), v["minor"].as_u64()),
            (Some(37), Some(2))
        );
        assert_eq!(v["suffix"], "beta3");
        assert_eq!(serde_json::from_value::<ImageRef>(v).unwrap(), r);
    }

    #[test]
    fn image_ref_orders_by_version() {
        let p = |v: &str| ImageRef::with_version(v, "google_apis", "arm64-v8a").unwrap();
        let mut v = [p("37.1"), p("36"), p("37.0"), p("36.1"), p("35")];
        v.sort();
        let names: Vec<String> = v.iter().map(ImageRef::version).collect();
        assert_eq!(names, ["35", "36", "36.1", "37.0", "37.1"]);
    }

    #[test]
    fn base_release_maps_a_bare_level_to_dot_zero() {
        let bare = ImageRef::new(37, "google_apis", "arm64-v8a");
        assert_eq!(bare.base_release().unwrap().version(), "37.0");
        let minor = ImageRef::with_version("37.1", "google_apis", "arm64-v8a").unwrap();
        assert!(minor.base_release().is_none());
        let beta = ImageRef::with_version("37-beta1", "google_apis", "arm64-v8a").unwrap();
        assert!(beta.base_release().is_none());
    }

    #[test]
    fn support_levels_follow_d23() {
        assert_eq!(Support::for_api(29), Support::Supported);
        assert_eq!(Support::for_api(36), Support::Supported);
        assert_eq!(Support::for_api(37), Support::Supported);
        assert_eq!(Support::for_api(38), Support::Unsupported);
        assert_eq!(Support::for_api(28), Support::BestEffort);
        assert_eq!(Support::for_api(27), Support::Unsupported);
        let support = |p: &str| {
            ImageRef::parse_package(&format!("system-images;android-{p};google_apis;arm64-v8a"))
                .unwrap()
                .support()
        };
        assert_eq!(support("36.1"), Support::Supported);
        assert_eq!(support("37.0"), Support::Supported);
        assert_eq!(support("37.2"), Support::Supported);
        assert_eq!(support("28"), Support::BestEffort);
        // Previews and SDK-extension builds aren't offered.
        assert_eq!(support("37.2-beta3"), Support::Unsupported);
        assert_eq!(support("36-ext19"), Support::Unsupported);
    }

    #[test]
    fn ps16k_images_are_16k_and_keep_their_root_rules() {
        let g = ImageRef::new(37, "google_apis_ps16k", "arm64-v8a");
        let p = ImageRef::new(37, "google_apis_playstore_ps16k", "arm64-v8a");
        assert!(g.is_16k() && p.is_16k());
        assert!(!ImageRef::new(37, "google_apis", "arm64-v8a").is_16k());
        assert!(g.allows_adb_root());
        assert!(!p.allows_adb_root());
    }

    #[test]
    fn device_status_tagged_json() {
        let s = DeviceStatus::Crashed {
            reason: "exit 1".into(),
            log: None,
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["state"], "crashed");
        assert_eq!(
            serde_json::to_value(DeviceStatus::Running).unwrap()["state"],
            "running"
        );
    }

    #[test]
    fn playstore_disallows_adb_root() {
        let ps = ImageRef::new(35, "google_apis_playstore", "arm64-v8a");
        let ga = ImageRef::new(35, "google_apis", "arm64-v8a");
        assert!(!ps.allows_adb_root());
        assert!(ga.allows_adb_root());
    }
}
