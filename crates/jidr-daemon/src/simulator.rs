//! iOS simulators on macOS over `simctl` (D50): `simulator.*`.
//!
//! A simulator isn't a Jidr device: CoreSimulator owns it, in Xcode's own
//! device set, so Xcode, Simulator.app and other tools see the same ones.
//! Commands name a simulator by UDID (or by its name when that's unique).
//! Jidr remembers which simulators it created (`simulators.json`) and only
//! erases or deletes those unless the caller passes `force`.
//!
//! `simulator.lease` gives each agent session its own fresh simulator: it is
//! created, booted, and tied to the caller's connection (an agent's `jidr
//! mcp`) or a TTL like pool leases (D42). When the lease ends the reaper
//! shuts it down and deletes it.
//!
//! A poller of `simctl list devices -j`, started by the first call,
//! publishes `simulator.added`, `simulator.changed` and `simulator.removed`.
//!
//! Tap, swipe, text, keys, rotation and the UI tree go through Jidr's XCTest
//! runner (`sim_runner`), built on this Mac on first use. Coordinates are
//! screenshot pixels, like the rest of Jidr; the runner works in points.
//!
//! `simulator.slim` turns off the background services a test simulator
//! doesn't need (D51, `jidr_simctl::slim`), so it uses about 1 GB instead of
//! 4. Booted simulators count against the RAM budget at the larger of that
//! expectation and their measured footprint.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use jidr_core::process::NoConsole;
use jidr_core::provider::{
    CallCtx, CommandProvider, CommandSpec, DaemonContext, NoParams, PathNote, parse_params,
};
use jidr_core::{
    JidrError, JidrResult, SimConnectInfo, SimDeviceTypeInfo, SimHolder, SimLease, SimRuntimeInfo,
    SimState, Simulator,
};
use jidr_simctl::{SimDevice, Simctl, StatusBar, slim};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::budget::DeviceUse;
use crate::leases::Renewal;
use crate::physical::write_file;
use crate::sim_runner::{KeyAction, to_points};
use crate::state::{State, lock};

/// What a booted simulator is expected to cost (simslim measured ~4 GB
/// `phys_footprint` for a stock iOS 26.5 simulator on an M1 Pro).
pub const SIM_EXPECTED_MB: u64 = 4096;
/// What a slim simulator is expected to cost (D51: simslim measured 0.9 GB;
/// 904 MB for an iOS 26.1 iPhone 17 Pro on this Mac).
pub const SIM_SLIM_EXPECTED_MB: u64 = 1024;
/// How often the poller lists simulators.
const POLL_EVERY: Duration = Duration::from_secs(3);
/// How long a budget decision waits for the simulators to be listed. Short: a
/// stuck CoreSimulator mustn't hold up Android devices, and MCP gives a whole
/// host 10 s to answer.
const BUDGET_LIST_WAIT: Duration = Duration::from_secs(2);
/// How long that listing may go on after it, for the next decision.
const BUDGET_LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// A TTL lease's default lifetime (the CLI's).
pub const DEFAULT_TTL: Duration = Duration::from_secs(2 * 60 * 60);

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SimParams {
    /// The simulator's UDID (`simulator.list`), or its name when only one
    /// simulator has it.
    pub device: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateParams {
    pub name: String,
    /// Device type id or name, e.g. `iPhone 17 Pro` (default: the newest iPhone the runtime supports).
    #[serde(default)]
    pub device_type: Option<String>,
    /// Runtime id, name or version, e.g. `iOS 26.1` or `26.1` (default: the newest iOS runtime with a regular iPhone, or with `device_type`).
    #[serde(default)]
    pub runtime: Option<String>,
    /// Boot it once created.
    #[serde(default)]
    pub boot: bool,
    /// Agents may erase and delete it without `--allow-destructive` (D5).
    /// MCP sets this for simulators an agent creates.
    #[serde(default)]
    pub agent_owned: bool,
    /// Slim it (D51): turn off about 170 background services a test
    /// simulator doesn't need, so it uses about 1 GB instead of 4. Needs
    /// iOS 18.5 or later; it boots and reboots the simulator.
    #[serde(default)]
    pub slim: bool,
    /// Start even past the host RAM budget.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeaseParams {
    /// Device type id or name (default: the newest iPhone).
    #[serde(default)]
    pub device_type: Option<String>,
    /// Runtime id, name or version (default: the newest iOS runtime with a regular iPhone, or with `device_type`).
    #[serde(default)]
    pub runtime: Option<String>,
    /// The simulator's name (default `Jidr agent <id>`).
    #[serde(default)]
    pub name: Option<String>,
    /// Lease lifetime in seconds. Without it the lease lasts as long as this
    /// client connection, plus 2 minutes.
    #[serde(default)]
    pub ttl_s: Option<u64>,
    /// Slim it (D51): turn off about 170 background services a test
    /// simulator doesn't need, so it uses about 1 GB instead of 4. Needs
    /// iOS 18.5 or later; it boots and reboots the simulator.
    #[serde(default)]
    pub slim: bool,
    /// Start even past the host RAM budget.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseParams {
    /// The lease id from `simulator.lease`.
    #[serde(default)]
    pub lease: Option<Uuid>,
    /// Or the leased simulator's UDID or name.
    #[serde(default)]
    pub device: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenewParams {
    /// The lease id from `simulator.lease`.
    pub lease: Uuid,
    /// New lifetime from now, in seconds (default 2 h for a TTL lease).
    /// Without it, a connection lease in its grace period moves to this
    /// connection.
    #[serde(default)]
    pub ttl_s: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloneParams {
    pub device: String,
    /// The copy's name.
    pub name: String,
    /// Slim the copy (a copy doesn't keep its source's slimming): it is
    /// booted for that and shut down again. Needs iOS 18.5 or later.
    #[serde(default)]
    pub slim: bool,
    /// Boot it for slimming even past the host RAM budget.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlimParams {
    pub device: String,
    /// A shut-down simulator is booted for it (and shut down again): boot
    /// it even past the host RAM budget.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameParams {
    pub device: String,
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BootParams {
    pub device: String,
    /// Start even past the host RAM budget.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForceParams {
    pub device: String,
    /// Required for a simulator Jidr didn't create.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotParams {
    pub device: String,
    /// Where to save the PNG (default `~/Pictures/Jidr/<name> <time>.png`).
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Return the PNG in the answer (`png`, base64) instead of saving a file.
    #[serde(default)]
    pub inline: bool,
    /// Fit the image in a square of this many pixels, keeping its aspect ratio.
    #[serde(default)]
    pub max_size: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordParams {
    pub device: String,
    /// Where to save the QuickTime movie (default `~/Movies/Jidr/<name> <time>.mov`).
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Stop on its own after this many seconds (default 600).
    #[serde(default)]
    pub max_seconds: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InstallParams {
    pub device: String,
    /// A simulator build: an `.app` folder, or a `.zip` holding one.
    pub app: PathBuf,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BundleParams {
    pub device: String,
    /// The app's bundle id, e.g. `com.example.app`.
    pub bundle: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchParams {
    pub device: String,
    pub bundle: String,
    /// Arguments passed to the app.
    #[serde(default)]
    pub args: Vec<String>,
    /// Quit it first if it's running.
    #[serde(default)]
    pub relaunch: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PushFileParams {
    pub device: String,
    /// The app whose data container receives the file.
    pub bundle: String,
    /// A file on this Mac.
    pub local: PathBuf,
    /// Path inside the app's data container (default `Documents/`).
    #[serde(default)]
    pub remote: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PullFileParams {
    pub device: String,
    pub bundle: String,
    /// Path inside the app's data container, e.g. `Documents/log.txt`.
    pub remote: String,
    /// Where to save it on this Mac.
    pub local: PathBuf,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogParams {
    pub device: String,
    /// How far back, in seconds (default 60).
    #[serde(default)]
    pub seconds: Option<u32>,
    /// Only the last N lines.
    #[serde(default)]
    pub lines: Option<u32>,
    /// A `log` predicate, e.g. `process == "MyApp"`.
    #[serde(default)]
    pub predicate: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UrlParams {
    pub device: String,
    /// A URL or deep link, e.g. `myapp://settings`.
    pub url: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocationParams {
    pub device: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RouteParams {
    pub device: String,
    /// A GPX or KML file.
    #[serde(default)]
    pub file: Option<PathBuf>,
    /// Or the points as `[lat, lon]` pairs.
    #[serde(default)]
    pub points: Vec<[f64; 2]>,
    /// Speed in metres per second (default 20).
    #[serde(default)]
    pub speed_mps: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppearanceParams {
    pub device: String,
    /// `light` or `dark`; without it the current one is returned.
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContentSizeParams {
    pub device: String,
    /// `extra-small` … `extra-extra-extra-large`, `accessibility-medium` …,
    /// `increment` or `decrement`; without it the current one is returned.
    #[serde(default)]
    pub size: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusBarParams {
    pub device: String,
    /// Remove every override.
    #[serde(default)]
    pub clear: bool,
    /// e.g. `9:41`, or an ISO date.
    #[serde(default)]
    pub time: Option<String>,
    /// `hide`, `wifi`, `3g`, `4g`, `lte`, `lte-a`, `lte+`, `5g`, `5g+`, `5g-uwb`, `5g-uc`.
    #[serde(default)]
    pub data_network: Option<String>,
    /// 0–3.
    #[serde(default)]
    pub wifi_bars: Option<u8>,
    /// 0–4.
    #[serde(default)]
    pub cellular_bars: Option<u8>,
    #[serde(default)]
    pub operator_name: Option<String>,
    /// `charging`, `charged` or `discharging`.
    #[serde(default)]
    pub battery_state: Option<String>,
    /// 0–100.
    #[serde(default)]
    pub battery_level: Option<u8>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrivacyParams {
    pub device: String,
    /// `grant`, `revoke` or `reset`.
    pub action: String,
    /// `all`, `calendar`, `contacts`, `contacts-limited`, `location`,
    /// `location-always`, `photos`, `photos-add`, `media-library`,
    /// `microphone`, `motion`, `reminders` or `siri`.
    pub service: String,
    /// The app (required for grant and revoke).
    #[serde(default)]
    pub bundle: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PushNotificationParams {
    pub device: String,
    pub bundle: String,
    /// The payload, with an `aps` object, e.g. `{"aps": {"alert": "Hi"}}`.
    pub payload: Value,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PasteboardParams {
    pub device: String,
    /// Text to put on the pasteboard; without it the current text is returned.
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaParams {
    pub device: String,
    /// Photos, videos or vCard contacts.
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CertParams {
    pub device: String,
    /// A CA certificate (PEM or DER), e.g. a debugging proxy's.
    pub cert: PathBuf,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TapParams {
    pub device: String,
    /// Screenshot pixels from the left.
    pub x: f64,
    /// Screenshot pixels from the top.
    pub y: f64,
    /// Hold this long (a long press).
    #[serde(default)]
    pub duration_ms: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SwipeParams {
    pub device: String,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    /// How long the swipe takes (default 300 ms).
    #[serde(default)]
    pub duration_ms: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextParams {
    pub device: String,
    /// Text to type into the focused field (any characters).
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeyParams {
    pub device: String,
    /// `home`, `volume_up`, `volume_down`, `enter`, `backspace`, `tab` (or
    /// `GoHome`, `Enter`, `Backspace`…).
    pub key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RotateParams {
    pub device: String,
    /// `portrait`, `landscape_left`, `landscape_right` or `portrait_upside_down`.
    pub orientation: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DownloadParams {
    /// `iOS`, `tvOS`, `watchOS` or `visionOS` (default `iOS`).
    #[serde(default)]
    pub platform: Option<String>,
    /// A specific OS version, e.g. `26.1` (default: the one this Xcode wants).
    #[serde(default)]
    pub version: Option<String>,
}

/// A simulator Jidr created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owned {
    pub udid: String,
    pub agent: bool,
    pub created_at: DateTime<Utc>,
}

/// What `simulators.json` holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct OwnedFile {
    #[serde(default)]
    simulators: Vec<Owned>,
    #[serde(default)]
    leases: Vec<SimLease>,
    /// UDIDs of the simulators Jidr slimmed (or found slim), D51.
    #[serde(default)]
    slim: Vec<String>,
}

/// What [`delete_recorded_simulators`] did, by UDID.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DeletedSimulators {
    pub deleted: Vec<String>,
    /// Those it couldn't delete.
    pub left: Vec<String>,
}

/// Deletes the simulators `file` (`simulators.json`) records as created by
/// Jidr, never others: `uninstall --purge`, once the daemon has stopped.
pub async fn delete_recorded_simulators(file: &Path) -> DeletedSimulators {
    let mut done = DeletedSimulators::default();
    let owned: OwnedFile = match std::fs::read_to_string(file) {
        Ok(t) => serde_json::from_str(&t).unwrap_or_else(|e| {
            tracing::warn!("{}: {e}", file.display());
            OwnedFile::default()
        }),
        Err(_) => return done,
    };
    let udids: Vec<String> = owned.simulators.into_iter().map(|o| o.udid).collect();
    // Don't look for `simctl` when there is nothing to delete.
    if udids.is_empty() {
        return done;
    }
    let simctl = match Simctl::detect().await {
        Ok(s) => s.with_timeout(Duration::from_secs(120)),
        Err(e) => {
            tracing::warn!("deleting simulators: {e}");
            done.left = udids;
            return done;
        }
    };
    for udid in udids {
        // Best effort: it may be shut down already, and delete says the rest.
        let _ = simctl.shutdown(&udid).await;
        match simctl.delete(&udid).await {
            Ok(()) => done.deleted.push(udid),
            // Deleted outside Jidr.
            Err(e) if e.code == jidr_core::ErrorCode::NotFound => {}
            Err(e) => {
                tracing::warn!("deleting simulator {udid}: {e}");
                done.left.push(udid);
            }
        }
    }
    done
}

/// RAM held for a simulator that was let in and may not be listed as booted
/// yet.
#[derive(Debug)]
struct Reservation {
    /// Empty until `simctl create` has answered.
    udid: String,
    name: String,
    mb: u64,
}

/// A request's hold on the RAM budget, released when it is dropped.
#[derive(Debug)]
struct Room {
    state: Arc<State>,
    key: Uuid,
}

impl Room {
    fn set_udid(&self, udid: &str) {
        if let Some(r) = lock(&self.state.sims.reserved).get_mut(&self.key) {
            r.udid = udid.to_string();
        }
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        lock(&self.state.sims.reserved).remove(&self.key);
    }
}

/// Simulator state the daemon keeps: what Jidr created, leases, the last
/// listing, recordings.
#[derive(Debug)]
pub struct SimHub {
    file: PathBuf,
    simctl: tokio::sync::Mutex<Option<Simctl>>,
    owned: Mutex<OwnedFile>,
    /// The last listing (for the RAM budget and events).
    listing: Mutex<Vec<SimDevice>>,
    /// The last measured footprint of each booted simulator, in MB (D51).
    footprints: Mutex<HashMap<String, u64>>,
    recordings: Mutex<HashMap<String, Arc<Notify>>>,
    watching: Mutex<bool>,
    /// Held while the simulators are listed for the budget: one at a time.
    budget_listing: tokio::sync::Mutex<()>,
    /// Set once the poller has listed the simulators: from then on the
    /// listing is its own, and a budget decision needs none.
    polled: AtomicBool,
    reserved: Mutex<HashMap<Uuid, Reservation>>,
    cache: PathBuf,
    logs: PathBuf,
    /// XCTest input runners by UDID.
    pub(crate) runners: crate::sim_runner::Runners,
}

fn grace() -> chrono::Duration {
    chrono::Duration::from_std(crate::leases::GRACE).unwrap_or_default()
}

impl SimHub {
    /// Loads `<data>/simulators.json`. Leases from before a daemon restart
    /// have no connection any more: they get the grace period, then the
    /// reaper takes them.
    pub fn load(file: PathBuf, cache: PathBuf, logs: PathBuf) -> Self {
        let mut owned: OwnedFile = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let deadline = Utc::now() + grace();
        for l in &mut owned.leases {
            if let SimHolder::Connection { .. } = l.holder {
                l.holder = SimHolder::Ttl;
                l.expires_at = Some(l.expires_at.map_or(deadline, |e| e.min(deadline)));
            }
        }
        Self {
            file,
            simctl: tokio::sync::Mutex::new(None),
            owned: Mutex::new(owned),
            listing: Mutex::new(Vec::new()),
            footprints: Mutex::new(HashMap::new()),
            recordings: Mutex::new(HashMap::new()),
            watching: Mutex::new(false),
            budget_listing: tokio::sync::Mutex::new(()),
            polled: AtomicBool::new(false),
            reserved: Mutex::new(HashMap::new()),
            cache,
            logs,
            runners: crate::sim_runner::Runners::default(),
        }
    }

    /// `simctl`, found once (and looked for again after a failure, so
    /// installing Xcode doesn't need a daemon restart).
    pub async fn simctl(&self) -> JidrResult<Simctl> {
        let mut s = self.simctl.lock().await;
        if let Some(s) = s.as_ref() {
            return Ok(s.clone());
        }
        let found = Simctl::detect().await?;
        *s = Some(found.clone());
        Ok(found)
    }

    fn save(&self, f: &OwnedFile) {
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.file.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(f).unwrap_or_default())?;
            std::fs::rename(&tmp, &self.file)
        };
        if let Err(e) = write() {
            tracing::warn!(file = %self.file.display(), "saving simulators: {e}");
        }
    }

    fn update(&self, f: impl FnOnce(&mut OwnedFile)) {
        let mut o = lock(&self.owned);
        f(&mut o);
        self.save(&o);
    }

    #[cfg(feature = "testing")]
    pub(crate) async fn preset_simctl(&self, simctl: Simctl) {
        *self.simctl.lock().await = Some(simctl);
    }

    pub fn owned(&self, udid: &str) -> Option<Owned> {
        lock(&self.owned)
            .simulators
            .iter()
            .find(|o| o.udid == udid)
            .cloned()
    }

    fn remember(&self, udid: &str, agent: bool) {
        self.update(|f| {
            f.simulators.retain(|o| o.udid != udid);
            f.simulators.push(Owned {
                udid: udid.to_string(),
                agent,
                created_at: Utc::now(),
            });
        });
    }

    fn forget(&self, udid: &str) {
        self.update(|f| {
            f.simulators.retain(|o| o.udid != udid);
            f.leases.retain(|l| l.udid != udid);
            f.slim.retain(|u| u != udid);
        });
    }

    pub fn is_slim(&self, udid: &str) -> bool {
        lock(&self.owned).slim.iter().any(|u| u == udid)
    }

    /// Records whether `udid` is slim (saved only when it changes).
    fn set_slim(&self, udid: &str, slim: bool) {
        if self.is_slim(udid) != slim {
            self.update(|f| {
                f.slim.retain(|u| u != udid);
                if slim {
                    f.slim.push(udid.to_string());
                }
            });
        }
    }

    /// What booting `udid` is expected to cost.
    pub fn expected_mb(&self, udid: &str) -> u64 {
        if self.is_slim(udid) {
            SIM_SLIM_EXPECTED_MB
        } else {
            SIM_EXPECTED_MB
        }
    }

    /// Booted simulators as the RAM budget counts them (D42, D51): the
    /// expected cost, and the last measurement. Plus those let in and not
    /// listed as booted yet.
    pub fn budget_uses(&self) -> Vec<DeviceUse> {
        let measured = lock(&self.footprints).clone();
        let booted = self.booted();
        // One per simulator: a lease and the boot inside it both hold one.
        let mut waiting: HashMap<String, DeviceUse> = HashMap::new();
        for (key, r) in lock(&self.reserved).iter() {
            if booted.iter().any(|(udid, _)| *udid == r.udid) {
                continue;
            }
            let id = Uuid::parse_str(&r.udid).unwrap_or(*key);
            let slot = if r.udid.is_empty() {
                key.to_string()
            } else {
                r.udid.clone()
            };
            let held = waiting.entry(slot).or_insert_with(|| DeviceUse {
                id,
                name: r.name.clone(),
                expected_mb: 0,
                measured_mb: None,
            });
            held.expected_mb = held.expected_mb.max(r.mb);
        }
        booted
            .into_iter()
            .filter_map(|(udid, name)| {
                Some(DeviceUse {
                    id: Uuid::parse_str(&udid).ok()?,
                    name,
                    expected_mb: self.expected_mb(&udid),
                    measured_mb: measured.get(&udid).copied().filter(|m| *m > 0),
                })
            })
            .chain(waiting.into_values())
            .collect()
    }

    /// Lists the simulators for a budget decision while no poller keeps the
    /// listing fresh: a daemon that just started has listed none. Without
    /// Xcode or developer tools there is nothing to count.
    async fn refresh_for_budget(&self) {
        if self.polled.load(Ordering::Acquire) {
            return;
        }
        // `xcrun` without any developer tools asks to install them.
        if self.simctl.lock().await.is_none() && !jidr_simctl::has_developer_tools().await {
            return;
        }
        let Ok(simctl) = self.simctl().await else {
            return;
        };
        if let Ok(devices) = simctl.devices().await
            // A poller that listed them meanwhile has a newer listing.
            && !self.polled.load(Ordering::Acquire)
        {
            self.set_listing(&devices);
        }
    }

    /// Measures the booted simulators (the daemon samples them with the
    /// Android devices).
    pub async fn sample_footprints(&self) {
        let udids = self.booted_udids();
        let m = jidr_simctl::footprint::measure(&udids).await;
        *lock(&self.footprints) = m.into_iter().map(|(u, f)| (u, f.mb)).collect();
    }

    /// Drops `udid`'s measurement (it rebooted, so it's out of date).
    fn forget_footprint(&self, udid: &str) {
        lock(&self.footprints).remove(udid);
    }

    pub fn leases(&self) -> Vec<SimLease> {
        lock(&self.owned).leases.clone()
    }

    pub fn lease_count(&self) -> usize {
        lock(&self.owned).leases.len()
    }

    pub fn lease_of(&self, udid: &str) -> Option<SimLease> {
        lock(&self.owned)
            .leases
            .iter()
            .find(|l| l.udid == udid)
            .cloned()
    }

    fn add_lease(&self, lease: SimLease) {
        self.update(|f| f.leases.push(lease));
    }

    /// Connection `conn` closed: its leases expire after the grace period.
    pub fn disconnected(&self, conn: u64, now: DateTime<Utc>) {
        let mut changed = false;
        let mut o = lock(&self.owned);
        for l in &mut o.leases {
            if l.holder == (SimHolder::Connection { id: conn }) && l.expires_at.is_none() {
                l.expires_at = Some(now + grace());
                changed = true;
            }
        }
        if changed {
            self.save(&o);
        }
    }

    /// Renews lease `id` for connection `conn` by the rules of
    /// [`crate::leases::renewal`] (D53). Simulator leases are separate from
    /// the pool's (D50); only the rules are shared.
    pub fn renew(
        &self,
        id: Uuid,
        ttl: Option<Duration>,
        conn: Option<u64>,
        now: DateTime<Utc>,
    ) -> JidrResult<SimLease> {
        let mut o = lock(&self.owned);
        let l = o
            .leases
            .iter_mut()
            .find(|l| l.id == id)
            .ok_or_else(|| JidrError::not_found(format!("no simulator lease {id}")))?;
        let holder = match l.holder {
            SimHolder::Connection { id } => Some(id),
            SimHolder::Ttl => None,
        };
        match crate::leases::renewal(holder, l.expires_at.is_some(), conn, ttl.is_some()) {
            Renewal::Keep => return Ok(l.clone()),
            Renewal::Extend => {
                let ttl = ttl.unwrap_or(DEFAULT_TTL);
                l.expires_at = Some(now + chrono::Duration::from_std(ttl).unwrap_or_default());
            }
            Renewal::Rebind => {
                if let Some(conn) = conn {
                    l.holder = SimHolder::Connection { id: conn };
                    l.expires_at = None;
                }
            }
            Renewal::Busy => {
                return Err(JidrError::busy(format!(
                    "simulator lease {id} is held by a connection that is still open"
                )));
            }
        }
        let l = l.clone();
        self.save(&o);
        Ok(l)
    }

    /// Leases due for release as of `now`.
    pub fn expired(&self, now: DateTime<Utc>) -> Vec<SimLease> {
        lock(&self.owned)
            .leases
            .iter()
            .filter(|l| l.expires_at.is_some_and(|e| e <= now))
            .cloned()
            .collect()
    }

    /// Booted simulators from the last listing, for the RAM budget.
    pub fn booted(&self) -> Vec<(String, String)> {
        lock(&self.listing)
            .iter()
            .filter(|d| SimState::from_simctl(&d.state, d.available).is_booted())
            .map(|d| (d.udid.clone(), d.name.clone()))
            .collect()
    }

    pub fn booted_udids(&self) -> Vec<String> {
        self.booted().into_iter().map(|(u, _)| u).collect()
    }

    fn set_listing(&self, devices: &[SimDevice]) {
        *lock(&self.listing) = devices.to_vec();
    }
}

pub struct SimulatorProvider {
    state: Arc<State>,
}

impl std::fmt::Debug for SimulatorProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimulatorProvider").finish_non_exhaustive()
    }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new::<NoParams>(
            "simulator.list",
            "iOS, tvOS, watchOS and visionOS simulators on this Mac (Xcode's device set): state, runtime, whether Jidr created or leased them",
        ),
        CommandSpec::new::<SimParams>("simulator.details", "One simulator's details"),
        CommandSpec::new::<SimParams>(
            "simulator.connect_info",
            "The UDID and platform of a booted simulator",
        ),
        CommandSpec::new::<NoParams>("simulator.runtimes", "Installed simulator runtimes"),
        CommandSpec::new::<NoParams>(
            "simulator.device_types",
            "Simulator device types (iPhone 17 Pro, iPad Air…)",
        ),
        CommandSpec::new::<DownloadParams>(
            "simulator.runtime_download",
            "Download a simulator runtime with Xcode (`xcodebuild -downloadPlatform`, about 8 GB)",
        )
        .long_running(),
        CommandSpec::new::<CreateParams>("simulator.create", "Create a simulator").long_running(),
        CommandSpec::new::<LeaseParams>(
            "simulator.lease",
            "Get your own fresh, booted simulator for this session; it's shut down and deleted when the lease ends (this connection closes, or ttl_s)",
        )
        .long_running(),
        CommandSpec::new::<ReleaseParams>(
            "simulator.release",
            "End a simulator lease: the simulator is shut down and deleted",
        ),
        CommandSpec::new::<RenewParams>(
            "simulator.renew",
            "Extend a simulator lease. Without ttl_s, a connection lease in its grace period moves to this connection (busy while its connection is open)",
        ),
        CommandSpec::new::<NoParams>("simulator.leases", "Simulator leases"),
        CommandSpec::new::<CloneParams>(
            "simulator.clone",
            "Copy a shut-down simulator (apps, data and settings); slim makes the copy slim",
        )
        .long_running(),
        CommandSpec::new::<SlimParams>(
            "simulator.slim",
            "Slim a simulator: turn off about 170 background services it doesn't need, so it uses about 1 GB instead of 4 (iOS 18.5 or later; it reboots)",
        )
        .long_running(),
        CommandSpec::new::<SlimParams>(
            "simulator.unslim",
            "Turn a slim simulator's background services back on (it reboots)",
        )
        .long_running(),
        CommandSpec::new::<RenameParams>("simulator.rename", "Rename a simulator"),
        CommandSpec::new::<BootParams>("simulator.boot", "Boot a simulator and wait until it's ready")
            .long_running(),
        CommandSpec::new::<SimParams>("simulator.shutdown", "Shut a simulator down"),
        CommandSpec::new::<ForceParams>(
            "simulator.erase",
            "Erase a simulator's apps, data and settings (force for one Jidr didn't create)",
        )
        .destructive(),
        CommandSpec::new::<ForceParams>(
            "simulator.delete",
            "Delete a simulator (force for one Jidr didn't create)",
        )
        .destructive(),
        CommandSpec::new::<ScreenshotParams>(
            "simulator.screenshot",
            "Save a PNG of a simulator's screen, or return it inline",
        )
        .path_out("path"),
        CommandSpec::new::<RecordParams>(
            "simulator.record",
            "Record a simulator's screen (QuickTime, H.264) until simulator.record_stop or max_seconds",
        )
        .long_running()
        .path_out("path"),
        CommandSpec::new::<SimParams>(
            "simulator.record_stop",
            "Stop a simulator's screen recording and save it",
        ),
        CommandSpec::new::<InstallParams>(
            "simulator.install",
            "Install a simulator build (.app, or a .zip holding one)",
        )
        .path_in("app")
        .path_note(PathNote::MayBeFolder),
        CommandSpec::new::<BundleParams>("simulator.uninstall", "Uninstall an app"),
        CommandSpec::new::<SimParams>("simulator.apps", "Installed apps"),
        CommandSpec::new::<LaunchParams>("simulator.launch", "Launch an app"),
        CommandSpec::new::<BundleParams>("simulator.terminate", "Quit an app"),
        CommandSpec::new::<PushFileParams>(
            "simulator.push_file",
            "Copy a file into an app's data container (default Documents/)",
        )
        .path_in("local"),
        CommandSpec::new::<PullFileParams>(
            "simulator.pull_file",
            "Copy a file out of an app's data container",
        )
        .path_out("local"),
        CommandSpec::new::<LogParams>("simulator.log", "Recent lines of a simulator's log"),
        CommandSpec::new::<UrlParams>("simulator.open_url", "Open a URL or deep link"),
        CommandSpec::new::<LocationParams>("simulator.location_set", "Set the simulated location"),
        CommandSpec::new::<RouteParams>(
            "simulator.location_route",
            "Move along a route (GPX/KML file or points) at a speed",
        )
        .path_in("file"),
        CommandSpec::new::<SimParams>(
            "simulator.location_clear",
            "Stop a route and clear the simulated location",
        ),
        CommandSpec::new::<AppearanceParams>(
            "simulator.appearance",
            "Get or set light or dark mode",
        ),
        CommandSpec::new::<ContentSizeParams>(
            "simulator.content_size",
            "Get or set the text size (Dynamic Type)",
        ),
        CommandSpec::new::<StatusBarParams>(
            "simulator.status_bar",
            "Override what the status bar shows (time, signal, battery), or clear it",
        ),
        CommandSpec::new::<PrivacyParams>(
            "simulator.privacy",
            "Grant, revoke or reset an app's permission without a prompt",
        ),
        CommandSpec::new::<PushNotificationParams>(
            "simulator.push_notification",
            "Send an app a push notification",
        ),
        CommandSpec::new::<PasteboardParams>(
            "simulator.pasteboard",
            "Get or set the pasteboard text",
        ),
        CommandSpec::new::<MediaParams>(
            "simulator.add_media",
            "Add photos, videos or contacts",
        )
        .path_in("files"),
        CommandSpec::new::<CertParams>(
            "simulator.trust_cert",
            "Trust a CA certificate (for a debugging proxy)",
        )
        .path_in("cert"),
        CommandSpec::new::<SimParams>(
            "simulator.input_prepare",
            "Start the XCTest input runner on a booted simulator (built once per Xcode version; tap and friends start it on demand)",
        )
        .long_running(),
        CommandSpec::new::<TapParams>(
            "simulator.tap",
            "Tap a simulator's screen (screenshot pixels); duration_ms for a long press",
        ),
        CommandSpec::new::<SwipeParams>(
            "simulator.swipe",
            "Swipe on a simulator's screen (screenshot pixels)",
        ),
        CommandSpec::new::<TextParams>(
            "simulator.text",
            "Type text into the focused field of the app in front",
        ),
        CommandSpec::new::<KeyParams>(
            "simulator.key",
            "Press home, volume or a text key (enter, backspace, tab)",
        ),
        CommandSpec::new::<RotateParams>("simulator.rotate", "Rotate a simulator"),
        CommandSpec::new::<SimParams>(
            "simulator.ui_tree",
            "The UI element tree of the app in front (type, identifier, label, value, frame in screenshot pixels)",
        ),
    ]
}

impl SimulatorProvider {
    pub fn new(state: Arc<State>) -> Self {
        Self { state }
    }

    fn hub(&self) -> &SimHub {
        &self.state.sims
    }
}

#[async_trait]
impl CommandProvider for SimulatorProvider {
    fn name(&self) -> &str {
        "simulator"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        specs()
    }

    async fn call(&self, ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value> {
        let hub = self.hub();
        let simctl = hub.simctl().await?;
        self.watch(&simctl);
        match method {
            "simulator.list" => {
                parse_params::<NoParams>(params)?;
                to_value(self.list(&simctl).await?)
            }
            "simulator.details" => {
                let p: SimParams = parse_params(params)?;
                let mut s = self.pick(&simctl, &p.device).await?;
                // A booted one says whether it's slim (also when something
                // other than Jidr slimmed it, or erased it).
                if s.state.is_booted()
                    && s.platform == "iOS"
                    && let Ok(off) = simctl.disabled_services(&s.udid).await
                {
                    s.slim = slim::is_slim(&off);
                    hub.set_slim(&s.udid, s.slim);
                }
                to_value(s)
            }
            "simulator.connect_info" => {
                let p: SimParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                to_value(SimConnectInfo {
                    udid: s.udid,
                    name: s.name,
                    platform: s.platform,
                })
            }
            "simulator.runtimes" => {
                parse_params::<NoParams>(params)?;
                let r: Vec<SimRuntimeInfo> = simctl
                    .runtimes()
                    .await?
                    .into_iter()
                    .map(|r| r.info)
                    .collect();
                to_value(r)
            }
            "simulator.device_types" => {
                parse_params::<NoParams>(params)?;
                to_value(simctl.device_types().await?)
            }
            "simulator.runtime_download" => {
                let p: DownloadParams = parse_params(params)?;
                runtime_download(ctx, p).await
            }
            "simulator.create" => {
                let p: CreateParams = parse_params(params)?;
                self.create(ctx, &simctl, p).await
            }
            "simulator.lease" => {
                let p: LeaseParams = parse_params(params)?;
                self.lease(ctx, &simctl, p).await
            }
            "simulator.release" => {
                let p: ReleaseParams = parse_params(params)?;
                let id = match (p.lease, p.device) {
                    (Some(id), _) => id,
                    (None, Some(dev)) => {
                        let s = self.pick(&simctl, &dev).await?;
                        hub.lease_of(&s.udid).map(|l| l.id).ok_or_else(|| {
                            JidrError::not_found(format!("{} isn't leased", s.display_name()))
                        })?
                    }
                    (None, None) => {
                        return Err(JidrError::usage("give `lease` or `device`"));
                    }
                };
                self.state.release_simulator(id).await
            }
            "simulator.renew" => {
                let p: RenewParams = parse_params(params)?;
                to_value(hub.renew(
                    p.lease,
                    p.ttl_s.map(Duration::from_secs),
                    ctx.connection,
                    Utc::now(),
                )?)
            }
            "simulator.leases" => {
                parse_params::<NoParams>(params)?;
                to_value(hub.leases())
            }
            "simulator.clone" => {
                let p: CloneParams = parse_params(params)?;
                let s = self.pick(&simctl, &p.device).await?;
                if s.state != SimState::Shutdown {
                    return Err(JidrError::busy(format!(
                        "shut {} down before copying it",
                        s.display_name()
                    )));
                }
                if p.slim {
                    slimmable(&s.display_name(), &s.platform, &s.runtime)?;
                }
                let udid = simctl.clone_device(&s.udid, &p.name).await?;
                hub.remember(&udid, false);
                self.state
                    .emit("simulator.added", json!({ "udid": udid, "name": p.name }));
                let copy = self.pick(&simctl, &udid).await?;
                if p.slim {
                    self.make_slim(ctx, &simctl, &copy, true, p.force, false)
                        .await?;
                }
                to_value(self.pick(&simctl, &udid).await?)
            }
            "simulator.slim" | "simulator.unslim" => {
                let p: SlimParams = parse_params(params)?;
                let s = self.pick(&simctl, &p.device).await?;
                self.make_slim(ctx, &simctl, &s, method == "simulator.slim", p.force, false)
                    .await
            }
            "simulator.rename" => {
                let p: RenameParams = parse_params(params)?;
                let s = self.pick(&simctl, &p.device).await?;
                simctl.rename(&s.udid, &p.name).await?;
                Ok(json!({ "udid": s.udid, "name": p.name }))
            }
            "simulator.boot" => {
                let p: BootParams = parse_params(params)?;
                let s = self.pick(&simctl, &p.device).await?;
                self.boot(ctx, &simctl, &s, p.force).await?;
                to_value(self.pick(&simctl, &s.udid).await?)
            }
            "simulator.shutdown" => {
                let p: SimParams = parse_params(params)?;
                let s = self.pick(&simctl, &p.device).await?;
                hub.runners.stop(&s.udid).await;
                simctl
                    .clone()
                    .with_timeout(Duration::from_secs(120))
                    .shutdown(&s.udid)
                    .await?;
                Ok(json!({ "udid": s.udid, "state": SimState::Shutdown }))
            }
            "simulator.erase" => {
                let p: ForceParams = parse_params(params)?;
                let s = self.pick(&simctl, &p.device).await?;
                guard_foreign(&s, p.force, "erase")?;
                if s.state.is_booted() {
                    simctl.shutdown(&s.udid).await?;
                }
                simctl.erase(&s.udid).await?;
                // Erasing also drops launchd's overrides.
                hub.set_slim(&s.udid, false);
                Ok(json!({ "erased": s.udid }))
            }
            "simulator.delete" => {
                let p: ForceParams = parse_params(params)?;
                let s = self.pick(&simctl, &p.device).await?;
                guard_foreign(&s, p.force, "delete")?;
                if let Some(l) = &s.lease {
                    return self.state.release_simulator(l.id).await;
                }
                remove(&simctl, hub, &s.udid).await?;
                self.state
                    .emit("simulator.removed", json!({ "udid": s.udid }));
                Ok(json!({ "deleted": s.udid, "name": s.name }))
            }
            "simulator.screenshot" => {
                let p: ScreenshotParams = parse_params(params)?;
                jidr_core::shot::check_params(p.inline, p.path.is_some(), p.max_size)?;
                let s = self.booted(&simctl, &p.device).await?;
                let full = simctl.screenshot_png(&s.udid).await?;
                let screen = jidr_core::shot::png_size(&full);
                let png = match p.max_size {
                    Some(m) => jidr_core::shot::fit_png(&full, m)?.0,
                    None => full,
                };
                if p.inline {
                    let scaled = p.max_size.is_some();
                    return jidr_core::shot::inline_answer(&png, screen.filter(|_| scaled));
                }
                let path = p.path.unwrap_or_else(|| {
                    jidr_core::paths::capture_path(&ctx.capture_dir("Pictures"), &s.name, "png")
                });
                write_file(&path, &png)?;
                let (w, h) = jidr_core::shot::png_size(&png).unwrap_or((0, 0));
                Ok(json!({ "path": path, "width": w, "height": h }))
            }
            "simulator.record" => {
                let p: RecordParams = parse_params(params)?;
                self.record(ctx, &simctl, p).await
            }
            "simulator.record_stop" => {
                let p: SimParams = parse_params(params)?;
                let s = self.pick(&simctl, &p.device).await?;
                let stop = lock(&hub.recordings).get(&s.udid).cloned();
                match stop {
                    Some(n) => {
                        n.notify_one();
                        Ok(json!({ "stopping": true }))
                    }
                    None => Err(JidrError::not_found(format!(
                        "{} isn't recording",
                        s.display_name()
                    ))),
                }
            }
            "simulator.install" => {
                let p: InstallParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                let (app, _tmp) = app_bundle(&p.app).await?;
                simctl.install(&s.udid, &app).await?;
                Ok(json!({ "installed": app, "udid": s.udid }))
            }
            "simulator.uninstall" => {
                let p: BundleParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                simctl.uninstall(&s.udid, &p.bundle).await?;
                Ok(json!({ "uninstalled": p.bundle }))
            }
            "simulator.apps" => {
                let p: SimParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                to_value(simctl.apps(&s.udid).await?)
            }
            "simulator.launch" => {
                let p: LaunchParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                let pid = simctl
                    .launch(&s.udid, &p.bundle, &p.args, p.relaunch)
                    .await?;
                Ok(json!({ "launched": p.bundle, "pid": pid }))
            }
            "simulator.terminate" => {
                let p: BundleParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                simctl.terminate(&s.udid, &p.bundle).await?;
                Ok(json!({ "terminated": p.bundle }))
            }
            "simulator.push_file" => {
                let p: PushFileParams = parse_params(params)?;
                if !p.local.exists() {
                    return Err(JidrError::usage(format!(
                        "no such file: {}",
                        p.local.display()
                    )));
                }
                let s = self.booted(&simctl, &p.device).await?;
                let root = simctl.app_container(&s.udid, &p.bundle, "data").await?;
                let remote = p.remote.unwrap_or_else(|| "Documents/".into());
                let dest = inside(&root, &remote)?;
                let dest = if remote.ends_with('/') || dest.is_dir() {
                    dest.join(p.local.file_name().unwrap_or_default())
                } else {
                    dest
                };
                let jail = ctx.confined().then_some(Jail {
                    root: &root,
                    src: false,
                });
                copy_path(&p.local, &dest, jail)?;
                Ok(json!({ "pushed": p.local, "remote": dest }))
            }
            "simulator.pull_file" => {
                let p: PullFileParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                let root = simctl.app_container(&s.udid, &p.bundle, "data").await?;
                let src = inside(&root, &p.remote)?;
                if !src.exists() {
                    return Err(JidrError::not_found(format!(
                        "no {} in {}'s data container",
                        p.remote, p.bundle
                    )));
                }
                let jail = ctx.confined().then_some(Jail {
                    root: &root,
                    src: true,
                });
                copy_path(&src, &p.local, jail)?;
                Ok(json!({ "pulled": src, "local": p.local }))
            }
            "simulator.log" => {
                let p: LogParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                let last = format!("{}s", p.seconds.unwrap_or(60).clamp(1, 3600));
                let mut args = vec![
                    "spawn", &s.udid, "log", "show", "--last", &last, "--style", "compact",
                ];
                if let Some(pr) = p.predicate.as_deref() {
                    args.extend(["--predicate", pr]);
                }
                let out = simctl
                    .clone()
                    .with_timeout(Duration::from_secs(120))
                    .run(&args)
                    .await?;
                let text = match p.lines {
                    Some(n) => crate::core_provider::tail_lines(&out.stdout, n as usize),
                    None => out.stdout,
                };
                Ok(json!({ "text": text }))
            }
            "simulator.open_url" => {
                let p: UrlParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                if simctl.open_url(&s.udid, &p.url).await? {
                    Ok(json!({ "opened": p.url, "confirmed": true }))
                } else {
                    Ok(json!({
                        "opened": p.url,
                        "confirmed": false,
                        "note": "simctl timed out waiting for the simulator to confirm; it usually opens anyway, so check with a screenshot",
                    }))
                }
            }
            "simulator.location_set" => {
                let p: LocationParams = parse_params(params)?;
                check_coords(p.lat, p.lon)?;
                let s = self.booted(&simctl, &p.device).await?;
                simctl.location_set(&s.udid, p.lat, p.lon).await?;
                Ok(json!({ "lat": p.lat, "lon": p.lon }))
            }
            "simulator.location_route" => {
                let p: RouteParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                let points = route_points(&p)?;
                let speed = p.speed_mps.unwrap_or(20.0);
                if !(speed > 0.0 && speed <= 1000.0) {
                    return Err(JidrError::usage("speed_mps must be between 0 and 1000"));
                }
                simctl.location_route(&s.udid, &points, speed, 1.0).await?;
                Ok(json!({ "points": points.len(), "speed_mps": speed }))
            }
            "simulator.location_clear" => {
                let p: SimParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                simctl.location_clear(&s.udid).await?;
                Ok(json!({ "cleared": true }))
            }
            "simulator.appearance" => {
                let p: AppearanceParams = parse_params(params)?;
                if let Some(m) = p.mode.as_deref()
                    && !matches!(m, "light" | "dark")
                {
                    return Err(JidrError::usage("mode is light or dark"));
                }
                let s = self.booted(&simctl, &p.device).await?;
                simctl.ui(&s.udid, "appearance", p.mode.as_deref()).await?;
                let now = simctl.ui(&s.udid, "appearance", None).await?;
                Ok(json!({ "mode": now }))
            }
            "simulator.content_size" => {
                let p: ContentSizeParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                simctl
                    .ui(&s.udid, "content_size", p.size.as_deref())
                    .await?;
                let now = simctl.ui(&s.udid, "content_size", None).await?;
                Ok(json!({ "size": now }))
            }
            "simulator.status_bar" => {
                let p: StatusBarParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                if p.clear {
                    simctl.status_bar_clear(&s.udid).await?;
                    return Ok(json!({ "cleared": true }));
                }
                let bar = StatusBar {
                    time: p.time,
                    data_network: p.data_network,
                    wifi_bars: p.wifi_bars.map(|b| b.min(3)),
                    cellular_bars: p.cellular_bars.map(|b| b.min(4)),
                    operator_name: p.operator_name,
                    battery_state: p.battery_state,
                    battery_level: p.battery_level.map(|b| b.min(100)),
                };
                if bar.is_empty() {
                    return Err(JidrError::usage(
                        "give at least one override, or clear: true",
                    ));
                }
                simctl.status_bar(&s.udid, &bar).await?;
                Ok(json!({ "overridden": true }))
            }
            "simulator.privacy" => {
                let p: PrivacyParams = parse_params(params)?;
                if !matches!(p.action.as_str(), "grant" | "revoke" | "reset") {
                    return Err(JidrError::usage("action is grant, revoke or reset"));
                }
                if p.action != "reset" && p.bundle.is_none() {
                    return Err(JidrError::usage(format!("{} needs bundle", p.action)));
                }
                let s = self.booted(&simctl, &p.device).await?;
                simctl
                    .privacy(&s.udid, &p.action, &p.service, p.bundle.as_deref())
                    .await?;
                Ok(json!({ "action": p.action, "service": p.service, "bundle": p.bundle }))
            }
            "simulator.push_notification" => {
                let p: PushNotificationParams = parse_params(params)?;
                if p.payload.get("aps").is_none_or(|a| !a.is_object()) {
                    return Err(JidrError::usage("payload needs an `aps` object"));
                }
                let s = self.booted(&simctl, &p.device).await?;
                simctl
                    .push(&s.udid, &p.bundle, &p.payload.to_string())
                    .await?;
                Ok(json!({ "sent": true }))
            }
            "simulator.pasteboard" => {
                let p: PasteboardParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                match p.text {
                    Some(t) => {
                        simctl.pbcopy(&s.udid, &t).await?;
                        Ok(json!({ "text": t }))
                    }
                    None => Ok(json!({ "text": simctl.pbpaste(&s.udid).await? })),
                }
            }
            "simulator.add_media" => {
                let p: MediaParams = parse_params(params)?;
                if let Some(missing) = p.files.iter().find(|f| !f.is_file()) {
                    return Err(JidrError::usage(format!(
                        "no such file: {}",
                        missing.display()
                    )));
                }
                if p.files.is_empty() {
                    return Err(JidrError::usage("give at least one file"));
                }
                let s = self.booted(&simctl, &p.device).await?;
                simctl.add_media(&s.udid, &p.files).await?;
                Ok(json!({ "added": p.files.len() }))
            }
            "simulator.trust_cert" => {
                let p: CertParams = parse_params(params)?;
                if !p.cert.is_file() {
                    return Err(JidrError::usage(format!(
                        "no such file: {}",
                        p.cert.display()
                    )));
                }
                let s = self.booted(&simctl, &p.device).await?;
                simctl.trust_cert(&s.udid, &p.cert).await?;
                Ok(json!({ "trusted": p.cert }))
            }
            "simulator.input_prepare" => {
                let p: SimParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                let r = self.runner(ctx, &s.udid).await?;
                let screen = r.screen().await?;
                Ok(json!({ "ready": true, "port": r.port, "screen": {
                    "width": screen.width, "height": screen.height, "scale": screen.scale } }))
            }
            "simulator.tap" => {
                let p: TapParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                let r = self.runner(ctx, &s.udid).await?;
                let k = r.screen().await?.scale;
                let mut req = json!({ "x": to_points(p.x, k), "y": to_points(p.y, k) });
                if let Some(ms) = p.duration_ms {
                    req["duration_ms"] = json!(ms.clamp(1, 10_000));
                }
                r.call("tap", req).await?;
                Ok(json!({ "tapped": [p.x, p.y] }))
            }
            "simulator.swipe" => {
                let p: SwipeParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                let r = self.runner(ctx, &s.udid).await?;
                let k = r.screen().await?.scale;
                let ms = p.duration_ms.unwrap_or(300).clamp(10, 10_000);
                r.call(
                    "swipe",
                    json!({
                        "x1": to_points(p.x1, k), "y1": to_points(p.y1, k),
                        "x2": to_points(p.x2, k), "y2": to_points(p.y2, k),
                        "duration_ms": ms,
                    }),
                )
                .await?;
                Ok(json!({ "swiped": [p.x1, p.y1, p.x2, p.y2], "duration_ms": ms }))
            }
            "simulator.text" => {
                let p: TextParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                if p.text.is_empty() {
                    return Ok(json!({ "typed": 0 }));
                }
                let ids = foreground_candidates(&simctl, &s.udid).await;
                let r = self.runner(ctx, &s.udid).await?;
                let v = r
                    .call("text", json!({ "text": p.text, "bundle_ids": ids }))
                    .await?;
                Ok(json!({ "typed": p.text.chars().count(), "bundle_id": v["bundle_id"] }))
            }
            "simulator.key" => {
                let p: KeyParams = parse_params(params)?;
                let action = crate::sim_runner::key_action(&p.key).ok_or_else(|| {
                    JidrError::usage(format!(
                        "unknown key {:?} for a simulator: home, volume_up, volume_down, enter, backspace, tab",
                        p.key
                    ))
                })?;
                let s = self.booted(&simctl, &p.device).await?;
                let r = self.runner(ctx, &s.udid).await?;
                match action {
                    KeyAction::Button(name) => {
                        r.call("key", json!({ "name": name })).await?;
                    }
                    KeyAction::Text(t) => {
                        let ids = foreground_candidates(&simctl, &s.udid).await;
                        r.call("text", json!({ "text": t, "bundle_ids": ids }))
                            .await?;
                    }
                }
                Ok(json!({ "key": p.key }))
            }
            "simulator.rotate" => {
                let p: RotateParams = parse_params(params)?;
                if !matches!(
                    p.orientation.as_str(),
                    "portrait" | "landscape_left" | "landscape_right" | "portrait_upside_down"
                ) {
                    return Err(JidrError::usage(
                        "orientation is portrait, landscape_left, landscape_right or portrait_upside_down",
                    ));
                }
                let s = self.booted(&simctl, &p.device).await?;
                let r = self.runner(ctx, &s.udid).await?;
                let v = r
                    .call("rotate", json!({ "orientation": p.orientation }))
                    .await?;
                Ok(v)
            }
            "simulator.ui_tree" => {
                let p: SimParams = parse_params(params)?;
                let s = self.booted(&simctl, &p.device).await?;
                let ids = foreground_candidates(&simctl, &s.udid).await;
                let r = self.runner(ctx, &s.udid).await?;
                let k = r.screen().await?.scale;
                let tree = r.call("tree", json!({ "bundle_ids": ids })).await?;
                Ok(crate::sim_runner::tree_in_pixels(tree, k))
            }
            _ => Err(JidrError::usage(format!("unknown method {method}"))),
        }
    }
}

impl SimulatorProvider {
    /// Every simulator in Xcode's set, with what Jidr knows about it.
    async fn list(&self, simctl: &Simctl) -> JidrResult<Vec<Simulator>> {
        let devices = simctl.devices().await?;
        self.hub().set_listing(&devices);
        let runtimes = simctl.runtimes().await.unwrap_or_default();
        let types = simctl.device_types().await.unwrap_or_default();
        Ok(devices
            .iter()
            .map(|d| describe(d, &runtimes, &types, self.hub()))
            .collect())
    }

    async fn pick(&self, simctl: &Simctl, selector: &str) -> JidrResult<Simulator> {
        let all = self.list(simctl).await?;
        pick(&all, selector).cloned()
    }

    /// A booted simulator, or `not_found` saying to boot it.
    async fn booted(&self, simctl: &Simctl, selector: &str) -> JidrResult<Simulator> {
        let s = self.pick(simctl, selector).await?;
        if !s.state.is_booted() {
            return Err(JidrError::not_found(format!(
                "{} isn't booted; boot it with `jidr sim boot {}`",
                s.display_name(),
                s.udid
            ))
            .with_data(json!({ "udid": s.udid, "state": s.state })));
        }
        Ok(s)
    }

    /// Boots `s` after the RAM budget admits it (D42).
    async fn boot(
        &self,
        ctx: &CallCtx,
        simctl: &Simctl,
        s: &Simulator,
        force: bool,
    ) -> JidrResult<()> {
        if s.state.is_booted() {
            return Ok(());
        }
        if s.state == SimState::Unavailable {
            return Err(JidrError::sdk(format!(
                "{} can't boot: {}",
                s.display_name(),
                s.hint.as_deref().unwrap_or("its runtime is missing")
            )));
        }
        let room = self
            .admit(simctl, &s.name, self.hub().expected_mb(&s.udid), force)
            .await?;
        room.set_udid(&s.udid);
        ctx.report(Some(0.2), &format!("Booting {}", s.name));
        simctl.boot(&s.udid).await?;
        // Listed as booted before `room` goes.
        self.relist(simctl).await;
        ctx.report(Some(1.0), "Booted");
        self.state.emit(
            "simulator.changed",
            json!({ "udid": s.udid, "state": SimState::Booted }),
        );
        Ok(())
    }

    async fn relist(&self, simctl: &Simctl) {
        if let Ok(devices) = simctl.devices().await {
            self.hub().set_listing(&devices);
        }
    }

    /// Refuses to boot past the host RAM budget (D42) unless `force`, and
    /// holds the simulator's share until the returned [`Room`] is dropped, so
    /// that requests made meanwhile see it. Lists the simulators first: the
    /// budget counts the booted ones from the last listing, and a daemon that
    /// just started hasn't listed any yet.
    async fn admit(
        &self,
        simctl: &Simctl,
        name: &str,
        need_mb: u64,
        force: bool,
    ) -> JidrResult<Room> {
        if !force {
            self.relist(simctl).await;
            self.state.read_memory_ahead().await;
        }
        // Checked and held under the gate Android starts use.
        let _gate = lock(&self.state.budget_gate);
        if !force
            && let Ok(b) = self.state.budget()
            && !b.fits(need_mb)
        {
            return Err(b.refusal(name, need_mb));
        }
        let key = Uuid::new_v4();
        lock(&self.hub().reserved).insert(
            key,
            Reservation {
                udid: String::new(),
                name: name.to_string(),
                mb: need_mb,
            },
        );
        Ok(Room {
            state: self.state.clone(),
            key,
        })
    }

    async fn create(&self, ctx: &CallCtx, simctl: &Simctl, p: CreateParams) -> JidrResult<Value> {
        ctx.report(Some(0.05), "Choosing a runtime");
        let (runtime, device_type) =
            choose(simctl, p.runtime.as_deref(), p.device_type.as_deref()).await?;
        if p.slim {
            slimmable(&p.name, &runtime.platform, &runtime.name)?;
        }
        let udid = simctl.create(&p.name, &device_type.id, &runtime.id).await?;
        self.hub().remember(&udid, p.agent_owned);
        self.state
            .emit("simulator.added", json!({ "udid": udid, "name": p.name }));
        let s = self.pick(simctl, &udid).await?;
        if p.slim {
            self.make_slim(ctx, simctl, &s, true, p.force, p.boot)
                .await?;
        } else if p.boot {
            self.boot(ctx, simctl, &s, p.force).await?;
        }
        to_value(self.pick(simctl, &udid).await?)
    }

    async fn lease(&self, ctx: &CallCtx, simctl: &Simctl, p: LeaseParams) -> JidrResult<Value> {
        ctx.report(Some(0.05), "Choosing a runtime");
        let (runtime, device_type) =
            choose(simctl, p.runtime.as_deref(), p.device_type.as_deref()).await?;
        if p.slim {
            slimmable("a leased simulator", &runtime.platform, &runtime.name)?;
        }
        let need = if p.slim {
            SIM_SLIM_EXPECTED_MB
        } else {
            SIM_EXPECTED_MB
        };
        let room = self.admit(simctl, "a simulator", need, p.force).await?;
        let id = Uuid::new_v4();
        let name = p
            .name
            .unwrap_or_else(|| format!("Jidr agent {}", &id.simple().to_string()[..6]));
        ctx.report(Some(0.1), &format!("Creating {name} ({})", runtime.name));
        let udid = simctl.create(&name, &device_type.id, &runtime.id).await?;
        room.set_udid(&udid);
        let now = Utc::now();
        let (holder, expires_at) = match (p.ttl_s, ctx.connection) {
            (None, Some(conn)) => (SimHolder::Connection { id: conn }, None),
            (ttl, _) => (
                SimHolder::Ttl,
                Some(
                    now + chrono::Duration::from_std(
                        ttl.map(Duration::from_secs).unwrap_or(DEFAULT_TTL),
                    )
                    .unwrap_or_default(),
                ),
            ),
        };
        let lease = SimLease {
            id,
            udid: udid.clone(),
            holder,
            expires_at,
            created_at: now,
        };
        // Recorded before the boot, so a client that disconnects mid-boot
        // still gets its simulator cleaned up.
        self.hub().remember(&udid, true);
        self.hub().add_lease(lease.clone());
        self.state.emit(
            "simulator.leased",
            json!({ "lease": id, "udid": udid, "name": name }),
        );
        let s = self.pick(simctl, &udid).await?;
        if let Err(e) = self.boot(ctx, simctl, &s, true).await {
            let _ = self.state.release_simulator(id).await;
            return Err(e);
        }
        if p.slim {
            let booted = self.pick(simctl, &udid).await?;
            if let Err(e) = self.make_slim(ctx, simctl, &booted, true, true, true).await {
                let _ = self.state.release_simulator(id).await;
                return Err(e);
            }
        }
        // Ready for input before the agent's first tap; a failure here
        // doesn't fail the lease (screenshots and simctl commands still work).
        let input = match self.runner(ctx, &udid).await {
            Ok(_) => json!({ "ready": true }),
            Err(e) => json!({ "ready": false, "error": e.message }),
        };
        let s = self.pick(simctl, &udid).await?;
        Ok(json!({ "lease": lease, "udid": udid, "simulator": s, "input": input }))
    }

    /// Slims `s`, or puts it back to stock (D51): one `launchctl` change
    /// per service, a reboot, then a read-back of what's off. A shut-down
    /// simulator is booted for it (within the RAM budget unless `force`)
    /// and shut down again unless `keep_booted`.
    async fn make_slim(
        &self,
        ctx: &CallCtx,
        simctl: &Simctl,
        s: &Simulator,
        to_slim: bool,
        force: bool,
        keep_booted: bool,
    ) -> JidrResult<Value> {
        if to_slim {
            slimmable(&s.display_name(), &s.platform, &s.runtime)?;
        }
        let hub = self.hub();
        let was_booted = s.state.is_booted();
        let need = if to_slim {
            SIM_SLIM_EXPECTED_MB
        } else {
            SIM_EXPECTED_MB
        };
        // Held for a booted one too: the reboot below lists it as shut down.
        let room = self
            .admit(simctl, &s.name, need, force || was_booted)
            .await?;
        room.set_udid(&s.udid);
        if !was_booted {
            ctx.report(Some(0.05), &format!("Booting {}", s.name));
            simctl.boot(&s.udid).await?;
        }
        ctx.report(Some(0.2), "Reading its services");
        let off = simctl.disabled_services(&s.udid).await?;
        let (disable, enable) = slim::changes(&off, to_slim);
        let changes = disable.len() + enable.len();
        if changes > 0 {
            let verb = if to_slim { "Turning off" } else { "Turning on" };
            ctx.report(Some(0.25), &format!("{verb} {changes} services"));
            simctl
                .set_services(&s.udid, &disable, &enable, &|done, total| {
                    let f = done as f32 / total.max(1) as f32;
                    ctx.report(
                        Some(0.25 + 0.5 * f),
                        &format!("{verb} services: {done} of {total}"),
                    );
                })
                .await?;
            ctx.report(Some(0.8), &format!("Rebooting {}", s.name));
            hub.runners.stop(&s.udid).await;
            simctl
                .clone()
                .with_timeout(Duration::from_secs(120))
                .shutdown(&s.udid)
                .await?;
            hub.forget_footprint(&s.udid);
            simctl.boot(&s.udid).await?;
            let after = simctl.disabled_services(&s.udid).await?;
            let (lost_off, lost_on) = slim::changes(&after, to_slim);
            let lost = lost_off.len() + lost_on.len();
            if lost > 0 {
                return Err(JidrError::sdk(format!(
                    "{} of {changes} service changes didn't survive the reboot of {}",
                    lost,
                    s.display_name()
                ))
                .with_data(json!({ "udid": s.udid, "lost": lost })));
            }
        }
        hub.set_slim(&s.udid, to_slim);
        let booted = was_booted || keep_booted;
        if !booted {
            ctx.report(Some(0.95), &format!("Shutting {} down", s.name));
            simctl
                .clone()
                .with_timeout(Duration::from_secs(120))
                .shutdown(&s.udid)
                .await?;
        }
        self.state.emit(
            "simulator.changed",
            json!({ "udid": s.udid, "state": if booted { SimState::Booted } else { SimState::Shutdown }, "slim": to_slim }),
        );
        ctx.report(Some(1.0), if to_slim { "Slim" } else { "Stock" });
        Ok(json!({
            "udid": s.udid,
            "slim": to_slim,
            "changed": changes > 0,
            "services": changes,
            "simulator": self.pick(simctl, &s.udid).await?,
        }))
    }

    /// `simulator.record`: `simctl io recordVideo` until stopped, then SIGINT
    /// so it finishes the file.
    async fn record(&self, ctx: &CallCtx, simctl: &Simctl, p: RecordParams) -> JidrResult<Value> {
        let s = self.booted(simctl, &p.device).await?;
        let secs = p.max_seconds.unwrap_or(600).clamp(1, 3600);
        let path = p.path.unwrap_or_else(|| {
            jidr_core::paths::capture_path(&ctx.capture_dir("Movies"), &s.name, "mov")
        });
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| JidrError::unexpected(format!("{}: {e}", dir.display())))?;
        }
        let hub = self.hub();
        let stop = Arc::new(Notify::new());
        {
            let mut recs = lock(&hub.recordings);
            if recs.contains_key(&s.udid) {
                return Err(JidrError::busy(format!("{} is already recording", s.name)));
            }
            recs.insert(s.udid.clone(), stop.clone());
        }
        let result = async {
            let mut child = simctl.record(&s.udid, &path).await?;
            ctx.report(None, "Recording");
            let started = tokio::time::Instant::now();
            let cancelled = tokio::select! {
                _ = child.wait() => false,
                _ = stop.notified() => false,
                _ = tokio::time::sleep(Duration::from_secs(u64::from(secs))) => false,
                _ = wait_cancel(&ctx.cancel) => true,
            };
            jidr_simctl::interrupt(&child).await.ok();
            ctx.report(None, "Saving the recording");
            let _ = tokio::time::timeout(Duration::from_secs(30), child.wait()).await;
            let seconds = started.elapsed().as_secs_f64();
            if cancelled {
                let _ = std::fs::remove_file(&path);
                return Err(jidr_core::cancel::cancelled());
            }
            if !path.is_file() {
                return Err(JidrError::sdk("simctl didn't write the recording"));
            }
            Ok(json!({ "path": path, "seconds": (seconds * 10.0).round() / 10.0 }))
        }
        .await;
        lock(&hub.recordings).remove(&s.udid);
        result
    }

    /// Starts the poller once, on the first call.
    fn watch(&self, simctl: &Simctl) {
        {
            let mut w = lock(&self.hub().watching);
            if *w {
                return;
            }
            *w = true;
        }
        let state = self.state.clone();
        let simctl = simctl.clone().with_timeout(Duration::from_secs(30));
        tokio::spawn(async move {
            let mut known: BTreeMap<String, SimState> = BTreeMap::new();
            let mut first = true;
            let mut tick: u64 = 0;
            loop {
                if let Ok(devices) = simctl.devices().await {
                    state.sims.set_listing(&devices);
                    state.sims.polled.store(true, Ordering::Release);
                    let now: BTreeMap<String, SimState> = devices
                        .iter()
                        .map(|d| (d.udid.clone(), SimState::from_simctl(&d.state, d.available)))
                        .collect();
                    if !first {
                        for (udid, change) in diff(&known, &now) {
                            match change {
                                Change::Added(st) => state
                                    .emit("simulator.added", json!({ "udid": udid, "state": st })),
                                Change::Changed(st) => state.emit(
                                    "simulator.changed",
                                    json!({ "udid": udid, "state": st }),
                                ),
                                Change::Removed => {
                                    // Deleted outside Jidr: forget it and its lease.
                                    state.sims.forget(&udid);
                                    state.emit("simulator.removed", json!({ "udid": udid }));
                                }
                            }
                        }
                    }
                    first = false;
                    known = now;
                }
                tick += 1;
                if tick.is_multiple_of(20) {
                    state.sims.runners.sweep(&state.sims.booted_udids()).await;
                }
                tokio::time::sleep(POLL_EVERY).await;
            }
        });
    }

    /// The simulator's input runner, started (and built) on first use.
    async fn runner(
        &self,
        ctx: &CallCtx,
        udid: &str,
    ) -> JidrResult<Arc<crate::sim_runner::Runner>> {
        supported()?;
        let hub = self.hub();
        let report = |m: &str| ctx.report(None, m);
        hub.runners.get(udid, &hub.cache, &hub.logs, &report).await
    }
}

/// `sdk` off macOS: the XCTest runner and Xcode's downloads need a Mac. A
/// runtime check, so the code around it is built (and linted) everywhere.
pub(crate) fn supported() -> JidrResult<()> {
    if cfg!(target_os = "macos") {
        Ok(())
    } else {
        Err(JidrError::sdk(
            "iOS simulators are not supported on this platform",
        ))
    }
}

/// `simctl` and the UDID of the booted simulator `selector` names, looked up
/// as every `simulator.*` command looks it up (`not_found` when there is no
/// such simulator or it isn't booted): a screen stream's target (#140).
pub(crate) async fn booted_udid(state: Arc<State>, selector: &str) -> JidrResult<(Simctl, String)> {
    let provider = SimulatorProvider::new(state);
    let simctl = provider.hub().simctl().await?;
    let s = provider.booted(&simctl, selector).await?;
    Ok((simctl, s.udid))
}

impl State {
    /// Refreshes what the RAM budget knows about simulators (D42), for at most
    /// [`BUDGET_LIST_WAIT`]. A listing that takes longer goes on by itself.
    pub(crate) async fn list_simulators_for_budget(self: &Arc<Self>) {
        if self.sims.polled.load(Ordering::Acquire) {
            return;
        }
        let state = self.clone();
        let listing = tokio::spawn(async move {
            match state.sims.budget_listing.try_lock() {
                Ok(_one) => {
                    // Finding Xcode's tools counts too: a hang there would
                    // keep every later request from listing.
                    let refresh = state.sims.refresh_for_budget();
                    let _ = tokio::time::timeout(BUDGET_LIST_TIMEOUT, refresh).await;
                }
                // Another request lists them already: its answer will do.
                Err(_) => drop(state.sims.budget_listing.lock().await),
            }
        });
        let _ = tokio::time::timeout(BUDGET_LIST_WAIT, listing).await;
    }

    /// Ends a simulator lease: the simulator is shut down and deleted.
    pub async fn release_simulator(&self, lease: Uuid) -> JidrResult<Value> {
        let l = self
            .sims
            .leases()
            .into_iter()
            .find(|l| l.id == lease)
            .ok_or_else(|| JidrError::not_found(format!("no simulator lease {lease}")))?;
        let simctl = self.sims.simctl().await?;
        remove(&simctl, &self.sims, &l.udid).await?;
        self.emit(
            "simulator.released",
            json!({ "lease": lease, "udid": l.udid }),
        );
        self.emit("simulator.removed", json!({ "udid": l.udid }));
        Ok(json!({ "released": lease, "udid": l.udid }))
    }

    /// One reaper pass over simulator leases as of `now`.
    pub async fn reap_simulators(&self, now: DateTime<Utc>) -> Vec<Uuid> {
        let mut done = Vec::new();
        for l in self.sims.expired(now) {
            match self.release_simulator(l.id).await {
                Ok(_) => done.push(l.id),
                Err(e) => tracing::warn!(lease = %l.id, "releasing a simulator failed: {e}"),
            }
        }
        done
    }
}

/// Shuts down and deletes a simulator Jidr is done with; one that's already
/// gone is fine.
async fn remove(simctl: &Simctl, hub: &SimHub, udid: &str) -> JidrResult<()> {
    hub.runners.stop(udid).await;
    let slow = simctl.clone().with_timeout(Duration::from_secs(120));
    if let Err(e) = slow.shutdown(udid).await
        && e.code != jidr_core::ErrorCode::NotFound
    {
        return Err(e);
    }
    match slow.delete(udid).await {
        Ok(()) => {}
        Err(e) if e.code == jidr_core::ErrorCode::NotFound => {}
        Err(e) => return Err(e),
    }
    hub.forget(udid);
    Ok(())
}

/// Apps that may be in front: the user's apps and the system apps people
/// test against. The runner falls back to SpringBoard (home screen, alerts).
async fn foreground_candidates(simctl: &Simctl, udid: &str) -> Vec<String> {
    let mut ids: Vec<String> = simctl
        .apps(udid)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.kind == "User")
        .map(|a| a.bundle_id)
        .collect();
    ids.extend(
        [
            "com.apple.Preferences",
            "com.apple.mobilesafari",
            "com.apple.MobileSMS",
            "com.apple.mobileslideshow",
            "com.apple.DocumentsApp",
            "com.apple.Maps",
            "com.apple.mobilecal",
            "com.apple.MobileAddressBook",
        ]
        .map(String::from),
    );
    ids
}

fn guard_foreign(s: &Simulator, force: bool, what: &str) -> JidrResult<()> {
    if s.jidr_owned || force {
        return Ok(());
    }
    Err(JidrError::usage(format!(
        "Jidr didn't create {}; pass force to {what} it anyway",
        s.display_name()
    ))
    .with_data(json!({ "udid": s.udid, "jidr_owned": false })))
}

/// The runtime and device type to create with: the newest available iOS
/// runtime that has a regular numbered iPhone, and its newest iPhone Pro,
/// unless named (see [`choose_pair`]).
async fn choose(
    simctl: &Simctl,
    runtime: Option<&str>,
    device_type: Option<&str>,
) -> JidrResult<(SimRuntimeInfo, SimDeviceTypeInfo)> {
    let runtimes = simctl.runtimes().await?;
    let all_types = if runtimes.iter().any(|r| r.device_types.is_empty()) {
        simctl.device_types().await?
    } else {
        Vec::new()
    };
    choose_pair(&runtimes, &all_types, runtime, device_type)
}

/// [`choose`] without `simctl`. A named runtime is used as is. Otherwise the
/// newest available iOS runtime that has the named device type, or, with
/// none named, a regular numbered iPhone: Xcode 27.1's iOS 27.1 runtime only
/// supports "iPhone Duo", whose screenshots are black, and the default must
/// not land on a runtime like that when an older one has an iPhone 17 Pro.
pub(crate) fn choose_pair(
    runtimes: &[jidr_simctl::Runtime],
    all_types: &[SimDeviceTypeInfo],
    runtime: Option<&str>,
    device_type: Option<&str>,
) -> JidrResult<(SimRuntimeInfo, SimDeviceTypeInfo)> {
    let types_of = |rt: &jidr_simctl::Runtime| {
        if rt.device_types.is_empty() {
            all_types.to_vec()
        } else {
            rt.device_types.clone()
        }
    };
    if runtime.is_some() {
        let rt = pick_runtime(runtimes, runtime)?;
        let dt = pick_device_type(&types_of(rt), device_type, &rt.info)?;
        return Ok((rt.info.clone(), dt));
    }
    let mut ios: Vec<&jidr_simctl::Runtime> = runtimes
        .iter()
        .filter(|r| r.info.available && r.info.platform == "iOS")
        .collect();
    ios.sort_by_key(|r| std::cmp::Reverse(jidr_simctl::parse::version_key(&r.info.version)));
    for rt in &ios {
        let types = types_of(rt);
        let fits = match device_type {
            Some(_) => pick_device_type(&types, device_type, &rt.info).is_ok(),
            None => types
                .iter()
                .any(|t| t.family == "iPhone" && model_number(&t.name) > 0),
        };
        if fits {
            let dt = pick_device_type(&types, device_type, &rt.info)?;
            return Ok((rt.info.clone(), dt));
        }
    }
    // Nothing better: the newest iOS runtime as it is, or its error.
    let rt = pick_runtime(runtimes, None)?;
    let dt = pick_device_type(&types_of(rt), device_type, &rt.info)?;
    Ok((rt.info.clone(), dt))
}

pub(crate) fn pick_runtime<'a>(
    runtimes: &'a [jidr_simctl::Runtime],
    want: Option<&str>,
) -> JidrResult<&'a jidr_simctl::Runtime> {
    let available = runtimes.iter().filter(|r| r.info.available);
    let found = match want {
        Some(w) => {
            let w = w.trim();
            let norm = |s: &str| s.to_lowercase().replace(' ', "");
            available.into_iter().find(|r| {
                r.info.id == w
                    || norm(&r.info.name) == norm(w)
                    || r.info.version == w && r.info.platform == "iOS"
            })
        }
        None => available
            .filter(|r| r.info.platform == "iOS")
            .max_by_key(|r| jidr_simctl::parse::version_key(&r.info.version)),
    };
    found.ok_or_else(|| {
        JidrError::not_found(match want {
            Some(w) => format!(
                "no installed simulator runtime {w:?}; `jidr sim runtimes` lists them"
            ),
            None => "no iOS simulator runtime is installed; download one with `jidr sim runtime-download` (about 8 GB) or in Xcode › Settings › Components".into(),
        })
    })
}

/// The first number in a device type name (`iPhone 17 Pro` → 17).
fn model_number(name: &str) -> u32 {
    name.split(|c: char| !c.is_ascii_digit())
        .find(|s| !s.is_empty())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

pub(crate) fn pick_device_type(
    types: &[SimDeviceTypeInfo],
    want: Option<&str>,
    runtime: &SimRuntimeInfo,
) -> JidrResult<SimDeviceTypeInfo> {
    if let Some(w) = want {
        let lw = w.trim().to_lowercase();
        return types
            .iter()
            .find(|t| t.id == w || t.name.to_lowercase() == lw)
            .cloned()
            .ok_or_else(|| {
                JidrError::not_found(format!(
                    "{} doesn't support a device type {w:?}; `jidr sim device-types` lists them",
                    runtime.name
                ))
            });
    }
    let family = match runtime.platform.as_str() {
        "tvOS" => "Apple TV",
        "watchOS" => "Apple Watch",
        "visionOS" => "Apple Vision",
        _ => "iPhone",
    };
    let of_family: Vec<&SimDeviceTypeInfo> = types.iter().filter(|t| t.family == family).collect();
    let newest = of_family.iter().map(|t| model_number(&t.name)).max();
    let pick = newest.and_then(|n| {
        let same: Vec<&&SimDeviceTypeInfo> = of_family
            .iter()
            .filter(|t| model_number(&t.name) == n)
            .collect();
        same.iter()
            .find(|t| t.name.ends_with(" Pro"))
            .or_else(|| same.iter().min_by_key(|t| t.name.len()))
            .map(|t| (**t).clone())
    });
    pick.or_else(|| types.last().cloned())
        .ok_or_else(|| JidrError::not_found(format!("{} lists no device types", runtime.name)))
}

/// Refuses to slim what wouldn't stay slim (D51): only iOS 18.5 or later
/// keeps launchd's overrides across a reboot. `runtime` is a runtime name,
/// `iOS 26.1`.
fn slimmable(what: &str, platform: &str, runtime: &str) -> JidrResult<()> {
    let version = runtime.rsplit(' ').next().unwrap_or_default();
    if slim::supported(platform, version) {
        return Ok(());
    }
    Err(JidrError::usage(format!(
        "{what} can't be slimmed: only iOS {} or later keeps its services off after a reboot, and it runs {runtime}; use a newer iOS runtime, or leave out slim",
        slim::MIN_IOS
    ))
    .with_data(json!({
        "reason": "slim_unsupported",
        "platform": platform,
        "runtime": runtime,
        "minimum": format!("iOS {}", slim::MIN_IOS),
    })))
}

/// What `simulator.list` returns for one device.
fn describe(
    d: &SimDevice,
    runtimes: &[jidr_simctl::Runtime],
    types: &[SimDeviceTypeInfo],
    hub: &SimHub,
) -> Simulator {
    let rt = runtimes.iter().find(|r| r.info.id == d.runtime_id);
    let owned = hub.owned(&d.udid);
    Simulator {
        udid: d.udid.clone(),
        name: d.name.clone(),
        state: SimState::from_simctl(&d.state, d.available),
        platform: rt.map_or_else(
            || jidr_simctl::parse::platform_of_runtime(&d.runtime_id),
            |r| r.info.platform.clone(),
        ),
        runtime: rt.map_or_else(
            || jidr_simctl::parse::runtime_name_from_id(&d.runtime_id),
            |r| r.info.name.clone(),
        ),
        runtime_id: d.runtime_id.clone(),
        device_type: types
            .iter()
            .chain(runtimes.iter().flat_map(|r| r.device_types.iter()))
            .find(|t| t.id == d.device_type_id)
            .map_or_else(
                || {
                    d.device_type_id
                        .rsplit('.')
                        .next()
                        .unwrap_or_default()
                        .replace('-', " ")
                },
                |t| t.name.clone(),
            ),
        device_type_id: d.device_type_id.clone(),
        jidr_owned: owned.is_some(),
        agent_owned: owned.is_some_and(|o| o.agent),
        lease: hub.lease_of(&d.udid),
        slim: hub.is_slim(&d.udid),
        data_path: d.data_path.clone(),
        hint: if d.available {
            None
        } else {
            Some(
                d.availability_error
                    .clone()
                    .unwrap_or_else(|| "its runtime isn't installed".into()),
            )
        },
    }
}

/// A simulator by UDID, or by name when exactly one has it.
pub(crate) fn pick<'a>(all: &'a [Simulator], selector: &str) -> JidrResult<&'a Simulator> {
    let sel = selector.trim();
    if let Some(s) = all.iter().find(|s| s.udid.eq_ignore_ascii_case(sel)) {
        return Ok(s);
    }
    let by_name: Vec<_> = all
        .iter()
        .filter(|s| s.name.eq_ignore_ascii_case(sel))
        .collect();
    match by_name.as_slice() {
        [one] => Ok(one),
        [] => Err(JidrError::not_found(format!(
            "no simulator {sel:?}; `jidr sim list` shows them"
        ))),
        many => Err(JidrError::usage(format!(
            "{} simulators are named {sel:?}; name one by UDID: {}",
            many.len(),
            many.iter()
                .map(|s| format!("{} ({})", s.udid, s.runtime))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Added(SimState),
    Changed(SimState),
    Removed,
}

pub(crate) fn diff(
    before: &BTreeMap<String, SimState>,
    after: &BTreeMap<String, SimState>,
) -> Vec<(String, Change)> {
    let mut out = Vec::new();
    for (udid, state) in after {
        match before.get(udid) {
            None => out.push((udid.clone(), Change::Added(*state))),
            Some(old) if old != state => out.push((udid.clone(), Change::Changed(*state))),
            Some(_) => {}
        }
    }
    for udid in before.keys() {
        if !after.contains_key(udid) {
            out.push((udid.clone(), Change::Removed));
        }
    }
    out
}

fn route_points(p: &RouteParams) -> JidrResult<Vec<(f64, f64)>> {
    let points: Vec<(f64, f64)> = match &p.file {
        Some(f) => {
            let text = std::fs::read_to_string(f)
                .map_err(|e| JidrError::usage(format!("{}: {e}", f.display())))?;
            jidr_core::track::parse(&text)?
                .into_iter()
                .map(|pt| (pt.lat, pt.lon))
                .collect()
        }
        None => p.points.iter().map(|[lat, lon]| (*lat, *lon)).collect(),
    };
    for (lat, lon) in &points {
        check_coords(*lat, *lon)?;
    }
    if points.len() < 2 {
        return Err(JidrError::usage(
            "a route needs a GPX/KML file or at least two points",
        ));
    }
    Ok(points)
}

fn check_coords(lat: f64, lon: f64) -> JidrResult<()> {
    if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) {
        Ok(())
    } else {
        Err(JidrError::usage(format!(
            "({lat}, {lon}) isn't a valid position"
        )))
    }
}

/// `remote` inside `root`; `..` and absolute paths are refused.
fn inside(root: &Path, remote: &str) -> JidrResult<PathBuf> {
    let rel = Path::new(remote.trim_start_matches('/'));
    if rel
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(JidrError::usage("remote paths can't contain `..`"));
    }
    Ok(root.join(rel))
}

/// The end of a copy that is an app's container, for a confined connection:
/// everything on that end must really (symlinks followed) be inside `root`.
#[derive(Clone, Copy)]
struct Jail<'a> {
    root: &'a Path,
    /// The container is the source (`pull_file`), else the destination.
    src: bool,
}

impl Jail<'_> {
    fn check(&self, src: &Path, dest: &Path) -> JidrResult<()> {
        let path = if self.src { src } else { dest };
        let outside = || JidrError::usage(format!("{} leaves the app's container", path.display()));
        let root = std::fs::canonicalize(self.root).map_err(|_| outside())?;
        // The nearest part that exists, resolved; a dangling link is outside.
        let mut at = path;
        let real = loop {
            if at.symlink_metadata().is_ok() {
                break std::fs::canonicalize(at).map_err(|_| outside())?;
            }
            at = at.parent().ok_or_else(outside)?;
        };
        if real.starts_with(&root) {
            Ok(())
        } else {
            Err(outside())
        }
    }
}

/// Copies a file or a folder (recursively), creating parent folders. With a
/// `jail` every file and folder on the container's end is checked first, so
/// a symlink that leaves the container is `usage`, not followed.
fn copy_path(src: &Path, dest: &Path, jail: Option<Jail<'_>>) -> JidrResult<()> {
    let err = |p: &Path, e: std::io::Error| JidrError::unexpected(format!("{}: {e}", p.display()));
    if let Some(j) = jail {
        j.check(src, dest)?;
    }
    if src.is_dir() {
        std::fs::create_dir_all(dest).map_err(|e| err(dest, e))?;
        for entry in std::fs::read_dir(src).map_err(|e| err(src, e))? {
            let entry = entry.map_err(|e| err(src, e))?;
            copy_path(&entry.path(), &dest.join(entry.file_name()), jail)?;
        }
        return Ok(());
    }
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| err(dir, e))?;
    }
    std::fs::copy(src, dest).map_err(|e| err(src, e)).map(drop)
}

/// The `.app` to install: the path itself, or the one inside a `.zip`
/// (unpacked with `ditto` into a temp folder kept alive by the guard).
async fn app_bundle(path: &Path) -> JidrResult<(PathBuf, Option<tempfile::TempDir>)> {
    if path.is_dir() && path.extension().is_some_and(|e| e == "app") {
        return Ok((path.to_path_buf(), None));
    }
    let is_zip = path.is_file()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    if !is_zip {
        return Err(JidrError::usage(format!(
            "{} isn't a simulator build: give an .app folder or a .zip holding one (App Store .ipa files run on devices only)",
            path.display()
        )));
    }
    let tmp = tempfile::Builder::new()
        .prefix("jidr-app")
        .tempdir()
        .map_err(|e| JidrError::unexpected(format!("temp dir: {e}")))?;
    let status = tokio::process::Command::new("/usr/bin/ditto")
        .no_console()
        .arg("-x")
        .arg("-k")
        .arg(path)
        .arg(tmp.path())
        .status()
        .await
        .map_err(|e| JidrError::unexpected(format!("ditto: {e}")))?;
    if !status.success() {
        return Err(JidrError::usage(format!("can't unzip {}", path.display())));
    }
    let app = find_app(tmp.path(), 3)
        .ok_or_else(|| JidrError::usage(format!("{} holds no .app", path.display())))?;
    Ok((app, Some(tmp)))
}

fn find_app(dir: &Path, depth: u32) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.extension().is_some_and(|x| x == "app") {
                return Some(p);
            }
            if !p.file_name().is_some_and(|n| n == "__MACOSX") {
                subdirs.push(p);
            }
        }
    }
    if depth == 0 {
        return None;
    }
    subdirs.into_iter().find_map(|d| find_app(&d, depth - 1))
}

/// `simulator.runtime_download`: `xcodebuild -downloadPlatform`, with its
/// progress lines as job progress.
async fn runtime_download(ctx: &CallCtx, p: DownloadParams) -> JidrResult<Value> {
    use tokio::io::AsyncBufReadExt;
    let platform = match p.platform.as_deref().map(str::to_lowercase).as_deref() {
        None | Some("ios") => "iOS",
        Some("tvos") => "tvOS",
        Some("watchos") => "watchOS",
        Some("visionos") | Some("xros") => "visionOS",
        Some(other) => {
            return Err(JidrError::usage(format!(
                "unknown platform {other:?}: iOS, tvOS, watchOS or visionOS"
            )));
        }
    };
    supported()?;
    let mut cmd = tokio::process::Command::new("/usr/bin/xcrun");
    cmd.no_console();
    cmd.args(["xcodebuild", "-downloadPlatform", platform]);
    if let Some(v) = &p.version {
        cmd.args(["-buildVersion", v]);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| JidrError::sdk(format!("cannot run xcodebuild: {e}")))?;
    ctx.report(
        None,
        &format!("Downloading the {platform} simulator runtime"),
    );
    let mut tail = Vec::new();
    if let Some(out) = child.stdout.take() {
        let mut lines = tokio::io::BufReader::new(out).lines();
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(l)) => {
                        let l = l.trim().to_string();
                        if !l.is_empty() {
                            ctx.report(percent(&l), &l);
                            tail.push(l);
                            if tail.len() > 20 {
                                tail.remove(0);
                            }
                        }
                    }
                    _ => break,
                },
                _ = wait_cancel(&ctx.cancel) => {
                    let _ = child.kill().await;
                    return Err(jidr_core::cancel::cancelled());
                }
            }
        }
    }
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| JidrError::unexpected(format!("xcodebuild: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let msg = if err.is_empty() { tail.join("\n") } else { err };
        let hint = if msg.contains("license") {
            "; accept Xcode's licence yourself first (`sudo xcodebuild -license`)"
        } else {
            ""
        };
        return Err(JidrError::sdk(format!(
            "xcodebuild -downloadPlatform {platform} failed: {msg}{hint}"
        )));
    }
    Ok(json!({ "platform": platform, "version": p.version }))
}

/// `12.3%` in an xcodebuild progress line.
fn percent(line: &str) -> Option<f32> {
    let i = line.find('%')?;
    let num: String = line[..i]
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    num.parse::<f32>().ok().map(|p| (p / 100.0).clamp(0.0, 1.0))
}

async fn wait_cancel(c: &jidr_core::Cancel) {
    while !c.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn to_value<T: Serialize>(v: T) -> JidrResult<Value> {
    serde_json::to_value(v).map_err(|e| JidrError::unexpected(format!("encoding result: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jidr_testkit::{install_fake, install_fake_fn};

    fn sim(udid: &str, name: &str) -> Simulator {
        Simulator {
            udid: udid.into(),
            name: name.into(),
            state: SimState::Shutdown,
            platform: "iOS".into(),
            runtime: "iOS 26.1".into(),
            runtime_id: "r".into(),
            device_type: name.into(),
            device_type_id: "t".into(),
            jidr_owned: false,
            agent_owned: false,
            lease: None,
            slim: false,
            data_path: None,
            hint: None,
        }
    }

    #[test]
    fn simulators_are_picked_by_udid_or_a_unique_name() {
        let all = vec![
            sim("AAAA", "iPhone 17 Pro"),
            sim("BBBB", "iPad Air"),
            sim("CCCC", "iPad Air"),
        ];
        assert_eq!(pick(&all, "aaaa").unwrap().udid, "AAAA");
        assert_eq!(pick(&all, "iphone 17 pro").unwrap().udid, "AAAA");
        assert_eq!(
            pick(&all, "iPad Air").unwrap_err().code,
            jidr_core::ErrorCode::Usage
        );
        assert_eq!(
            pick(&all, "nope").unwrap_err().code,
            jidr_core::ErrorCode::NotFound
        );
    }

    #[test]
    fn foreign_simulators_need_force() {
        let mut s = sim("AAAA", "x");
        assert!(guard_foreign(&s, false, "delete").is_err());
        assert!(guard_foreign(&s, true, "delete").is_ok());
        s.jidr_owned = true;
        assert!(guard_foreign(&s, false, "delete").is_ok());
    }

    fn dt(name: &str) -> SimDeviceTypeInfo {
        SimDeviceTypeInfo {
            id: format!("id.{name}"),
            name: name.into(),
            family: if name.starts_with("iPad") {
                "iPad"
            } else {
                "iPhone"
            }
            .into(),
        }
    }

    fn rt(platform: &str, version: &str) -> jidr_simctl::Runtime {
        jidr_simctl::Runtime {
            info: SimRuntimeInfo {
                id: format!(
                    "com.apple.CoreSimulator.SimRuntime.{platform}-{}",
                    version.replace('.', "-")
                ),
                name: format!("{platform} {version}"),
                platform: platform.into(),
                version: version.into(),
                build: "x".into(),
                available: true,
            },
            device_types: Vec::new(),
        }
    }

    #[test]
    fn the_newest_ios_runtime_and_iphone_pro_are_the_default() {
        let rts = vec![rt("iOS", "18.5"), rt("iOS", "26.1"), rt("tvOS", "27.0")];
        assert_eq!(pick_runtime(&rts, None).unwrap().info.version, "26.1");
        assert_eq!(
            pick_runtime(&rts, Some("18.5")).unwrap().info.version,
            "18.5"
        );
        assert_eq!(
            pick_runtime(&rts, Some("ios 18.5")).unwrap().info.version,
            "18.5"
        );
        assert!(pick_runtime(&rts, Some("iOS 9")).is_err());
        assert!(pick_runtime(&[], None).is_err());

        let types = vec![
            dt("iPhone 16 Pro"),
            dt("iPhone 17"),
            dt("iPhone 17 Pro Max"),
            dt("iPhone 17 Pro"),
            dt("iPad Pro 13-inch (M5)"),
        ];
        let info = &rts[1].info;
        assert_eq!(
            pick_device_type(&types, None, info).unwrap().name,
            "iPhone 17 Pro"
        );
        assert_eq!(
            pick_device_type(&types, Some("iphone 16 pro"), info)
                .unwrap()
                .name,
            "iPhone 16 Pro"
        );
        assert!(pick_device_type(&types, Some("Pixel"), info).is_err());
    }

    fn rt_with(platform: &str, version: &str, types: &[&str]) -> jidr_simctl::Runtime {
        let mut r = rt(platform, version);
        r.device_types = types.iter().map(|t| dt(t)).collect();
        r
    }

    // Regression: Xcode 27.1's iOS 27.1 runtime supports only "iPhone Duo"
    // (black screenshots), and the default lease landed on it.
    #[test]
    fn the_default_skips_a_runtime_without_a_numbered_iphone() {
        let rts = vec![
            rt_with("iOS", "27.1", &["iPhone Duo"]),
            rt_with(
                "iOS",
                "26.1",
                &["iPhone 17", "iPhone 17 Pro", "iPad Air 11-inch (M3)"],
            ),
            rt_with("iOS", "18.5", &["iPhone 16 Pro"]),
        ];
        let (r, d) = choose_pair(&rts, &[], None, None).unwrap();
        assert_eq!(
            (r.version.as_str(), d.name.as_str()),
            ("26.1", "iPhone 17 Pro")
        );
        // Asking for it, or for its runtime, still gets it.
        let (r, d) = choose_pair(&rts, &[], None, Some("iPhone Duo")).unwrap();
        assert_eq!(
            (r.version.as_str(), d.name.as_str()),
            ("27.1", "iPhone Duo")
        );
        let (r, d) = choose_pair(&rts, &[], Some("27.1"), None).unwrap();
        assert_eq!(
            (r.version.as_str(), d.name.as_str()),
            ("27.1", "iPhone Duo")
        );
        // A named type picks the newest runtime that has it.
        let (r, _) = choose_pair(&rts, &[], None, Some("iPhone 16 Pro")).unwrap();
        assert_eq!(r.version, "18.5");
        // Only the odd runtime: it's used rather than failing.
        let (r, d) = choose_pair(&rts[..1], &[], None, None).unwrap();
        assert_eq!(
            (r.version.as_str(), d.name.as_str()),
            ("27.1", "iPhone Duo")
        );
    }

    // Regression: the first lease after the daemon started skipped the RAM
    // budget, because no simulator listing had happened yet.
    #[tokio::test]
    async fn admission_counts_simulators_booted_before_the_first_listing() {
        let dir = tempfile::tempdir().unwrap();
        let td = daemon(dir.path(), 8192).await;
        // A simctl that reports one booted simulator, someone else's.
        let fake = install_fake(
            dir.path(),
            "simctl",
            &json!([{ "stdout": r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-1":[{"udid":"7883BE7C-9443-46AF-A2AB-40AB0A0D6FE4","name":"Busy","state":"Booted","isAvailable":true,"deviceTypeIdentifier":"x"}]}}"# }]),
        )
        .unwrap();
        let simctl = Simctl::new(&fake);
        let provider = SimulatorProvider::new(td.daemon.state().clone());
        assert!(provider.hub().booted().is_empty(), "nothing listed yet");
        // 75% of 8 GB is 6 GB: the booted one (4 GB) leaves no room for another.
        let e = provider
            .admit(&simctl, "a simulator", SIM_EXPECTED_MB, false)
            .await
            .unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::ResourceExhausted, "{e}");
        assert!(
            provider
                .admit(&simctl, "a simulator", SIM_EXPECTED_MB, true)
                .await
                .is_ok(),
            "force"
        );
    }

    async fn daemon(dir: &Path, total_mb: u64) -> crate::testing::TestDaemon {
        crate::testing::TestDaemon::start_with_memory(
            dir,
            jidr_sdk::host::HostMemory {
                total_mb,
                available_mb: total_mb,
            },
        )
        .await
        .unwrap()
    }

    // #128: the budget counts what a booted simulator really uses, so on a
    // 16 GB Mac a fourth simulator boots once three are slim.
    #[tokio::test]
    async fn measured_slim_simulators_leave_room_for_more() {
        let dir = tempfile::tempdir().unwrap();
        let td = daemon(dir.path(), 16384).await;
        let udids = [
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
            "33333333-3333-4333-8333-333333333333",
        ];
        let devices: Vec<String> = udids
            .iter()
            .map(|u| format!(r#"{{"udid":"{u}","name":"S","state":"Booted","isAvailable":true,"deviceTypeIdentifier":"x"}}"#))
            .collect();
        let list = format!(
            r#"{{"devices":{{"com.apple.CoreSimulator.SimRuntime.iOS-26-1":[{}]}}}}"#,
            devices.join(",")
        );
        let fake = install_fake(dir.path(), "simctl", &json!([{ "stdout": list }])).unwrap();
        let simctl = Simctl::new(&fake);
        let provider = SimulatorProvider::new(td.daemon.state().clone());
        let hub = provider.hub();

        // Stock: 3 × 4 GB fills the 12 GB budget.
        let e = provider
            .admit(&simctl, "a simulator", SIM_SLIM_EXPECTED_MB, false)
            .await
            .unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::ResourceExhausted, "{e}");

        // Slim and measured at ~0.9 GB: each counts 1 GB.
        for u in udids {
            hub.set_slim(u, true);
            lock(&hub.footprints).insert(u.to_string(), 904);
        }
        provider
            .admit(&simctl, "a simulator", SIM_SLIM_EXPECTED_MB, false)
            .await
            .unwrap();
        let b = td.daemon.state().budget().unwrap();
        assert_eq!(b.used_mb, 3 * 1024);
        assert!(b.devices.iter().all(|d| d.measured_mb == Some(904)));

        // A measurement above the expectation counts (a slim one still
        // booting stock, say).
        lock(&hub.footprints).insert(udids[0].to_string(), 2700);
        assert_eq!(td.daemon.state().budget().unwrap().used_mb, 2700 + 2 * 1024);
    }

    /// A fake `simctl` for one simulator: `list`, `boot`, `bootstatus`,
    /// `shutdown`, and launchd's overrides as files in `off/`. With
    /// `volatile` in the folder, a boot loses them (as iOS 18.3 does).
    fn slim_fake(dir: &Path, runtime: &str) -> Simctl {
        use std::io::Write;
        std::fs::create_dir_all(dir.join("off")).unwrap();
        let (d, runtime) = (dir.to_path_buf(), runtime.to_string());
        let fake = install_fake_fn(dir, "simctl", move |call, reply| {
            let mut calls = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(d.join("calls"))
                .unwrap();
            calls.write_all(format!("{}\n", call.line()).as_bytes()).unwrap();
            let state = std::fs::read_to_string(d.join("state")).unwrap_or_else(|_| "Shutdown".into());
            let off = d.join("off");
            match (call.arg(0), call.arg(1), call.arg(3)) {
                ("list", "devices", _) => reply.out(format!(
                    r#"{{"devices":{{"com.apple.CoreSimulator.SimRuntime.iOS-{runtime}":[{{"udid":"AB23FDD0-7426-4825-836D-D15A7539267D","name":"Probe","state":"{state}","isAvailable":true,"deviceTypeIdentifier":"com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro"}}]}}}}"#
                )),
                ("list", "runtimes", _) => reply.out(r#"{"runtimes":[]}"#),
                ("list", "devicetypes", _) => reply.out(r#"{"devicetypes":[]}"#),
                ("boot", ..) if state == "Booted" => {
                    reply.err("Unable to boot device in current state: Booted\n");
                    return 149;
                }
                ("boot", ..) => {
                    if d.join("volatile").exists() {
                        for f in std::fs::read_dir(&off).unwrap() {
                            std::fs::remove_file(f.unwrap().path()).unwrap();
                        }
                    }
                    std::fs::write(d.join("state"), "Booted").unwrap();
                }
                ("shutdown", ..) => std::fs::write(d.join("state"), "Shutdown").unwrap(),
                ("spawn", _, verb @ ("disable" | "enable")) => {
                    let label = call.arg(4).strip_prefix("system/").unwrap_or(call.arg(4));
                    if verb == "disable" {
                        std::fs::write(off.join(label), "").unwrap();
                    } else {
                        let _ = std::fs::remove_file(off.join(label));
                    }
                }
                ("spawn", _, "print-disabled") => {
                    let mut labels: Vec<String> = std::fs::read_dir(&off)
                        .unwrap()
                        .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
                        .collect();
                    labels.sort();
                    reply.out("\tdisabled services = {\n");
                    for l in labels {
                        reply.out(format!("\t\t\"{l}\" => disabled\n"));
                    }
                    reply.out("\t}\n");
                }
                _ => {}
            }
            0
        })
        .unwrap();
        Simctl::new(fake)
    }

    async fn provider_with(td: &crate::testing::TestDaemon, simctl: Simctl) -> SimulatorProvider {
        let provider = SimulatorProvider::new(td.daemon.state().clone());
        *provider.hub().simctl.lock().await = Some(simctl);
        provider
    }

    const PROBE: &str = "AB23FDD0-7426-4825-836D-D15A7539267D";

    #[tokio::test]
    async fn slim_reboots_reads_back_and_unslims() {
        let dir = tempfile::tempdir().unwrap();
        let td = daemon(dir.path(), 65536).await;
        let fakes = dir.path().join("fake");
        let provider = provider_with(&td, slim_fake(&fakes, "26-1")).await;
        let ctx = CallCtx::new(td.daemon.state().clone());

        let v = provider
            .call(&ctx, "simulator.slim", json!({ "device": PROBE }))
            .await
            .unwrap();
        assert_eq!(v["slim"], true);
        assert_eq!(v["changed"], true);
        assert_eq!(v["services"], slim::profile().len());
        assert_eq!(v["simulator"]["slim"], true);
        assert_eq!(v["simulator"]["state"], "shutdown", "shut down again");
        let calls = std::fs::read_to_string(fakes.join("calls")).unwrap();
        let order: Vec<&str> = calls
            .lines()
            .filter(|l| {
                l.starts_with("boot ") || l.starts_with("shutdown ") || l.contains("print-disabled")
            })
            .collect();
        assert_eq!(
            order,
            [
                format!("boot {PROBE}"),
                format!("spawn {PROBE} launchctl print-disabled system"),
                format!("shutdown {PROBE}"),
                format!("boot {PROBE}"),
                format!("spawn {PROBE} launchctl print-disabled system"),
                format!("shutdown {PROBE}"),
            ],
            "boot, read, change, reboot, read back, shut down"
        );
        assert!(!fakes.join("off/com.apple.assetsd").exists(), "kept");

        // Already slim: nothing changes, no reboot.
        let v = provider
            .call(&ctx, "simulator.slim", json!({ "device": PROBE }))
            .await
            .unwrap();
        assert_eq!(v["changed"], false);

        provider
            .call(&ctx, "simulator.boot", json!({ "device": PROBE }))
            .await
            .unwrap();
        let d = provider
            .call(&ctx, "simulator.details", json!({ "device": PROBE }))
            .await
            .unwrap();
        assert_eq!(d["slim"], true, "read from the booted simulator");

        let v = provider
            .call(&ctx, "simulator.unslim", json!({ "device": PROBE }))
            .await
            .unwrap();
        assert_eq!(v["slim"], false);
        assert_eq!(v["simulator"]["state"], "booted", "stays booted");
        assert_eq!(std::fs::read_dir(fakes.join("off")).unwrap().count(), 0);
        assert!(!provider.hub().is_slim(PROBE));
    }

    #[tokio::test]
    async fn overrides_lost_at_the_reboot_are_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let td = daemon(dir.path(), 65536).await;
        let fakes = dir.path().join("fake");
        let provider = provider_with(&td, slim_fake(&fakes, "26-1")).await;
        std::fs::write(fakes.join("volatile"), "").unwrap();
        let ctx = CallCtx::new(td.daemon.state().clone());
        let e = provider
            .call(&ctx, "simulator.slim", json!({ "device": PROBE }))
            .await
            .unwrap_err();
        assert!(e.message.contains("didn't survive the reboot"), "{e}");
        assert!(!provider.hub().is_slim(PROBE));
    }

    #[tokio::test]
    async fn runtimes_before_ios_18_5_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let td = daemon(dir.path(), 65536).await;
        let fakes = dir.path().join("fake");
        let provider = provider_with(&td, slim_fake(&fakes, "18-3")).await;
        let ctx = CallCtx::new(td.daemon.state().clone());
        let e = provider
            .call(&ctx, "simulator.slim", json!({ "device": PROBE }))
            .await
            .unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::Usage, "{e}");
        assert_eq!(e.data.as_ref().unwrap()["reason"], "slim_unsupported");
        assert_eq!(e.data.as_ref().unwrap()["minimum"], "iOS 18.5");
        let calls = std::fs::read_to_string(fakes.join("calls")).unwrap();
        assert!(!calls.contains("boot"), "refused before booting");
        // Unslimming is always allowed.
        provider
            .call(&ctx, "simulator.unslim", json!({ "device": PROBE }))
            .await
            .unwrap();
    }

    /// Regression: several requests at once all passed the budget, because
    /// letting one in reserved nothing until it was listed as booted.
    #[tokio::test]
    async fn an_admitted_simulator_counts_until_its_request_ends() {
        let dir = tempfile::tempdir().unwrap();
        // 75% of 8 GB: room for one stock simulator.
        let td = daemon(dir.path(), 8192).await;
        let fake = install_fake(
            dir.path(),
            "simctl",
            &json!([{ "stdout": r#"{"devices":{}}"# }]),
        )
        .unwrap();
        let simctl = Simctl::new(&fake);
        let provider = SimulatorProvider::new(td.daemon.state().clone());
        let first = provider
            .admit(&simctl, "a simulator", SIM_EXPECTED_MB, false)
            .await
            .unwrap();
        let e = provider
            .admit(&simctl, "a simulator", SIM_EXPECTED_MB, false)
            .await
            .unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::ResourceExhausted, "{e}");
        // Android starts see it too.
        assert_eq!(td.daemon.state().budget().unwrap().used_mb, SIM_EXPECTED_MB);
        // The request fails or ends.
        drop(first);
        assert_eq!(td.daemon.state().budget().unwrap().used_mb, 0);
    }

    #[tokio::test]
    async fn a_booted_simulator_counts_once() {
        let dir = tempfile::tempdir().unwrap();
        let td = daemon(dir.path(), 65536).await;
        let provider = provider_with(&td, slim_fake(&dir.path().join("fake"), "26-1")).await;
        let ctx = CallCtx::new(td.daemon.state().clone());
        let simctl = provider.hub().simctl().await.unwrap();
        let room = provider
            .admit(&simctl, "a simulator", SIM_EXPECTED_MB, false)
            .await
            .unwrap();
        room.set_udid(PROBE);
        provider
            .call(&ctx, "simulator.boot", json!({ "device": PROBE }))
            .await
            .unwrap();
        assert_eq!(td.daemon.state().budget().unwrap().used_mb, SIM_EXPECTED_MB);
        drop(room);
        assert_eq!(td.daemon.state().budget().unwrap().used_mb, SIM_EXPECTED_MB);
        assert!(lock(&provider.hub().reserved).is_empty());
    }

    /// Regression: after a daemon start `host.budget` and `device.start` left
    /// out booted simulators until a `simulator.*` call.
    #[tokio::test]
    async fn the_budget_counts_simulators_before_any_simulator_call() {
        let dir = tempfile::tempdir().unwrap();
        let td = daemon(dir.path(), 8192).await;
        let fake = install_fake(
            dir.path(),
            "simctl",
            &json!([{ "stdout": r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-1":[{"udid":"7883BE7C-9443-46AF-A2AB-40AB0A0D6FE4","name":"Busy","state":"Booted","isAvailable":true,"deviceTypeIdentifier":"x"}]}}"# }]),
        )
        .unwrap();
        let simctl = Simctl::new(&fake);
        // The first run of a new binary can be slow; the budget waits 2 s.
        simctl.devices().await.unwrap();
        *td.daemon.state().sims.simctl.lock().await = Some(simctl);
        // A poller that has started and listed nothing yet doesn't count.
        *lock(&td.daemon.state().sims.watching) = true;
        let client = jidr_client::Client::connect(&td.paths.endpoint(), "test")
            .await
            .unwrap();
        client
            .call("device.create", json!({ "name": "P", "image": "35" }))
            .await
            .unwrap();
        // The start first: it must not depend on `host.budget`.
        let id = td.daemon.state().with_store(|s| s.find("P").unwrap().id);
        let e = td
            .daemon
            .state()
            .start_admitted(id, false, false, &jidr_core::Cancel::new())
            .await
            .unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::ResourceExhausted, "{e}");
        td.daemon.state().sims.set_listing(&[]);
        let b = client.call("host.budget", json!({})).await.unwrap();
        assert_eq!(b["used_mb"], SIM_EXPECTED_MB, "{b}");
    }

    /// A slow CoreSimulator holds up a budget decision for a moment only, and
    /// what it lists in the end counts for the next one.
    #[tokio::test]
    async fn a_slow_simulator_listing_does_not_hold_up_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let td = daemon(dir.path(), 8192).await;
        let fake = install_fake(
            dir.path(),
            "simctl",
            &json!([{ "log_args_to": "calls", "sleep_ms": 5000, "stdout": r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-1":[{"udid":"7883BE7C-9443-46AF-A2AB-40AB0A0D6FE4","name":"Busy","state":"Booted","isAvailable":true,"deviceTypeIdentifier":"x"}]}}"# }]),
        )
        .unwrap();
        let state = td.daemon.state();
        *state.sims.simctl.lock().await = Some(Simctl::new(&fake));

        let asked = std::time::Instant::now();
        tokio::join!(
            state.list_simulators_for_budget(),
            state.list_simulators_for_budget()
        );
        assert!(asked.elapsed() < Duration::from_secs(4), "it waited");
        assert_eq!(state.budget().unwrap().used_mb, 0);

        for _ in 0..200 {
            if state.budget().unwrap().used_mb > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(state.budget().unwrap().used_mb, SIM_EXPECTED_MB);
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        assert_eq!(calls.lines().count(), 1, "one listing for both: {calls}");
    }

    #[test]
    fn listings_diff_into_events() {
        let mut before = BTreeMap::new();
        before.insert("A".to_string(), SimState::Shutdown);
        before.insert("B".to_string(), SimState::Booted);
        let mut after = BTreeMap::new();
        after.insert("A".to_string(), SimState::Booted);
        after.insert("C".to_string(), SimState::Shutdown);
        assert_eq!(
            diff(&before, &after),
            vec![
                ("A".into(), Change::Changed(SimState::Booted)),
                ("C".into(), Change::Added(SimState::Shutdown)),
                ("B".into(), Change::Removed),
            ]
        );
    }

    #[test]
    fn leases_of_a_closed_connection_expire_after_grace() {
        let dir = tempfile::tempdir().unwrap();
        let hub = SimHub::load(
            dir.path().join("simulators.json"),
            dir.path().join("cache"),
            dir.path().join("logs"),
        );
        let now = Utc::now();
        hub.add_lease(SimLease {
            id: Uuid::new_v4(),
            udid: "A".into(),
            holder: SimHolder::Connection { id: 7 },
            expires_at: None,
            created_at: now,
        });
        assert!(hub.expired(now + chrono::Duration::days(1)).is_empty());
        hub.disconnected(8, now);
        assert!(hub.expired(now + chrono::Duration::days(1)).is_empty());
        hub.disconnected(7, now);
        assert!(hub.expired(now + chrono::Duration::seconds(60)).is_empty());
        assert_eq!(hub.expired(now + chrono::Duration::seconds(121)).len(), 1);

        // A restarted daemon gives leftover connection leases the grace period.
        let again = SimHub::load(
            dir.path().join("simulators.json"),
            dir.path().join("cache"),
            dir.path().join("logs"),
        );
        let l = again.leases().pop().unwrap();
        assert_eq!(l.holder, SimHolder::Ttl);
        assert!(l.expires_at.is_some());
    }

    #[test]
    fn a_simulator_lease_in_grace_is_rebound_and_a_ttl_renew_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let load = || {
            SimHub::load(
                dir.path().join("simulators.json"),
                dir.path().join("cache"),
                dir.path().join("logs"),
            )
        };
        let hub = load();
        let now = Utc::now();
        let id = Uuid::new_v4();
        hub.add_lease(SimLease {
            id,
            udid: "A".into(),
            holder: SimHolder::Connection { id: 7 },
            expires_at: None,
            created_at: now,
        });
        let busy = hub.renew(id, None, Some(8), now).unwrap_err();
        assert_eq!(busy.code, jidr_core::ErrorCode::Busy);
        assert_eq!(
            hub.renew(id, None, Some(7), now).unwrap().holder,
            SimHolder::Connection { id: 7 }
        );
        hub.disconnected(7, now);
        // With `ttl_s` an in-grace lease keeps the TTL behaviour.
        let r = hub
            .renew(id, Some(Duration::from_secs(600)), Some(8), now)
            .unwrap();
        assert_eq!(r.holder, SimHolder::Connection { id: 7 });
        assert_eq!(r.expires_at, Some(now + chrono::Duration::seconds(600)));
        hub.disconnected(7, now);
        // Without it the lease moves to the caller, and survives the old grace.
        let r = hub.renew(id, None, Some(8), now).unwrap();
        assert_eq!(r.holder, SimHolder::Connection { id: 8 });
        assert_eq!(r.expires_at, None);
        assert!(hub.expired(now + chrono::Duration::days(1)).is_empty());
        assert_eq!(
            load().leases().pop().unwrap().holder,
            SimHolder::Ttl,
            "after a restart it is a TTL lease"
        );
        hub.disconnected(8, now);
        assert_eq!(hub.expired(now + chrono::Duration::seconds(121)).len(), 1);
        let ttl = load().leases().pop().unwrap();
        let r = load().renew(ttl.id, None, Some(9), now).unwrap();
        assert_eq!(r.holder, SimHolder::Ttl, "a TTL lease renews by TTL");
        assert_eq!(
            hub.renew(Uuid::new_v4(), None, Some(8), now)
                .unwrap_err()
                .code,
            jidr_core::ErrorCode::NotFound
        );
    }

    #[test]
    fn container_paths_stay_inside() {
        let root = Path::new("/c");
        assert_eq!(
            inside(root, "Documents/a.txt").unwrap(),
            Path::new("/c/Documents/a.txt")
        );
        assert_eq!(
            inside(root, "/Library/x").unwrap(),
            Path::new("/c/Library/x")
        );
        assert!(inside(root, "../etc/passwd").is_err());
    }

    /// A symlink inside an app's container that points outside it: a confined
    /// copy refuses it (D53), an unconfined one follows it as before.
    #[cfg(unix)]
    #[test]
    fn a_confined_copy_refuses_a_symlink_out_of_the_container() {
        let usage = jidr_core::ErrorCode::Usage;
        let tmp = tempfile::tempdir().unwrap();
        let container = tmp.path().join("container");
        let secret = tmp.path().join("secret");
        std::fs::create_dir_all(container.join("Documents")).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        std::fs::write(secret.join("key"), "s3cret").unwrap();
        std::fs::write(container.join("Documents/own.txt"), "mine").unwrap();
        std::os::unix::fs::symlink(&secret, container.join("Documents/link")).unwrap();
        std::os::unix::fs::symlink(secret.join("key"), container.join("keylink")).unwrap();
        let pull = Jail {
            root: &container,
            src: true,
        };

        // Pull a link to a file outside, and a folder holding a link out.
        let out = tmp.path().join("out");
        for (remote, local) in [("keylink", "k"), ("Documents", "d")] {
            let src = inside(&container, remote).unwrap();
            let e = copy_path(&src, &out.join(local), Some(pull)).unwrap_err();
            assert_eq!(e.code, usage, "{remote}: {e}");
        }
        assert!(!out.join("k").exists());

        // Push through a link that leads out, and through a dangling one.
        let push = Jail {
            root: &container,
            src: false,
        };
        let file = tmp.path().join("in.txt");
        std::fs::write(&file, "x").unwrap();
        std::os::unix::fs::symlink(secret.join("new"), container.join("dangling")).unwrap();
        for remote in ["Documents/link/in.txt", "dangling"] {
            let dest = inside(&container, remote).unwrap();
            let e = copy_path(&file, &dest, Some(push)).unwrap_err();
            assert_eq!(e.code, usage, "{remote}: {e}");
        }
        assert!(!secret.join("in.txt").exists() && !secret.join("new").exists());

        // Inside the container a confined copy works, new folders included.
        let own = inside(&container, "Documents/own.txt").unwrap();
        copy_path(&own, &out.join("own.txt"), Some(pull)).unwrap();
        let dest = inside(&container, "Documents/new/in.txt").unwrap();
        copy_path(&file, &dest, Some(push)).unwrap();
        assert_eq!(std::fs::read_to_string(dest).unwrap(), "x");

        // Unconfined, the link is followed, as before.
        copy_path(&container.join("keylink"), &out.join("k"), None).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("k")).unwrap(), "s3cret");
    }

    #[test]
    fn progress_percent() {
        assert_eq!(
            percent("Downloading iOS 26.1: 42.5% (3.4 GB of 8 GB)"),
            Some(0.425)
        );
        assert_eq!(percent("Preparing"), None);
    }

    #[test]
    fn routes_need_two_valid_points() {
        let p = |points: Vec<[f64; 2]>| RouteParams {
            device: "x".into(),
            file: None,
            points,
            speed_mps: None,
        };
        assert!(route_points(&p(vec![[1.0, 2.0]])).is_err());
        assert!(route_points(&p(vec![[1.0, 2.0], [95.0, 2.0]])).is_err());
        assert_eq!(
            route_points(&p(vec![[1.0, 2.0], [3.0, 4.0]]))
                .unwrap()
                .len(),
            2
        );
    }
}
