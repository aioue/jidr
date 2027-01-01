//! MCP tools against the fake daemon: tool list, generic commands, D5
//! policy, and the device tools' path through the daemon (D53).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use base64::Engine;
use common::Mcp;
use jidr_daemon::testing::TestDaemon;
use jidr_mcp::McpOptions;
use rmcp::model::ContentBlock;
use serde_json::{Value, json};

async fn setup(opts: McpOptions) -> (tempfile::TempDir, TestDaemon, jidr_client::Client, Mcp) {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let human = jidr_client::Client::connect(&d.paths.endpoint(), "test")
        .await
        .unwrap();
    let agent = jidr_client::Client::connect(&d.paths.endpoint(), "mcp")
        .await
        .unwrap();
    let mcp = Mcp::connect(agent, opts).await;
    (tmp, d, human, mcp)
}

#[tokio::test]
async fn tools_are_listed_with_annotations() {
    let (_t, d, _h, mcp) = setup(McpOptions::default()).await;
    let tools = mcp.tools().await;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for want in [
        "command_list",
        "command_run",
        "jobs_list",
        "jobs_wait",
        "jobs_cancel",
        "screenshot",
        "tap",
        "swipe",
        "type_text",
        "press_key",
        "ui_dump",
        "logcat_tail",
        "proxy_set",
        "proxy_clear",
        "ca_cert_install",
        "simulator_lease",
        "simulator_release",
    ] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    for t in &tools {
        let a = t
            .annotations
            .as_ref()
            .unwrap_or_else(|| panic!("{} has no annotations", t.name));
        assert!(
            a.read_only_hint.is_some()
                && a.destructive_hint.is_some()
                && a.open_world_hint.is_some(),
            "{}",
            t.name
        );
        assert_eq!(
            t.input_schema.get("type"),
            Some(&json!("object")),
            "{}",
            t.name
        );
        assert!(t.description.as_ref().is_some_and(|d| d.len() > 10));
    }
    let shot = tools.iter().find(|t| t.name == "screenshot").unwrap();
    assert_eq!(
        shot.annotations.as_ref().unwrap().read_only_hint,
        Some(true)
    );
    d.stop().await;
}

#[tokio::test]
async fn generic_commands_and_jobs() {
    let (_t, d, _h, mcp) = setup(McpOptions::default()).await;
    let list = mcp
        .call("command_list", json!({ "prefix": "device." }))
        .await;
    let list = common::text(&list);
    let (head, cmds) = list.split_once('\n').unwrap();
    assert!(head.contains("`prefix` or `query`"), "{head}");
    assert!(cmds.lines().all(|c| c.starts_with("device.")), "{cmds}");
    assert!(
        cmds.lines()
            .any(|c| c.starts_with("device.start: ") && c.contains("[job")),
        "{cmds}"
    );

    let created = mcp
        .ok(
            "command_run",
            json!({ "command": "device.create", "params": { "name": "Bot", "image": "35" } }),
        )
        .await;
    assert_eq!(
        created["agent_owned"], true,
        "devices an agent creates are its own (D5)"
    );
    let started = mcp
        .ok(
            "command_run",
            json!({ "command": "device.start", "params": { "device": "Bot" } }),
        )
        .await;
    assert_eq!(started["status"]["state"], "running", "jobs are waited for");
    let logs = mcp
        .call("logcat_tail", json!({ "device": "Bot", "lines": 5 }))
        .await;
    assert!(common::text(&logs).contains("hello"));

    // A job still running at the timeout comes back as a job.
    let _gate = d.backend.gate_starts();
    mcp.ok(
        "command_run",
        json!({ "command": "device.stop", "params": { "device": "Bot" } }),
    )
    .await;
    let pending = mcp
        .ok(
            "command_run",
            json!({ "command": "device.start", "params": { "device": "Bot" }, "timeout_s": 1 }),
        )
        .await;
    assert_eq!(pending["pending"], true);
    let jobs = mcp.ok("jobs_list", json!({})).await;
    let job = jobs["jobs"][0]["id"].as_str().unwrap().to_string();
    mcp.ok("jobs_cancel", json!({ "job": job })).await;

    // Errors are tool results with a code the agent can act on.
    let e = mcp
        .err(
            "command_run",
            json!({ "command": "device.start", "params": { "device": "nope" } }),
        )
        .await;
    assert_eq!(e["code"], "not_found");
    let e = mcp
        .err(
            "command_run",
            json!({ "command": "device.start", "params": { "devise": "Bot" } }),
        )
        .await;
    assert_eq!(e["code"], "usage");
    let e = mcp
        .err("command_run", json!({ "command": "nope.nope" }))
        .await;
    assert!(e["message"].as_str().unwrap().contains("command_list"));
    for blocked in [
        "daemon.shutdown",
        "events.subscribe",
        "logcat.follow",
        "hello",
    ] {
        let e = mcp.err("command_run", json!({ "command": blocked })).await;
        assert!(
            e["message"].as_str().unwrap().contains("can't be called"),
            "{blocked}"
        );
    }
    let e = mcp.err("tap", json!({ "device": "Bot", "x": 1 })).await;
    assert_eq!(e["code"], "usage", "missing y");
    let e = mcp.err("proxy_set", json!({ "device": "Bot" })).await;
    assert_eq!(e["code"], "usage", "missing port");
    let e = mcp.err("ca_cert_install", json!({ "device": "Bot" })).await;
    assert_eq!(e["code"], "usage", "missing path");
    d.stop().await;
}

/// The whole list is for finding a command; its params come with the few that
/// match. The list with every schema was 159 kB, some 40,000 tokens.
#[tokio::test]
async fn command_list_starts_short() {
    let (_t, d, _h, mcp) = setup(McpOptions::default()).await;
    let list = async |args: Value| common::text(&mcp.call("command_list", args).await);

    let all = list(json!({})).await;
    assert!(all.lines().count() > 100, "{all}");
    assert!(all.len() < 25_000, "{} bytes", all.len());
    assert!(!all.contains("\n  "), "no params yet: {all}");

    let start = list(json!({ "prefix": "device.start" })).await;
    assert!(start.starts_with("device.start: "), "{start}");
    assert!(start.contains("\n  device string"), "{start}");
    assert!(
        start.contains("\n  cold_boot? boolean = false: "),
        "{start}"
    );

    let install = list(json!({ "query": "INSTALL apk" })).await;
    assert!(install.contains("file.install: "), "{install}");
    assert!(install.contains("(a file it reads)"), "{install}");
    let none = list(json!({ "query": "frobnicate" })).await;
    assert!(
        none.starts_with("No command matches") && none.contains("device"),
        "{none}"
    );
    d.stop().await;
}

/// `command_run` answers with the fields asked for, and its errors with what
/// the next call needs.
#[tokio::test]
async fn command_run_says_what_is_needed_and_no_more() {
    let (_t, d, _h, mcp) = setup(McpOptions::default()).await;
    let run = |args: Value| mcp.call("command_run", args);
    for name in ["A", "B"] {
        run(json!({ "command": "device.create", "params": { "name": name, "image": "35" } })).await;
    }
    let r = run(json!({ "command": "device.list", "fields": ["name", "status.state"] })).await;
    assert_eq!(
        common::text(&r),
        r#"[{"name":"A","status":{"state":"stopped"}},{"name":"B","status":{"state":"stopped"}}]"#
    );
    assert_eq!(r.structured_content, None, "once, not twice");

    let e = common::text(&run(json!({ "command": "device.boot" })).await);
    assert!(
        e.contains("did you mean ") && e.contains(r#"{prefix: "device."}"#),
        "{e}"
    );
    let e = run(json!({ "command": "device.start", "params": { "devise": "A" } })).await;
    let e = common::text(&e);
    assert!(
        e.contains("unknown field `devise`") && e.contains("\n  device string"),
        "{e}"
    );
    // The policy's `data` is in the text, which is all some clients show.
    let e =
        run(json!({ "command": "physical.shell", "params": { "device": "x", "command": "ls" } }))
            .await;
    let e = common::text(&e);
    assert!(e.contains(r#"data: {"policy":"D5""#), "{e}");
    d.stop().await;
}

/// A tool with an output schema keeps to it, and the other way round: only
/// those send structured content. Clients refuse an answer that doesn't fit.
#[tokio::test]
async fn structured_answers_match_their_schemas() {
    let (_t, d, human, mcp) = setup(McpOptions::default()).await;
    phone_adb(&d.studio.join("platform-tools"), phone_screen_png());
    human
        .call("device.create", json!({ "name": "Seed", "image": "35" }))
        .await
        .unwrap();
    let phone = "R5CT1234ABC";
    let tools = mcp.tools().await;
    for (name, args) in [
        ("hosts_list", json!({})),
        ("jobs_list", json!({})),
        ("command_run", json!({ "command": "device.list" })),
        ("command_list", json!({})),
        ("screenshot", json!({ "device": phone })),
        ("tap", json!({ "device": phone, "x": 1, "y": 2 })),
        (
            "swipe",
            json!({ "device": phone, "x1": 1, "y1": 2, "x2": 3, "y2": 4 }),
        ),
        ("type_text", json!({ "device": phone, "text": "hi" })),
        ("press_key", json!({ "device": phone, "key": "GoHome" })),
    ] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        let r = mcp.call(name, args).await;
        assert_ne!(r.is_error, Some(true), "{name}: {}", common::text(&r));
        assert_eq!(
            r.structured_content.is_some(),
            tool.output_schema.is_some(),
            "{name}"
        );
        if let (Some(v), Some(schema)) = (&r.structured_content, &tool.output_schema) {
            fits(v, &json!(schema), name);
        }
    }
    d.stop().await;
}

/// Checks `v` against the parts of JSON Schema the output schemas use.
fn fits(v: &Value, schema: &Value, at: &str) {
    let is = |t: &Value| match t.as_str().unwrap() {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "integer" => v.is_u64() || v.is_i64(),
        "null" => v.is_null(),
        other => panic!("{at}: unknown type {other}"),
    };
    match &schema["type"] {
        Value::Null => {}
        Value::Array(types) => assert!(types.iter().any(is), "{at}: {v}"),
        one => assert!(is(one), "{at}: {v} isn't {one}"),
    }
    for name in schema["required"].as_array().into_iter().flatten() {
        assert!(v.get(name.as_str().unwrap()).is_some(), "{at}.{name}: {v}");
    }
    for (name, s) in schema["properties"].as_object().into_iter().flatten() {
        if let Some(v) = v.get(name) {
            fits(v, s, &format!("{at}.{name}"));
        }
    }
    for item in v.as_array().into_iter().flatten() {
        fits(item, &schema["items"], at);
    }
}

#[tokio::test]
async fn destructive_policy_d5() {
    let (_t, d, human, mcp) = setup(McpOptions::default()).await;
    // A device the user made: the agent may use it but not destroy it.
    human
        .call("device.create", json!({ "name": "Users", "image": "35" }))
        .await
        .unwrap();
    mcp.ok(
        "command_run",
        json!({ "command": "device.start", "params": { "device": "Users" } }),
    )
    .await;
    mcp.ok(
        "command_run",
        json!({ "command": "device.stop", "params": { "device": "Users" } }),
    )
    .await;
    for cmd in ["device.delete", "device.reset"] {
        let e = mcp
            .err(
                "command_run",
                json!({ "command": cmd, "params": { "device": "Users" } }),
            )
            .await;
        assert_eq!(e["data"]["policy"], "D5", "{cmd}: {e}");
    }
    // Its own device: allowed.
    mcp.ok(
        "command_run",
        json!({ "command": "device.create", "params": { "name": "Mine", "image": "35" } }),
    )
    .await;
    mcp.ok(
        "command_run",
        json!({ "command": "device.delete", "params": { "device": "Mine" } }),
    )
    .await;
    // Explicitly not agent-owned → refused even though the agent made it.
    mcp.ok("command_run", json!({ "command": "device.create", "params": { "name": "Shared", "image": "35", "agent_owned": false } })).await;
    mcp.err(
        "command_run",
        json!({ "command": "device.delete", "params": { "device": "Shared" } }),
    )
    .await;
    d.stop().await;

    // With --allow-destructive, anything goes.
    let (_t, d, human, mcp) = setup(McpOptions {
        allow_destructive: true,
    })
    .await;
    human
        .call("device.create", json!({ "name": "Users", "image": "35" }))
        .await
        .unwrap();
    mcp.ok(
        "command_run",
        json!({ "command": "device.delete", "params": { "device": "Users" } }),
    )
    .await;
    d.stop().await;
}

/// Regression: an agent could mark the user's device agent-owned with
/// `device.edit` and then delete it.
#[tokio::test]
async fn only_the_user_marks_a_device_agent_owned() {
    let (_t, d, human, mcp) = setup(McpOptions::default()).await;
    human
        .call("device.create", json!({ "name": "Users", "image": "35" }))
        .await
        .unwrap();
    let edit = |params| json!({ "command": "device.edit", "params": params });
    let e = mcp
        .err(
            "command_run",
            edit(json!({ "device": "Users", "agent_owned": true })),
        )
        .await;
    assert_eq!(e["data"]["policy"], "D5", "{e}");
    let message = e["message"].as_str().unwrap();
    assert!(message.contains("the user has to"), "{e}");
    assert!(message.contains("--agent-owned true"), "{e}");
    mcp.err(
        "command_run",
        json!({ "command": "device.delete", "params": { "device": "Users" } }),
    )
    .await;

    // Every other edit still works.
    let renamed = mcp
        .ok(
            "command_run",
            edit(json!({ "device": "Users", "name": "Renamed", "agent_owned": null })),
        )
        .await;
    assert_eq!(renamed["name"], "Renamed");
    assert_eq!(renamed["agent_owned"], false);

    // Marked by the user, the agent may delete it.
    human
        .call(
            "device.edit",
            json!({ "device": "Renamed", "agent_owned": true }),
        )
        .await
        .unwrap();
    mcp.ok(
        "command_run",
        json!({ "command": "device.delete", "params": { "device": "Renamed" } }),
    )
    .await;
    d.stop().await;

    let (_t, d, human, mcp) = setup(McpOptions {
        allow_destructive: true,
    })
    .await;
    human
        .call("device.create", json!({ "name": "Users", "image": "35" }))
        .await
        .unwrap();
    let marked = mcp
        .ok(
            "command_run",
            edit(json!({ "device": "Users", "agent_owned": true })),
        )
        .await;
    assert_eq!(marked["agent_owned"], true);
    d.stop().await;
}

/// Regression: a `logcat_tail` filter could be a logcat option.
#[tokio::test]
async fn logcat_tail_refuses_options_as_filters() {
    let (_t, d, human, mcp) = setup(McpOptions::default()).await;
    human
        .call("device.create", json!({ "name": "P", "image": "35" }))
        .await
        .unwrap();
    mcp.ok(
        "command_run",
        json!({ "command": "device.start", "params": { "device": "P" } }),
    )
    .await;
    let e = mcp
        .err(
            "logcat_tail",
            json!({ "device": "P", "filter": ["-f/sdcard/v.txt"] }),
        )
        .await;
    assert_eq!(e["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("-f/sdcard/v.txt"));
    d.stop().await;
}

/// An agent can't open the TLS listener (D57) without `--allow-destructive`,
/// even naming a device it owns.
#[tokio::test]
async fn server_commands_need_allow_destructive() {
    let (_t, d, _human, mcp) = setup(McpOptions::default()).await;
    mcp.ok(
        "command_run",
        json!({ "command": "device.create", "params": { "name": "Mine", "image": "35" } }),
    )
    .await;
    for params in [
        json!({ "addr": "127.0.0.1:0" }),
        json!({ "device": "Mine", "addr": "127.0.0.1:0" }),
    ] {
        let e = mcp
            .err(
                "command_run",
                json!({ "command": "server.listen", "params": params }),
            )
            .await;
        assert_eq!(e["data"]["policy"], "D5", "{e}");
        assert!(
            e["message"]
                .as_str()
                .unwrap()
                .contains("--allow-destructive"),
            "{e}"
        );
    }
    d.stop().await;

    // With --allow-destructive the daemon answers (this one isn't a server).
    let (_t, d, _human, mcp) = setup(McpOptions {
        allow_destructive: true,
    })
    .await;
    let e = mcp
        .err(
            "command_run",
            json!({ "command": "server.listen", "params": {} }),
        )
        .await;
    assert!(e["data"]["policy"].is_null(), "{e}");
    // On Windows the daemon refuses servers before it asks for server mode.
    let expected = if cfg!(windows) {
        "isn't available on Windows"
    } else {
        "jidr server install"
    };
    assert!(e["message"].as_str().unwrap().contains(expected), "{e}");
    d.stop().await;
}

/// A phone is never agent-owned: an agent's own device named like the phone's
/// model doesn't open `physical.shell`, which picks a phone by that name.
#[tokio::test]
async fn an_agents_device_named_like_a_phone_does_not_open_its_shell() {
    let (_t, d, _human, mcp) = setup(McpOptions::default()).await;
    phone_adb(&d.studio.join("platform-tools"), Vec::new());
    mcp.ok(
        "command_run",
        json!({ "command": "device.create", "params": { "name": "Pixel 8", "image": "35" } }),
    )
    .await;
    // The name does select the phone.
    let phone = mcp
        .ok(
            "command_run",
            json!({ "command": "physical.connect_info", "params": { "device": "Pixel 8" } }),
        )
        .await;
    assert_eq!(phone["serial"], "R5CT1234ABC", "{phone}");

    let e = mcp
        .err(
            "command_run",
            json!({
                "command": "physical.shell",
                "params": { "device": "Pixel 8", "command": "id" },
            }),
        )
        .await;
    assert_eq!(e["data"]["policy"], "D5", "{e}");
    d.stop().await;
}

/// The MCPB bundle's manifest (packaging/mcp/manifest.json) lists the tools
/// for Claude Desktop and the registries; it must match what the server serves.
#[test]
fn mcpb_manifest_lists_every_tool() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packaging/mcp/manifest.json"
    );
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut listed: Vec<&str> = manifest["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let served = jidr_mcp::JidrMcp::tools();
    let mut served: Vec<&str> = served.iter().map(|t| t.name.as_ref()).collect();
    listed.sort_unstable();
    served.sort_unstable();
    assert_eq!(listed, served);
}

/// pool_get leases a clone for the MCP session (its daemon connection) and
/// pool_release gives it back; D5 lets the agent release its own clone.
#[tokio::test]
async fn pool_tools_lease_for_the_session() {
    let (_t, d, human, mcp) = setup(McpOptions::default()).await;
    human
        .call(
            "device.create",
            json!({ "name": "Src", "image": "35", "profile": "agent-lean" }),
        )
        .await
        .unwrap();
    let job = human
        .call("device.start", json!({ "device": "Src" }))
        .await
        .unwrap();
    human
        .wait_job(jidr_client::pending_job(&job).unwrap(), None)
        .await
        .unwrap();
    let job = human
        .call(
            "base.create",
            json!({ "from_device": "Src", "name": "Base" }),
        )
        .await
        .unwrap();
    let base = human
        .wait_job(jidr_client::pending_job(&job).unwrap(), None)
        .await
        .unwrap();
    assert_eq!(base.state, jidr_core::JobState::Succeeded, "{base:?}");

    let got = mcp.ok("pool_get", json!({ "base": "Base" })).await;
    assert_eq!(got["lease"]["holder"]["kind"], "connection", "{got}");
    assert!(got["serial"].as_str().unwrap().starts_with("emulator-"));
    let name = got["device"]["name"].as_str().unwrap().to_string();
    mcp.ok("pool_release", json!({ "device": name })).await;
    let leases = human.call("pool.list", json!({})).await.unwrap();
    assert_eq!(leases, json!([]));
    let e = mcp.err("pool_release", json!({})).await;
    assert_eq!(e["code"], "usage", "{e}");
    d.stop().await;
}

/// adb for one ready USB phone: `exec-out screencap` prints `png`,
/// `wm size` says 1080×2400.
fn phone_adb(dir: &std::path::Path, png: Vec<u8>) {
    jidr_testkit::install_fake_fn(dir, "adb", move |call, reply| {
        match (call.arg(0), call.arg(1)) {
            ("devices", _) => reply.out(
                "List of devices attached\n\
                 R5CT1234ABC            device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n\n",
            ),
            ("track-devices", _) => {
                reply.wait(std::time::Duration::from_secs(30));
            }
            ("exec-out", _) => reply.out(&png),
            ("shell", "wm size") => reply.out("Physical size: 1080x2400\n"),
            _ => {}
        }
        0
    })
    .unwrap();
}

/// A 1080×2400 PNG, as a phone's `screencap` gives it.
fn phone_screen_png() -> Vec<u8> {
    let (w, h) = (1080u32, 2400u32);
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, w, h);
        enc.set_color(png::ColorType::Rgba);
        let mut wr = enc.write_header().unwrap();
        wr.write_image_data(&vec![90u8; (w * h * 4) as usize])
            .unwrap();
    }
    png
}

/// #143 regression: the `screenshot` tool returns an image block and its
/// size, now that it goes through the daemon's inline screenshots.
#[tokio::test]
async fn screenshot_returns_an_image_through_the_daemon() {
    let (_t, d, _h, mcp) = setup(McpOptions::default()).await;
    phone_adb(&d.studio.join("platform-tools"), phone_screen_png());

    let shot = mcp
        .call("screenshot", json!({ "device": "R5CT1234ABC" }))
        .await;
    assert_ne!(shot.is_error, Some(true), "{shot:?}");
    let png = shot
        .content
        .iter()
        .find_map(|c| match c {
            ContentBlock::Image(i) => Some(i.data.clone()),
            _ => None,
        })
        .expect("an image");
    let png = base64::engine::general_purpose::STANDARD
        .decode(png)
        .unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    // Regression: with structured content beside it, Claude Code shows the
    // model the image and that, and drops the text that explains coordinates.
    assert_eq!(shot.structured_content, None);
    let note = common::text(&shot);
    assert!(
        note.contains("461×1024 of a 1080×2400 screen")
            && note.contains("this image's coordinates"),
        "{note}"
    );
    d.stop().await;
}

/// A stopped Jidr device's name or id never means the USB phone whose model
/// it matches.
#[tokio::test]
async fn a_stopped_device_is_not_swapped_for_a_phone_of_the_same_model() {
    let (_t, d, human, mcp) = setup(McpOptions::default()).await;
    phone_adb(&d.studio.join("platform-tools"), phone_screen_png());
    let created = human
        .call("device.create", json!({ "name": "Pixel 8", "image": "35" }))
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap();

    for device in ["Pixel 8", "pixel 8", id] {
        for (tool, args) in [
            ("tap", json!({ "device": device, "x": 1, "y": 1 })),
            ("screenshot", json!({ "device": device })),
            ("logcat_tail", json!({ "device": device })),
        ] {
            let e = mcp.err(tool, args).await;
            assert_eq!(e["code"], "not_found", "{tool} {e}");
            assert!(
                e["message"].as_str().unwrap().contains("not running"),
                "{tool} {e}"
            );
        }
    }
    // The phone is still reached by its serial.
    mcp.ok("logcat_tail", json!({ "device": "R5CT1234ABC" }))
        .await;
    d.stop().await;
}

/// #143 regression: every command the device tools call exists in a daemon
/// with the widgets provider, as `jidr daemon` runs it.
#[tokio::test]
async fn device_tools_call_commands_the_daemon_has() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_with_providers(tmp.path(), vec![jidr_widgets::provider()])
        .await
        .unwrap();
    let c = jidr_client::Client::connect(&d.paths.endpoint(), "test")
        .await
        .unwrap();
    let list = c.call("commands.list", json!({})).await.unwrap();
    let ids: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    for m in jidr_mcp::device::commands() {
        assert!(ids.contains(&m), "the daemon has no {m}");
    }
    d.stop().await;
}

/// Regression: the screen size was read once per end of a swipe, so a screen
/// that turned in between gave the two ends different scales.
#[tokio::test]
async fn both_ends_of_a_swipe_use_one_screen_size() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_with_providers(tmp.path(), vec![jidr_widgets::provider()])
        .await
        .unwrap();
    let (tx, swipes) = std::sync::mpsc::channel();
    let sizes = std::sync::atomic::AtomicU32::new(0);
    jidr_testkit::install_fake_fn(
        &d.studio.join("platform-tools"),
        "adb",
        move |call, reply| {
            let line = call.line();
            if line.starts_with("devices") {
                reply.out("List of devices attached\nPHONE1 device usb:1-1 model:Pixel_8\n\n");
            } else if line.starts_with("track-devices") {
                reply.wait(std::time::Duration::from_secs(30));
            } else if line.contains("wm size") {
                // Another size at every read after the first.
                let n = sizes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                reply.out(if n == 0 {
                    "Physical size: 1080x2400\n"
                } else {
                    "Physical size: 540x1200\n"
                });
            } else if line.contains("input swipe") {
                let _ = tx.send(line);
            }
            0
        },
    )
    .unwrap();
    let agent = jidr_client::Client::connect(&d.paths.endpoint(), "mcp")
        .await
        .unwrap();
    let mcp = Mcp::connect(agent, McpOptions::default()).await;
    let r = mcp
        .call(
            "swipe",
            json!({ "device": "PHONE1", "x1": 100, "y1": 100, "x2": 100, "y2": 800 }),
        )
        .await;
    assert_ne!(r.is_error, Some(true), "{r:?}");
    let line = swipes.try_recv().unwrap();
    assert!(line.contains("input swipe 234 234 234 1875"), "{line}");
    d.stop().await;
}

/// `jidr mcp --host` (D53): the MCP server over a remote connection, whose
/// fake `ssh` bridges to a `TestDaemon`'s socket.
#[cfg(unix)]
mod remote_hosts {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use jidr_client::Client;
    use jidr_client::hosts::Hosts;
    use jidr_client::ssh::SshOptions;
    use jidr_core::{Endpoint, JidrPaths};
    use jidr_testkit::{FakeSsh, install_fake_fn, install_fake_ssh};

    use super::*;

    /// Creating this file in the test's folder kills the fake `ssh`.
    const KILL_SSH: &str = "kill-ssh";

    const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

    /// An MCP server whose client is connected to host `mini`, which is `d`.
    async fn remote_mcp(tmp: &Path, d: &TestDaemon) -> Mcp {
        let paths = JidrPaths::under(tmp.join("client"));
        let mut hosts = Hosts::default();
        hosts.add("mini", "ssh://me@mini.local").unwrap();
        hosts.save(&paths).unwrap();
        let Endpoint::Unix(socket) = d.paths.endpoint() else {
            panic!("a Unix socket");
        };
        let ssh = install_fake_ssh(
            &tmp.join("bin"),
            FakeSsh::Bridge {
                socket: &socket,
                first_line: Some(DIAL),
                stop_file: Some(&tmp.join(KILL_SSH)),
            },
        )
        .unwrap();
        let opts = SshOptions {
            program: Some(ssh),
            reconnect_start: Some(std::time::Duration::from_millis(50)),
            reconnect_max: Some(std::time::Duration::from_millis(200)),
            ..Default::default()
        };
        let client = Client::connect_host_with(&paths, "mini", "mcp", &opts)
            .await
            .unwrap();
        assert!(client.is_remote());
        Mcp::connect(client, McpOptions::default()).await
    }

    /// A running device `P` on the server.
    async fn running_device(d: &TestDaemon) {
        let human = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
        human
            .call("device.create", json!({ "name": "P", "image": "35" }))
            .await
            .unwrap();
        human
            .run("device.start", json!({ "device": "P" }), |_| {})
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn remote_host_lists_commands_takes_screenshots_and_taps() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let d = TestDaemon::start(tmp.path()).await.unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let png = phone_screen_png();
        install_fake_fn(&d.studio.join("platform-tools"), "adb", move |call, reply| {
            seen.lock().unwrap().push(call.line());
            match (call.arg(0), call.arg(1)) {
                ("devices", _) => reply.out(
                    "List of devices attached\n\
                     R5CT1234ABC            device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n\n",
                ),
                ("track-devices", _) => {
                    reply.wait(std::time::Duration::from_secs(30));
                }
                ("exec-out", _) => reply.out(&png),
                ("shell", "wm size") => reply.out("Physical size: 1080x2400\n"),
                _ => {}
            }
            0
        })
        .unwrap();
        let mcp = remote_mcp(tmp.path(), &d).await;

        let list = mcp.call("command_list", json!({ "prefix": "file." })).await;
        let list = common::text(&list);
        assert!(list.contains("file.install: "), "{list}");

        let shot = mcp
            .call("screenshot", json!({ "device": "R5CT1234ABC" }))
            .await;
        assert_ne!(shot.is_error, Some(true), "{shot:?}");
        assert!(
            shot.content
                .iter()
                .any(|c| matches!(c, ContentBlock::Image(_))),
            "an inline image"
        );

        mcp.ok("tap", json!({ "device": "R5CT1234ABC", "x": 10, "y": 20 }))
            .await;
        let log = calls.lock().unwrap().join("\n");
        assert!(log.contains("tap"), "{log}");
        drop(mcp);
        d.stop().await;
    }

    #[tokio::test]
    async fn remote_host_command_run_uploads_the_apk_it_installs() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let d = TestDaemon::start(tmp.path()).await.unwrap();
        running_device(&d).await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        install_fake_fn(
            &d.studio.join("platform-tools"),
            "adb",
            move |call, reply| {
                seen.lock().unwrap().push(call.line());
                reply.out("Success\n");
                0
            },
        )
        .unwrap();
        let mcp = remote_mcp(tmp.path(), &d).await;
        let apk = tmp.path().join("app.apk");
        std::fs::write(&apk, vec![7u8; 100_000]).unwrap();

        mcp.ok(
            "command_run",
            json!({ "command": "file.install", "params": { "device": "P", "apk": apk } }),
        )
        .await;

        let log = calls.lock().unwrap().join("\n");
        let line = log.lines().find(|l| l.contains("install")).expect(&log);
        let inside = d.paths.transfers_dir();
        assert!(line.contains(&*inside.to_string_lossy()), "{line}");
        assert!(!line.contains(&*apk.to_string_lossy()), "{line}");
        let human = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
        let held = human.call("transfer.list", json!({})).await.unwrap();
        assert_eq!(held["uploads"], json!([]), "the upload is deleted after");
        assert_eq!(held["files"], json!([]));
        drop(mcp);
        d.stop().await;
    }

    #[tokio::test]
    async fn remote_host_without_the_input_commands_is_daemon_stale() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        // No widgets provider: this server has no `input.tap`.
        let d = TestDaemon::start(tmp.path()).await.unwrap();
        running_device(&d).await;
        let mcp = remote_mcp(tmp.path(), &d).await;

        let e = mcp
            .err("tap", json!({ "device": "P", "x": 1, "y": 2 }))
            .await;
        assert_eq!(e["code"], "daemon_stale", "{e}");
        assert_eq!(e["data"]["remote"], true, "{e}");
        // The tap asks for the screen size first.
        assert_eq!(e["data"]["command"], "input.screen", "{e}");
        drop(mcp);
        d.stop().await;
    }

    /// A long-running command with an `in` file: it waits to be released, then
    /// notes whether its file is still there.
    struct SlowProvider {
        started: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        file_was_there: Arc<std::sync::atomic::AtomicBool>,
    }

    #[derive(serde::Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct SlowParams {
        path: std::path::PathBuf,
    }

    #[async_trait::async_trait]
    impl jidr_core::provider::CommandProvider for SlowProvider {
        fn name(&self) -> &str {
            "slow"
        }
        fn commands(&self) -> Vec<jidr_core::provider::CommandSpec> {
            vec![
                jidr_core::provider::CommandSpec::new::<SlowParams>(
                    "slow.use",
                    "Use a file slowly",
                )
                .long_running()
                .path_in("path"),
            ]
        }
        async fn call(
            &self,
            _: &jidr_core::provider::CallCtx,
            _: &str,
            params: serde_json::Value,
        ) -> jidr_core::JidrResult<serde_json::Value> {
            let p: SlowParams = serde_json::from_value(params).unwrap();
            self.started.notify_one();
            self.release.notified().await;
            self.file_was_there
                .store(p.path.is_file(), std::sync::atomic::Ordering::SeqCst);
            Ok(json!({ "used": true }))
        }
    }

    /// A job that outlives the `ssh` link: `command_run` waits for the
    /// reconnect and follows the same job, and the file it uploaded is not
    /// deleted while the job still uses it (it is, once the job ended).
    #[tokio::test]
    async fn command_run_follows_its_job_through_a_killed_ssh() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let (started, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        let file_was_there = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let d = TestDaemon::start_with_providers(
            tmp.path(),
            vec![Arc::new(SlowProvider {
                started: started.clone(),
                release: release.clone(),
                file_was_there: file_was_there.clone(),
            })],
        )
        .await
        .unwrap();
        let mcp = remote_mcp(tmp.path(), &d).await;
        let file = tmp.path().join("in.bin");
        std::fs::write(&file, vec![3u8; 50_000]).unwrap();

        let kill = tmp.path().join(KILL_SSH);
        let driver = async {
            started.notified().await;
            std::fs::write(&kill, b"").unwrap();
            // Long enough for the link to drop and come back.
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            release.notify_one();
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            tokio::join!(
                mcp.ok(
                    "command_run",
                    json!({ "command": "slow.use", "params": { "path": file } }),
                ),
                driver
            )
        })
        .await
        .expect("the call ends");

        assert_eq!(result["used"], true, "{result}");
        assert!(
            file_was_there.load(std::sync::atomic::Ordering::SeqCst),
            "the uploaded file was deleted while the job ran"
        );
        let human = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
        let held = human.call("transfer.list", json!({})).await.unwrap();
        assert_eq!(held["uploads"], json!([]), "deleted once the job ended");
        drop(mcp);
        d.stop().await;
    }

    /// Provides `wipe.with {device, path}`, which is destructive and says which
    /// device it ran on.
    struct WipeProvider;

    #[derive(serde::Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct WipeParams {
        device: String,
        #[serde(rename = "path")]
        _path: std::path::PathBuf,
    }

    #[async_trait::async_trait]
    impl jidr_core::provider::CommandProvider for WipeProvider {
        fn name(&self) -> &str {
            "wipe"
        }
        fn commands(&self) -> Vec<jidr_core::provider::CommandSpec> {
            vec![
                jidr_core::provider::CommandSpec::new::<WipeParams>("wipe.with", "Wipe a device")
                    .destructive()
                    .path_in("path"),
            ]
        }
        async fn call(
            &self,
            ctx: &jidr_core::provider::CallCtx,
            _: &str,
            params: serde_json::Value,
        ) -> jidr_core::JidrResult<serde_json::Value> {
            let p: WipeParams = serde_json::from_value(params).unwrap();
            Ok(json!({ "wiped": ctx.daemon.device(&p.device).await?.id }))
        }
    }

    /// Regression: the owner was checked by name and the command then ran by
    /// name, so renaming devices during the upload moved it to another device.
    #[tokio::test]
    async fn a_destructive_command_runs_on_the_device_that_was_checked() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let d = TestDaemon::start_with_providers(tmp.path(), vec![Arc::new(WipeProvider)])
            .await
            .unwrap();
        let human = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
        let mut ids = Vec::new();
        for (name, agent_owned) in [("Mine", true), ("Users", false)] {
            let made = human
                .call(
                    "device.create",
                    json!({ "name": name, "image": "35", "agent_owned": agent_owned }),
                )
                .await
                .unwrap();
            ids.push(made["id"].clone());
        }
        let mcp = remote_mcp(tmp.path(), &d).await;
        let file = tmp.path().join("in.bin");
        std::fs::write(&file, vec![3u8; 16 << 20]).unwrap();

        let swap = async {
            loop {
                let held = human.call("transfer.list", json!({})).await.unwrap();
                if held["uploads"] != json!([]) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            for (from, to) in [("Mine", "Old"), ("Users", "Mine")] {
                human
                    .call("device.edit", json!({ "device": from, "name": to }))
                    .await
                    .unwrap();
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            tokio::join!(
                mcp.ok(
                    "command_run",
                    json!({ "command": "wipe.with", "params": { "device": "Mine", "path": file } }),
                ),
                swap
            )
        })
        .await
        .expect("the call ends");
        assert_eq!(
            result["wiped"], ids[0],
            "ran on the user's device: {result}"
        );
        drop(mcp);
        d.stop().await;
    }

    /// A pool lease taken through MCP is moved to the new connection after the
    /// `ssh` dies, so it doesn't run into the grace period.
    #[tokio::test]
    async fn lease_survives_a_killed_ssh() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let d = TestDaemon::start(tmp.path()).await.unwrap();
        let human = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
        human
            .call(
                "device.create",
                json!({ "name": "Src", "image": "35", "profile": "agent-lean" }),
            )
            .await
            .unwrap();
        human
            .run("device.start", json!({ "device": "Src" }), |_| {})
            .await
            .unwrap();
        human
            .run(
                "base.create",
                json!({ "from_device": "Src", "name": "Base" }),
                |_| {},
            )
            .await
            .unwrap();
        let mcp = remote_mcp(tmp.path(), &d).await;

        let got = mcp.ok("pool_get", json!({ "base": "Base" })).await;
        let lease = got["lease"]["id"].as_str().unwrap().to_string();
        let first = got["lease"]["holder"]["id"].as_u64().unwrap();

        std::fs::write(tmp.path().join(KILL_SSH), b"").unwrap();
        let moved = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let rows = human.call("pool.list", json!({})).await.unwrap();
                let l = &rows[0]["lease"];
                // Bound to a new connection, and not counting down a grace period.
                if l["id"] == lease.as_str()
                    && l["holder"]["kind"] == "connection"
                    && l["holder"]["id"].as_u64() != Some(first)
                    && l["expires_at"].is_null()
                {
                    return l.clone();
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the lease is renewed on the new connection");
        assert_eq!(moved["id"], lease.as_str());

        // Released, it isn't renewed any more.
        mcp.ok("pool_release", json!({ "lease": lease })).await;
        drop(mcp);
        d.stop().await;
    }
}
