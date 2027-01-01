//! The daemon's own commands: daemon, sdk, image, profile, device, file, logcat.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use jidr_adb::{Adb, InstallOptions};
use jidr_core::provider::{
    CallCtx, CommandProvider, CommandSpec, DaemonContext, DeviceParams, NoParams, parse_params,
};
use jidr_core::{
    Device, ImageRef, JidrError, JidrResult, LaunchPrefs, RemotePaths, RootMode, RootState,
};
use jidr_sdk::{
    AvdSpec, CatalogFilter, ConsentStore, Fetcher, Repository, Sdk, SdkSet, profiles, repo,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::state::State;
use crate::tls_listener::TlsListener;

pub struct CoreProvider {
    state: Arc<State>,
    /// Runs as a server (`jidr daemon --server`, D53).
    server: bool,
    /// The daemon's count of open remote connections.
    remote_clients: Arc<AtomicUsize>,
    /// The TLS listener (D57), for `daemon.status` `listen`.
    tls: Arc<TlsListener>,
    /// The two slow parts of `daemon.status`, which the GUI asks for every
    /// 3 s: see [`STATUS_CACHE`].
    transfers_bytes: Mutex<Option<(Instant, u64)>>,
    gui_session: Mutex<Option<(Instant, Option<bool>)>>,
}

/// How long `daemon.status` reuses the size of the transfers folder and the
/// GUI-session probe.
const STATUS_CACHE: Duration = Duration::from_secs(30);

/// The value in `slot` when it is younger than [`STATUS_CACHE`].
fn fresh<T: Copy>(slot: &Mutex<Option<(Instant, T)>>) -> Option<T> {
    slot.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .filter(|(at, _)| at.elapsed() < STATUS_CACHE)
        .map(|(_, v)| v)
}

fn remember<T>(slot: &Mutex<Option<(Instant, T)>>, value: T) {
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), value));
}

impl CoreProvider {
    pub fn new(
        state: Arc<State>,
        server: bool,
        remote_clients: Arc<AtomicUsize>,
        tls: Arc<TlsListener>,
    ) -> Self {
        Self {
            state,
            server,
            remote_clients,
            tls,
            transfers_bytes: Mutex::new(None),
            gui_session: Mutex::new(None),
        }
    }

    /// `daemon.status`: the daemon, and what `jidr server status` shows of the
    /// server side (D53).
    async fn daemon_status(&self) -> JidrResult<Value> {
        let devices = self.state.devices().await;
        let bytes = match fresh(&self.transfers_bytes) {
            Some(b) => b,
            None => {
                let transfers = self.state.paths.transfers_dir();
                let b = tokio::task::spawn_blocking(move || crate::transfers::dir_size(&transfers))
                    .await
                    .unwrap_or(0);
                remember(&self.transfers_bytes, b);
                b
            }
        };
        let gui_session = match fresh(&self.gui_session) {
            Some(g) => g,
            None => {
                let data = self.state.paths.data.clone();
                let g = tokio::task::spawn_blocking(move || gui_session(&data))
                    .await
                    .unwrap_or(None);
                remember(&self.gui_session, g);
                g
            }
        };
        Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "protocol": crate::rpc::PROTOCOL_VERSION,
            "pid": std::process::id(),
            "uptime_s": self.state.started_at.elapsed().as_secs(),
            "devices": devices.len(),
            "running": self.state.running_count(),
            "socket": self.state.paths.endpoint().to_string(),
            "os": std::env::consts::OS,
            "server": self.server,
            "remote_connections": self.remote_clients.load(Ordering::Relaxed),
            "transfers": {
                "bytes": bytes,
                "max_bytes": u64::from(self.state.settings().transfers_max_mb) * 1024 * 1024,
            },
            "gui_session": gui_session,
            "listen": self.tls.listening().map(|(addr, pin)| json!({
                "addr": addr.to_string(),
                "pin": pin.to_string(),
            })),
        }))
    }
}

/// Names the `launchctl` program the GUI-session probe runs (tests point it
/// at a fake).
#[cfg(target_os = "macos")]
const LAUNCHCTL_ENV: &str = "JIDR_LAUNCHCTL";

/// Whether the user this daemon runs as has a GUI session: on a Mac,
/// `launchctl print gui/<uid>` succeeds only when one is loaded (a Mac server
/// with nobody logged in has none, and then its LaunchAgent isn't loaded).
/// `None` off macOS or when `launchctl` can't run. The uid is the owner of
/// the data directory.
fn gui_session(data: &std::path::Path) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata(data).ok()?.uid();
        let program = std::env::var_os(LAUNCHCTL_ENV).unwrap_or_else(|| "launchctl".into());
        probe_gui_session(&program, uid, PROBE_TIMEOUT)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = data;
        None
    }
}

/// The longest the GUI-session probe may run.
#[cfg(target_os = "macos")]
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// `Some(true)` when `launchctl print gui/<uid>` succeeds, `Some(false)` when
/// it fails, `None` when it can't run or doesn't finish within `timeout`
/// (the child is killed).
#[cfg(target_os = "macos")]
fn probe_gui_session(program: &std::ffi::OsStr, uid: u32, timeout: Duration) -> Option<bool> {
    let mut child = std::process::Command::new(program)
        .args(["print", &format!("gui/{uid}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.success()),
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateParams {
    /// Unique device name.
    pub name: String,
    /// System image: `35`, `35:google_apis`, `37.0:google_apis:arm64-v8a` or
    /// `system-images;android-35;google_apis;arm64-v8a`. A bare API level
    /// such as `37` also finds `android-37.0`.
    pub image: String,
    /// Hardware profile id (`profile.list`); default `phone-6.1-fhd`.
    #[serde(default)]
    pub profile: Option<String>,
    /// RAM in MB (overrides the profile).
    #[serde(default)]
    pub ram_mb: Option<u32>,
    /// Virtual CPU cores (overrides the profile).
    #[serde(default)]
    pub cpus: Option<u32>,
    /// Screen width in pixels (overrides the profile).
    #[serde(default)]
    pub width: Option<u32>,
    /// Screen height in pixels (overrides the profile).
    #[serde(default)]
    pub height: Option<u32>,
    /// Screen density in dpi (overrides the profile).
    #[serde(default)]
    pub density: Option<u32>,
    /// Data partition size in MB (overrides the profile).
    #[serde(default)]
    pub data_mb: Option<u32>,
    /// Default: the `default_root_mode` setting (`adb` unless changed), or
    /// `none` when that is `adb` and the image doesn't allow adb root (D7).
    #[serde(default)]
    pub root_mode: Option<RootMode>,
    /// Agents may run destructive commands on it (D5).
    #[serde(default)]
    pub agent_owned: Option<bool>,
}

/// `settings.set`: only the given fields change.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsParams {
    /// Root mode for `device.create` without `root_mode`.
    #[serde(default)]
    pub default_root_mode: Option<RootMode>,
    /// Save a quick-boot snapshot on stop (D29); from each device's next start.
    #[serde(default)]
    pub quick_boot: Option<bool>,
    /// Share of host RAM running devices may use, 10–100 percent (D42).
    #[serde(default)]
    pub budget_percent: Option<u8>,
    /// Hibernate running devices idle this many minutes; 0 = off.
    #[serde(default)]
    pub auto_hibernate_minutes: Option<u32>,
    /// Which paths remote connections may name: `confined` (the transfers
    /// folder only, the default) or `trusted` (D53).
    #[serde(default)]
    pub remote_paths: Option<RemotePaths>,
    /// Largest size of the transfers folder in MB (finished files and open
    /// uploads), at least 1 (default 8192) (D53).
    #[serde(default)]
    pub transfers_max_mb: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditParams {
    /// Device name or id.
    pub device: String,
    /// New name.
    #[serde(default)]
    pub name: Option<String>,
    /// RAM in MB (overrides the profile).
    #[serde(default)]
    pub ram_mb: Option<u32>,
    /// Virtual CPU cores (overrides the profile).
    #[serde(default)]
    pub cpus: Option<u32>,
    /// Screen width in pixels (overrides the profile).
    #[serde(default)]
    pub width: Option<u32>,
    /// Screen height in pixels (overrides the profile).
    #[serde(default)]
    pub height: Option<u32>,
    /// Screen density in dpi (overrides the profile).
    #[serde(default)]
    pub density: Option<u32>,
    #[serde(default)]
    pub agent_owned: Option<bool>,
    /// Hibernate this device after so many idle minutes (0 = never); `null`
    /// follows the `auto_hibernate_minutes` setting.
    #[serde(default, deserialize_with = "some_or_null")]
    pub auto_hibernate_minutes: Option<Option<u32>>,
}

/// `Some(None)` for an explicit `null`, so it can clear a value.
fn some_or_null<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<u32>>, D::Error> {
    Option::<u32>::deserialize(d).map(Some)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloneParams {
    /// Device to copy (must be stopped).
    pub device: String,
    /// Name of the copy.
    pub name: String,
    /// Keep this snapshot (name or id): a copy-on-write clone whose first
    /// start resumes it, in seconds (D42). Without it the copy cold-boots.
    #[serde(default)]
    pub keep_snapshot: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartParams {
    /// Device name or id.
    pub device: String,
    /// Ignore the quick-boot snapshot.
    #[serde(default)]
    pub cold_boot: bool,
    /// Start even past the host RAM budget (`resource_exhausted` otherwise).
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InstallParams {
    pub device: String,
    /// Path of the APK on this machine (the base APK of a split app).
    pub apk: PathBuf,
    /// Paths of the app's split APKs, installed together with `apk`.
    #[serde(default)]
    pub splits: Vec<PathBuf>,
    /// Replace an installed app (`-r`); `false` refuses to (`-R`).
    #[serde(default = "yes")]
    pub replace: bool,
    /// Grant runtime permissions (`-g`).
    #[serde(default)]
    pub grant_permissions: bool,
    /// Allow a version downgrade (`-d`).
    #[serde(default)]
    pub downgrade: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PushParams {
    pub device: String,
    /// Local file.
    pub local: PathBuf,
    /// Device path; default `/sdcard/Download/`.
    #[serde(default)]
    pub remote: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PullParams {
    pub device: String,
    pub remote: String,
    pub local: PathBuf,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogcatDumpParams {
    pub device: String,
    /// Only the last N lines.
    #[serde(default)]
    pub lines: Option<u32>,
    /// logcat filter specs, e.g. `["ActivityManager:I", "*:S"]`.
    #[serde(default)]
    pub filter: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackagesParams {
    /// SDK package paths, e.g. `emulator`, `system-images;android-35;google_apis;arm64-v8a`.
    pub packages: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptLicenseParams {
    /// License id, e.g. `android-sdk-license`.
    pub id: String,
    /// SHA-256 of the license text you were shown (from `sdk.licenses`).
    pub sha256: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImageListParams {
    /// Include images that aren't installed (needs network; falls back to
    /// installed images when offline).
    #[serde(default = "yes")]
    pub available: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImageParams {
    /// `35`, `35:google_apis`, `36.1:google_apis` or a full `system-images;…`
    /// package. A bare API level such as `37` also finds `android-37.0`.
    pub image: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CacheImportParams {
    /// A local file to add to the download cache (e.g. a Magisk APK for offline use).
    pub path: PathBuf,
    /// Its expected SHA-256; the import fails if the file doesn't match.
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CachePruneParams {
    /// Only remove downloads older than this many days (default: all).
    #[serde(default)]
    pub older_than_days: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogsParams {
    pub device: String,
    /// Where to write the zip (default: Jidr's logs folder).
    #[serde(default)]
    pub output: Option<PathBuf>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DeviceDetails {
    pub device: Device,
    pub avd_dir: PathBuf,
    pub config: BTreeMap<String, String>,
    /// Bytes on disk used by the device's AVD (D30).
    pub disk_usage: u64,
    /// SHA-256 of the image's unmodified `ramdisk.img` in the SDK (gap G14);
    /// absent when the image isn't installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pristine_ramdisk_sha256: Option<String>,
}

/// The root mode `device.create` uses without `root_mode`: the setting, but
/// `none` instead of `adb` on images that refuse adb root (Play Store).
fn default_root(setting: RootMode, image: &ImageRef) -> RootMode {
    if setting == RootMode::Adb && !image.allows_adb_root() {
        RootMode::None
    } else {
        setting
    }
}

/// Points a copied device's per-device files (a Magisk patched ramdisk under
/// `<avd>/jidr/`) at the copies in `dst_dir`, so no two devices share one.
/// Paths outside `src_dir` stay as they are.
pub(crate) fn move_device_files(
    launch: &mut LaunchPrefs,
    root: &mut RootState,
    src_dir: &std::path::Path,
    dst_dir: &std::path::Path,
) {
    for path in [&mut launch.ramdisk, &mut root.patched_ramdisk_path] {
        if let Some(p) = path
            && let Ok(rel) = p.strip_prefix(src_dir)
        {
            *p = dst_dir.join(rel);
        }
    }
}

/// The folder id of the snapshot a user named: a tag's label in
/// `<avd>/jidr/snapshots.json` (the snapshot manager's tags), else the name.
fn snapshot_id_for(avd_dir: &std::path::Path, sel: &str) -> String {
    let sel = sel.trim();
    std::fs::read_to_string(avd_dir.join("jidr").join("snapshots.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Map<String, Value>>(&t).ok())
        .and_then(|tags| {
            tags.iter()
                .find(|(_, t)| t.get("label").and_then(Value::as_str) == Some(sel))
                .map(|(id, _)| id.clone())
        })
        .unwrap_or_else(|| sel.to_string())
}

/// Parses an image selector; the ABI defaults to the host's.
pub fn parse_image(sel: &str) -> JidrResult<ImageRef> {
    if sel.starts_with("system-images;") {
        return ImageRef::parse_package(sel)
            .ok_or_else(|| JidrError::usage(format!("invalid image package {sel:?}")));
    }
    let mut parts = sel.split(':');
    let version = parts.next().unwrap_or_default().trim();
    let version = version.strip_prefix("android-").unwrap_or(version);
    let tag = parts
        .next()
        .filter(|t| !t.is_empty())
        .unwrap_or("google_apis");
    let abi = parts
        .next()
        .filter(|a| !a.is_empty())
        .unwrap_or(jidr_sdk::host::host_abi());
    if parts.next().is_some() {
        return Err(JidrError::usage(format!("invalid image {sel:?}")));
    }
    ImageRef::with_version(version, tag, abi).ok_or_else(|| {
        JidrError::usage(format!(
            "invalid image {sel:?}: expected e.g. 35:google_apis or 37.0:google_apis"
        ))
    })
}

/// The installed image a selector names, and the SDK holding it. A bare API
/// level also matches its `.0` package (`37` → `android-37.0`, #123).
fn find_installed(sdks: &SdkSet, image: &ImageRef) -> Option<(ImageRef, Sdk)> {
    std::iter::once(image.clone())
        .chain(image.base_release())
        .find_map(|i| sdks.find_image(&i).cloned().map(|sdk| (i, sdk)))
}

/// The packages to add so `image` can boot: a newer emulator when the one in
/// use is older than the image's minimum (Android 17 needs 37.2, #123),
/// installed in the private SDK, with platform tools when it has none, so the
/// private SDK becomes the one in use. Empty when the emulator is new enough,
/// or missing (then `image.install` installs both anyway).
fn emulator_update(repo: &Repository, sdks: &SdkSet, image: &ImageRef) -> Vec<String> {
    let Ok(tools) = sdks.tools() else {
        return Vec::new();
    };
    let Some(min) = repo
        .latest(&image.package(), 0)
        .and_then(|p| p.min_emulator.as_ref())
    else {
        return Vec::new();
    };
    let current = tools
        .emulator_version()
        .and_then(|v| repo::Revision::parse(&v));
    if current.is_some_and(|c| &c >= min) {
        return Vec::new();
    }
    let mut packages = vec!["emulator".to_string()];
    if !sdks.private.has_adb() {
        packages.push("platform-tools".to_string());
    }
    packages
}

/// The package a selector names in `repo`: itself if listed, else its `.0`
/// package (`37` → `android-37.0`, #123).
fn remote_image(repo: &Repository, image: ImageRef) -> ImageRef {
    if repo.latest(&image.package(), 0).is_some() {
        return image;
    }
    image
        .base_release()
        .filter(|b| repo.latest(&b.package(), 0).is_some())
        .unwrap_or(image)
}

/// `logcat -d` arguments. logcat applies `-t N` to the raw buffer *before*
/// tag filtering, so with a filter we dump everything and keep the last N
/// matching lines ourselves (`tail_lines`).
pub fn logcat_args(lines: Option<u32>, filter: &[String]) -> JidrResult<Vec<String>> {
    check_logcat_filter(filter)?;
    let mut args = Vec::new();
    if let (Some(n), true) = (lines, filter.is_empty()) {
        args.extend(["-t".to_string(), n.to_string()]);
    }
    args.extend(filter.iter().cloned());
    Ok(args)
}

/// logcat reads an argument that starts with `-` as an option wherever it
/// stands, and some options write files on the device (`-f`) or clear the log.
pub(crate) fn check_logcat_filter(filter: &[String]) -> JidrResult<()> {
    match filter.iter().find(|f| f.starts_with('-')) {
        Some(f) => Err(JidrError::usage(format!(
            "{f:?} is a logcat option, not a filter; filters look like `ActivityManager:I` or `*:S`"
        ))),
        None => Ok(()),
    }
}

pub fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = lines[lines.len().saturating_sub(n)..].join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

pub(crate) fn validate_device_name(name: &str) -> JidrResult<()> {
    let name = name.trim();
    if name.is_empty() || name.len() > 64 || name.contains(['/', '\n', '\r']) {
        return Err(JidrError::usage(
            "device names are 1–64 characters, without / or newlines",
        ));
    }
    if Uuid::parse_str(name).is_ok() {
        return Err(JidrError::usage(
            "a device name can't look like a device id",
        ));
    }
    Ok(())
}

pub(crate) fn json<T: Serialize>(v: T) -> JidrResult<Value> {
    serde_json::to_value(v).map_err(|e| JidrError::unexpected(format!("encoding result: {e}")))
}

/// Keeps the emulator from raising a device's RAM. Emulator 37.3 gives every
/// Android 17 phone at least 4 GB, whatever `hw.ramSize` says. `-lowram` only
/// removes that minimum: Android isn't told it is a low-RAM device.
const LOWRAM: &str = "-lowram";
/// The first API level whose phones the emulator raises to [`RAISED_TO_MB`].
const RAM_RAISED_API: u32 = 37;
const RAISED_TO_MB: u32 = 4096;
/// The least a profile gives a device from [`RAM_RAISED_API`] on. Android 17
/// boots with 2 GB, but keeps killing cached apps (31 while eight apps were
/// opened in turn; one with 3 GB).
const MIN_PROFILE_RAM_MB: u32 = 3072;

/// The emulator arguments that make it keep `ram_mb`.
fn exact_ram_args(api: u32, ram_mb: u32) -> Vec<String> {
    if api >= RAM_RAISED_API && ram_mb < RAISED_TO_MB {
        vec![LOWRAM.into()]
    } else {
        Vec::new()
    }
}

fn hw_changes(
    ram_mb: Option<u32>,
    cpus: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
    density: Option<u32>,
) -> BTreeMap<String, Option<String>> {
    [
        ("hw.ramSize", ram_mb),
        ("hw.cpu.ncore", cpus),
        ("hw.lcd.width", width),
        ("hw.lcd.height", height),
        ("hw.lcd.density", density),
    ]
    .into_iter()
    .filter_map(|(k, v)| v.map(|v| (k.to_string(), Some(v.to_string()))))
    .collect()
}

impl CoreProvider {
    async fn adb(&self, device: &Device) -> JidrResult<Adb> {
        let info = self.state.connect_info(device.id).await?;
        Ok(Adb::new(info.adb_path).device(info.adb_serial))
    }

    async fn repository(&self) -> JidrResult<Repository> {
        let base = self.state.sdk_repo.clone().unwrap_or_else(repo::repo_base);
        Fetcher::new()?.repository(&base).await
    }

    fn cache(&self) -> jidr_sdk::DownloadCache {
        jidr_sdk::DownloadCache::new(self.state.paths.downloads())
    }

    fn consent(&self) -> JidrResult<ConsentStore> {
        ConsentStore::load(self.state.paths.consent_file())
    }

    /// Installs packages into the private SDK after checking licenses.
    async fn install_packages(
        &self,
        ctx: &CallCtx,
        repo: &Repository,
        packages: &[String],
    ) -> JidrResult<Value> {
        let pkgs = packages
            .iter()
            .map(|p| {
                repo.latest(p, 0)
                    .ok_or_else(|| JidrError::not_found(format!("no SDK package {p}")))
            })
            .collect::<JidrResult<Vec<_>>>()?;
        let consent = self.consent()?;
        let pending = consent.pending(repo, &pkgs)?;
        if !pending.is_empty() {
            return Err(JidrError::sdk(format!(
                "accept these licenses first: {}",
                pending
                    .iter()
                    .map(|p| p.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .with_data(json!({ "pending_licenses": pending })));
        }
        let fetcher = Fetcher::new()?;
        let sdk = self.state.sdks().private;
        let n = pkgs.len() as f32;
        let mut installed = Vec::new();
        for (i, pkg) in pkgs.iter().enumerate() {
            let report = |p: jidr_sdk::Progress| {
                let frac = if p.total > 0 {
                    p.done as f32 / p.total as f32
                } else {
                    0.0
                };
                let fraction = Some((i as f32 + frac) / n);
                let message = format!("{:?} {}", p.phase, p.package);
                // B5: bytes only while downloading; other phases clear them.
                if p.phase == jidr_sdk::Phase::Downloading {
                    ctx.report_bytes(fraction, &message, p.done, p.total);
                } else {
                    ctx.report(fraction, &message);
                }
            };
            let dir = jidr_sdk::install(&fetcher, &sdk, repo, &consent, pkg, &report, &ctx.cancel)
                .await?;
            installed.push(
                json!({ "package": pkg.path, "revision": pkg.revision.to_string(), "path": dir }),
            );
        }
        Ok(json!({ "installed": installed }))
    }

    async fn create(&self, p: CreateParams) -> JidrResult<Value> {
        validate_device_name(&p.name)?;
        let name = p.name.trim().to_string();
        if self.state.with_store(|s| s.name_taken(&name, None)) {
            return Err(JidrError::usage(format!(
                "a device named {name:?} already exists"
            )));
        }
        let image = parse_image(&p.image)?;
        let (image, sdk) = find_installed(&self.state.sdks(), &image).ok_or_else(|| {
            JidrError::sdk(format!(
                "{} is not installed; run `jidr image install {}`",
                image.package(),
                p.image
            ))
        })?;
        let mut profile = match &p.profile {
            Some(id) => profiles::find(id)?,
            None => profiles::default_profile()?,
        };
        if image.api >= RAM_RAISED_API {
            profile.ram_mb = profile.ram_mb.max(MIN_PROFILE_RAM_MB);
        }
        if let Some(v) = p.ram_mb {
            profile.ram_mb = v;
        }
        if let Some(v) = p.cpus {
            profile.cpus = v;
        }
        if let Some(v) = p.width {
            profile.width = v;
        }
        if let Some(v) = p.height {
            profile.height = v;
        }
        if let Some(v) = p.density {
            profile.density = v;
        }
        if let Some(v) = p.data_mb {
            profile.data_mb = v;
        }
        let mode = p
            .root_mode
            .unwrap_or_else(|| default_root(self.state.settings().default_root_mode, &image));
        if mode == RootMode::Adb && !image.allows_adb_root() {
            return Err(JidrError::usage(format!(
                "{} images don't allow adb root; use root_mode magisk or none",
                image.tag
            )));
        }
        let avds = self.state.avds();
        let avd = self
            .state
            .with_store(|s| s.avd_id_for(&name, |id| avds.exists(id)));
        avds.create(&AvdSpec {
            name: avd.clone(),
            display_name: name.clone(),
            profile: profile.clone(),
            image: image.clone(),
            overrides: BTreeMap::new(),
        })?;
        let image_api = image.api;
        let device = Device {
            id: Uuid::new_v4(),
            name,
            avd,
            profile: profile.id,
            image,
            sdk_root: sdk.root,
            root: RootState {
                mode,
                ..Default::default()
            },
            agent_owned: p.agent_owned.unwrap_or(false),
            created_at: chrono::Utc::now(),
            launch: LaunchPrefs {
                extra_args: exact_ram_args(image_api, profile.ram_mb),
                audio: (!profile.audio).then_some(false),
                camera_back: profile.camera_back,
                camera_front: profile.camera_front,
                ..Default::default()
            },
            status: Default::default(),
            runtime: None,
            footprint_mb: None,
            auto_hibernate_minutes: None,
            base: false,
            pool_base: None,
            network_shaping: Default::default(),
        };
        self.state.insert_device(&device)?;
        json(device)
    }

    async fn edit(&self, p: EditParams) -> JidrResult<Value> {
        let d = self.state.device(&p.device).await?;
        let changes = hw_changes(p.ram_mb, p.cpus, p.width, p.height, p.density);
        // The measured footprint belongs to the RAM it ran with.
        let new_ram = p.ram_mb.is_some_and(|mb| mb != self.state.ram_mb(&d));
        if !changes.is_empty() {
            if d.status.is_active() {
                return Err(JidrError::busy(format!(
                    "{} is running; stop it to change its hardware",
                    d.name
                )));
            }
            self.state.avds().edit(&d.avd, &changes)?;
        }
        if let Some(name) = &p.name {
            validate_device_name(name)?;
            if self.state.with_store(|s| s.name_taken(name, Some(d.id))) {
                return Err(JidrError::usage(format!(
                    "a device named {name:?} already exists"
                )));
            }
            self.state.avds().edit(
                &d.avd,
                &BTreeMap::from([("avd.ini.displayname".into(), Some(name.clone()))]),
            )?;
        }
        let (name, agent_owned, auto) = (p.name, p.agent_owned, p.auto_hibernate_minutes);
        let ram_args = exact_ram_args(d.image.api, self.state.ram_mb(&d));
        let d = self
            .state
            .update_device(
                d.id,
                Box::new(move |d| {
                    if let Some(n) = name {
                        d.name = n.trim().to_string();
                    }
                    if let Some(a) = agent_owned {
                        d.agent_owned = a;
                    }
                    if let Some(m) = auto {
                        d.auto_hibernate_minutes = m;
                    }
                    if new_ram {
                        d.footprint_mb = None;
                        // Only now: a snapshot needs the RAM it was saved with.
                        d.launch.extra_args.retain(|a| a != LOWRAM);
                        d.launch.extra_args.extend(ram_args);
                    }
                }),
            )
            .await?;
        json(d)
    }

    async fn clone_device(&self, p: CloneParams) -> JidrResult<Value> {
        let src = self.state.device(&p.device).await?;
        if src.status.is_active() {
            return Err(JidrError::busy(format!(
                "{} is running; stop it before cloning",
                src.name
            )));
        }
        validate_device_name(&p.name)?;
        let name = p.name.trim().to_string();
        if self.state.with_store(|s| s.name_taken(&name, None)) {
            return Err(JidrError::usage(format!(
                "a device named {name:?} already exists"
            )));
        }
        let avds = self.state.avds();
        let avd = self
            .state
            .with_store(|s| s.avd_id_for(&name, |id| avds.exists(id)));
        let src_dir = avds.dir(&src.avd);
        let kept = match &p.keep_snapshot {
            Some(sel) => {
                let id = snapshot_id_for(&src_dir, sel);
                avds.clone_with_snapshot(&src.avd, &avd, &name, &id)?;
                Some(id)
            }
            None => {
                avds.clone_avd(&src.avd, &avd, &name)?;
                None
            }
        };
        let dst_dir = avds.dir(&avd);
        let mut launch = src.launch.clone();
        let mut root = src.root.clone();
        move_device_files(&mut launch, &mut root, &src_dir, &dst_dir);
        launch.force_cold_boot = kept.is_none();
        launch.resume_snapshot = kept;
        let device = Device {
            id: Uuid::new_v4(),
            name,
            avd,
            created_at: chrono::Utc::now(),
            launch,
            root,
            status: Default::default(),
            runtime: None,
            footprint_mb: src.footprint_mb,
            base: false,
            pool_base: None,
            ..src
        };
        self.state.insert_device(&device)?;
        json(device)
    }

    async fn reset(&self, p: DeviceParams) -> JidrResult<Value> {
        let d = self.state.device(&p.device).await?;
        // A wipe would take the snapshot its clones resume.
        if d.base {
            return Err(JidrError::usage(format!(
                "{} is a base (read-only) and can't be reset; remove it with `jidr base rm` and make it again",
                d.name
            )));
        }
        if d.status.is_active() {
            self.state.stop_device(d.id).await?;
        }
        self.state.avds().factory_reset(&d.avd)?;
        let d = self
            .state
            .update_device(
                d.id,
                Box::new(|d| {
                    d.launch.force_cold_boot = true;
                    // The wipe took the hibernate snapshot with it.
                    d.launch.resume_snapshot = None;
                    // And Magisk's app, environment and grants. `verified_at`
                    // stays: it shows as root that needs checking again.
                    if d.root.mode == jidr_core::RootMode::Magisk {
                        d.root.health = jidr_core::RootHealth::Unverified;
                    }
                    if matches!(d.status, jidr_core::DeviceStatus::Hibernated) {
                        d.status = jidr_core::DeviceStatus::Stopped;
                    }
                }),
            )
            .await?;
        json(d)
    }

    async fn delete(&self, p: DeviceParams) -> JidrResult<Value> {
        let d = self.state.device(&p.device).await?;
        // The pool deletes these itself, with the checks on their leases.
        if d.base {
            return Err(JidrError::usage(format!(
                "{} is a base; remove it with `jidr base rm` (base.delete)",
                d.name
            )));
        }
        if crate::state::lock(&self.state.leases)
            .for_device(d.id)
            .is_some()
        {
            return Err(JidrError::usage(format!(
                "{} is a leased clone; give it back with `jidr pool release` (pool.release)",
                d.name
            )));
        }
        let d = self.state.remove_device(d.id).await?;
        Ok(json!({ "deleted": d.id, "name": d.name }))
    }

    async fn details(&self, p: DeviceParams) -> JidrResult<Value> {
        let device = self.state.device(&p.device).await?;
        let avds = self.state.avds();
        let config = avds
            .config(&device.avd)
            .map(|c| c.entries())
            .unwrap_or_default();
        let disk_usage = avds.disk_usage(&device.avd).unwrap_or(0);
        let pristine_ramdisk_sha256 =
            jidr_sdk::pristine_ramdisk_sha256(&self.state.sdks(), &device.image);
        json(DeviceDetails {
            avd_dir: avds.dir(&device.avd),
            device,
            config,
            disk_usage,
            pristine_ramdisk_sha256,
        })
    }

    async fn image_list(&self, p: ImageListParams) -> JidrResult<Value> {
        let repo = if p.available {
            match self.repository().await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("offline image list: {e}");
                    Repository::default()
                }
            }
        } else {
            Repository::default()
        };
        json(jidr_sdk::image_catalog(
            &repo,
            &self.state.sdks(),
            &CatalogFilter::default(),
        ))
    }

    async fn image_install(&self, ctx: &CallCtx, p: ImageParams) -> JidrResult<Value> {
        let image = parse_image(&p.image)?;
        let repo = self.repository().await?;
        let sdks = self.state.sdks();
        let mut packages = Vec::new();
        if sdks.tools().is_err() {
            packages.extend(["emulator".to_string(), "platform-tools".to_string()]);
        }
        let image = match find_installed(&sdks, &image) {
            Some((installed, _)) => installed,
            None => {
                let image = remote_image(&repo, image);
                packages.extend(emulator_update(&repo, &sdks, &image));
                packages.push(image.package());
                image
            }
        };
        if packages.is_empty() {
            return Ok(
                json!({ "installed": [], "message": format!("{} is already installed", image.package()) }),
            );
        }
        self.install_packages(ctx, &repo, &packages).await
    }

    async fn sdk_status(&self) -> JidrResult<Value> {
        let sdks = self.state.sdks();
        let tools = sdks.tools().ok().cloned();
        let emulator = tools.as_ref().map(|s| s.emulator());
        let (hypervisor, hypervisor_problem) = tokio::task::spawn_blocking(move || {
            let emulator = emulator.as_deref();
            (
                jidr_sdk::host::hypervisor_available(emulator),
                jidr_sdk::host::hypervisor_problem(emulator),
            )
        })
        .await
        .unwrap_or((false, None));
        Ok(json!({
            "private_sdk": sdks.private.root,
            "studio_sdk": sdks.studio.as_ref().map(|s| &s.root),
            "tools_sdk": tools.as_ref().map(|s| &s.root),
            "emulator_version": tools.as_ref().and_then(|s| s.emulator_version()),
            "hypervisor": hypervisor,
            "hypervisor_problem": hypervisor_problem,
            "host_abi": jidr_sdk::host::host_abi(),
            "free_bytes": jidr_sdk::host::free_space(&self.state.paths.data).unwrap_or(0),
            "installed_images": sdks.private.installed_images().into_iter()
                .chain(sdks.studio.iter().flat_map(|s| s.installed_images()))
                .map(|i| i.package()).collect::<Vec<_>>(),
        }))
    }
}

#[async_trait]
impl CommandProvider for CoreProvider {
    fn name(&self) -> &str {
        "core"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new::<NoParams>(
                "daemon.status",
                "Daemon version, uptime, device counts, server mode, remote connections, the transfers folder and the TLS listener",
            ),
            CommandSpec::new::<NoParams>(
                "host.budget",
                "Host RAM, the device budget and what each running device uses",
            ),
            CommandSpec::new::<NoParams>(
                "sdk.status",
                "Where the SDKs are, emulator version, hypervisor, free disk",
            ),
            CommandSpec::new::<PackagesParams>(
                "sdk.licenses",
                "Licenses still to accept before installing packages, with their text",
            ),
            CommandSpec::new::<AcceptLicenseParams>(
                "sdk.accept_license",
                "Record consent to a license text by its SHA-256 (D8)",
            ),
            CommandSpec::new::<PackagesParams>(
                "sdk.install",
                "Install SDK packages into Jidr's private SDK",
            )
            .long_running(),
            CommandSpec::new::<ImageListParams>(
                "image.list",
                "System images for this host, installed or available",
            ),
            CommandSpec::new::<ImageParams>(
                "image.install",
                "Install a system image (and the emulator if missing)",
            )
            .long_running(),
            CommandSpec::new::<NoParams>("profile.list", "Built-in hardware profiles"),
            CommandSpec::new::<CreateParams>(
                "device.create",
                "Create a device from a profile and a system image",
            ),
            CommandSpec::new::<EditParams>(
                "device.edit",
                "Rename a device or change its hardware (stopped)",
            )
            .locks_device(),
            CommandSpec::new::<CloneParams>(
                "device.clone",
                "Copy a stopped device under a new name; keep_snapshot makes a copy-on-write clone that resumes that snapshot",
            )
            .locks_device(),
            CommandSpec::new::<StartParams>(
                "device.start",
                "Start a device and wait until it has booted",
            )
            .long_running()
            .locks_device(),
            CommandSpec::new::<DeviceParams>(
                "device.stop",
                "Stop a device, saving its quick-boot state",
            )
            .locks_device(),
            CommandSpec::new::<DeviceParams>(
                "device.hibernate",
                "Save a running device's whole state and stop it; device.start resumes it in seconds",
            )
            .long_running()
            .locks_device(),
            CommandSpec::new::<DeviceParams>("device.reset", "Factory reset: wipe all user data")
                .destructive()
                .locks_device(),
            CommandSpec::new::<DeviceParams>("device.delete", "Delete a device and its data")
                .destructive()
                .locks_device(),
            CommandSpec::new::<NoParams>("device.list", "All devices with their status"),
            CommandSpec::new::<DeviceParams>(
                "device.details",
                "A device's settings, config.ini, status and disk usage",
            ),
            CommandSpec::new::<DeviceParams>(
                "device.connect_info",
                "gRPC endpoint, token and adb serial of a running device",
            ),
            CommandSpec::new::<InstallParams>("file.install", "Install an APK on a running device")
                .locks_device()
                .path_in("apk")
                .path_in("splits"),
            CommandSpec::new::<PushParams>(
                "file.push",
                "Copy a file to a running device (default /sdcard/Download/)",
            )
            .path_in("local"),
            CommandSpec::new::<PullParams>("file.pull", "Copy a file from a running device")
                .path_out("local"),
            CommandSpec::new::<LogcatDumpParams>("logcat.dump", "Dump the device log"),
            CommandSpec::new::<DeviceParams>("logcat.clear", "Clear the device log"),
            CommandSpec::new::<LogsParams>(
                "device.logs",
                "Zip a device's settings, emulator and crash logs and logcat for a bug report",
            )
            .path_out("output"),
            CommandSpec::new::<NoParams>("cache.list", "Files in the download cache (by SHA-256)"),
            CommandSpec::new::<CacheImportParams>(
                "cache.import",
                "Add a local file to the download cache (offline Magisk, D30)",
            )
            .path_in("path"),
            CommandSpec::new::<CachePruneParams>(
                "cache.prune",
                "Delete cached downloads (they're downloaded again when needed)",
            ),
            CommandSpec::new::<NoParams>(
                "settings.get",
                "Daemon-wide settings: default root mode, quick boot on stop, RAM budget, auto-hibernate",
            ),
            CommandSpec::new::<SettingsParams>(
                "settings.set",
                "Change daemon-wide settings (only the fields given)",
            ),
        ]
    }

    async fn call(&self, ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value> {
        match method {
            "daemon.status" => {
                parse_params::<NoParams>(params)?;
                self.daemon_status().await
            }
            "sdk.status" => {
                parse_params::<NoParams>(params)?;
                self.sdk_status().await
            }
            "host.budget" => {
                parse_params::<NoParams>(params)?;
                self.state.read_memory_ahead().await;
                self.state.list_simulators_for_budget().await;
                json(self.state.budget()?)
            }
            "sdk.licenses" => {
                let p: PackagesParams = parse_params(params)?;
                let repo = self.repository().await?;
                let pkgs = p
                    .packages
                    .iter()
                    .map(|n| {
                        repo.latest(n, 0)
                            .ok_or_else(|| JidrError::not_found(format!("no SDK package {n}")))
                    })
                    .collect::<JidrResult<Vec<_>>>()?;
                json(self.consent()?.pending(&repo, &pkgs)?)
            }
            "sdk.accept_license" => {
                let p: AcceptLicenseParams = parse_params(params)?;
                let repo = self.repository().await?;
                json(self.consent()?.accept_hash(&repo, &p.id, &p.sha256)?)
            }
            "sdk.install" => {
                let p: PackagesParams = parse_params(params)?;
                let repo = self.repository().await?;
                self.install_packages(ctx, &repo, &p.packages).await
            }
            "image.list" => self.image_list(parse_params(params)?).await,
            "image.install" => self.image_install(ctx, parse_params(params)?).await,
            "profile.list" => {
                parse_params::<NoParams>(params)?;
                json(profiles::builtin())
            }
            "device.create" => self.create(parse_params(params)?).await,
            "device.edit" => self.edit(parse_params(params)?).await,
            "device.clone" => self.clone_device(parse_params(params)?).await,
            "device.start" => {
                let p: StartParams = parse_params(params)?;
                let d = self.state.device(&p.device).await?;
                json(
                    self.state
                        .start_admitted(d.id, p.cold_boot, p.force, &ctx.cancel)
                        .await?,
                )
            }
            "device.stop" => {
                let p: DeviceParams = parse_params(params)?;
                let d = self.state.device(&p.device).await?;
                let (d, state_lost) = self.state.stop(d.id, false).await?;
                let mut v = json(d)?;
                if state_lost {
                    v["state_saved"] = json!(false);
                }
                Ok(v)
            }
            "device.hibernate" => {
                let p: DeviceParams = parse_params(params)?;
                let d = self.state.device(&p.device).await?;
                ctx.report(None, "Saving memory and disk");
                json(self.state.hibernate(d.id).await?)
            }
            "device.reset" => self.reset(parse_params(params)?).await,
            "device.delete" => self.delete(parse_params(params)?).await,
            "device.list" => {
                parse_params::<NoParams>(params)?;
                json(self.state.devices().await)
            }
            "device.details" => self.details(parse_params(params)?).await,
            "settings.get" => {
                parse_params::<NoParams>(params)?;
                json(self.state.settings())
            }
            "settings.set" => {
                let p: SettingsParams = parse_params(params)?;
                if let Some(b) = p.budget_percent
                    && !(10..=100).contains(&b)
                {
                    return Err(JidrError::usage("budget_percent must be 10–100"));
                }
                if ctx.remote && (p.remote_paths.is_some() || p.transfers_max_mb.is_some()) {
                    return Err(JidrError::usage(
                        "remote_paths and transfers_max_mb can't be changed on a remote connection; change them on the server",
                    ));
                }
                if p.transfers_max_mb == Some(0) {
                    return Err(JidrError::usage("transfers_max_mb must be at least 1"));
                }
                json(self.state.update_settings(|s| {
                    if let Some(b) = p.budget_percent {
                        s.budget_percent = b;
                    }
                    if let Some(m) = p.auto_hibernate_minutes {
                        s.auto_hibernate_minutes = m;
                    }
                    if let Some(m) = p.default_root_mode {
                        s.default_root_mode = m;
                    }
                    if let Some(q) = p.quick_boot {
                        s.quick_boot = q;
                    }
                    if let Some(r) = p.remote_paths {
                        s.remote_paths = r;
                    }
                    if let Some(m) = p.transfers_max_mb {
                        s.transfers_max_mb = m;
                    }
                })?)
            }
            "device.connect_info" => {
                let p: DeviceParams = parse_params(params)?;
                let d = self.state.device(&p.device).await?;
                json(self.state.connect_info(d.id).await?)
            }
            "file.install" => {
                let p: InstallParams = parse_params(params)?;
                let d = self.state.device(&p.device).await?;
                if let Some(missing) = std::iter::once(&p.apk)
                    .chain(&p.splits)
                    .find(|f| !f.is_file())
                {
                    return Err(JidrError::usage(format!(
                        "no such APK: {}",
                        missing.display()
                    )));
                }
                let opts = InstallOptions {
                    replace: p.replace,
                    grant_permissions: p.grant_permissions,
                    downgrade: p.downgrade,
                };
                self.adb(&d)
                    .await?
                    .with_timeout(Duration::from_secs(600))
                    .install_with_splits(&p.apk, &p.splits, opts)
                    .await?;
                Ok(json!({ "installed": p.apk }))
            }
            "file.push" => {
                let p: PushParams = parse_params(params)?;
                let d = self.state.device(&p.device).await?;
                let remote = p.remote.unwrap_or_else(|| "/sdcard/Download/".into());
                self.adb(&d)
                    .await?
                    .with_timeout(Duration::from_secs(600))
                    .push(&p.local, &remote)
                    .await?;
                Ok(json!({ "pushed": p.local, "remote": remote }))
            }
            "file.pull" => {
                let p: PullParams = parse_params(params)?;
                let d = self.state.device(&p.device).await?;
                self.adb(&d)
                    .await?
                    .with_timeout(Duration::from_secs(600))
                    .pull(&p.remote, &p.local)
                    .await?;
                Ok(json!({ "pulled": p.remote, "local": p.local }))
            }
            "logcat.dump" => {
                let p: LogcatDumpParams = parse_params(params)?;
                let args = logcat_args(p.lines, &p.filter)?;
                let d = self.state.device(&p.device).await?;
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let text = self.adb(&d).await?.logcat_dump(&args).await?;
                let text = match (p.lines, p.filter.is_empty()) {
                    (Some(n), false) => tail_lines(&text, n as usize),
                    _ => text,
                };
                Ok(json!({ "text": text }))
            }
            "device.logs" => {
                let p: LogsParams = parse_params(params)?;
                let d = self.state.device(&p.device).await?;
                let logcat = match self.adb(&d).await {
                    Ok(adb) => adb
                        .with_timeout(Duration::from_secs(30))
                        .logcat_dump(&[])
                        .await
                        .ok(),
                    Err(_) => None,
                };
                let out = p.output.unwrap_or_else(|| {
                    ctx.capture_folder
                        .clone()
                        .unwrap_or_else(|| self.state.paths.logs.clone())
                        .join(format!(
                            "{}-logs-{}.zip",
                            d.avd,
                            chrono::Utc::now().format("%Y%m%d-%H%M%S")
                        ))
                });
                let files = crate::bundle::write_bundle(
                    &out,
                    &d,
                    &self.state.avds().dir(&d.avd),
                    &self.state.paths.device_logs(&d.avd),
                    logcat.as_deref(),
                )?;
                Ok(json!({ "path": out, "files": files }))
            }
            "cache.list" => {
                parse_params::<NoParams>(params)?;
                json(self.cache().list())
            }
            "cache.import" => {
                let p: CacheImportParams = parse_params(params)?;
                json(self.cache().import(&p.path, p.sha256.as_deref())?)
            }
            "cache.prune" => {
                let p: CachePruneParams = parse_params(params)?;
                let age = p
                    .older_than_days
                    .map(|d| Duration::from_secs(d.saturating_mul(86_400)));
                json(self.cache().prune(age))
            }
            "logcat.clear" => {
                let p: DeviceParams = parse_params(params)?;
                let d = self.state.device(&p.device).await?;
                self.adb(&d).await?.logcat_clear().await?;
                Ok(json!({ "cleared": true }))
            }
            other => Err(JidrError::usage(format!(
                "core provider has no command {other}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_selectors() {
        let host = jidr_sdk::host::host_abi();
        assert_eq!(
            parse_image("35").unwrap(),
            ImageRef::new(35, "google_apis", host)
        );
        assert_eq!(parse_image("33:default").unwrap().tag, "default");
        assert_eq!(parse_image("34:google_apis:x86_64").unwrap().abi, "x86_64");
        assert_eq!(
            parse_image("system-images;android-31;google_apis_playstore;arm64-v8a")
                .unwrap()
                .tag,
            "google_apis_playstore"
        );
        for bad in [
            "",
            "x",
            "35:a:b:c",
            "system-images;nope",
            "37.",
            "37-",
            "Baklava",
        ] {
            assert!(parse_image(bad).is_err(), "{bad}");
        }
    }

    /// #123: selectors with a minor version or a preview suffix.
    #[test]
    fn image_selectors_with_minor_versions() {
        let host = jidr_sdk::host::host_abi();
        let p = |sel: &str| parse_image(sel).unwrap().package();
        assert_eq!(
            p("37.0"),
            format!("system-images;android-37.0;google_apis;{host}")
        );
        assert_eq!(
            p("android-36.1:google_apis_playstore"),
            format!("system-images;android-36.1;google_apis_playstore;{host}")
        );
        assert_eq!(
            p("37.1:google_apis_ps16k:arm64-v8a"),
            "system-images;android-37.1;google_apis_ps16k;arm64-v8a"
        );
        assert_eq!(
            p("system-images;android-37.2-beta3;google_apis_ps16k;arm64-v8a"),
            "system-images;android-37.2-beta3;google_apis_ps16k;arm64-v8a"
        );
    }

    /// #123: `37` installs `android-37.0`, as there's no `android-37`;
    /// `36` stays `android-36`, which exists next to `android-36.1`.
    #[test]
    fn a_bare_level_installs_its_dot_zero_package() {
        let pkg = |p: &str| {
            format!(
                r#"<remotePackage path="system-images;android-{p};google_apis;arm64-v8a"><revision><major>1</major></revision><archives/></remotePackage>"#
            )
        };
        let xml = format!("<r>{}{}{}</r>", pkg("36"), pkg("36.1"), pkg("37.0"));
        let repo = Repository::parse(&xml, "file:///x.xml").unwrap();
        let image = |v: &str| ImageRef::with_version(v, "google_apis", "arm64-v8a").unwrap();
        assert_eq!(remote_image(&repo, image("37")), image("37.0"));
        assert_eq!(remote_image(&repo, image("36")), image("36"));
        assert_eq!(remote_image(&repo, image("36.1")), image("36.1"));
        // Not listed at all: unchanged, so the error names what was asked.
        assert_eq!(remote_image(&repo, image("38")), image("38"));
    }

    /// #123: Android 17 images need emulator 37.2 or later; an older one
    /// in use (Android Studio's, read-only) gets a newer emulator, and
    /// platform tools, in the private SDK.
    #[test]
    fn an_image_that_needs_a_newer_emulator_installs_one() {
        let xml = r#"<r>
          <remotePackage path="system-images;android-37.0;google_apis;arm64-v8a"><revision><major>2</major></revision>
            <dependencies><dependency path="emulator"><min-revision><major>37</major><minor>2</minor></min-revision></dependency></dependencies><archives/></remotePackage>
          <remotePackage path="system-images;android-35;google_apis;arm64-v8a"><revision><major>1</major></revision><archives/></remotePackage>
        </r>"#;
        let repo = Repository::parse(xml, "file:///x.xml").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let tools = |root: &std::path::Path, version: &str| {
            let sdk = jidr_sdk::Sdk::read_only(root);
            for f in [sdk.emulator(), sdk.adb()] {
                std::fs::create_dir_all(f.parent().unwrap()).unwrap();
                std::fs::write(f, b"x").unwrap();
            }
            std::fs::write(
                root.join("emulator/source.properties"),
                format!("Pkg.Revision={version}\n"),
            )
            .unwrap();
        };
        let studio = dir.path().join("studio");
        tools(&studio, "35.6.11");
        let paths = jidr_core::JidrPaths::under(dir.path().join("j"));
        let sdks = SdkSet {
            private: Sdk::private(&paths),
            studio: Some(Sdk::read_only(&studio)),
        };
        let image = |v: &str| ImageRef::with_version(v, "google_apis", "arm64-v8a").unwrap();
        assert_eq!(
            emulator_update(&repo, &sdks, &image("37.0")),
            ["emulator", "platform-tools"]
        );
        assert!(emulator_update(&repo, &sdks, &image("35")).is_empty());
        // A private SDK with platform tools and an older emulator: only the
        // emulator.
        tools(&paths.sdk(), "36.1.2");
        assert_eq!(emulator_update(&repo, &sdks, &image("37.0")), ["emulator"]);
        // New enough.
        tools(&paths.sdk(), "37.2.1");
        assert!(emulator_update(&repo, &sdks, &image("37.0")).is_empty());
    }

    /// Regression: `logcat -d -t 500 Tag:I *:S` applies the 500 to the raw
    /// buffer first, so a filtered tail came back empty on a busy device.
    #[test]
    fn filtered_logcat_tails_after_filtering() {
        let f = vec!["ActivityManager:I".to_string(), "*:S".to_string()];
        assert_eq!(
            logcat_args(Some(500), &f).unwrap(),
            f,
            "no -t with a filter"
        );
        assert_eq!(logcat_args(Some(50), &[]).unwrap(), vec!["-t", "50"]);
        assert!(logcat_args(None, &[]).unwrap().is_empty());
        assert_eq!(tail_lines("a\nb\nc\n", 2), "b\nc\n");
        assert_eq!(tail_lines("a\n", 5), "a\n");
        assert_eq!(tail_lines("", 5), "");
    }

    #[test]
    fn device_names() {
        validate_device_name("My phone 6.1″").unwrap();
        for bad in [
            "",
            "   ",
            "a/b",
            &"x".repeat(65),
            "6f9619ff-8b86-d011-b42d-00cf4fc964ff",
        ] {
            assert!(validate_device_name(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn daemon_status_probes_again_only_once_its_cache_is_old() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = jidr_core::JidrPaths::under(tmp.path());
        let tls = TlsListener::new(&paths, Default::default());
        let state = State::new(
            crate::DaemonConfig::new(paths.clone()),
            Arc::new(jidr_backend::fake::FakeBackend::default()),
            None,
        )
        .unwrap();
        let p = CoreProvider::new(state, false, Arc::default(), Arc::new(tls));
        remember(&p.gui_session, Some(false));
        let bytes = async || p.daemon_status().await.unwrap()["transfers"]["bytes"].clone();
        assert_eq!(bytes().await, 0);

        std::fs::create_dir_all(paths.transfers_dir()).unwrap();
        std::fs::write(paths.transfers_dir().join("f"), b"12345").unwrap();
        assert_eq!(bytes().await, 0, "not measured again");
        let status = p.daemon_status().await.unwrap();
        assert_eq!(status["gui_session"], false, "not probed again");

        let old = Instant::now().checked_sub(STATUS_CACHE).unwrap();
        *p.transfers_bytes.lock().unwrap() = Some((old, 0));
        assert_eq!(bytes().await, 5, "the old value is not reused");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_gui_session_probe_follows_launchctl_print() {
        let secs = Duration::from_secs(5);
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("args.log");
        let ok = jidr_testkit::install_fake(
            &tmp.path().join("ok"),
            "launchctl",
            &json!([{ "log_args_to": log, "exit": 0 }]),
        )
        .unwrap();
        assert_eq!(probe_gui_session(ok.as_os_str(), 501, secs), Some(true));
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().trim(),
            "print gui/501"
        );
        let no = jidr_testkit::install_fake(
            &tmp.path().join("no"),
            "launchctl",
            &json!([{ "exit": 113 }]),
        )
        .unwrap();
        assert_eq!(probe_gui_session(no.as_os_str(), 501, secs), Some(false));
        assert_eq!(
            probe_gui_session(std::ffi::OsStr::new("/nonexistent/launchctl"), 501, secs),
            None
        );
        // A probe that hangs is killed and counts as unknown.
        let slow = jidr_testkit::install_fake(
            &tmp.path().join("slow"),
            "launchctl",
            &json!([{ "sleep_ms": 5000 }]),
        )
        .unwrap();
        let started = Instant::now();
        assert_eq!(
            probe_gui_session(slow.as_os_str(), 501, Duration::from_millis(200)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
