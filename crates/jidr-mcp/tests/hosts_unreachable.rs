//! MCP with a saved host that can't be reached (D58), on every OS: what
//! `hosts.rs` covers without its fake `ssh` bridge, which needs a Unix socket.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use common::Mcp;
use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_client::ssh::SshOptions;
use jidr_core::JidrPaths;
use jidr_daemon::testing::TestDaemon;
use jidr_mcp::{McpOptions, Targets};
use jidr_testkit::{FakeSsh, install_fake_ssh};
use serde_json::{Value, json};

/// `jidr mcp` on this machine's daemon, with the saved host `down`, whose
/// `ssh` always fails.
async fn mcp_with_a_down_host(root: &std::path::Path) -> (TestDaemon, Mcp) {
    let local = TestDaemon::start(&root.join("local")).await.unwrap();
    let paths = JidrPaths::under(root.join("client"));
    let mut hosts = Hosts::default();
    hosts.add("down", "ssh://me@down.test").unwrap();
    hosts.save(&paths).unwrap();
    let ssh = install_fake_ssh(
        &root.join("bin"),
        FakeSsh::Fail {
            stderr: "ssh: connect to host down.test port 22: Connection refused\n",
        },
    )
    .unwrap();
    let opts = SshOptions {
        program: Some(ssh),
        reconnect_start: Some(Duration::from_millis(50)),
        reconnect_max: Some(Duration::from_millis(200)),
        reconnect_wait: Some(Duration::from_secs(3)),
    };
    let client = Client::connect(&local.paths.endpoint(), "mcp")
        .await
        .unwrap();
    let targets = Targets::all(client, paths, opts);
    let mcp = Mcp::connect_targets(targets, McpOptions::default()).await;
    (local, mcp)
}

#[tokio::test]
async fn hosts_list_has_this_machine_and_the_host_that_is_down() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let (local, mcp) = mcp_with_a_down_host(tmp.path()).await;

    let list = mcp.ok("hosts_list", json!({})).await;
    let [here, down] = list["hosts"].as_array().unwrap().as_slice() else {
        panic!("two hosts: {list}");
    };
    assert_eq!(
        (&here["host"], &here["local"], &here["connected"]),
        (&Value::Null, &json!(true), &json!(true)),
        "{here}"
    );
    assert!(here["budget"]["free_mb"].is_u64(), "{here}");
    assert_eq!(
        (&down["host"], &down["local"], &down["connected"]),
        (&json!("down"), &json!(false), &json!(false)),
        "{down}"
    );
    assert_eq!(down["error"]["data"]["host"], "down", "{down}");
    assert!(down.get("budget").is_none(), "{down}");

    drop(mcp);
    local.stop().await;
}

#[tokio::test]
async fn calls_reach_this_machine_and_name_the_host_that_is_down() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let (local, mcp) = mcp_with_a_down_host(tmp.path()).await;

    mcp.ok(
        "command_run",
        json!({ "command": "device.create", "params": { "name": "Here", "image": "35" } }),
    )
    .await;
    for args in [
        json!({ "command": "device.details", "params": { "device": "Here" } }),
        json!({ "command": "device.details", "host": "local", "params": { "device": "Here" } }),
    ] {
        let d = mcp.ok("command_run", args.clone()).await;
        assert_eq!(d["device"]["name"], "Here", "{args}: {d}");
    }

    // The host's own failure, by prefix and by param; this machine still answers.
    for args in [
        json!({ "command": "device.details", "params": { "device": "down/Here" } }),
        json!({ "command": "device.list", "host": "down" }),
    ] {
        let e = mcp.err("command_run", args.clone()).await;
        assert_eq!(
            (&e["data"]["host"], &e["data"]["ssh"]),
            (&json!("down"), &json!("unreachable")),
            "{args}: {e}"
        );
    }
    mcp.ok("command_run", json!({ "command": "device.list" }))
        .await;

    // Calls that name no host they could go to.
    for (args, says) in [
        (
            json!({ "command": "device.details", "host": "local", "params": { "device": "down/Here" } }),
            "host local conflicts with down/",
        ),
        (
            json!({ "command": "device.list", "host": "any" }),
            "pool_get and simulator_lease",
        ),
        (
            json!({ "command": "device.details", "params": { "device": "down:Here" } }),
            "down/Here",
        ),
    ] {
        let e = mcp.err("command_run", args.clone()).await;
        assert_eq!(e["code"], "usage", "{args}: {e}");
        let msg = e["message"].as_str().unwrap();
        assert!(msg.contains(says), "{args}: {msg}");
    }

    drop(mcp);
    local.stop().await;
}
