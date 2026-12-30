//! `snapshot.save` offline, with the fake backend. A real save is
//! `snapshot_emulator.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use jidr_client::Client;
use jidr_daemon::testing::TestDaemon;
use serde_json::json;

/// The save goes through the backend, which bounds it and keeps the crash
/// watcher from taking an emulator busy saving for a hung one.
#[tokio::test]
async fn a_save_goes_through_the_backend() {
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
    d.stop().await;
}
