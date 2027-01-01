//! MCP across hosts (D58): one local and several remote `TestDaemon`s, each
//! behind the one fake `ssh`, which picks the daemon by destination.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

mod common;

use std::time::Duration;

use common::hosts::{HostSpec, MultiHost, TlsHost};
use common::{Mcp, text};
use jidr_client::Client;
use jidr_core::provider::{CommandSpec, NoParams};
use jidr_daemon::testing::TestDaemon;
use jidr_mcp::McpOptions;
use serde_json::{Value, json};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::oneshot;

/// The USB phone every fake host has, by the same serial.
const SERIAL: &str = "R5CT1234ABC";
/// A phone plugged in but not authorized: its error comes from the daemon
/// itself and never falls through to simulators (no `xcrun` in tests).
const UNAUTHORIZED: &str = "R5CTUNAUTH";

/// A fake `adb` on `d` with the ready phones `serials`, all `width`×2000
/// (`wm size`) with `log` as their logcat, and [`UNAUTHORIZED`]. The width
/// and the log tell which daemon answered.
fn phones(d: &TestDaemon, serials: &[&str], width: u32, log: &str) {
    let mut devices = String::from("List of devices attached\n");
    for s in serials {
        devices.push_str(&format!(
            "{s}            device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n"
        ));
    }
    devices.push_str(&format!(
        "{UNAUTHORIZED}             unauthorized usb:1-2 transport_id:4\n\n"
    ));
    let wm = format!("Physical size: {width}x2000\n");
    let log = format!("{log}\n");
    let png = small_png();
    jidr_testkit::install_fake_fn(
        &d.studio.join("platform-tools"),
        "adb",
        move |call, reply| {
            match (call.arg(0), call.arg(1)) {
                ("devices", _) => reply.out(&devices),
                ("track-devices", _) => {
                    reply.wait(Duration::from_secs(30));
                }
                ("exec-out", _) => reply.out(&png),
                ("shell", "wm size") => reply.out(&wm),
                ("logcat", _) => reply.out(&log),
                _ => {}
            }
            0
        },
    )
    .unwrap();
}

/// A 10×20 PNG: the screen size comes from `wm size`.
fn small_png() -> Vec<u8> {
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, 10, 20);
        enc.set_color(png::ColorType::Rgba);
        let mut wr = enc.write_header().unwrap();
        wr.write_image_data(&[90u8; 10 * 20 * 4]).unwrap();
    }
    png
}

/// The screen width `screenshot` reports for `device`.
async fn width(mcp: &Mcp, device: &str) -> u32 {
    let r = mcp.call("screenshot", json!({ "device": device })).await;
    // "Screenshot 461×1024 of a 1080×2400 screen …"
    let note = text(&r);
    note.split_once(" of a ")
        .and_then(|(_, screen)| screen.split_once('×')?.0.parse().ok())
        .unwrap_or_else(|| panic!("{device}: {note}"))
}

/// The text `logcat_tail` returns for `device`.
async fn log(mcp: &Mcp, device: &str) -> String {
    let r = mcp
        .call("logcat_tail", json!({ "device": device, "lines": 5 }))
        .await;
    assert_ne!(r.is_error, Some(true), "{device}: {}", text(&r));
    text(&r)
}

/// The id a daemon gives itself, asked over its own socket.
async fn host_id(d: &TestDaemon) -> uuid::Uuid {
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    c.daemon().host.as_ref().expect("hello's host").id
}

/// Waits until `rx` sees a reconnect.
async fn reconnected(rx: &mut tokio::sync::watch::Receiver<u64>) {
    tokio::time::timeout(Duration::from_secs(10), rx.changed())
        .await
        .expect("a reconnect within 10 s")
        .unwrap();
}

/// The tooling itself: each host's client reaches its own daemon over the
/// one fake `ssh`, and killing or breaking one host's `ssh` leaves the
/// other alone.
#[tokio::test]
async fn fake_ssh_reaches_a_different_daemon_per_host() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![HostSpec::new("mini"), HostSpec::new("lab")],
    )
    .await;
    let mini = hosts.connect("mini", "test").await.unwrap();
    let lab = hosts.connect("lab", "test").await.unwrap();
    assert!(mini.is_remote() && lab.is_remote());

    let id = |c: &Client| c.daemon().host.as_ref().expect("hello's host").id;
    assert_eq!(id(&mini), host_id(hosts.daemon(Some("mini"))).await);
    assert_eq!(id(&lab), host_id(hosts.daemon(Some("lab"))).await);
    assert_ne!(id(&mini), id(&lab));
    assert_ne!(id(&mini), host_id(hosts.daemon(None)).await);

    // A device made through mini exists on mini only.
    mini.call("device.create", json!({ "name": "OnMini", "image": "35" }))
        .await
        .unwrap();
    let names = |list: serde_json::Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["name"].as_str().map(str::to_owned))
            .collect()
    };
    let on_lab = names(lab.call("device.list", json!({})).await.unwrap());
    assert!(!on_lab.contains(&"OnMini".to_owned()), "{on_lab:?}");

    // Killing mini's ssh: mini reconnects, lab never noticed.
    let mut mini_rx = mini.subscribe_reconnects();
    let lab_rx = lab.subscribe_reconnects();
    hosts.kill_ssh("mini");
    reconnected(&mut mini_rx).await;
    assert!(!hosts.remote("mini").stop_file.exists(), "the fake took it");
    assert!(!lab_rx.has_changed().unwrap(), "lab kept its connection");
    let on_mini = names(mini.call("device.list", json!({})).await.unwrap());
    assert!(on_mini.contains(&"OnMini".to_owned()), "{on_mini:?}");

    // Breaking mini: its calls fail as unreachable, lab still answers.
    hosts.break_host("mini");
    hosts.kill_ssh("mini");
    // The fake polls its stop file, so the first calls may still get through.
    let e = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match mini.call("device.list", json!({})).await {
                Ok(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                Err(e) => break e,
            }
        }
    })
    .await
    .expect("mini's calls fail within 20 s");
    let data = e.data.clone().unwrap_or_default();
    assert_eq!(data["host"], "mini", "{e:?}");
    lab.call("device.list", json!({})).await.unwrap();
    let e = hosts.connect("mini", "test").await.unwrap_err();
    assert_eq!(
        e.data.clone().unwrap_or_default()["ssh"],
        "unreachable",
        "{e:?}"
    );
    hosts.mend_host("mini");
    hosts.connect("mini", "test").await.unwrap();

    drop((mini, lab));
    hosts.stop().await;
}

/// A host saved later is reached once listed; a destination the fake
/// wasn't given fails like a name that doesn't resolve.
#[tokio::test]
async fn fake_ssh_reaches_a_host_listed_later_and_not_an_unknown_one() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("late").unlisted()]).await;
    let e = hosts.connect("late", "test").await.unwrap_err();
    assert_eq!(e.code, jidr_core::ErrorCode::NotFound, "{e:?}");
    hosts.list("late");
    let late = hosts.connect("late", "test").await.unwrap();
    assert_eq!(
        late.daemon().host.as_ref().unwrap().id,
        host_id(hosts.daemon(Some("late"))).await
    );

    let mut saved = jidr_client::hosts::Hosts::load(&hosts.paths).unwrap();
    saved.add("nohost", "ssh://me@nohost.test").unwrap();
    saved.save(&hosts.paths).unwrap();
    let e = hosts.connect("nohost", "test").await.unwrap_err();
    assert_eq!(
        e.data.clone().unwrap_or_default()["ssh"],
        "unreachable",
        "{e:?}"
    );

    drop(late);
    hosts.stop().await;
}

/// One `jidr mcp` serves this machine and every saved host (D58): the
/// device tools go where the `host/` prefix says, with the prefix removed.
#[tokio::test]
async fn routes_device_tools_by_host_prefix() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![
            HostSpec::new("mini"),
            HostSpec::new("lab"),
            HostSpec::new("down").broken(),
        ],
    )
    .await;
    let nohost = format!("nohost/{SERIAL}");
    // An adb serial can hold a `/`: one whose prefix isn't a host is local.
    phones(
        hosts.daemon(None),
        &[SERIAL, &nohost],
        1000,
        "local says hi",
    );
    phones(hosts.daemon(Some("mini")), &[SERIAL], 1100, "mini says hi");
    phones(hosts.daemon(Some("lab")), &[SERIAL], 1200, "lab says hi");
    let mcp = hosts.mcp().await;

    for (device, want, said) in [
        (SERIAL.to_owned(), 1000, "local says hi"),
        (format!("mini/{SERIAL}"), 1100, "mini says hi"),
        (format!("lab/{SERIAL}"), 1200, "lab says hi"),
        (nohost.clone(), 1000, "local says hi"),
    ] {
        assert_eq!(width(&mcp, &device).await, want, "{device}");
        assert!(log(&mcp, &device).await.contains(said), "{device}");
    }

    let e = mcp
        .err("screenshot", json!({ "device": format!("mini:{SERIAL}") }))
        .await;
    assert_eq!(e["code"], "usage", "{e}");

    // A remote host's own error says which host answered; a local one doesn't.
    let e = mcp
        .err(
            "tap",
            json!({ "device": format!("mini/{UNAUTHORIZED}"), "x": 1, "y": 1 }),
        )
        .await;
    assert_eq!(
        (&e["code"], &e["data"]["host"]),
        (&json!("not_found"), &json!("mini")),
        "{e}"
    );
    assert_eq!(e["data"]["state"], "unauthorized", "{e}");
    let e = mcp.err("ui_dump", json!({ "device": UNAUTHORIZED })).await;
    assert_eq!(e["data"]["host"], Value::Null, "{e}");

    // A host whose `ssh` fails is a tool error naming it, not a crash.
    let e = mcp
        .err("screenshot", json!({ "device": format!("down/{SERIAL}") }))
        .await;
    assert_eq!(e["data"]["host"], "down", "{e}");

    // A connected host that breaks: its calls fail naming it, lab answers.
    hosts.break_host("mini");
    hosts.kill_ssh("mini");
    // The fake polls its stop file, so the first calls may still get through.
    let e = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let r = mcp
                .call("screenshot", json!({ "device": format!("mini/{SERIAL}") }))
                .await;
            if r.is_error == Some(true) {
                break r.structured_content.unwrap_or_default();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("mini's calls fail within 30 s");
    assert_eq!(e["data"]["host"], "mini", "{e}");
    assert_eq!(width(&mcp, &format!("lab/{SERIAL}")).await, 1200);
    assert_eq!(width(&mcp, SERIAL).await, 1000);

    drop(mcp);
    hosts.stop().await;
}

/// `jidr mcp --host mini` serves mini alone: a plain name goes to mini, and
/// another saved host's prefix is `usage`.
#[tokio::test]
async fn routes_everything_to_the_only_host() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![HostSpec::new("mini"), HostSpec::new("lab")],
    )
    .await;
    phones(hosts.daemon(None), &[SERIAL], 1000, "local says hi");
    phones(hosts.daemon(Some("mini")), &[SERIAL], 1100, "mini says hi");
    phones(hosts.daemon(Some("lab")), &[SERIAL], 1200, "lab says hi");
    let mcp = Mcp::connect_targets(hosts.only("mini").await, McpOptions::default()).await;

    assert_eq!(width(&mcp, SERIAL).await, 1100);
    assert_eq!(width(&mcp, &format!("mini/{SERIAL}")).await, 1100);
    assert!(log(&mcp, SERIAL).await.contains("mini says hi"));
    let e = mcp
        .err("screenshot", json!({ "device": format!("lab/{SERIAL}") }))
        .await;
    assert_eq!(e["code"], "usage", "{e}");
    let msg = e["message"].as_str().unwrap();
    assert!(msg.contains("serves only mini"), "{msg}");

    drop(mcp);
    hosts.stop().await;
}

/// A host saved while MCP runs is reached without a restart: its prefix
/// is looked up in `hosts.json` again.
#[tokio::test]
async fn routes_to_a_host_saved_after_start() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("late").unlisted()]).await;
    let late = format!("late/{SERIAL}");
    phones(hosts.daemon(None), &[SERIAL, &late], 1000, "local says hi");
    phones(hosts.daemon(Some("late")), &[SERIAL], 1300, "late says hi");
    let mcp = hosts.mcp().await;

    assert_eq!(width(&mcp, &late).await, 1000, "not saved yet: local");
    hosts.list("late");
    assert_eq!(width(&mcp, &late).await, 1300);
    assert!(log(&mcp, &late).await.contains("late says hi"));

    drop(mcp);
    hosts.stop().await;
}

/// A saved host given another URL while MCP runs is reached at the new one,
/// and one removed is cut off at once: its prefix is a plain name again,
/// and `host: "mini"` isn't a host any more, although MCP had connected it.
#[tokio::test]
async fn a_removed_or_repointed_host_is_cut_off() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![HostSpec::new("mini"), HostSpec::new("lab")],
    )
    .await;
    let on_mini = format!("mini/{SERIAL}");
    // Once mini isn't a host, `mini/<serial>` is this machine's adb serial.
    phones(
        hosts.daemon(None),
        &[SERIAL, &on_mini],
        1000,
        "local says hi",
    );
    phones(hosts.daemon(Some("mini")), &[SERIAL], 1100, "mini says hi");
    phones(hosts.daemon(Some("lab")), &[SERIAL], 1200, "lab says hi");
    let mcp = hosts.mcp().await;
    assert_eq!(width(&mcp, &on_mini).await, 1100);
    mcp.ok("command_list", json!({ "host": "mini" })).await;

    // mini now points at lab's address.
    let mut saved = jidr_client::hosts::Hosts::load(&hosts.paths).unwrap();
    saved.remove("mini").unwrap();
    let lab = format!("ssh://{}", hosts.remote("lab").destination);
    saved.add("mini", &lab).unwrap();
    saved.save(&hosts.paths).unwrap();
    assert_eq!(width(&mcp, &on_mini).await, 1200, "the new URL");

    // mini removed.
    let mut saved = jidr_client::hosts::Hosts::load(&hosts.paths).unwrap();
    saved.remove("mini").unwrap();
    saved.save(&hosts.paths).unwrap();
    assert_eq!(width(&mcp, &on_mini).await, 1000, "a local name again");
    let e = mcp.err("command_list", json!({ "host": "mini" })).await;
    assert_eq!(e["code"], "not_found", "{e}");
    let list = mcp.ok("hosts_list", json!({})).await;
    let names: Vec<&Value> = list["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| &h["host"])
        .collect();
    assert_eq!(names, [&Value::Null, &json!("lab")], "{list}");
    assert_eq!(width(&mcp, &format!("lab/{SERIAL}")).await, 1200);

    drop(mcp);
    hosts.stop().await;
}

/// A caller that stops waiting for a connect (the 10 s of `hosts_list`,
/// placement and `jobs_list`) leaves it to finish: the host is connected
/// for the next call instead of its `ssh` being killed half way.
#[tokio::test]
async fn a_connect_outlives_a_caller_that_stopped_waiting() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let mut hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("mini")]).await;
    // mini's ssh reaches a gate instead of its daemon: the connect is under
    // way once the gate has it, and can't finish before the gate opens.
    let gate = tmp.path().join("gate.sock");
    let listener = UnixListener::bind(&gate).unwrap();
    let daemon = std::mem::replace(&mut hosts.remotes[0].socket, gate);
    hosts.mend_host("mini"); // writes the ssh rules again
    let (started, connecting) = oneshot::channel();
    let (open, opened) = oneshot::channel::<()>();
    let bridge = tokio::spawn(async move {
        let (mut ssh, _) = listener.accept().await.unwrap();
        started.send(()).unwrap();
        opened.await.unwrap();
        let mut daemon = UnixStream::connect(daemon).await.unwrap();
        // Ends with the ssh; how doesn't matter.
        let _ = tokio::io::copy_bidirectional(&mut ssh, &mut daemon).await;
    });

    let targets = std::sync::Arc::new(hosts.targets().await);
    tokio::select! {
        c = targets.client_detached(Some("mini")) => {
            panic!("the connect ended at the closed gate: {:?}", c.map(|_| ()));
        }
        // The caller stops waiting half way through the connect.
        r = connecting => r.unwrap(),
    }
    assert!(!targets.connected(Some("mini")), "the gate is closed");
    open.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !targets.connected(Some("mini")) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the connect finished on its own");
    let opened: Vec<String> = targets.opened().into_iter().map(|(n, _)| n).collect();
    assert_eq!(opened, ["mini"]);

    drop(targets);
    bridge.await.unwrap();
    hosts.stop().await;
}

/// The names in a `device.list` answer.
fn device_names(list: &Value) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["name"].as_str().map(str::to_owned))
        .collect()
}

/// `command_run` and `command_list` go to the host `host` or a `host/`
/// prefix of `params.device` names (D58); both naming different hosts, or
/// `host: "any"`, is `usage`.
#[tokio::test]
async fn host_params_route_command_run_and_command_list() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![HostSpec::new("mini"), HostSpec::new("lab")],
    )
    .await;
    let mcp = hosts.mcp().await;

    mcp.ok(
        "command_run",
        json!({ "command": "device.create", "host": "mini", "params": { "name": "OnMini", "image": "35" } }),
    )
    .await;
    let on_mini = mcp
        .ok(
            "command_run",
            json!({ "command": "device.list", "host": "mini" }),
        )
        .await;
    assert!(
        device_names(&on_mini).contains(&"OnMini".into()),
        "{on_mini}"
    );
    for args in [
        json!({ "command": "device.list" }),
        json!({ "command": "device.list", "host": "local" }),
        json!({ "command": "device.list", "host": "lab" }),
    ] {
        let list = mcp.ok("command_run", args.clone()).await;
        assert!(
            !device_names(&list).contains(&"OnMini".into()),
            "{args}: {list}"
        );
    }

    // A `host/` prefix picks the host and is taken off the name.
    for args in [
        json!({ "command": "device.details", "params": { "device": "mini/OnMini" } }),
        json!({ "command": "device.details", "host": "mini", "params": { "device": "mini/OnMini" } }),
        json!({ "command": "device.details", "host": "mini", "params": { "device": "OnMini" } }),
    ] {
        let d = mcp.ok("command_run", args.clone()).await;
        assert_eq!(d["device"]["name"], "OnMini", "{args}: {d}");
    }

    // A remote host's error says which host answered.
    let e = mcp
        .err(
            "command_run",
            json!({ "command": "device.details", "params": { "device": "mini/Nope" } }),
        )
        .await;
    assert_eq!(
        (&e["code"], &e["data"]["host"]),
        (&json!("not_found"), &json!("mini")),
        "{e}"
    );

    for (args, says) in [
        (
            json!({ "command": "device.details", "host": "lab", "params": { "device": "mini/OnMini" } }),
            "host lab conflicts with mini/",
        ),
        (
            json!({ "command": "device.details", "host": "local", "params": { "device": "mini/OnMini" } }),
            "host local conflicts with mini/",
        ),
        (
            json!({ "command": "device.list", "host": "any" }),
            "pool_get and simulator_lease",
        ),
        (
            json!({ "command": "device.details", "params": { "device": "mini:OnMini" } }),
            "mini/OnMini",
        ),
    ] {
        let e = mcp.err("command_run", args.clone()).await;
        assert_eq!(e["code"], "usage", "{args}: {e}");
        let msg = e["message"].as_str().unwrap();
        assert!(msg.contains(says), "{args}: {msg}");
    }

    let listed = mcp
        .call(
            "command_list",
            json!({ "host": "mini", "prefix": "device.details" }),
        )
        .await;
    let listed = text(&listed);
    assert!(listed.starts_with("device.details: "), "{listed}");
    let e = mcp.err("command_list", json!({ "host": "any" })).await;
    assert_eq!(e["code"], "usage", "{e}");

    drop(mcp);
    hosts.stop().await;
}

/// The ids and hosts of the jobs a `jobs_list` answer lists.
fn listed_jobs(list: &Value) -> Vec<(String, Value)> {
    list["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| (j["id"].as_str().unwrap().to_owned(), j["host"].clone()))
        .collect()
}

/// A job still running at `timeout_s` on a saved host comes back with its
/// host, `jobs_list` shows it tagged with that host next to this machine's,
/// and `jobs_cancel {job}` cancels it there. A connected host that breaks
/// is listed under `unreachable`.
#[tokio::test]
async fn host_params_follow_a_job_to_its_host() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![HostSpec::new("mini"), HostSpec::new("lab")],
    )
    .await;
    let mcp = hosts.mcp().await;
    // Each start on mini and here waits for a permit the test never gives.
    let _mini_gate = hosts.daemon(Some("mini")).backend.gate_starts();
    let _local_gate = hosts.daemon(None).backend.gate_starts();

    let mut started = Vec::new();
    for (host, device) in [(json!("mini"), "Slow"), (Value::Null, "Here")] {
        mcp.ok(
            "command_run",
            json!({ "command": "device.create", "host": host, "params": { "name": device, "image": "35" } }),
        )
        .await;
        let pending = mcp
            .ok(
                "command_run",
                json!({ "command": "device.start", "host": host, "params": { "device": device }, "timeout_s": 1 }),
            )
            .await;
        assert_eq!(pending["pending"], true, "{pending}");
        assert_eq!(pending["host"], host, "{pending}");
        started.push((pending["job"]["id"].as_str().unwrap().to_owned(), host));
    }
    let (mini_job, local_job) = (started[0].clone(), started[1].clone());
    // lab is connected once, with no jobs.
    mcp.ok("command_list", json!({ "host": "lab" })).await;

    let all = mcp.ok("jobs_list", json!({})).await;
    let jobs = listed_jobs(&all);
    assert!(jobs.contains(&mini_job), "{all}");
    assert!(jobs.contains(&local_job), "{all}");
    assert_eq!(all["unreachable"], json!([]), "{all}");
    assert_eq!(
        listed_jobs(&mcp.ok("jobs_list", json!({ "host": "mini" })).await),
        std::slice::from_ref(&mini_job)
    );
    assert_eq!(
        listed_jobs(&mcp.ok("jobs_list", json!({ "host": "local" })).await),
        std::slice::from_ref(&local_job)
    );

    // Each job is cancelled where it runs: mini's as recorded, this
    // machine's by default.
    for (job, host) in [&mini_job, &local_job] {
        mcp.ok("jobs_cancel", json!({ "job": job })).await;
        let on = if host.is_null() {
            json!("local")
        } else {
            host.clone()
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let list = mcp
                    .ok("jobs_list", json!({ "host": on, "all": true }))
                    .await;
                let state = list["jobs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|j| j["id"] == json!(job))
                    .map(|j| j["state"].clone());
                if state == Some(json!("cancelled")) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{job} cancelled on {on}"));
    }
    let e = mcp
        .err("jobs_cancel", json!({ "job": mini_job.0, "host": "any" }))
        .await;
    assert_eq!(e["code"], "usage", "{e}");

    // A connected host that breaks is unreachable; the others still answer.
    hosts.break_host("lab");
    hosts.kill_ssh("lab");
    let all = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let all = mcp.ok("jobs_list", json!({ "all": true })).await;
            if all["unreachable"].as_array().is_some_and(|u| !u.is_empty()) {
                break all;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("lab unreachable within 60 s");
    let unreachable = all["unreachable"].as_array().unwrap();
    assert_eq!(unreachable.len(), 1, "{all}");
    assert_eq!(unreachable[0]["host"], "lab", "{all}");
    assert!(unreachable[0]["error"]["code"].is_string(), "{all}");
    let jobs = listed_jobs(&all);
    assert!(jobs.iter().any(|j| j.0 == mini_job.0), "{all}");
    assert!(jobs.iter().any(|j| j.0 == local_job.0), "{all}");
    let e = mcp.err("jobs_list", json!({ "host": "lab" })).await;
    assert_eq!(e["data"]["host"], "lab", "{e}");

    drop(mcp);
    hosts.stop().await;
}

/// A base `Base` on `d`, made from a started fake-backend device; returns a
/// client of `d` over its own socket (not through the fake `ssh`).
async fn base_on(d: &TestDaemon) -> Client {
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
    human
}

/// The names of the devices `c`'s daemon has.
async fn names_on(c: &Client) -> Vec<String> {
    let list = c.call("device.list", json!({})).await.unwrap();
    list.as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["name"].as_str().map(str::to_owned))
        .collect()
}

/// The only lease in `c`'s daemon's `pool.list`.
async fn only_lease(c: &Client) -> Value {
    let rows = c.call("pool.list", json!({})).await.unwrap();
    assert_eq!(rows.as_array().map(Vec::len), Some(1), "{rows}");
    rows[0]["lease"].clone()
}

/// `pool_get {host}` leases on that host and says so (`host`, `device_ref`);
/// the lease is recorded under it, so after mini's `ssh` dies only mini's
/// lease is renewed on mini's new connection, lab's is left alone, and
/// `pool_release` by lease or by `device_ref` releases each where it is.
#[tokio::test]
async fn pool_lease_on_host_is_renewed_and_released_there() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![HostSpec::new("mini"), HostSpec::new("lab")],
    )
    .await;
    let mini = base_on(hosts.daemon(Some("mini"))).await;
    let lab = base_on(hosts.daemon(Some("lab"))).await;
    let local = Client::connect(&hosts.daemon(None).paths.endpoint(), "test")
        .await
        .unwrap();
    let mcp = hosts.mcp().await;

    let got = mcp
        .ok("pool_get", json!({ "base": "Base", "host": "mini" }))
        .await;
    let name = got["device"]["name"].as_str().unwrap().to_owned();
    assert_eq!(got["host"], "mini", "{got}");
    assert_eq!(got["device_ref"], format!("mini/{name}"), "{got}");
    assert!(names_on(&mini).await.contains(&name));
    assert!(!names_on(&lab).await.contains(&name));
    assert!(!names_on(&local).await.contains(&name));
    let details = mcp
        .ok(
            "command_run",
            json!({ "command": "device.details", "params": { "device": got["device_ref"] } }),
        )
        .await;
    assert_eq!(details["device"]["id"], got["device"]["id"], "{details}");
    let mini_lease = got["lease"]["id"].as_str().unwrap().to_owned();
    let first = only_lease(&mini).await["holder"]["id"].as_u64().unwrap();
    // `command_run pool.renew {lease}` without `host` goes where the lease
    // was taken, as the docs tell agents to call it.
    let renewed = mcp
        .ok(
            "command_run",
            json!({ "command": "pool.renew", "params": { "lease": mini_lease } }),
        )
        .await;
    assert!(renewed.to_string().contains(&mini_lease), "{renewed}");

    let on_lab = mcp
        .ok("pool_get", json!({ "base": "Base", "host": "lab" }))
        .await;
    assert_eq!(on_lab["host"], "lab", "{on_lab}");
    let lab_before = only_lease(&lab).await;

    // mini's `ssh` dies: its lease moves to the new connection and isn't
    // counting down a grace period; lab's is untouched.
    hosts.kill_ssh("mini");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let l = only_lease(&mini).await;
            if l["id"] == mini_lease.as_str()
                && l["holder"]["kind"] == "connection"
                && l["holder"]["id"].as_u64() != Some(first)
                && l["expires_at"].is_null()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("mini's lease renewed on its new connection");
    assert_eq!(only_lease(&lab).await, lab_before);

    // Released where each lease is: by lease (its recorded host) and by
    // `device_ref` (its prefix).
    let released = mcp.ok("pool_release", json!({ "lease": mini_lease })).await;
    assert_eq!(released["released"], mini_lease.as_str(), "{released}");
    assert_eq!(mini.call("pool.list", json!({})).await.unwrap(), json!([]));
    mcp.ok("pool_release", json!({ "device": on_lab["device_ref"] }))
        .await;
    assert_eq!(lab.call("pool.list", json!({})).await.unwrap(), json!([]));

    drop(mcp);
    hosts.stop().await;
}

/// The lease on `c`'s daemon, if there is one.
async fn any_lease(c: &Client) -> Option<Value> {
    let rows = c.call("pool.list", json!({})).await.unwrap();
    rows.as_array()?.first().map(|r| r["lease"].clone())
}

/// A `pool_get` whose boot is still going when mini's `ssh` dies: the
/// watcher renews mini's leases at the reconnect, before this one is
/// recorded, so MCP renews it itself once the job ends. Without that, the
/// lease stays with the dead connection and is reaped after its grace.
/// `command_run pool.release {lease}` without `host` then releases it on
/// mini.
#[tokio::test]
async fn a_lease_recorded_after_a_reconnect_moves_to_the_new_connection() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("mini")]).await;
    let mini = base_on(hosts.daemon(Some("mini"))).await;
    let mcp = hosts.mcp().await;
    let gate = hosts.daemon(Some("mini")).backend.gate_starts();

    let get = mcp.call("pool_get", json!({ "base": "Base", "host": "mini" }));
    let drive = async {
        // The clone's lease exists, held by MCP's first connection, while
        // its boot waits for the gate.
        let first = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(l) = any_lease(&mini).await {
                    break l["holder"]["id"].as_u64().unwrap();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("pool.get's lease");
        hosts.kill_ssh("mini");
        // The server saw that connection close: the lease is in its grace.
        tokio::time::timeout(Duration::from_secs(30), async {
            while any_lease(&mini)
                .await
                .is_some_and(|l| l["expires_at"].is_null())
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the lease in its grace period");
        // MCP's link to mini is back.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let r = mcp
                    .call(
                        "command_run",
                        json!({ "command": "host.budget", "host": "mini" }),
                    )
                    .await;
                if r.is_error != Some(true) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("mini reconnected");
        gate.add_permits(1);
        first
    };
    let (got, first) = tokio::join!(get, drive);
    assert_ne!(got.is_error, Some(true), "{}", text(&got));
    let got = got.structured_content.unwrap_or_default();
    let lease = got["lease"]["id"].as_str().unwrap().to_owned();

    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let l = only_lease(&mini).await;
            if l["id"] == lease.as_str()
                && l["holder"]["kind"] == "connection"
                && l["holder"]["id"].as_u64() != Some(first)
                && l["expires_at"].is_null()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the lease moved to MCP's new connection");

    let released = mcp
        .ok(
            "command_run",
            json!({ "command": "pool.release", "params": { "lease": lease } }),
        )
        .await;
    assert_eq!(released["released"], lease.as_str(), "{released}");
    assert_eq!(mini.call("pool.list", json!({})).await.unwrap(), json!([]));

    drop(mcp);
    hosts.stop().await;
}

/// A `pool.get` that `command_run` gave up on at `timeout_s` is recorded
/// once its job succeeds (#183). mini's `ssh` died while the clone booted,
/// and the reconnect's renewals ran before MCP knew of the lease, so MCP
/// moves it to the new connection when the job ends. `jobs_wait {job}` then
/// answers on mini with the result, placed there, and `command_run
/// pool.release {lease}` without `host` releases it on mini.
#[tokio::test]
async fn a_lease_whose_job_outlived_command_run_is_recorded_and_renewed() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("mini")]).await;
    let mini = base_on(hosts.daemon(Some("mini"))).await;
    let mcp = hosts.mcp().await;
    let gate = hosts.daemon(Some("mini")).backend.gate_starts();

    let pending = mcp
        .ok(
            "command_run",
            json!({ "command": "pool.get", "host": "mini", "params": { "base": "Base" }, "timeout_s": 1 }),
        )
        .await;
    assert_eq!(pending["pending"], true, "{pending}");
    assert_eq!(pending["host"], "mini", "{pending}");
    let job = pending["job"]["id"].as_str().unwrap().to_owned();
    let first = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(l) = any_lease(&mini).await {
                break l["holder"]["id"].as_u64().unwrap();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("pool.get's lease");

    hosts.kill_ssh("mini");
    tokio::time::timeout(Duration::from_secs(30), async {
        while any_lease(&mini)
            .await
            .is_some_and(|l| l["expires_at"].is_null())
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the lease in its grace period");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let r = mcp
                .call(
                    "command_run",
                    json!({ "command": "host.budget", "host": "mini" }),
                )
                .await;
            if r.is_error != Some(true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("mini reconnected");
    gate.add_permits(1);

    let lease = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let l = only_lease(&mini).await;
            if l["holder"]["kind"] == "connection"
                && l["holder"]["id"].as_u64() != Some(first)
                && l["expires_at"].is_null()
            {
                break l["id"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the lease moved to MCP's new connection");

    let done = mcp
        .ok("jobs_wait", json!({ "job": job, "timeout_s": 30 }))
        .await;
    assert_eq!(done["lease"]["id"], lease.as_str(), "{done}");
    assert_eq!(done["host"], "mini", "{done}");
    let name = done["device"]["name"].as_str().unwrap();
    assert_eq!(done["device_ref"], format!("mini/{name}"), "{done}");

    let released = mcp
        .ok(
            "command_run",
            json!({ "command": "pool.release", "params": { "lease": lease } }),
        )
        .await;
    assert_eq!(released["released"], lease.as_str(), "{released}");
    assert_eq!(mini.call("pool.list", json!({})).await.unwrap(), json!([]));

    drop(mcp);
    hosts.stop().await;
}

/// A fake `adb` on `d` with the ready phone [`SERIAL`], whose
/// `screenrecord` runs for 4 s and whose `pull` writes `video`.
fn recorder(d: &TestDaemon, video: Vec<u8>) {
    let devices = format!(
        "List of devices attached\n{SERIAL}            device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n\n"
    );
    jidr_testkit::install_fake_fn(
        &d.studio.join("platform-tools"),
        "adb",
        move |call, reply| {
            match (call.arg(0), call.arg(1)) {
                ("devices", _) => reply.out(&devices),
                ("track-devices", _) | ("shell", "screenrecord") => {
                    let secs = if call.arg(0) == "shell" { 4 } else { 30 };
                    reply.wait(Duration::from_secs(secs));
                }
                ("pull", _) => std::fs::write(call.arg(2), &video).unwrap(),
                _ => {}
            }
            0
        },
    )
    .unwrap();
}

/// A command that writes a file and is still running at `timeout_s` leaves
/// the file on the server (`output_on_server`); `jobs_wait {job}` waits for
/// it on its host and fetches the file to the path the agent gave (#183).
#[tokio::test]
async fn jobs_wait_fetches_a_pending_jobs_output() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("mini")]).await;
    let video = b"an MP4 from mini".to_vec();
    recorder(hosts.daemon(Some("mini")), video.clone());
    let mcp = hosts.mcp().await;
    let local = tmp.path().join("out").join("rec.mp4");

    let pending = mcp
        .ok(
            "command_run",
            json!({
                "command": "physical.record",
                "params": { "device": format!("mini/{SERIAL}"), "path": local, "max_seconds": 30 },
                "timeout_s": 1,
            }),
        )
        .await;
    assert_eq!(pending["pending"], true, "{pending}");
    assert_eq!(pending["host"], "mini", "{pending}");
    let on_server = pending["output_on_server"].as_array().unwrap();
    assert_eq!(on_server.len(), 1, "{pending}");
    assert!(!local.exists());

    let job = pending["job"]["id"].as_str().unwrap();
    let done = mcp
        .ok("jobs_wait", json!({ "job": job, "timeout_s": 60 }))
        .await;
    assert_eq!(done["path"], json!(local), "{done}");
    assert_eq!(std::fs::read(&local).unwrap(), video);

    drop(mcp);
    hosts.stop().await;
}

/// `simulator_lease {host}` and `simulator_release` by `host/UDID` go to
/// that host, whose error says so. Linux only: on a Mac the daemon would
/// run the real `xcrun`.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn simulator_lease_on_host_goes_to_that_host() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("mini")]).await;
    let mcp = hosts.mcp().await;
    let e = mcp.err("simulator_lease", json!({ "host": "mini" })).await;
    assert_eq!(e["data"]["host"], "mini", "{e}");
    let e = mcp
        .err(
            "simulator_release",
            json!({ "device": "mini/5CB58484-F3D8-4482-A8CA-6A979D33FB66" }),
        )
        .await;
    assert_eq!(e["data"]["host"], "mini", "{e}");
    drop(mcp);
    hosts.stop().await;
}

/// 75% of `total_mb`: a host's RAM budget at the default `budget_percent`.
fn budget_of(total_mb: u64) -> u64 {
    total_mb * 3 / 4
}

/// The hosts of `v["candidates"]`, in order.
fn candidate_hosts(v: &Value) -> Vec<Value> {
    v["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["host"].clone())
        .collect()
}

/// The candidate for `host` in `v["candidates"]`.
fn candidate(v: &Value, host: Value) -> Value {
    v["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["host"] == host)
        .unwrap_or_else(|| panic!("no candidate {host} in {v}"))
        .clone()
}

/// `hosts_list` lists this machine and every saved host, connecting them,
/// each with its RAM budget; a host that can't be reached has `error`
/// instead, and never fails the tool. Under `--host mini`, only mini.
#[tokio::test]
async fn hosts_list_lists_every_host_with_its_budget() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        Some(16 * 1024),
        vec![
            HostSpec::new("mini").memory(64 * 1024),
            HostSpec::new("lab").memory(32 * 1024),
            HostSpec::new("down").broken(),
        ],
    )
    .await;
    let mcp = hosts.mcp().await;

    let list = mcp.ok("hosts_list", json!({})).await;
    let entries = list["hosts"].as_array().unwrap();
    let names: Vec<&Value> = entries.iter().map(|h| &h["host"]).collect();
    assert_eq!(
        names,
        [&Value::Null, &json!("mini"), &json!("lab"), &json!("down")],
        "{list}"
    );
    for (h, total_mb) in entries.iter().zip([16 * 1024, 64 * 1024, 32 * 1024]) {
        let budget_mb = budget_of(total_mb);
        assert_eq!(
            h["budget"],
            json!({ "budget_mb": budget_mb, "used_mb": 0, "free_mb": budget_mb }),
            "{h}"
        );
        // Connected before this call: only this machine.
        assert_eq!(h["connected"], h["host"].is_null(), "{h}");
        assert!(
            h["os"].is_string() && h["arch"].is_string() && h["version"].is_string(),
            "{h}"
        );
        assert!(h.get("error").is_none(), "{h}");
    }
    assert_eq!(entries[0]["local"], true, "{list}");
    assert_eq!(entries[1]["local"], false, "{list}");
    let down = &entries[3];
    assert_eq!(
        (&down["local"], &down["connected"]),
        (&json!(false), &json!(false)),
        "{down}"
    );
    assert!(down["error"]["code"].is_string(), "{down}");
    assert_eq!(down["error"]["data"]["host"], "down", "{down}");
    assert!(down.get("budget").is_none(), "{down}");

    // The first call connected mini and lab.
    let list = mcp.ok("hosts_list", json!({})).await;
    let connected: Vec<&Value> = list["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| &h["connected"])
        .collect();
    assert_eq!(
        connected,
        [&json!(true), &json!(true), &json!(true), &json!(false)],
        "{list}"
    );
    drop(mcp);

    let only = Mcp::connect_targets(hosts.only("mini").await, McpOptions::default()).await;
    let list = only.ok("hosts_list", json!({})).await;
    let entries = list["hosts"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{list}");
    assert_eq!(
        (
            &entries[0]["host"],
            &entries[0]["local"],
            &entries[0]["connected"]
        ),
        (&json!("mini"), &json!(false), &json!(true)),
        "{list}"
    );
    assert_eq!(entries[0]["budget"]["budget_mb"], budget_of(64 * 1024));

    drop(only);
    hosts.stop().await;
}

/// `pool_get {host: "any"}` leases on the host with the base and the most
/// free room, says so in `placed`, and records the lease there. This
/// machine has 16 GB with two lean devices running (8 of its 12 GB budget),
/// mini 64 GB and lab 32 GB, each with the same base: mini. With mini
/// unreachable: lab, and mini is listed as `unreachable`.
#[tokio::test]
async fn any_places_a_pool_lease_on_the_host_with_the_most_room() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        Some(16 * 1024),
        vec![
            HostSpec::new("mini").memory(64 * 1024),
            HostSpec::new("lab").memory(32 * 1024),
        ],
    )
    .await;
    let local = base_on(hosts.daemon(None)).await;
    let mini = base_on(hosts.daemon(Some("mini"))).await;
    let lab = base_on(hosts.daemon(Some("lab"))).await;
    for name in ["Busy1", "Busy2"] {
        local
            .call(
                "device.create",
                json!({ "name": name, "image": "35", "profile": "agent-lean" }),
            )
            .await
            .unwrap();
        local
            .run("device.start", json!({ "device": name }), |_| {})
            .await
            .unwrap();
    }
    let here = local.call("host.budget", json!({})).await.unwrap();
    let local_free = here["budget_mb"].as_u64().unwrap() - here["used_mb"].as_u64().unwrap();
    assert!(local_free <= budget_of(16 * 1024) / 2, "{here}");
    let need = local.call("base.list", json!({})).await.unwrap()[0]["expected_mb"].clone();
    let mcp = hosts.mcp().await;

    let got = mcp
        .ok("pool_get", json!({ "base": "Base", "host": "any" }))
        .await;
    let name = got["device"]["name"].as_str().unwrap().to_owned();
    assert_eq!(
        (&got["host"], &got["device_ref"]),
        (&json!("mini"), &json!(format!("mini/{name}"))),
        "{got}"
    );
    let placed = &got["placed"];
    assert_eq!(
        (&placed["host"], &placed["free_mb"], &placed["need_mb"]),
        (&json!("mini"), &json!(budget_of(64 * 1024)), &need),
        "{placed}"
    );
    assert_eq!(
        candidate_hosts(placed),
        [Value::Null, json!("mini"), json!("lab")]
    );
    assert_eq!(candidate(placed, Value::Null)["free_mb"], local_free);
    assert_eq!(
        candidate(placed, json!("lab"))["free_mb"],
        budget_of(32 * 1024)
    );
    assert!(
        names_on(&mini).await.contains(&name),
        "the clone is on mini"
    );
    assert!(!names_on(&lab).await.contains(&name));
    // Recorded under mini: a release by lease goes there.
    mcp.ok("pool_release", json!({ "lease": got["lease"]["id"] }))
        .await;
    assert_eq!(mini.call("pool.list", json!({})).await.unwrap(), json!([]));
    drop(mcp);

    hosts.break_host("mini");
    let mcp = hosts.mcp().await;
    let got = mcp
        .ok("pool_get", json!({ "base": "Base", "host": "Any" }))
        .await;
    assert_eq!(
        (&got["host"], &got["placed"]["host"]),
        (&json!("lab"), &json!("lab")),
        "{got}"
    );
    let skipped = candidate(&got["placed"], json!("mini"));
    assert_eq!(skipped["skipped"], "unreachable", "{got}");
    assert!(skipped.get("free_mb").is_none(), "{got}");
    mcp.ok("pool_release", json!({ "device": got["device_ref"] }))
        .await;
    assert_eq!(lab.call("pool.list", json!({})).await.unwrap(), json!([]));

    drop(mcp);
    hosts.stop().await;
}

/// One `jidr mcp` serves a `jidr://` host next to an `ssh` one (D57, D58):
/// the calls go there over TLS, without the `host/` prefix. A proxy `host`
/// that is a saved host's name is set as given, with a warning.
#[tokio::test]
async fn a_jidr_host_is_served_over_tls_next_to_an_ssh_host() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("mini")]).await;
    let lab = TlsHost::start(&hosts.paths, "lab", |method, params| {
        Some(match method {
            "host.budget" => json!({ "budget_mb": 9000, "used_mb": 1000 }),
            "commands.list" => json!([CommandSpec::new::<NoParams>("device.details", "x")]),
            _ => params.clone(),
        })
    })
    .await;
    let mcp = hosts.mcp().await;

    let list = mcp.ok("hosts_list", json!({})).await;
    let [_, mini, on_lab] = list["hosts"].as_array().unwrap().as_slice() else {
        panic!("three hosts: {list}");
    };
    assert_eq!(mini["host"], "mini", "{list}");
    assert!(mini.get("error").is_none(), "{list}");
    assert_eq!(on_lab["host"], "lab", "{list}");
    assert_eq!(on_lab["budget"]["free_mb"], 8000, "{list}");

    mcp.ok(
        "command_run",
        json!({ "command": "device.details", "params": { "device": "lab/P" } }),
    )
    .await;
    assert_eq!(lab.calls("device.details"), [json!({ "device": "P" })]);

    let set = async |host: &str| {
        let args = json!({ "device": "lab/P", "host": host, "port": 8080 });
        mcp.ok("proxy_set", args).await
    };
    let plain = set("10.0.0.9").await;
    assert!(plain.get("warning").is_none(), "{plain}");
    let named = set("mini").await;
    assert_eq!(named["host"], "mini", "set all the same: {named}");
    let warning = named["warning"].as_str().unwrap();
    assert!(warning.contains("saved host"), "{warning}");

    drop(mcp);
    hosts.stop().await;
}

/// The `jidr://` host `lab`, which has the base and more room than any other
/// host, and closes the connection when it is asked for `hangs_up_on`.
async fn roomy_lab(hosts: &MultiHost, hangs_up_on: &'static str) -> TlsHost {
    TlsHost::start(&hosts.paths, "lab", move |method, _| {
        (method != hangs_up_on).then(|| match method {
            "host.budget" => json!({ "budget_mb": 1 << 30, "used_mb": 0 }),
            "base.list" => json!([{ "name": "Base", "expected_mb": 1024 }]),
            "commands.list" => json!([CommandSpec::new::<NoParams>("pool.get", "x")]),
            _ => Value::Null,
        })
    })
    .await
}

/// `host: "any"` goes on to the next host that fits when the first one's
/// link breaks before the lease command was sent (#189).
#[tokio::test]
async fn any_tries_the_next_host_when_the_link_breaks_before_the_lease() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![]).await;
    let local = base_on(hosts.daemon(None)).await;
    let lab = roomy_lab(&hosts, "commands.list").await;
    let mcp = hosts.mcp().await;

    let got = mcp
        .ok("pool_get", json!({ "base": "Base", "host": "any" }))
        .await;
    assert_eq!(got["placed"]["host"], Value::Null, "{got}");
    assert_eq!(lab.calls("commands.list").len(), 1, "lab was tried first");
    assert!(lab.calls("pool.get").is_empty());
    assert!(any_lease(&local).await.is_some());

    drop(mcp);
    hosts.stop().await;
}

/// A link lost after `pool.get` went out may leave a lease on that host, so
/// `host: "any"` fails and takes no second one (#189).
#[tokio::test]
async fn any_tries_no_other_host_once_the_lease_was_asked_for() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![]).await;
    let local = base_on(hosts.daemon(None)).await;
    let lab = roomy_lab(&hosts, "pool.get").await;
    let mcp = hosts.mcp().await;

    let e = mcp
        .err("pool_get", json!({ "base": "Base", "host": "any" }))
        .await;
    assert_eq!(e["data"]["host"], "lab", "{e}");
    assert_eq!(e["data"]["lost"], true, "{e}");
    assert_eq!(lab.calls("pool.get").len(), 1);
    assert_eq!(any_lease(&local).await, None);

    drop(mcp);
    hosts.stop().await;
}

/// With the base only on lab, `host: "any"` picks lab and says why the
/// others were skipped; a base no host has is `not_found` with every
/// host's answer in `data.candidates`.
#[tokio::test]
async fn any_places_on_the_only_host_with_the_base() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![HostSpec::new("mini"), HostSpec::new("lab")],
    )
    .await;
    let lab = base_on(hosts.daemon(Some("lab"))).await;
    let mcp = hosts.mcp().await;

    let got = mcp
        .ok("pool_get", json!({ "base": "Base", "host": "any" }))
        .await;
    assert_eq!(
        (&got["host"], &got["placed"]["host"]),
        (&json!("lab"), &json!("lab")),
        "{got}"
    );
    for host in [Value::Null, json!("mini")] {
        assert_eq!(
            candidate(&got["placed"], host)["skipped"],
            "no_base",
            "{got}"
        );
    }
    assert_eq!(
        lab.call("pool.list", json!({}))
            .await
            .unwrap()
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    mcp.ok("pool_release", json!({ "lease": got["lease"]["id"] }))
        .await;
    assert_eq!(lab.call("pool.list", json!({})).await.unwrap(), json!([]));

    let e = mcp
        .err("pool_get", json!({ "base": "Nope", "host": "any" }))
        .await;
    assert_eq!(e["code"], "not_found", "{e}");
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("no host has base Nope"),
        "{e}"
    );
    assert_eq!(
        candidate_hosts(&e["data"]),
        [Value::Null, json!("mini"), json!("lab")]
    );
    for host in [Value::Null, json!("mini"), json!("lab")] {
        assert_eq!(candidate(&e["data"], host)["skipped"], "no_base", "{e}");
    }

    drop(mcp);
    hosts.stop().await;
}

/// `simulator_lease {host: "any"}` with no Mac among the hosts is `sdk`,
/// each host skipped as `not_macos`. Linux only: on a Mac the fakes are
/// Macs and the lease would run the real `xcrun`.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn any_simulator_lease_without_a_mac_is_sdk() {
    let tmp = jidr_testkit::short_tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("mini")]).await;
    let mcp = hosts.mcp().await;
    let e = mcp.err("simulator_lease", json!({ "host": "any" })).await;
    assert_eq!(e["code"], "sdk", "{e}");
    assert_eq!(candidate_hosts(&e["data"]), [Value::Null, json!("mini")]);
    for host in [Value::Null, json!("mini")] {
        assert_eq!(candidate(&e["data"], host)["skipped"], "not_macos", "{e}");
    }
    drop(mcp);
    hosts.stop().await;
}
