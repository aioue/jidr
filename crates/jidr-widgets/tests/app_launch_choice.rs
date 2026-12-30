//! `app.launch` of an app with two launcher activities, offline: a daemon with
//! the fake backend and a fake `adb`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::mpsc;

use jidr_client::Client;
use jidr_daemon::testing::TestDaemon;
use serde_json::json;

/// Regression: Android answers `resolve-activity` with its chooser then, and
/// that is what `am start` got.
#[tokio::test]
async fn two_launcher_activities_start_the_apps_first_not_the_chooser() {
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
                reply.out("priority=0\nandroid/com.android.internal.app.ResolverActivity\n");
            } else if line.contains("query-activities") {
                reply.out(
                    "2 activities found:\n  Activity #0:\n    priority=0\n    com.example/.Main\n  \
                     Activity #1:\n    priority=0\n    com.example/.Leaks\n",
                );
            } else if line.contains("am start") {
                let _ = tx.send(line);
                reply.out("Status: ok\nComplete\n");
            } else if line.contains("dumpsys window") {
                reply.out("mCurrentFocus=Window{1 u0 com.example/com.example.Main}\n");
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
        line.contains("com.example/.Main") && !line.contains("Resolver"),
        "{line}"
    );
    d.stop().await;
}
