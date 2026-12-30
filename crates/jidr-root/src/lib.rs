//! CommandProvider for root modes: adb root, Magisk, verify and revert.
//!
//! Commands (plan, "Root engine"):
//! - `root.status`: the stored root state of a device;
//! - `root.verify`: checks the live uid (and Magisk version) against the mode;
//! - `root.set`: switches the mode, live when the device is running;
//! - `root.writable_system`: a writable `/system` on an adb-root device
//!   (#25, [`writable`]);
//! - `root.module.install`: installs a Magisk module zip on a Magisk device;
//! - `file.flash`: routes any zip by its type (ADR-0004, [`flash`]): a module
//!   installs, recovery/Riru/image zips are refused, the rest is copied;
//! - `device.props.get` / `device.props.set`: a Full-root device's build
//!   props (Phase 9f, [`props`]);
//! - `root.cacert.install` / `.list` / `.verify` / `.remove`: CA
//!   certificates in a Full-root device's system store ([`cacerts`]);
//! - `root.helper.status`: starts the rooted on-device helper if needed and
//!   reports what runs (ADR-0003, `jidr-helper`).
//!
//! adb-mode devices get `adb root` after every boot through
//! [`CommandProvider::on_booted`]; Magisk devices get a re-patch check.

mod adb_mode;
mod adb_ready;
pub mod cacerts;
pub mod flash;
mod magisk;
pub mod props;
mod verify;
mod writable;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jidr_core::provider::{CallCtx, CommandProvider, CommandSpec, DeviceParams, parse_params};
use jidr_core::{Device, DeviceStatus, JidrError, JidrResult, RootHealth, RootMode};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub use magisk::pins::MagiskPin;
pub use verify::Verification;

/// Shown in `root.status` and `root.set` results so the UI and CLI agree.
pub const PLAY_INTEGRITY_NOTICE: &str = "Play Integrity cannot pass on any emulator; Zygisk/DenyList only hides root from local checks.";

/// The root provider, for `jidr daemon` to register (gap G8).
pub fn provider() -> Arc<dyn CommandProvider> {
    Arc::new(RootProvider::default())
}

#[derive(Debug)]
pub struct RootProvider {
    /// How long a Full-root setup waits for the granted shell `su` to answer
    /// before it cold-boots once more.
    su_settle: Duration,
    /// The pinned releases, the one to install and update to first; `None`: `assets/magisk-pins.toml` (tests replace it).
    pins: Option<Vec<MagiskPin>>,
}

impl Default for RootProvider {
    fn default() -> Self {
        Self {
            su_settle: magisk::SU_SETTLE,
            pins: None,
        }
    }
}

impl RootProvider {
    /// A provider that gives the shell `su` `su_settle` to answer (tests).
    pub fn with_su_settle(su_settle: Duration) -> Self {
        Self {
            su_settle,
            ..Self::default()
        }
    }

    /// A provider that takes `pins` as the pinned releases
    /// (tests: no offline test has the real one).
    pub fn with_pins(pins: Vec<MagiskPin>) -> Self {
        Self {
            pins: Some(pins),
            ..Self::default()
        }
    }

    fn pins(&self) -> JidrResult<Vec<MagiskPin>> {
        match &self.pins {
            Some(pins) => Ok(pins.clone()),
            None => magisk::pins::pins(),
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetParams {
    /// Device name or id.
    pub device: String,
    /// `none`, `adb` (images that allow it) or `magisk`.
    pub mode: RootMode,
    /// SHA-256 of a Magisk APK already in the download cache (the CLI imports
    /// it with `--magisk <path>` before calling this); overrides the pinned
    /// release (D30, offline). Without it, a device that is in Full root with
    /// an APK chosen this way keeps it.
    #[serde(default)]
    pub magisk_sha256: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModuleInstallParams {
    /// Device name or id (must be in `magisk` mode).
    pub device: String,
    /// A local Magisk module zip.
    pub path: PathBuf,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutoGrantParams {
    /// Device name or id (must be in `magisk` mode).
    pub device: String,
    /// Grant every app root without a prompt (D22, off by default).
    pub enabled: bool,
}

#[async_trait]
impl CommandProvider for RootProvider {
    fn name(&self) -> &str {
        "root"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new::<DeviceParams>("root.status", "Show a device's root mode and health"),
            CommandSpec::new::<DeviceParams>(
                "root.verify",
                "Check a running device's root against its mode",
            )
            .locks_device(),
            CommandSpec::new::<SetParams>(
                "root.set",
                "Set a device's root mode (applied live if it is running; the next start is a cold boot)",
            )
            .locks_device()
            .long_running(),
            CommandSpec::new::<writable::SetParams>(
                "root.writable_system",
                "Make /system writable on a shell-root (adb) device (-writable-system + adb remount), or back to read-only; cold boots it if running",
            )
            .locks_device()
            .long_running(),
            CommandSpec::new::<ModuleInstallParams>(
                "root.module.install",
                "Install a Magisk module zip and reboot (Full-root devices only)",
            )
            .locks_device()
            .long_running()
            .destructive()
            .path_in("path"),
            CommandSpec::new::<flash::FlashParams>(
                "file.flash",
                "Flash a zip: a Magisk or Zygisk module installs and reboots a Full-root device; recovery, Riru and image zips are refused; anything else is copied to /sdcard/Download",
            )
            .locks_device()
            .long_running()
            .destructive()
            .path_in("path"),
            CommandSpec::new::<AutoGrantParams>(
                "root.auto_grant",
                "Grant every app root without a prompt on a Full-root device (D22, off by default)",
            )
            .locks_device(),
            CommandSpec::new::<DeviceParams>(
                "device.props.get",
                "A device's build props (model, brand, fingerprint…) and whether a restart is pending",
            ),
            CommandSpec::new::<props::SetParams>(
                "device.props.set",
                "Set a Full-root device's build props; the next start (a cold boot) applies them",
            )
            .locks_device(),
            CommandSpec::new::<cacerts::InstallParams>(
                "root.cacert.install",
                "Trust a CA certificate (PEM or DER, e.g. Burp's) as a system cert on a running Full-root device; restarts it",
            )
            .locks_device()
            .long_running()
            .path_in("path"),
            CommandSpec::new::<DeviceParams>(
                "root.cacert.list",
                "The CA certificates Jidr added to a running Full-root device and whether each is trusted",
            ),
            CommandSpec::new::<DeviceParams>(
                "root.cacert.verify",
                "Check that every CA certificate Jidr added is in the system store apps read",
            )
            .locks_device(),
            CommandSpec::new::<DeviceParams>(
                "root.helper.status",
                "Start the rooted on-device helper if needed (Shell or Full root) and report its version, uid and SELinux context",
            ),
            CommandSpec::new::<cacerts::RemoveParams>(
                "root.cacert.remove",
                "Remove a CA certificate Jidr added (or all of them); restarts the device",
            )
            .locks_device()
            .long_running(),
        ]
    }

    async fn call(&self, ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value> {
        match method {
            "root.status" => {
                let p: DeviceParams = parse_params(params)?;
                let device = ctx.daemon.device(&p.device).await?;
                Ok(status(&device))
            }
            "root.verify" => {
                let p: DeviceParams = parse_params(params)?;
                let device = ctx.daemon.device(&p.device).await?;
                ensure_running(&device)?;
                to_value(verify::verify(ctx, &device).await?)
            }
            "root.set" => set(ctx, parse_params(params)?, &self.pins()?, self.su_settle).await,
            "root.writable_system" => writable::set(ctx, parse_params(params)?).await,
            "root.module.install" => {
                let p: ModuleInstallParams = parse_params(params)?;
                let device = ctx.daemon.device(&p.device).await?;
                ensure_running(&device)?;
                if device.root.mode != RootMode::Magisk {
                    return Err(JidrError::usage(
                        "root.module.install needs a Full-root (Magisk) device",
                    ));
                }
                let module = flash::module_to_install(&p.path)?;
                magisk::install_module(ctx, &device, &p.path, &module).await
            }
            "file.flash" => flash::flash(ctx, parse_params(params)?).await,
            "root.auto_grant" => auto_grant(ctx, parse_params(params)?).await,
            "device.props.get" => {
                props::get(ctx, &parse_params::<DeviceParams>(params)?.device).await
            }
            "device.props.set" => props::set(ctx, parse_params(params)?).await,
            "root.cacert.install" => cacerts::install(ctx, parse_params(params)?).await,
            "root.cacert.list" => {
                cacerts::list(ctx, &parse_params::<DeviceParams>(params)?.device).await
            }
            "root.cacert.verify" => {
                cacerts::verify(ctx, &parse_params::<DeviceParams>(params)?.device).await
            }
            "root.cacert.remove" => cacerts::remove(ctx, parse_params(params)?).await,
            "root.helper.status" => {
                helper_status(ctx, &parse_params::<DeviceParams>(params)?.device).await
            }
            other => Err(JidrError::not_found(format!("unknown method {other}"))),
        }
    }

    async fn on_booted(&self, ctx: &CallCtx, device: &Device) -> JidrResult<()> {
        match device.root.mode {
            RootMode::Adb => {
                adb_mode::apply(ctx, device, RootMode::Adb).await?;
                writable::on_booted(ctx, device).await
            }
            RootMode::Magisk => {
                magisk::on_booted(ctx, device, &self.pins().unwrap_or_default()).await
            }
            RootMode::None => Ok(()),
        }
    }
}

fn to_value<T: serde::Serialize>(v: T) -> JidrResult<Value> {
    serde_json::to_value(v).map_err(|e| JidrError::unexpected(format!("serializing result: {e}")))
}

fn status(device: &Device) -> Value {
    let mut status = json!({
        "device": device.id,
        "name": device.name,
        "root": device.root,
        "adb_root_allowed": device.image.allows_adb_root(),
        "play_integrity": PLAY_INTEGRITY_NOTICE,
    });
    if device.root.mode == RootMode::Magisk && device.root.health != RootHealth::Ok {
        status["note"] = json!(format!(
            "Full root isn't verified (a data reset removes Magisk's setup): run `jidr root set {:?} magisk` again",
            device.name
        ));
    }
    status
}

fn is_running(device: &Device) -> bool {
    matches!(device.status, DeviceStatus::Running)
}

pub(crate) fn ensure_running(device: &Device) -> JidrResult<()> {
    if is_running(device) {
        Ok(())
    } else {
        Err(JidrError::usage(format!(
            "{} is not running; start it first",
            device.name
        )))
    }
}

async fn set(
    ctx: &CallCtx,
    p: SetParams,
    pins: &[MagiskPin],
    su_settle: Duration,
) -> JidrResult<Value> {
    let device = ctx.daemon.device(&p.device).await?;
    if p.mode == RootMode::Adb && !device.image.allows_adb_root() {
        return Err(JidrError::usage(format!(
            "{} images don't allow adb root; use mode none, or magisk for full root",
            device.image.tag
        )));
    }
    // #25: writable /system is an adb-root setting; leaving adb root drops it
    // (torn down live while adbd is still root, then the cold boot).
    if p.mode != device.root.mode && device.root.writable_system && is_running(&device) {
        writable::drop_overlay_live(ctx, &device).await;
    }
    if p.mode == RootMode::Magisk {
        return magisk::to_magisk(ctx, &device, p.magisk_sha256, pins, su_settle).await;
    }

    let changed = device.root.mode != p.mode;
    // Leaving Magisk: clear the patch and cold-boot before applying the target
    // mode, so `none` and `adb` behave exactly as they do today.
    let device = if device.root.mode == RootMode::Magisk {
        magisk::clear_patch(ctx, &device, p.mode).await?
    } else if changed {
        let mode = p.mode;
        ctx.daemon
            .update_device(
                device.id,
                Box::new(move |d: &mut Device| {
                    d.root.mode = mode;
                    if mode != RootMode::Adb {
                        d.root.writable_system = false;
                    }
                    d.root.health = RootHealth::Unverified;
                    d.root.verified_at = None;
                    // D29: a root change never resumes a snapshot taken under the old mode.
                    d.launch.force_cold_boot = true;
                }),
            )
            .await?
    } else {
        device
    };

    if !is_running(&device) {
        return Ok(json!({
            "device": device.id,
            "mode": device.root.mode,
            "changed": changed,
            "applied": "next_boot",
            "play_integrity": PLAY_INTEGRITY_NOTICE,
        }));
    }
    ctx.cancel.check()?;
    ctx.report(None, &format!("Applying {} root", mode_label(p.mode)));
    let verification = adb_mode::apply(ctx, &device, p.mode).await?;
    Ok(json!({
        "device": device.id,
        "mode": p.mode,
        "changed": changed,
        "applied": "live",
        "verification": verification,
        "play_integrity": PLAY_INTEGRITY_NOTICE,
    }))
}

fn mode_label(mode: RootMode) -> &'static str {
    match mode {
        RootMode::None => "no",
        RootMode::Adb => "shell (adb)",
        RootMode::Magisk => "full (Magisk)",
    }
}

/// `root.helper.status`: connects to the on-device helper, starting it as
/// root first if nothing of this build answers (ADR-0003).
async fn helper_status(ctx: &CallCtx, selector: &str) -> JidrResult<Value> {
    let device = ctx.daemon.device(selector).await?;
    ensure_running(&device)?;
    let helper = jidr_helper::host::Helper::for_device(ctx, &device).await?;
    Ok(json!({
        "device": device.id,
        "name": device.name,
        "root_mode": device.root.mode,
        "helper": helper.pong,
        "port": helper.port,
    }))
}

/// `root.auto_grant`: toggle the D22 "auto-grant all" flag. Only Full root.
/// Stored on the device; applied live when running, on the next boot otherwise.
async fn auto_grant(ctx: &CallCtx, p: AutoGrantParams) -> JidrResult<Value> {
    let device = ctx.daemon.device(&p.device).await?;
    if device.root.mode != RootMode::Magisk {
        return Err(JidrError::usage(format!(
            "{} isn't Full-root (Magisk); auto-grant applies to Magisk devices only",
            device.name
        )));
    }
    let enabled = p.enabled;
    // Applying it takes `adb root`: refused before it is stored.
    let can_apply = device.image.allows_adb_root();
    if enabled && !can_apply {
        return Err(JidrError::usage(format!(
            "{} images don't allow adb root, which auto-grant needs",
            device.image.tag
        )));
    }
    let device = ctx
        .daemon
        .update_device(
            device.id,
            Box::new(move |d: &mut Device| {
                d.root.auto_grant_all = enabled;
            }),
        )
        .await?;
    if !is_running(&device) {
        return Ok(json!({
            "device": device.id,
            "auto_grant_all": enabled,
            "applied": "next_boot",
        }));
    }
    // Turning it off where it can't be applied leaves nothing to undo.
    if can_apply {
        let adb = verify::device_adb(ctx, &device).await?;
        magisk::auto_grant::apply(&adb, enabled).await?;
    }
    Ok(json!({
        "device": device.id,
        "auto_grant_all": enabled,
        "applied": "live",
    }))
}
