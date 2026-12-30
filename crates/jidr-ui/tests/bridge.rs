//! The GUI's daemon bridges against in-process daemons: initial load,
//! event-driven reload, and reconnect after the daemon goes away, for the
//! local daemon and for a saved host behind the fake `ssh` (D53), calls
//! that move files on a saved host, and device actions sent through their
//! host's bridge, and hosts added and removed in Settings › Hosts.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// `JIDR_SSH` points the remote bridges at the fake `ssh`. It is set before
// the test starts any thread, and nextest runs each test in its own process.
#![allow(unsafe_code)]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use jidr_client::{Client, SpawnOptions};
use jidr_daemon::testing::TestDaemon;
use jidr_ui::bridge::{Bridges, Conn, HostKey, Update};
use serde_json::json;

fn wait_for(rx: &mpsc::Receiver<Update>, what: &str, f: impl Fn(&Update) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(u) = rx.recv_timeout(Duration::from_millis(200))
            && f(&u)
        {
            return;
        }
    }
    panic!("timed out waiting for {what}");
}

/// Spawn options that never start a daemon (the test runs its own).
fn no_spawn() -> SpawnOptions {
    SpawnOptions {
        program: Some("/nonexistent/jidr".into()),
        timeout: Some(Duration::from_millis(200)),
        ..Default::default()
    }
}

#[test]
fn loads_follows_events_and_reconnects() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let td = rt.block_on(TestDaemon::start(tmp.path())).unwrap();
    let paths = td.paths.clone();

    let (tx, rx) = mpsc::channel();
    let bridges = Bridges::new(paths.clone(), move |u| {
        let _ = tx.send(u);
    })
    .unwrap();
    bridges.connect_with(no_spawn());
    // No saved hosts: this machine only, as before hosts existed.
    assert_eq!(bridges.all().len(), 1);

    wait_for(&rx, "online", |u| {
        matches!(u, Update::Conn(HostKey::Local, Conn::Online))
    });
    wait_for(
        &rx,
        "empty device list with the RAM budget",
        |u| matches!(u, Update::Data(HostKey::Local, d) if d.devices.is_empty() && d.budget.is_some()),
    );

    // A device created by another client shows up through events.
    rt.block_on(async {
        let c = Client::connect(&paths.endpoint(), "test").await.unwrap();
        c.call(
            "device.create",
            json!({"name": "Pixel-ish 6.1", "image": "35"}),
        )
        .await
        .unwrap();
    });
    wait_for(
        &rx,
        "the new device",
        |u| matches!(u, Update::Data(HostKey::Local, d) if d.devices.iter().any(|i| i.device.name == "Pixel-ish 6.1")),
    );

    // The daemon goes away: the bridge notices and keeps retrying.
    rt.block_on(td.stop());
    wait_for(&rx, "reconnecting", |u| {
        matches!(u, Update::Conn(HostKey::Local, Conn::Reconnecting(_)))
    });

    // A new daemon on the same socket: back online with the same device.
    let td = rt.block_on(TestDaemon::start(tmp.path())).unwrap();
    wait_for(&rx, "online again", |u| {
        matches!(u, Update::Conn(HostKey::Local, Conn::Online))
    });
    wait_for(
        &rx,
        "the device after reconnect",
        |u| matches!(u, Update::Data(HostKey::Local, d) if d.devices.len() == 1),
    );
    rt.block_on(td.stop());
}

/// Locally a command that starts a job answers with the job: `call` doesn't
/// follow it (only a saved host's calls do, to move files).
#[test]
fn a_local_job_command_through_call_returns_the_job_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let td = rt.block_on(TestDaemon::start(tmp.path())).unwrap();
    rt.block_on(async {
        let c = Client::connect(&td.paths.endpoint(), "test").await.unwrap();
        c.call("device.create", json!({"name": "P", "image": "35"}))
            .await
            .unwrap();
    });

    let (tx, rx) = mpsc::channel();
    let bridges = Bridges::new(td.paths.clone(), move |u| {
        let _ = tx.send(u);
    })
    .unwrap();
    bridges.connect_with(no_spawn());
    wait_for(
        &rx,
        "the local data",
        |u| matches!(u, Update::Data(HostKey::Local, d) if d.devices.len() == 1),
    );

    let (done, answer) = mpsc::channel();
    bridges
        .local()
        .call("device.start", json!({"device": "P"}), move |r| {
            let _ = done.send(r);
        });
    let first = answer
        .recv_timeout(Duration::from_secs(20))
        .unwrap()
        .unwrap();
    assert!(
        jidr_client::pending_job(&first).is_some(),
        "the job itself, not its result: {first}"
    );
    drop(bridges);
    rt.block_on(td.stop());
}

#[test]
fn try_again_skips_the_wait_before_an_unreachable_host_is_tried_again() {
    // A saved host the bridge can't reach waits longer before each try (2 s,
    // then 4 s…); the sidebar's "Try again" connects at once (#140).
    let tmp = tempfile::tempdir().unwrap();
    let paths = jidr_core::JidrPaths::under(tmp.path());
    let (tx, rx) = mpsc::channel();
    let bridges = Bridges::new(paths, move |u| {
        let _ = tx.send(u);
    })
    .unwrap();
    // Not in `hosts.json`: every try fails, and none needs attention.
    let ghost = HostKey::Remote("ghost".into());
    let bridge = bridges.start_remote("ghost");
    wait_for(
        &rx,
        "unreachable",
        |u| matches!(u, Update::Conn(h, Conn::Reconnecting(_)) if *h == ghost),
    );
    let asked = Instant::now();
    bridge.retry();
    wait_for(
        &rx,
        "connecting again",
        |u| matches!(u, Update::Conn(h, Conn::Connecting) if *h == ghost),
    );
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "tried again at once, not after the 4 s wait"
    );
}

#[cfg(unix)]
mod remote {
    use super::*;

    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    use jidr_client::hosts::Hosts;
    use jidr_core::{Device, DeviceStatus, Endpoint, JidrPaths};
    use jidr_testkit::{FakeSsh, install_fake_fn, install_fake_ssh_hosts};
    use jidr_ui::app::Ctx;
    use slint::{ComponentHandle, Model};
    use uuid::Uuid;

    /// What `jidr daemon dial` sends first: marks the connection remote.
    const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;
    const MINI: &str = "me@mini.test";
    const LOCKED: &str = "me@locked.test";
    const REFUSED: &str = "ssh: connect to host mini.test port 22: Connection refused\n";
    const DENIED: &str = "me@locked.test: Permission denied (publickey).\n";

    /// Updates from several bridges interleave: what a wait didn't match is
    /// kept for the next one.
    struct Waiter {
        rx: mpsc::Receiver<Update>,
        backlog: Vec<Update>,
    }

    impl Waiter {
        fn wait(&mut self, what: &str, f: impl Fn(&Update) -> bool) {
            if let Some(i) = self.backlog.iter().position(&f) {
                self.backlog.remove(i);
                return;
            }
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if let Ok(u) = self.rx.recv_timeout(Duration::from_millis(200)) {
                    if f(&u) {
                        return;
                    }
                    self.backlog.push(u);
                }
            }
            panic!("timed out waiting for {what}");
        }
    }

    fn is_mini(h: &HostKey) -> bool {
        *h == HostKey::Remote("mini".into())
    }

    /// The fake `ssh`: `mini` bridges to `socket` (or is refused when
    /// `broken`), `locked` refuses the key.
    fn install_ssh(
        bin: &std::path::Path,
        socket: &std::path::Path,
        stop: &std::path::Path,
        broken: bool,
    ) -> std::path::PathBuf {
        let mini = if broken {
            FakeSsh::Fail { stderr: REFUSED }
        } else {
            FakeSsh::Bridge {
                socket,
                first_line: Some(DIAL),
                stop_file: Some(stop),
            }
        };
        let locked = FakeSsh::Fail { stderr: DENIED };
        install_fake_ssh_hosts(bin, &[(MINI, mini), (LOCKED, locked)]).unwrap()
    }

    #[test]
    fn each_saved_host_has_its_own_bridge_that_reconnects() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        // `TestDaemon::start(root)` serves `JidrPaths::under(root/j)`; the
        // fake goes in before any thread starts.
        let mini_root = tmp.path().join("mini");
        let Endpoint::Unix(socket) = JidrPaths::under(mini_root.join("j")).endpoint() else {
            panic!("a Unix socket");
        };
        let stop = tmp.path().join("stop-mini");
        let bin = tmp.path().join("bin");
        let ssh = install_ssh(&bin, &socket, &stop, false);
        // SAFETY: no other thread runs yet; see the file's note.
        unsafe { std::env::set_var("JIDR_SSH", &ssh) };

        let rt = tokio::runtime::Runtime::new().unwrap();
        let local = rt
            .block_on(TestDaemon::start(&tmp.path().join("local")))
            .unwrap();
        let mini = rt.block_on(TestDaemon::start(&mini_root)).unwrap();
        assert_eq!(mini.paths.endpoint(), Endpoint::Unix(socket.clone()));
        // Only mini has a device: each bridge loads its own host's data.
        rt.block_on(async {
            let c = Client::connect(&mini.paths.endpoint(), "test")
                .await
                .unwrap();
            c.call("device.create", json!({"name": "On mini", "image": "35"}))
                .await
                .unwrap();
        });
        let mut hosts = Hosts::default();
        hosts.add("mini", &format!("ssh://{MINI}")).unwrap();
        hosts.add("locked", &format!("ssh://{LOCKED}")).unwrap();
        hosts.save(&local.paths).unwrap();

        let (tx, rx) = mpsc::channel();
        let bridges = Bridges::new(local.paths.clone(), move |u| {
            let _ = tx.send(u);
        })
        .unwrap();
        bridges.connect_with(no_spawn());
        assert_eq!(bridges.all().len(), 3, "local, locked and mini");
        assert!(bridges.get(&HostKey::Remote("mini".into())).is_some());

        let mut rx = Waiter {
            rx,
            backlog: Vec::new(),
        };
        rx.wait("the local data", |u| {
            matches!(u, Update::Data(HostKey::Local, d)
                if d.devices.is_empty() && d.budget.is_some())
        });
        rx.wait("mini's data", |u| {
            matches!(u, Update::Data(h, d) if is_mini(h)
                && d.devices.iter().any(|i| i.device.name == "On mini")
                && d.budget.is_some())
        });
        rx.wait("locked needs attention", |u| {
            matches!(u, Update::Conn(HostKey::Remote(n), Conn::NeedsAttention(_))
                if n == "locked")
        });

        // Mini's side goes away (its `ssh` dies and can't come back yet):
        // reconnecting, then online with its data again once it can.
        install_ssh(&bin, &socket, &stop, true);
        rx.backlog.clear();
        std::fs::write(&stop, b"").unwrap();
        rx.wait(
            "mini reconnecting",
            |u| matches!(u, Update::Conn(h, Conn::Reconnecting(_)) if is_mini(h)),
        );
        install_ssh(&bin, &socket, &stop, false);
        rx.wait(
            "mini online again",
            |u| matches!(u, Update::Conn(h, Conn::Online) if is_mini(h)),
        );
        rx.wait(
            "mini's data after the reconnect",
            |u| matches!(u, Update::Data(h, d) if is_mini(h) && d.devices.len() == 1),
        );

        bridges.stop(&HostKey::Remote("locked".into()));
        assert!(bridges.get(&HostKey::Remote("locked".into())).is_none());
        bridges.stop(&HostKey::Local);
        assert_eq!(bridges.all().len(), 2, "the local bridge always runs");
        drop(bridges);
        rt.block_on(local.stop());
        rt.block_on(mini.stop());
    }

    /// What the remote daemon's fake `adb` saw: every call, and the bytes
    /// of the last `push`.
    #[derive(Default)]
    struct Adb {
        calls: Mutex<Vec<String>>,
        pushed: Mutex<Vec<u8>>,
    }

    /// Creates a device named `name` on the daemon at `paths`; its id.
    fn create(rt: &tokio::runtime::Runtime, paths: &JidrPaths, name: &str) -> Uuid {
        rt.block_on(async {
            let c = Client::connect(&paths.endpoint(), "test").await.unwrap();
            let d = c
                .call("device.create", json!({"name": name, "image": "35"}))
                .await
                .unwrap();
            Uuid::parse_str(d["id"].as_str().unwrap()).unwrap()
        })
    }

    /// Waits until the daemon at `paths` says the device `id` runs.
    fn wait_running(rt: &tokio::runtime::Runtime, paths: &JidrPaths, id: Uuid) {
        rt.block_on(async {
            let c = Client::connect(&paths.endpoint(), "test").await.unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                let devices: Vec<Device> = c.call_as("device.list", json!({})).await.unwrap();
                if devices
                    .iter()
                    .any(|d| d.id == id && d.status == DeviceStatus::Running)
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("{id} never ran on {}", paths.data.display());
        });
    }

    /// RB3b: a device action from the app goes through the bridge of the
    /// device's host, a local device's through the local one; once the
    /// host's bridge is gone, the action does nothing.
    #[test]
    fn a_device_action_goes_through_the_bridge_of_its_host() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let mini_root = tmp.path().join("mini");
        let Endpoint::Unix(socket) = JidrPaths::under(mini_root.join("j")).endpoint() else {
            panic!("a Unix socket");
        };
        let ssh = install_ssh(
            &tmp.path().join("bin"),
            &socket,
            &tmp.path().join("stop-mini"),
            false,
        );
        // SAFETY: no other thread runs yet; see the file's note.
        unsafe { std::env::set_var("JIDR_SSH", &ssh) };

        let rt = tokio::runtime::Runtime::new().unwrap();
        let local = rt
            .block_on(TestDaemon::start(&tmp.path().join("local")))
            .unwrap();
        let mini = rt.block_on(TestDaemon::start(&mini_root)).unwrap();
        let here = create(&rt, &local.paths, "Here");
        let on_mini = create(&rt, &mini.paths, "On mini");
        let mut hosts = Hosts::default();
        hosts.add("mini", &format!("ssh://{MINI}")).unwrap();
        hosts.save(&local.paths).unwrap();

        jidr_ui::offscreen::init().unwrap();
        let app = jidr_ui::AppWindow::new().unwrap();
        let (tx, rx) = mpsc::channel();
        let ctx = Rc::new(Ctx {
            app: app.clone_strong(),
            bridges: Bridges::new(local.paths.clone(), move |u| {
                let _ = tx.send(u);
            })
            .unwrap(),
            state: jidr_ui::app::state(),
            prefs: RefCell::default(),
            paths: local.paths.clone(),
            windows: RefCell::default(),
            catalog: RefCell::default(),
            pending_confirm: RefCell::default(),
            player: RefCell::default(),
            pending_exhausted: RefCell::default(),
        });
        ctx.bridges.connect_with(no_spawn());
        // What the app's sink keeps: each host's device list.
        let mut data = BTreeMap::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while data.len() < 2 && Instant::now() < deadline {
            if let Ok(Update::Data(h, d)) = rx.recv_timeout(Duration::from_millis(200))
                && d.devices.len() == 1
            {
                data.insert(h, d);
            }
        }
        assert_eq!(data.len(), 2, "both hosts' devices");
        ctx.state.borrow_mut().data = data;

        let mini_key = HostKey::Remote("mini".into());
        assert_eq!(ctx.bridge_of(on_mini).unwrap().host(), &mini_key);
        assert_eq!(ctx.bridge_of(here).unwrap().host(), &HostKey::Local);
        // Only mini's daemon has this device: it runs only if `device.start`
        // went through mini's bridge.
        jidr_ui::launcher::start(&ctx, on_mini);
        wait_running(&rt, &mini.paths, on_mini);
        jidr_ui::launcher::start(&ctx, here);
        wait_running(&rt, &local.paths, here);

        // Mini removed: its devices' actions have no bridge and do nothing.
        ctx.bridges.stop(&mini_key);
        assert!(ctx.bridge_of(on_mini).is_none());
        jidr_ui::launcher::stop(&ctx, on_mini);

        drop(ctx);
        rt.block_on(local.stop());
        rt.block_on(mini.stop());
    }

    #[test]
    fn a_remote_push_through_call_uploads_the_file_first() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let mini_root = tmp.path().join("mini");
        let Endpoint::Unix(socket) = JidrPaths::under(mini_root.join("j")).endpoint() else {
            panic!("a Unix socket");
        };
        let ssh = install_ssh(
            &tmp.path().join("bin"),
            &socket,
            &tmp.path().join("stop-mini"),
            false,
        );
        // SAFETY: no other thread runs yet; see the file's note.
        unsafe { std::env::set_var("JIDR_SSH", &ssh) };

        let rt = tokio::runtime::Runtime::new().unwrap();
        let local = rt
            .block_on(TestDaemon::start(&tmp.path().join("local")))
            .unwrap();
        let mini = rt.block_on(TestDaemon::start(&mini_root)).unwrap();
        // Mini has a running device whose `adb` keeps what it is pushed.
        rt.block_on(async {
            let c = Client::connect(&mini.paths.endpoint(), "test")
                .await
                .unwrap();
            c.call("device.create", json!({"name": "P", "image": "35"}))
                .await
                .unwrap();
            c.run("device.start", json!({"device": "P"}), |_| {})
                .await
                .unwrap();
        });
        let adb = Arc::new(Adb::default());
        let seen = adb.clone();
        install_fake_fn(
            &mini.studio.join("platform-tools"),
            "adb",
            move |call, reply| {
                seen.calls.lock().unwrap().push(call.line());
                if call.arg(0) == "push" {
                    *seen.pushed.lock().unwrap() = std::fs::read(call.arg(1)).unwrap();
                }
                reply.out("Success\n");
                0
            },
        )
        .unwrap();
        let mut hosts = Hosts::default();
        hosts.add("mini", &format!("ssh://{MINI}")).unwrap();
        hosts.save(&local.paths).unwrap();

        let (tx, rx) = mpsc::channel();
        let bridges = Bridges::new(local.paths.clone(), move |u| {
            let _ = tx.send(u);
        })
        .unwrap();
        bridges.connect_with(no_spawn());
        let mut rx = Waiter {
            rx,
            backlog: Vec::new(),
        };
        rx.wait(
            "mini's data",
            |u| matches!(u, Update::Data(h, d) if is_mini(h) && d.devices.len() == 1),
        );

        let file = tmp.path().join("notes.txt");
        std::fs::write(&file, b"from this machine").unwrap();
        let (done, answer) = mpsc::channel();
        bridges.get(&HostKey::Remote("mini".into())).unwrap().call(
            "file.push",
            json!({"device": "P", "local": file, "remote": "/sdcard/Download/notes.txt"}),
            move |r| {
                let _ = done.send(r);
            },
        );
        answer
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap();

        let log = adb.calls.lock().unwrap().join("\n");
        let push = log.lines().find(|l| l.contains("push")).expect(&log);
        let inside = mini.paths.transfers_dir();
        assert!(push.contains(&*inside.to_string_lossy()), "{push}");
        assert!(!push.contains(&*file.to_string_lossy()), "{push}");
        assert_eq!(*adb.pushed.lock().unwrap(), b"from this machine");
        let left = std::fs::read_dir(&inside).map_or(0, |d| d.count());
        assert_eq!(left, 0, "the upload is removed after the command");

        drop(bridges);
        rt.block_on(local.stop());
        rt.block_on(mini.stop());
    }

    /// Code review P2-1: an APK dropped on a saved host's device goes up
    /// once for every step (`app.inspect`, `file.install`, `app.launch`):
    /// `upload` moves it, each `call` sends the server's path, and `done`
    /// removes it.
    #[test]
    fn an_upload_serves_several_calls_and_is_removed_when_done() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let mini_root = tmp.path().join("mini");
        let Endpoint::Unix(socket) = JidrPaths::under(mini_root.join("j")).endpoint() else {
            panic!("a Unix socket");
        };
        let ssh = install_ssh(
            &tmp.path().join("bin"),
            &socket,
            &tmp.path().join("stop-mini"),
            false,
        );
        // SAFETY: no other thread runs yet; see the file's note.
        unsafe { std::env::set_var("JIDR_SSH", &ssh) };

        let rt = tokio::runtime::Runtime::new().unwrap();
        let local = rt
            .block_on(TestDaemon::start(&tmp.path().join("local")))
            .unwrap();
        let mini = rt.block_on(TestDaemon::start(&mini_root)).unwrap();
        rt.block_on(async {
            let c = Client::connect(&mini.paths.endpoint(), "test")
                .await
                .unwrap();
            c.call("device.create", json!({"name": "P", "image": "35"}))
                .await
                .unwrap();
            c.run("device.start", json!({"device": "P"}), |_| {})
                .await
                .unwrap();
        });
        let adb = Arc::new(Adb::default());
        let seen = adb.clone();
        install_fake_fn(
            &mini.studio.join("platform-tools"),
            "adb",
            move |call, reply| {
                seen.calls.lock().unwrap().push(call.line());
                reply.out("Success\n");
                0
            },
        )
        .unwrap();
        let mut hosts = Hosts::default();
        hosts.add("mini", &format!("ssh://{MINI}")).unwrap();
        hosts.save(&local.paths).unwrap();

        let (tx, rx) = mpsc::channel();
        let bridges = Bridges::new(local.paths.clone(), move |u| {
            let _ = tx.send(u);
        })
        .unwrap();
        bridges.connect_with(no_spawn());
        let mut rx = Waiter {
            rx,
            backlog: Vec::new(),
        };
        rx.wait(
            "mini's data",
            |u| matches!(u, Update::Data(h, d) if is_mini(h) && d.devices.len() == 1),
        );

        let apk = tmp.path().join("app.apk");
        std::fs::write(&apk, b"an apk").unwrap();
        let b = bridges.get(&HostKey::Remote("mini".into())).unwrap();
        assert!(b.is_remote());
        let inside = mini.paths.transfers_dir();
        let count = || std::fs::read_dir(&inside).map_or(0, |d| d.count());
        // On the bridges' runtime, as the app's drop handler runs it.
        let io = bridges.handle();
        let up = io
            .block_on(b.upload(
                "file.install",
                json!({"device": "P", "apk": apk, "replace": true}),
            ))
            .unwrap();
        let server = up.params()["apk"].as_str().unwrap().to_owned();
        assert!(server.starts_with(&*inside.to_string_lossy()), "{server}");
        for _ in 0..2 {
            io.block_on(up.call(
                "file.install",
                json!({"device": "P", "apk": server, "replace": true}),
            ))
            .unwrap();
        }
        assert_eq!(count(), 1, "one upload for both installs");

        let log = adb.calls.lock().unwrap().join("\n");
        let installs: Vec<&str> = log
            .lines()
            .filter(|l| l.split_whitespace().any(|w| w == "install"))
            .collect();
        assert_eq!(installs.len(), 2, "{log}");
        assert!(
            installs.iter().all(|l| l.contains(&server)),
            "both name the same server path: {log}"
        );
        assert!(!log.contains(&*apk.to_string_lossy()), "{log}");

        io.block_on(up.done());
        assert_eq!(count(), 0, "the upload is removed when done");

        drop(bridges);
        rt.block_on(local.stop());
        rt.block_on(mini.stop());
    }

    /// RB6: a command with an `out` path, sent through a saved host's
    /// bridge with a path on this machine (as the app's pulls, screenshots
    /// and recordings are), writes the file at that path here; the server
    /// keeps no copy. `file.pull` stands in for `media.screenshot`, which
    /// needs the emulator's gRPC that the fake backend doesn't serve: both
    /// are `out` paths moved by the same `with_files` (GAPS RA-46).
    #[test]
    fn a_remote_out_path_through_call_writes_the_file_here() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let mini_root = tmp.path().join("mini");
        let Endpoint::Unix(socket) = JidrPaths::under(mini_root.join("j")).endpoint() else {
            panic!("a Unix socket");
        };
        let ssh = install_ssh(
            &tmp.path().join("bin"),
            &socket,
            &tmp.path().join("stop-mini"),
            false,
        );
        // SAFETY: no other thread runs yet; see the file's note.
        unsafe { std::env::set_var("JIDR_SSH", &ssh) };

        let rt = tokio::runtime::Runtime::new().unwrap();
        let local = rt
            .block_on(TestDaemon::start(&tmp.path().join("local")))
            .unwrap();
        let mini = rt.block_on(TestDaemon::start(&mini_root)).unwrap();
        rt.block_on(async {
            let c = Client::connect(&mini.paths.endpoint(), "test")
                .await
                .unwrap();
            c.call("device.create", json!({"name": "P", "image": "35"}))
                .await
                .unwrap();
            c.run("device.start", json!({"device": "P"}), |_| {})
                .await
                .unwrap();
        });
        // Mini's `adb pull` writes the device's file where it is told.
        let adb = Arc::new(Adb::default());
        let seen = adb.clone();
        install_fake_fn(
            &mini.studio.join("platform-tools"),
            "adb",
            move |call, reply| {
                seen.calls.lock().unwrap().push(call.line());
                if call.arg(0) == "pull" {
                    std::fs::write(call.arg(2), b"from the device").unwrap();
                }
                reply.out("Success\n");
                0
            },
        )
        .unwrap();
        let mut hosts = Hosts::default();
        hosts.add("mini", &format!("ssh://{MINI}")).unwrap();
        hosts.save(&local.paths).unwrap();

        let (tx, rx) = mpsc::channel();
        let bridges = Bridges::new(local.paths.clone(), move |u| {
            let _ = tx.send(u);
        })
        .unwrap();
        bridges.connect_with(no_spawn());
        let mut rx = Waiter {
            rx,
            backlog: Vec::new(),
        };
        rx.wait(
            "mini's data",
            |u| matches!(u, Update::Data(h, d) if is_mini(h) && d.devices.len() == 1),
        );

        let here = tmp.path().join("saved").join("report.txt");
        std::fs::create_dir_all(here.parent().unwrap()).unwrap();
        let (done, answer) = mpsc::channel();
        bridges.get(&HostKey::Remote("mini".into())).unwrap().call(
            "file.pull",
            json!({"device": "P", "remote": "/sdcard/Download/report.txt", "local": here}),
            move |r| {
                let _ = done.send(r);
            },
        );
        let result = answer
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap();

        assert_eq!(std::fs::read(&here).unwrap(), b"from the device");
        let log = adb.calls.lock().unwrap().join("\n");
        let pull = log.lines().find(|l| l.contains("pull")).expect(&log);
        let inside = mini.paths.transfers_dir();
        assert!(pull.contains(&*inside.to_string_lossy()), "{pull}");
        assert!(!pull.contains(&*here.to_string_lossy()), "{pull}");
        assert!(
            !result.to_string().contains(&*inside.to_string_lossy()),
            "the result names no server path: {result}"
        );
        let left = std::fs::read_dir(&inside).map_or(0, |d| d.count());
        assert_eq!(left, 0, "the server's copy is removed once fetched");

        drop(bridges);
        rt.block_on(local.stop());
        rt.block_on(mini.stop());
    }
    /// RB5: Settings › Hosts › Add host with a bare `user@host` saves
    /// `ssh://user@host` in `hosts.json`, starts the host's bridge (which
    /// reaches the host's daemon through the fake `ssh`) and tests it. The
    /// test's answer comes back through Slint's event loop, which the
    /// offscreen platform doesn't run: the row says it is testing, and the
    /// same probe answers through the fake here.
    #[test]
    fn adding_a_host_in_settings_saves_it_starts_its_bridge_and_tests_it() {
        let tmp = jidr_testkit::short_tempdir().unwrap();
        let mini_root = tmp.path().join("mini");
        let Endpoint::Unix(socket) = JidrPaths::under(mini_root.join("j")).endpoint() else {
            panic!("a Unix socket");
        };
        let ssh = install_ssh(
            &tmp.path().join("bin"),
            &socket,
            &tmp.path().join("stop-mini"),
            false,
        );
        // SAFETY: no other thread runs yet; see the file's note.
        unsafe { std::env::set_var("JIDR_SSH", &ssh) };

        let rt = tokio::runtime::Runtime::new().unwrap();
        let local = rt
            .block_on(TestDaemon::start(&tmp.path().join("local")))
            .unwrap();
        let mini = rt.block_on(TestDaemon::start(&mini_root)).unwrap();
        create(&rt, &mini.paths, "On mini");

        jidr_ui::offscreen::init().unwrap();
        let app = jidr_ui::AppWindow::new().unwrap();
        let (tx, rx) = mpsc::channel();
        let ctx = Rc::new(Ctx {
            app: app.clone_strong(),
            bridges: Bridges::new(local.paths.clone(), move |u| {
                let _ = tx.send(u);
            })
            .unwrap(),
            state: jidr_ui::app::state(),
            prefs: RefCell::default(),
            paths: local.paths.clone(),
            windows: RefCell::default(),
            catalog: RefCell::default(),
            pending_confirm: RefCell::default(),
            player: RefCell::default(),
            pending_exhausted: RefCell::default(),
        });
        let win = jidr_ui::SettingsWindow::new().unwrap();
        jidr_ui::settings::hosts::wire(&win, &ctx);
        ctx.windows.borrow_mut().push(Box::new(win.clone_strong()));
        assert_eq!(win.get_hosts().row_count(), 0, "no hosts saved yet");

        // A reserved name is refused with jidr-client's words; nothing is saved.
        jidr_ui::settings::hosts::add(&ctx, &win.as_weak(), "local", MINI, "");
        assert!(
            win.get_add_error().contains("reserved"),
            "{}",
            win.get_add_error()
        );
        assert!(Hosts::load(&local.paths).unwrap().list().is_empty());

        win.set_add_open(true);
        jidr_ui::settings::hosts::add(&ctx, &win.as_weak(), "mini", MINI, "");
        let saved = Hosts::load(&local.paths).unwrap();
        assert_eq!(saved.get("mini").unwrap().url, format!("ssh://{MINI}"));
        assert!(!win.get_add_open(), "the sheet closed");
        let rows: Vec<_> = win.get_hosts().iter().collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "mini");
        assert!(rows[0].testing, "the new host is being tested");

        // Its bridge connects through the fake `ssh` and loads mini's device.
        let mut rx = Waiter {
            rx,
            backlog: Vec::new(),
        };
        rx.wait(
            "mini online",
            |u| matches!(u, Update::Conn(h, Conn::Online) if is_mini(h)),
        );
        rx.wait(
            "mini's device",
            |u| matches!(u, Update::Data(h, d) if is_mini(h) && d.devices.len() == 1),
        );
        let probe = rt
            .block_on(jidr_client::probe::probe_host(&local.paths, "mini", "gui"))
            .unwrap();
        assert_eq!(probe.devices, 1);
        assert!(jidr_ui::settings::hosts::probe_text(&probe).contains("1 device"));

        // Removing it stops the bridge and takes it out of hosts.json.
        jidr_ui::settings::hosts::remove(&ctx, "mini");
        assert!(ctx.bridges.get(&HostKey::Remote("mini".into())).is_none());
        assert!(Hosts::load(&local.paths).unwrap().list().is_empty());
        assert_eq!(win.get_hosts().row_count(), 0);

        drop(ctx);
        rt.block_on(local.stop());
        rt.block_on(mini.stop());
    }
}
