//! Offline tests of Magisk mode: the patched ramdisk, the full `root.set
//! magisk` flow, revert, re-patch, the SDK hash staying untouched, and
//! `root.module.install` refusal on non-Magisk devices.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::{Env, to_magisk};
use jidr_core::provider::DaemonContext as _;
use jidr_core::{ErrorCode, RootHealth, RootMode};
use jidr_root::{MagiskPin, RootProvider};
use serde_json::json;

#[tokio::test]
async fn magisk_flow_roots_and_verifies_a_device() {
    let env = Env::start().await;
    env.create("phone", "35:google_apis", None).await;

    let r = to_magisk(&env, "phone").await;
    assert_eq!(r["mode"], "magisk");
    assert_eq!(r["changed"], true);
    assert_eq!(r["applied"], "live");
    assert_eq!(r["verification"]["uid"], 0, "{r}");
    assert_eq!(r["verification"]["command"], "su -c id");
    // The fake adb prints `magisk -v` as `30.7:MAGISK:R`; only the version is kept.
    assert_eq!(r["verification"]["magisk_version"], "30.7");
    assert_eq!(r["magisk_version"], "30.7");
    assert!(
        r["play_integrity"]
            .as_str()
            .unwrap()
            .contains("Play Integrity")
    );

    let d = env.device("phone").await;
    assert_eq!(d.root.mode, RootMode::Magisk);
    assert_eq!(
        d.root.magisk_version.as_deref(),
        Some(common::MAGISK_VERSION)
    );
    assert!(d.root.patched_ramdisk_path.is_some());
    assert!(d.launch.ramdisk.is_some());
    assert!(env.su_granted(), "the shell su was granted");

    let status = env
        .call("root.status", json!({ "device": "phone" }))
        .await
        .unwrap();
    assert_eq!(status["root"]["mode"], "magisk");
    assert_eq!(status["root"]["health"], "ok");
    assert!(
        status["play_integrity"]
            .as_str()
            .unwrap()
            .contains("Play Integrity")
    );
}

#[tokio::test]
async fn a_shell_su_that_hangs_after_the_grant_gets_one_more_cold_boot() {
    // Regression (2026-11-03, API 35): steps 1–4 passed, then verify failed
    // with "su -c id timed out after 20 s" while magiskd ran; only a cold
    // boot and a new grant ("Try again") fixed it. The setup now does that
    // itself.
    let env = Env::start_with(Arc::new(RootProvider::with_su_settle(
        Duration::from_millis(300),
    )))
    .await;
    env.create("phone", "35:google_apis", None).await;
    env.stick_su();

    let r = to_magisk(&env, "phone").await;
    assert_eq!(r["verification"]["uid"], 0, "{r}");
    assert_eq!(
        env.adb_count("grant-writes"),
        2,
        "granted again after the cold boot"
    );
    assert_eq!(
        env.backend.launches().len(),
        3,
        "patched boot, reboot, and one recovery cold boot"
    );
    assert_eq!(env.device("phone").await.root.health, RootHealth::Ok);
}

#[tokio::test]
async fn a_healthy_setup_cold_boots_twice_and_grants_once() {
    let env = Env::start().await;
    env.create("phone", "35:google_apis", None).await;
    to_magisk(&env, "phone").await;
    assert_eq!(env.adb_count("grant-writes"), 1);
    assert_eq!(env.backend.launches().len(), 2);
}

#[tokio::test]
async fn cold_boots_shut_android_down_first() {
    // Regression (#78): a new device lost the `AndroidWifi` network its first
    // boot adds. Wi-Fi saves it 10 s later, and the setup stopped the
    // emulator (which skips Android's shutdown) and cold-booted before that.
    let env = Env::start().await;
    let d = env.create("phone", "35:google_apis", None).await;
    env.call("device.start", json!({ "device": "phone" }))
        .await
        .unwrap();
    to_magisk(&env, "phone").await;
    assert_eq!(
        env.adb_count("shutdowns"),
        2,
        "before the patched boot and the reboot"
    );
    assert_eq!(env.backend.power_offs(), vec![d.avd.clone(), d.avd.clone()]);
    assert_eq!(
        env.backend.unsaved_stops(),
        vec![d.avd.clone(), d.avd],
        "no quick-boot save before a cold boot"
    );
}

#[tokio::test]
async fn sdk_ramdisk_hash_is_unchanged_by_magisk() {
    let env = Env::start().await;
    env.create("phone", "35:google_apis", None).await;
    let before = env.pristine_sha256();
    to_magisk(&env, "phone").await;
    assert_eq!(
        env.pristine_sha256(),
        before,
        "the shared SDK image is untouched"
    );
}

#[tokio::test]
async fn re_patch_when_the_pristine_image_changes() {
    let env = Env::start().await;
    env.create("phone", "35:google_apis", None).await;
    to_magisk(&env, "phone").await;

    let d = env.device("phone").await;
    let patched = env.patched_ramdisk(&d);
    let first = std::fs::read(&patched).unwrap();

    // Simulate an image update: the pristine ramdisk gains an entry.
    let image = jidr_daemon::testing::fake_image();
    let pristine = env.studio.join(image.sysdir()).join("ramdisk.img");
    let mut a = jidr_cpio::Archive::new();
    a.insert(jidr_cpio::Entry::file(
        "init",
        0o750,
        b"#!stock init".to_vec(),
    ));
    a.insert(jidr_cpio::Entry::file("extra", 0o644, b"new".to_vec()));
    let ramdisk = jidr_cpio::Ramdisk {
        segments: vec![jidr_cpio::Segment {
            compression: jidr_cpio::Compression::None,
            archive: a,
        }],
        trailing: Vec::new(),
    };
    std::fs::write(&pristine, ramdisk.to_bytes().unwrap()).unwrap();

    // Re-patch: the patched copy is rebuilt from the new pristine.
    to_magisk(&env, "phone").await;
    let second = std::fs::read(&patched).unwrap();
    assert_ne!(first, second, "the patched ramdisk was rebuilt");
    let d = env.device("phone").await;
    assert_eq!(
        d.root.magisk_version.as_deref(),
        Some(common::MAGISK_VERSION)
    );
}

/// Imports `apk` into the cache and returns a pin naming it.
async fn release(env: &Env, apk: &Path, version: &str) -> MagiskPin {
    let entry = env
        .call("cache.import", json!({ "path": apk }))
        .await
        .unwrap();
    MagiskPin {
        version: version.into(),
        url: "file:///unused".into(),
        sha256: entry["sha256"].as_str().unwrap().into(),
        license: "GPL-3.0-only".into(),
        source: "test".into(),
    }
}

/// An `Env` whose boot hook pins 30.7, then the earlier 30.6, both cached,
/// and the earlier one. `files` writes the APKs: the pins need their hashes
/// before the `Env` with those pins exists.
async fn pinned_env(files: &Env) -> (Env, MagiskPin) {
    let apks = [
        ("30.7", files.apk_of("30.7")),
        ("30.6", files.apk_of("30.6")),
    ];
    let mut pins = Vec::new();
    for (version, apk) in &apks {
        pins.push(release(files, apk, version).await);
    }
    let env = Env::start_with(Arc::new(RootProvider::with_pins(pins.clone()))).await;
    for (version, apk) in &apks {
        release(&env, apk, version).await;
    }
    (env, pins.remove(1))
}

async fn set_magisk(env: &Env, sha256: &str) {
    env.call(
        "root.set",
        json!({ "device": "phone", "mode": "magisk", "magisk_sha256": sha256 }),
    )
    .await
    .unwrap();
}

fn patched_name(d: &jidr_core::Device) -> String {
    let path = d.launch.ramdisk.as_ref().unwrap();
    path.file_name().unwrap().to_string_lossy().into_owned()
}

#[tokio::test]
async fn the_boot_hook_keeps_a_magisk_apk_the_user_chose() {
    let files = Env::start().await;
    let (env, _) = pinned_env(&files).await;
    env.create("phone", "35:google_apis", None).await;
    let chosen = release(&env, &files.apk_of("28.1"), "28.1").await;
    set_magisk(&env, &chosen.sha256).await;

    let d = env.device("phone").await;
    assert_eq!(patched_name(&d), "ramdisk.magisk-28.1.img");
}

/// The advice after a data reset is `root set <name> magisk`: it must not
/// swap the Magisk the user chose for the pinned one.
#[tokio::test]
async fn setting_full_root_up_again_keeps_a_magisk_apk_the_user_chose() {
    let files = Env::start().await;
    let (env, _) = pinned_env(&files).await;
    env.create("phone", "35:google_apis", None).await;
    let chosen = release(&env, &files.apk_of("28.1"), "28.1").await;
    set_magisk(&env, &chosen.sha256).await;
    env.call("device.reset", json!({ "device": "phone" }))
        .await
        .unwrap();
    let again = || env.call("root.set", json!({ "device": "phone", "mode": "magisk" }));

    again().await.unwrap();
    let d = env.device("phone").await;
    assert_eq!(patched_name(&d), "ramdisk.magisk-28.1.img");
    assert_eq!(d.root.magisk_version.as_deref(), Some("28.1"));

    // No longer cached: it says so, and the device stays as it is.
    let downloads = env.daemon.state().paths().downloads();
    let cached = jidr_sdk::DownloadCache::new(downloads)
        .get(&chosen.sha256)
        .unwrap();
    std::fs::remove_file(cached.unwrap()).unwrap();
    let e = again().await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage);
    assert!(e.message.contains("--magisk <apk>"), "{e}");
    let d = env.device("phone").await;
    assert_eq!(patched_name(&d), "ramdisk.magisk-28.1.img");
    assert_eq!(d.root.health, RootHealth::Ok);

    // Leaving Full root lets go of the choice.
    env.call("root.set", json!({ "device": "phone", "mode": "none" }))
        .await
        .unwrap();
    again().await.unwrap();
    let d = env.device("phone").await;
    assert_eq!(patched_name(&d), "ramdisk.magisk-30.7.img");
}

#[tokio::test]
async fn the_boot_hook_updates_a_device_from_an_earlier_pin() {
    let files = Env::start().await;
    let (env, earlier) = pinned_env(&files).await;
    env.create("phone", "35:google_apis", None).await;
    set_magisk(&env, &earlier.sha256).await;

    // The first of the setup's boots already patches for the second.
    let d = env.device("phone").await;
    assert_eq!(patched_name(&d), "ramdisk.magisk-30.7.img");
}

#[tokio::test]
async fn a_reset_leaves_full_root_unverified_and_says_to_set_it_up_again() {
    let env = Env::start().await;
    env.create("phone", "35:google_apis", None).await;
    to_magisk(&env, "phone").await;
    let status = env
        .call("root.status", json!({ "device": "phone" }))
        .await
        .unwrap();
    assert!(status.get("note").is_none(), "{status}");

    env.call("device.reset", json!({ "device": "phone" }))
        .await
        .unwrap();

    let status = env
        .call("root.status", json!({ "device": "phone" }))
        .await
        .unwrap();
    assert_eq!(status["root"]["health"], "unverified", "{status}");
    assert!(
        status["note"]
            .as_str()
            .unwrap()
            .contains("jidr root set \"phone\" magisk"),
        "{status}"
    );
}

#[tokio::test]
async fn revert_deletes_the_patched_file_and_clears_launch() {
    let env = Env::start().await;
    env.create("phone", "35:google_apis", None).await;
    to_magisk(&env, "phone").await;

    let d = env.device("phone").await;
    let patched = env.patched_ramdisk(&d);
    assert!(patched.exists());

    let r = env
        .call("root.set", json!({ "device": "phone", "mode": "none" }))
        .await
        .unwrap();
    assert_eq!(r["applied"], "live");
    assert_eq!(r["verification"]["uid"], 2000, "back to the non-root shell");

    let d = env.device("phone").await;
    assert_eq!(d.root.mode, RootMode::None);
    assert!(d.root.patched_ramdisk_path.is_none());
    assert!(d.launch.ramdisk.is_none(), "launch.ramdisk cleared");
    assert!(!patched.exists(), "the patched file was deleted");
    // The provenance sidecar is deleted together with the patched file.
    assert!(!env.patched_ramdisk(&d).with_extension("img.json").exists());
}

#[tokio::test]
async fn module_install_refuses_non_magisk_devices() {
    let env = Env::start().await;
    env.create("phone", "35:google_apis", Some("adb")).await;
    env.call("device.start", json!({ "device": "phone" }))
        .await
        .unwrap();

    let err = env
        .call(
            "root.module.install",
            json!({ "device": "phone", "path": "module.zip" }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Usage);
    assert!(err.message.contains("Magisk"), "{err}");
}

#[tokio::test]
async fn module_install_command_is_destructive_and_locked() {
    let env = Env::start().await;
    let (_, spec) = env.daemon.registry().get("root.module.install").unwrap();
    assert!(spec.destructive, "D35: destructive for MCP");
    assert!(spec.locks_device);
    assert!(spec.long_running);
    // The magisk override is an optional param of root.set (D30, offline).
    let (_, set) = env.daemon.registry().get("root.set").unwrap();
    let schema = set.params.to_string();
    assert!(schema.contains("magisk_sha256"), "{schema}");
}
