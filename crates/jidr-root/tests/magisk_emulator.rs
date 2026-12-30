//! Phase 9d acceptance on a real emulator: none → magisk (full setup) → none,
//! with `su -c id` = uid 0 in magisk mode and the shared SDK ramdisk hash
//! unchanged at the end.
//!
//! The image comes from `JIDR_TEST_IMAGE` (default: API 31 `google_apis` for
//! the host ABI) in `JIDR_TEST_SDK` (default: Android Studio's SDK, opened
//! read-only). Magisk is the pinned release, downloaded at runtime (or a local
//! APK via `JIDR_TEST_MAGISK`). The AVD lives in a temp Jidr home.
#![cfg(feature = "emulator")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{call, emulator_daemon, magisk_params, test_image};
use jidr_adb::Adb;
use jidr_backend::testing::{AvdGuard, kill_orphans, unique_avd};
use jidr_core::RootMode;
use jidr_core::provider::{CallCtx, DaemonContext};
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn magisk_root_cycle_none_magisk_none() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = emulator_daemon(tmp.path());
    let ctx = CallCtx::new(daemon.state().clone());
    let state = daemon.state().clone();
    let image = test_image();
    println!("image: {image}");
    kill_orphans("root-magisk");
    let name = unique_avd("root-magisk");

    call(
        &daemon,
        &ctx,
        "device.create",
        json!({ "name": name, "image": image, "profile": "small-phone-5", "root_mode": "none" }),
    )
    .await;
    let device = state.device(&name).await.unwrap();
    let _guard = AvdGuard::new(&device.avd);
    // The pristine ramdisk Jidr must never touch (D3).
    let pristine = device
        .sdk_root
        .join(device.image.sysdir())
        .join("ramdisk.img");
    let before = jidr_sdk::cache::sha256_file(&pristine).unwrap();

    // An optional local APK avoids the runtime download (offline tests).
    let params = magisk_params(&daemon, &ctx, &name).await;

    // 1. none → magisk: the full setup (patch, cold boot, app, env, grant).
    let r = call(&daemon, &ctx, "root.set", params).await;
    assert_eq!(r["mode"], "magisk", "{r}");
    assert_eq!(r["verification"]["uid"], 0, "{r}");
    assert_eq!(r["verification"]["command"], "su -c id");

    let d = state.device(&name).await.unwrap();
    assert_eq!(d.root.mode, RootMode::Magisk);
    assert!(d.root.magisk_version.is_some());

    // 2. The shared SDK ramdisk is byte-identical.
    assert_eq!(jidr_sdk::cache::sha256_file(&pristine).unwrap(), before);

    let info = state.connect_info(d.id).await.unwrap();
    let adb = Adb::new(info.adb_path).device(info.adb_serial);

    // 2a. #78: the new device's first boot saved the emulator's Wi-Fi network
    // and the setup's cold boots kept it.
    let networks = adb.shell("cmd wifi list-networks").await.unwrap();
    assert!(
        networks.contains("AndroidWifi"),
        "AndroidWifi is still saved: {networks}"
    );

    // 2b. auto-grant all (D22/G15): on → Magisk's setting reads "grant", off → "prompt".
    let prefs =
        "/data/user_de/0/com.topjohnwu.magisk/shared_prefs/com.topjohnwu.magisk_preferences.xml";

    let r = call(
        &daemon,
        &ctx,
        "root.auto_grant",
        json!({ "device": name, "enabled": true }),
    )
    .await;
    assert_eq!(r["applied"], "live", "{r}");
    let out = adb.shell(&format!("su -c 'cat {prefs}'")).await.unwrap();
    assert!(
        out.contains("su_auto_response\">2</string>"),
        "Magisk auto-grants every app: {out}"
    );

    let r = call(
        &daemon,
        &ctx,
        "root.auto_grant",
        json!({ "device": name, "enabled": false }),
    )
    .await;
    assert_eq!(r["applied"], "live", "{r}");
    let out = adb.shell(&format!("su -c 'cat {prefs}'")).await.unwrap();
    assert!(
        out.contains("su_auto_response\">0</string>"),
        "Magisk is back to the prompt: {out}"
    );

    // 3. magisk → none: revert deletes the patched copy and cold-boots.
    let r = call(
        &daemon,
        &ctx,
        "root.set",
        json!({ "device": name, "mode": "none" }),
    )
    .await;
    assert_eq!(r["applied"], "live", "{r}");
    assert_ne!(r["verification"]["uid"], 0, "{r}");
    let d = state.device(&name).await.unwrap();
    assert_eq!(d.root.mode, RootMode::None);
    assert!(d.root.patched_ramdisk_path.is_none());

    call(&daemon, &ctx, "device.stop", json!({ "device": name })).await;
    call(&daemon, &ctx, "device.delete", json!({ "device": name })).await;
}
