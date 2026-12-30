//! `snapshot.save` and `load` offline, with the fake backend. Real ones are in
//! `snapshot_emulator.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use jidr_client::Client;
use jidr_daemon::testing::TestDaemon;
use serde_json::json;

/// They go through the backend, which bounds them and keeps the crash watcher
/// from taking an emulator busy with one for a hung one.
#[tokio::test]
async fn saves_and_restores_go_through_the_backend() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_with_providers(tmp.path(), vec![jidr_widgets::provider()])
        .await
        .unwrap();
    // A restore waits until the guest answers.
    jidr_testkit::set_rules(
        &d.studio.join("platform-tools/adb"),
        &json!([
            { "args": ["shell", "echo ok"], "skip_serial": true, "stdout": "ok\n" },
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
    let saved = c
        .run(
            "snapshot.save",
            json!({ "device": "P", "name": "Logged in" }),
            |_| {},
        )
        .await
        .unwrap();
    let saves = d.backend.saves();
    assert_eq!(saves.len(), 1, "{saves:?}");
    assert_eq!(json!(saves[0].1), saved["id"]);
    let list = c
        .call("snapshot.list", json!({ "device": "P" }))
        .await
        .unwrap();
    assert_eq!(list["snapshots"][0]["name"], "Logged in", "{list}");
    c.run(
        "snapshot.load",
        json!({ "device": "P", "name": "Logged in" }),
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(d.backend.loads(), saves);
    d.stop().await;
}
