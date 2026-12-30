//! `app.launch` failures, offline: a daemon with the fake backend and a fake
//! `adb`. A real launch is `widgets_emulator.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use jidr_client::Client;
use jidr_core::ErrorCode;
use jidr_daemon::testing::TestDaemon;
use serde_json::json;

#[tokio::test]
async fn launch_tells_a_missing_package_from_one_without_a_launcher() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_with_providers(tmp.path(), vec![jidr_widgets::provider()])
        .await
        .unwrap();
    jidr_testkit::set_rules(
        &d.studio.join("platform-tools/adb"),
        &json!([
            { "args": ["shell", "cmd package resolve-activity*"], "skip_serial": true,
              "stdout": "No activity found\n" },
            { "args": ["shell", "monkey*"], "skip_serial": true,
              "stdout": "** No activities found to run, monkey aborted.\n", "exit": 252 },
            { "args": ["shell", "pm path com.example.service"], "skip_serial": true,
              "stdout": "package:/data/app/base.apk\n" },
            { "args": ["shell", "pm path*"], "skip_serial": true, "exit": 1 },
            { "stdout": "ok\n" }
        ]),
    )
    .unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    c.call("device.create", json!({ "name": "P", "image": "35" }))
        .await
        .unwrap();
    c.run("device.start", json!({ "device": "P" }), |_| {})
        .await
        .unwrap();
    for (package, message) in [
        ("com.example.gone", "com.example.gone is not installed on P"),
        (
            "com.example.service",
            "com.example.service has no launcher activity on P",
        ),
    ] {
        let e = c
            .call("app.launch", json!({ "device": "P", "package": package }))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        assert_eq!(e.message, message);
    }
    d.stop().await;
}
