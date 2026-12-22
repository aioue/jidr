//! `fingerprint.scenario` (D52, #22): Genymotion's fingerprint scenarios.
//!
//! Recognised and unrecognised are a touch on the emulator console, which
//! goes through the real fingerprint HAL. The emulator's HALs only ever
//! report a good image, so dirty, partial, insufficient, too fast and too
//! slow go through Android's biometric test session instead: a small dex
//! (`helpers/jidr-fingerprint`, built by `cargo xtask fingerprint-dex`) run
//! with `app_process` as the shell user calls `ITestSession.notifyAcquired`,
//! which hands the code to whatever is authenticating. No root, nothing
//! installed, and the real HAL keeps working. Research:
//! `docs/research/fingerprint-scenarios.md`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use jidr_core::provider::{CallCtx, CommandSpec, parse_params};
use jidr_core::{JidrError, JidrResult, display_path};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::device::{Target, target};

/// The dex's file name, in the helper folders the daemon searches
/// (`jidr_helper::host::search_dirs`).
pub const DEX_FILE: &str = "jidr-fingerprint.dex";
/// Where the dex goes on the device.
pub const DEX_DEVICE_PATH: &str = "/data/local/tmp/jidr-fingerprint.dex";
/// The first API with the biometric test session (Android 12).
pub const MIN_API: u32 = 31;
/// How long the finger rests on the sensor for recognised and unrecognised.
const TOUCH: Duration = Duration::from_millis(300);

/// What the finger does on the sensor.
// The variants have plain comments, not doc comments, so the schema lists
// them as an enum and the command reference shows their names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scenario {
    // An enrolled finger: authentication succeeds.
    Recognized,
    // A finger that isn't enrolled: authentication fails.
    Unrecognized,
    // The sensor is dirty.
    Dirty,
    // Only part of the finger was read.
    Partial,
    // The image wasn't good enough to process.
    Insufficient,
    // The finger moved too fast.
    TooFast,
    // The finger moved too slowly.
    TooSlow,
}

impl Scenario {
    /// The name on the wire.
    pub fn name(self) -> &'static str {
        match self {
            Scenario::Recognized => "recognized",
            Scenario::Unrecognized => "unrecognized",
            Scenario::Dirty => "dirty",
            Scenario::Partial => "partial",
            Scenario::Insufficient => "insufficient",
            Scenario::TooFast => "too_fast",
            Scenario::TooSlow => "too_slow",
        }
    }

    /// The finger touched when the caller names none: 1 (the first one
    /// Settings enrolls) for recognised, 10 for unrecognised.
    pub fn default_finger(self) -> u8 {
        match self {
            Scenario::Unrecognized => 10,
            _ => 1,
        }
    }

    /// The acquired code to send on `hal`, or `None` for the two scenarios
    /// that are a real touch. HIDL takes the framework's constants
    /// (`FINGERPRINT_ACQUIRED_PARTIAL` = 1 …); AIDL takes `AcquiredInfo`,
    /// where `GOOD` is 1, so every value is one higher.
    pub fn acquired_code(self, hal: Hal) -> Option<u8> {
        let framework = match self {
            Scenario::Recognized | Scenario::Unrecognized => return None,
            Scenario::Partial => 1,
            Scenario::Insufficient => 2,
            Scenario::Dirty => 3,
            Scenario::TooSlow => 4,
            Scenario::TooFast => 5,
        };
        Some(match hal {
            Hal::Hidl => framework,
            Hal::Aidl => framework + 1,
        })
    }
}

/// The fingerprint HAL generation, as `dumpsys fingerprint` names its
/// provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hal {
    /// `fingerprint@2.1`, provider `Fingerprint21` (API 31–33 images).
    Hidl,
    /// `IFingerprint`, provider `FingerprintProvider` (API 34 and later).
    Aidl,
}

/// What `dumpsys fingerprint` says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FingerprintState {
    /// `None`: no fingerprint provider (no sensor).
    pub hal: Option<Hal>,
    /// Enrolled fingers, when the dump lists them.
    pub enrolled: Option<u64>,
    /// Whether an authentication (or detection) is running, when the dump
    /// shows the scheduler's current operation.
    pub listening: Option<bool>,
}

/// Reads `dumpsys fingerprint` (API 31 and later).
pub fn parse_dumpsys(text: &str) -> FingerprintState {
    let mut state = FingerprintState::default();
    for line in text.lines().map(str::trim) {
        if line.contains("provider: Fingerprint21") {
            state.hal = Some(Hal::Hidl);
        } else if line.contains("provider: FingerprintProvider") {
            state.hal = state.hal.or(Some(Hal::Aidl));
        } else if line.starts_with("{\"service\"") {
            let prints = serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|v| v.get("prints").and_then(Value::as_array).cloned());
            if let Some(prints) = prints {
                let n: u64 = prints
                    .iter()
                    .filter_map(|p| p.get("count").and_then(Value::as_u64))
                    .sum();
                state.enrolled = Some(state.enrolled.unwrap_or(0) + n);
            }
        } else if let Some(op) = line.strip_prefix("Current operation:") {
            let busy = op.contains("AuthenticationClient") || op.contains("DetectClient");
            state.listening = Some(state.listening.unwrap_or(false) || busy);
        }
    }
    state
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScenarioParams {
    /// Device name or id.
    pub device: String,
    pub scenario: Scenario,
    /// The finger touched for `recognized` (default 1, an enrolled one) and
    /// `unrecognized` (default 10, one that isn't enrolled), 1–10.
    #[serde(default)]
    pub finger: Option<u8>,
}

pub fn specs() -> Vec<CommandSpec> {
    vec![CommandSpec::new::<ScenarioParams>(
        "fingerprint.scenario",
        "Play a fingerprint scenario to the app that is authenticating: recognized, unrecognized, dirty, partial, insufficient, too_fast or too_slow",
    )]
}

/// The `app_process` line that sends `code` (stderr folded into stdout, so
/// a failure's message comes back).
pub fn inject_command(code: u8) -> String {
    format!(
        "CLASSPATH={DEX_DEVICE_PATH} app_process / dev.jidr.fingerprint.Main acquired {code} 2>&1"
    )
}

/// The dex on the host, in the first helper folder that has it.
pub fn locate_dex(dirs: &[PathBuf]) -> JidrResult<PathBuf> {
    dirs.iter()
        .map(|d| d.join(DEX_FILE))
        .find(|p| p.is_file())
        .ok_or_else(|| {
            JidrError::not_found(format!(
                "the fingerprint scenario injector isn't built (looked in {}); build it with `cargo xtask fingerprint-dex`",
                dirs.iter()
                    .map(display_path)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
}

pub async fn call(ctx: &CallCtx, params: Value) -> JidrResult<Value> {
    let p: ScenarioParams = parse_params(params)?;
    if let Some(f) = p.finger
        && !(1..=10).contains(&f)
    {
        return Err(JidrError::usage("finger is 1–10"));
    }
    let t = target(ctx, &p.device).await?;
    match p.scenario {
        Scenario::Recognized | Scenario::Unrecognized => touch(&t, &p).await,
        scenario => {
            if p.finger.is_some() {
                return Err(JidrError::usage(
                    "finger is only for recognized and unrecognized",
                ));
            }
            acquired(&t, scenario).await
        }
    }
}

/// Recognised or unrecognised: the finger lands on the sensor and lifts.
async fn touch(t: &Target, p: &ScenarioParams) -> JidrResult<Value> {
    let finger = p.finger.unwrap_or(p.scenario.default_finger());
    let listening = if t.device.image.api >= MIN_API {
        dumpsys(t).await.ok().and_then(|s| s.listening)
    } else {
        None
    };
    t.console_cmd(&format!("finger touch {finger}")).await?;
    tokio::time::sleep(TOUCH).await;
    t.console_cmd("finger remove").await?;
    Ok(json!({ "scenario": p.scenario, "finger": finger, "delivered": listening }))
}

/// Dirty, partial, insufficient, too fast or too slow, through the test
/// session.
async fn acquired(t: &Target, scenario: Scenario) -> JidrResult<Value> {
    let api = t.device.image.api;
    if api < MIN_API {
        return Err(JidrError::usage(format!(
            "{} needs Android 12 (API {MIN_API}) or later; {} is API {api}. Recognized and unrecognized work on every API",
            scenario.name(),
            t.device.name
        )));
    }
    let state = dumpsys(t).await?;
    let hal = state
        .hal
        .ok_or_else(|| JidrError::usage(format!("{} has no fingerprint sensor", t.device.name)))?;
    if state.enrolled == Some(0) {
        return Err(JidrError::usage(format!(
            "no fingerprint is enrolled on {}: add one in Settings › Security (touch the sensor with `jidr finger touch`)",
            t.device.name
        )));
    }
    let code = scenario
        .acquired_code(hal)
        .ok_or_else(|| JidrError::unexpected("no acquired code for this scenario"))?;
    let dex = locate_dex(&jidr_helper::host::search_dirs())?;
    push_dex(t, &dex).await?;
    let (status, out) = t.adb().shell_status(&inject_command(code)).await?;
    match status {
        0 => Ok(json!({ "scenario": scenario, "delivered": state.listening })),
        3 => Err(JidrError::usage(format!(
            "{} has no fingerprint sensor: {}",
            t.device.name,
            out.trim()
        ))),
        _ => Err(JidrError::unexpected(format!(
            "the fingerprint scenario injector failed (exit {status}): {}",
            out.trim()
        ))),
    }
}

async fn dumpsys(t: &Target) -> JidrResult<FingerprintState> {
    Ok(parse_dumpsys(&t.adb().shell("dumpsys fingerprint").await?))
}

/// Pushes the dex unless the device already has this build.
async fn push_dex(t: &Target, dex: &Path) -> JidrResult<()> {
    let local = jidr_helper::sha256_file(dex)
        .map_err(|e| JidrError::unexpected(format!("reading {}: {e}", dex.display())))?;
    let adb = t.adb();
    let (_, remote) = adb
        .shell_status(&format!("sha256sum {DEX_DEVICE_PATH} 2>/dev/null"))
        .await?;
    if remote.split_whitespace().next() == Some(local.as_str()) {
        return Ok(());
    }
    adb.push(dex, DEX_DEVICE_PATH).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `dumpsys fingerprint` on API 35 while Settings' BiometricPrompt runs
    /// (trimmed from a real device).
    const AIDL_AUTH: &str = r#"Dumping for sensorId: 0, provider: FingerprintProvider
Fps state: 0
{"service":"FingerprintProvider\/default","prints":[{"id":0,"count":1,"accept":0,"reject":0,"acquire":0,"lockout":0,"permanentLockout":0,"acceptCrypto":0,"rejectCrypto":0,"acquireCrypto":0}]}
HAL deaths since last reboot: 0
Dump of BiometricScheduler BiometricScheduler
Type: 3
Current operation: {[11] com.android.server.biometrics.sensors.fingerprint.aidl.FingerprintAuthenticationClient, proto=3, owner=com.android.settings, cookie=1757966245, requestId=1, userId=0}, State: 2
Pending operations: 0
"#;

    /// API 31, idle, nothing enrolled.
    const HIDL_IDLE: &str = r#"Dumping for sensorId: 0, provider: Fingerprint21
Fps state: 0
{"service":"Fingerprint21","isUdfps":false,"isPowerbuttonFps":false,"prints":[{"id":0,"count":0,"accept":0,"reject":0,"acquire":0,"lockout":0,"permanentLockout":0,"acceptCrypto":0,"rejectCrypto":0,"acquireCrypto":0}]}
HAL deaths since last reboot: 0
Dump of BiometricScheduler BiometricScheduler/Fingerprint21
Current operation: null
Pending operations: 0
"#;

    #[test]
    fn reads_the_hal_enrollments_and_whether_anyone_listens() {
        assert_eq!(
            parse_dumpsys(AIDL_AUTH),
            FingerprintState {
                hal: Some(Hal::Aidl),
                enrolled: Some(1),
                listening: Some(true),
            }
        );
        assert_eq!(
            parse_dumpsys(HIDL_IDLE),
            FingerprintState {
                hal: Some(Hal::Hidl),
                enrolled: Some(0),
                listening: Some(false),
            }
        );
        // The lock screen's detection counts as listening too.
        let detect = HIDL_IDLE.replace(
            "Current operation: null",
            "Current operation: {[3] FingerprintDetectClient, owner=com.android.systemui}",
        );
        assert_eq!(parse_dumpsys(&detect).listening, Some(true));
        // A device without a sensor prints no provider.
        assert_eq!(parse_dumpsys(""), FingerprintState::default());
    }

    /// The codes proven on API 31 (HIDL) and API 35/36 (AIDL).
    #[test]
    fn codes_follow_the_hal_generation() {
        let all = [
            (Scenario::Partial, 1),
            (Scenario::Insufficient, 2),
            (Scenario::Dirty, 3),
            (Scenario::TooSlow, 4),
            (Scenario::TooFast, 5),
        ];
        for (s, framework) in all {
            assert_eq!(s.acquired_code(Hal::Hidl), Some(framework), "{s:?}");
            assert_eq!(s.acquired_code(Hal::Aidl), Some(framework + 1), "{s:?}");
        }
        for s in [Scenario::Recognized, Scenario::Unrecognized] {
            assert_eq!(s.acquired_code(Hal::Aidl), None);
        }
        assert_eq!(Scenario::Recognized.default_finger(), 1);
        assert_eq!(Scenario::Unrecognized.default_finger(), 10);
    }

    #[test]
    fn scenarios_are_snake_case_on_the_wire() {
        for s in [
            Scenario::Recognized,
            Scenario::Unrecognized,
            Scenario::Dirty,
            Scenario::Partial,
            Scenario::Insufficient,
            Scenario::TooFast,
            Scenario::TooSlow,
        ] {
            assert_eq!(json!(s), json!(s.name()));
        }
        let p: ScenarioParams =
            serde_json::from_value(json!({ "device": "P", "scenario": "dirty" })).unwrap();
        assert_eq!(p.scenario, Scenario::Dirty);
        assert!(
            serde_json::from_value::<ScenarioParams>(json!({ "device": "P", "scenario": "wet" }))
                .is_err()
        );
    }

    #[test]
    fn the_injector_runs_as_the_shell_user_from_tmp() {
        assert_eq!(
            inject_command(4),
            "CLASSPATH=/data/local/tmp/jidr-fingerprint.dex app_process / dev.jidr.fingerprint.Main acquired 4 2>&1"
        );
    }

    #[test]
    fn a_missing_dex_says_how_to_build_it() {
        let tmp = tempfile::tempdir().unwrap();
        let e = locate_dex(&[tmp.path().to_path_buf()]).unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::NotFound);
        assert!(
            e.message.contains("cargo xtask fingerprint-dex"),
            "{}",
            e.message
        );
        std::fs::write(tmp.path().join(DEX_FILE), b"dex\n035").unwrap();
        assert_eq!(
            locate_dex(&[PathBuf::from("/nonexistent"), tmp.path().to_path_buf()]).unwrap(),
            tmp.path().join(DEX_FILE)
        );
    }
}
