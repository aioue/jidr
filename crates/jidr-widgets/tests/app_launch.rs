//! `app.launch` offline: a daemon with the fake backend and a fake `adb`. A
//! real launch is `widgets_emulator.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::mpsc;

use jidr_client::Client;
use jidr_daemon::testing::TestDaemon;
use serde_json::json;

/// Regression: the component went into the device's shell without quotes, so
/// `$Launcher` was read as a variable and left out.
#[tokio::test]
async fn a_nested_launcher_class_reaches_am_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_with_providers(tmp.path(), vec![jidr_widgets::provider()])
        .await
        .unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    c.call("device.create", json!({ "name": "P", "image": "35" }))
        .await
        .unwrap();
    c.run("device.start", json!({ "device": "P" }), |_| {})
        .await
        .unwrap();
    let (tx, started) = mpsc::channel();
    jidr_testkit::install_fake_fn(
        &d.studio.join("platform-tools"),
        "adb",
        move |call, reply| {
            let line = call.line();
            if line.contains("resolve-activity") {
                reply.out("priority=0\ncom.example/com.example.Main$Launcher\n");
            } else if line.contains("am start") {
                let _ = tx.send(line);
                reply.out("Status: ok\nComplete\n");
            } else if line.contains("dumpsys window") {
                reply.out("mCurrentFocus=Window{1 u0 com.example/com.example.Main$Launcher}\n");
            }
            0
        },
    )
    .unwrap();
    c.call(
        "app.launch",
        json!({ "device": "P", "package": "com.example" }),
    )
    .await
    .unwrap();
    let line = started.try_recv().unwrap();
    assert!(
        line.contains("am start -W -n 'com.example/com.example.Main$Launcher'"),
        "{line}"
    );
    d.stop().await;
}
