//! Synced folders (#27) over the socket: the fake backend, a real folder
//! watcher, and a fake adb that logs what it's asked to do.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{Conn, Harness};
use jidr_testkit::install_fake;
use serde_json::{Value, json};

/// Replaces the fake SDK's adb with one that logs its arguments.
fn logging_adb(h: &Harness) -> PathBuf {
    let log = h.tmp.path().join("adb.log");
    install_fake(
        &h.tmp.path().join("studio/platform-tools"),
        "adb",
        &json!([{ "log_args_to": log, "stdout": "ok\n" }]),
    )
    .unwrap();
    log
}

fn adb_log(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

/// Reads events until `pick` returns something, for at most 15 s.
async fn wait_for<T>(sub: &mut Conn, mut pick: impl FnMut(&str, &Value) -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let v = sub.read().await;
            if v["method"] == "event"
                && let Some(t) = pick(
                    v["params"]["topic"].as_str().unwrap_or_default(),
                    &v["params"]["data"],
                )
            {
                return t;
            }
        }
    })
    .await
    .expect("event never came")
}

/// Waits until a `file.sync.synced` of sync `id` satisfies `ok`.
async fn synced(sub: &mut Conn, id: &Value, ok: impl Fn(&Value) -> bool) -> Value {
    wait_for(sub, |topic, d| {
        (topic == "file.sync.synced" && &d["id"] == id && ok(d)).then(|| d.clone())
    })
    .await
}

async fn running_device(c: &mut Conn, name: &str) {
    c.ok("device.create", json!({ "name": name, "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": name })).await;
}

fn folder(h: &Harness) -> PathBuf {
    let dir = h.tmp.path().join("site");
    for (f, body) in [
        ("index.html", "<h1>hi</h1>"),
        ("css/app.css", "body{}"),
        ("node_modules/left-pad/index.js", "x"),
        (".git/HEAD", "ref"),
    ] {
        let p = dir.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    std::fs::canonicalize(dir).unwrap()
}

#[tokio::test]
async fn a_sync_mirrors_the_folder_then_each_change_until_the_device_stops() {
    let h = Harness::start().await;
    let log = logging_adb(&h);
    let mut c = h.client().await;
    let mut sub = h.client().await;
    sub.ok("events.subscribe", json!({ "topics": ["file.sync."] }))
        .await;
    running_device(&mut c, "P").await;
    let dir = folder(&h);

    let s = c
        .ok("file.sync.start", json!({ "device": "P", "local": dir }))
        .await;
    let id = s["id"].clone();
    assert_eq!(s["remote"], "/sdcard/Download/site");
    assert_eq!(s["files"], 2, ".git and node_modules are skipped: {s}");
    assert_eq!(s["ignore"], json!([".DS_Store", ".git", "node_modules"]));
    assert_eq!(s["state"], "mirroring");

    let first = synced(&mut sub, &id, |_| true).await;
    assert_eq!(first["pushed"], 2, "{first}");
    let l = adb_log(&log);
    assert!(
        l.contains("set -e; mkdir -p '/sdcard/Download/site'"),
        "{l}"
    );
    assert!(
        l.contains(&format!(
            "push {} {} /sdcard/Download/site/",
            dir.join("css").display(),
            dir.join("index.html").display()
        )),
        "the clean tree goes in one push: {l}"
    );
    assert!(!l.contains("node_modules") && !l.contains(".git"), "{l}");

    // A change goes out alone.
    std::fs::write(dir.join("css/app.css"), "body{color:red}").unwrap();
    synced(&mut sub, &id, |d| d["pushed"] == 1).await;
    let l = adb_log(&log);
    assert!(
        l.contains(&format!(
            "push {} /sdcard/Download/site/css/",
            dir.join("css/app.css").display()
        )),
        "{l}"
    );

    // Deleting on the host deletes on the device.
    std::fs::remove_file(dir.join("index.html")).unwrap();
    synced(&mut sub, &id, |d| d["removed"] == 1).await;
    assert!(
        adb_log(&log).contains("rm -rf '/sdcard/Download/site/index.html'"),
        "{}",
        adb_log(&log)
    );

    // Changes under a skipped folder never reach the device.
    std::fs::write(dir.join("node_modules/left-pad/index.js"), "y").unwrap();

    let list = c.ok("file.sync.list", json!({ "device": "P" })).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["id"], id);
    assert!(list[0]["pushed"].as_u64().unwrap() >= 3, "{list}");
    assert!(list[0]["last_error"].is_null(), "{list}");

    // One sync per device folder.
    let e = c
        .err(
            "file.sync.start",
            json!({ "device": "P", "local": dir, "remote": "/sdcard/Download/site/css" }),
        )
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");

    // Stopping the device ends the sync.
    c.ok("device.stop", json!({ "device": "P" })).await;
    let reason = wait_for(&mut sub, |topic, d| {
        (topic == "file.sync.stopped" && d["id"] == id).then(|| d["reason"].clone())
    })
    .await;
    assert_eq!(reason, "device_stopped");
    assert_eq!(c.ok("file.sync.list", json!({})).await, json!([]));
    assert!(!adb_log(&log).contains("node_modules"));
    h.stop().await;
}

/// An adb that refuses a push with a source for which `refuses` is true, and
/// logs the source names of each push: `ok a.js b.js` or `no a.js b.js`.
fn refusing_adb(h: &Harness, refuses: impl Fn(&str) -> bool + Send + Sync + 'static) -> PathBuf {
    failing_adb(h, refuses, |_| (0, "ok\n".into()))
}

/// [`refusing_adb`], where `shell` gives the exit code and output of a shell
/// command.
fn failing_adb(
    h: &Harness,
    refuses: impl Fn(&str) -> bool + Send + Sync + 'static,
    shell: impl Fn(&str) -> (i32, String) + Send + Sync + 'static,
) -> PathBuf {
    let pushes = h.tmp.path().join("pushes.log");
    let log = std::sync::Mutex::new(pushes.clone());
    std::fs::write(&pushes, "").unwrap();
    jidr_testkit::install_fake_fn(
        &h.tmp.path().join("studio/platform-tools"),
        "adb",
        move |call, reply| {
            if call.arg(0) == "shell" {
                let (code, out) = shell(call.arg(1));
                reply.out(out);
                return code;
            }
            if call.arg(0) != "push" {
                reply.out("ok\n");
                return 0;
            }
            let sources: Vec<String> = (1..)
                .map(|i| call.arg(i))
                .take_while(|a| !a.is_empty())
                .filter_map(|a| Some(Path::new(a).file_name()?.to_str()?.to_string()))
                .collect();
            let sources = &sources[..sources.len() - 1];
            let refused = sources.iter().any(|s| refuses(s));
            let line = format!(
                "{} {}\n",
                if refused { "no" } else { "ok" },
                sources.join(" ")
            );
            let log = log.lock().unwrap();
            let mut log = std::fs::File::options().append(true).open(&*log).unwrap();
            log.write_all(line.as_bytes()).unwrap();
            if refused {
                reply.err("adb: error: failed to copy: No space left on device\n");
                return 1;
            }
            0
        },
    )
    .unwrap();
    pushes
}

/// The names of all sources that reached the device.
fn arrived(pushes: &Path) -> Vec<String> {
    let log = std::fs::read_to_string(pushes).unwrap();
    log.lines()
        .filter_map(|l| l.strip_prefix("ok "))
        .flat_map(|l| l.split(' ').map(str::to_owned))
        .collect()
}

async fn arrives(pushes: &Path, name: &str) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while !arrived(pushes).iter().any(|a| a == name) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{name} was never sent"));
}

/// Waits for the next `file.sync.error`.
async fn fails(sub: &mut Conn, id: &Value) -> Value {
    wait_for(sub, |topic, d| {
        (topic == "file.sync.error" && &d["id"] == id).then(|| d.clone())
    })
    .await
}

/// Waits until nothing is left to send again.
async fn settles(c: &mut Conn) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while !c.ok("file.sync.list", json!({})).await[0]["last_error"].is_null() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the sync keeps its error");
}

/// A file that fails to copy doesn't take the rest of its batch with it, is
/// sent again until it arrives, and keeps `last_error` until then.
#[tokio::test]
async fn a_failed_copy_is_sent_again_and_keeps_its_error() {
    let h = Harness::start().await;
    let full = h.tmp.path().join("full");
    let flag = full.clone();
    let pushes = refusing_adb(&h, move |s| s == "a.js" && flag.exists());
    let mut c = h.client().await;
    let mut sub = h.client().await;
    sub.ok("events.subscribe", json!({ "topics": ["file.sync."] }))
        .await;
    running_device(&mut c, "P").await;
    let dir = h.tmp.path().join("dist");
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["a.js", "b.js"] {
        std::fs::write(dir.join(f), "1").unwrap();
    }
    std::fs::write(&full, "").unwrap();

    let s = c
        .ok("file.sync.start", json!({ "device": "P", "local": dir }))
        .await;
    let id = s["id"].clone();
    assert!(fails(&mut sub, &id).await.get("repeated").is_none());
    assert_eq!(arrived(&pushes), ["b.js"]);

    // A later change goes through, without waiting for another try of a.js;
    // the error stays while that is missing.
    std::fs::write(dir.join("c.js"), "1").unwrap();
    arrives(&pushes, "c.js").await;
    let log = std::fs::read_to_string(&pushes).unwrap();
    assert!(log.lines().any(|l| l == "ok c.js"), "{log}");
    assert!(!log.contains("a.js c.js"), "{log}");
    // Its batch ends with an event of its own.
    synced(&mut sub, &id, |d| d["pushed"] == 1).await;
    // A retry that fails the same way says so (the first one failed as part of
    // a longer push, so its message differs).
    while fails(&mut sub, &id).await["repeated"] != true {}
    let list = c.ok("file.sync.list", json!({})).await;
    assert!(
        list[0]["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("No space")),
        "{list}"
    );

    std::fs::remove_file(&full).unwrap();
    settles(&mut c).await;
    assert!(arrived(&pushes).contains(&"a.js".into()));
    let list = c.ok("file.sync.list", json!({})).await;
    assert!(list[0]["last_error"].is_null(), "{list}");
    h.stop().await;
}

/// Regression (#289): when the device's folders couldn't be prepared the files
/// were pushed all the same, maybe to the wrong place, and again at each retry.
#[tokio::test]
async fn nothing_is_pushed_until_the_device_folder_is_prepared() {
    let h = Harness::start().await;
    let broken = h.tmp.path().join("broken");
    std::fs::write(&broken, "").unwrap();
    let flag = broken.clone();
    let pushes = failing_adb(
        &h,
        |_| false,
        move |cmd| match cmd.contains("mkdir -p") && flag.exists() {
            true => (1, String::new()),
            false => (0, String::new()),
        },
    );
    let mut c = h.client().await;
    let mut sub = h.client().await;
    sub.ok("events.subscribe", json!({ "topics": ["file.sync."] }))
        .await;
    running_device(&mut c, "P").await;
    let dir = h.tmp.path().join("dist");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.js"), "1").unwrap();

    // The first copy, then a retry of it.
    let s = c
        .ok("file.sync.start", json!({ "device": "P", "local": dir }))
        .await;
    let id = s["id"].clone();
    let e = fails(&mut sub, &id).await;
    assert!(
        e["error"]
            .as_str()
            .is_some_and(|e| e.contains("failed: adb gave no reason")),
        "{e}"
    );
    while fails(&mut sub, &id).await["repeated"] != true {}
    // A change, which has a batch of its own.
    std::fs::write(dir.join("b.js"), "1").unwrap();
    fails(&mut sub, &id).await;
    assert_eq!(std::fs::read_to_string(&pushes).unwrap(), "");
    let list = c.ok("file.sync.list", json!({})).await;
    assert_eq!(list[0]["pushed"], 0, "{list}");

    std::fs::remove_file(&broken).unwrap();
    arrives(&pushes, "a.js").await;
    arrives(&pushes, "b.js").await;
    settles(&mut c).await;
    h.stop().await;
}

/// A path the device never takes fails alone: what is in the same batch, or
/// waits with it for the next retry, still arrives.
#[tokio::test]
async fn a_path_that_cannot_be_prepared_holds_up_nothing_else() {
    let h = Harness::start().await;
    let broken = h.tmp.path().join("broken");
    std::fs::write(&broken, "").unwrap();
    let flag = broken.clone();
    let pushes = failing_adb(
        &h,
        |_| false,
        move |cmd| {
            if !cmd.contains("/0bad") || !flag.exists() {
                return (0, String::new());
            }
            // The checks: the number of each that names a bad path.
            let unmet = cmd
                .split("; ")
                .filter(|c| c.contains("/0bad"))
                .filter_map(|c| Some(format!("{}\n", c.split_once("|| echo ")?.1)))
                .collect::<String>();
            match (unmet.is_empty(), cmd.contains("|| :")) {
                (false, _) => (0, unmet),
                (true, true) => (0, "mkdir: '0bad': Permission denied\n".into()),
                (true, false) => (1, String::new()),
            }
        },
    );
    let mut c = h.client().await;
    let mut sub = h.client().await;
    sub.ok("events.subscribe", json!({ "topics": ["file.sync."] }))
        .await;
    running_device(&mut c, "P").await;
    let dir = h.tmp.path().join("dist");
    // Something is skipped in `0bad`, so the first copy makes that folder.
    for f in ["0bad/node_modules/m.js", "0bad/x.js", "good.js", "web/y.js"] {
        let p = dir.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "1").unwrap();
    }
    let s = c
        .ok("file.sync.start", json!({ "device": "P", "local": dir }))
        .await;
    let id = s["id"].clone();
    let e = fails(&mut sub, &id).await;
    assert!(e["error"].as_str().unwrap().ends_with("Permission denied"));
    assert_eq!(arrived(&pushes), ["good.js", "web"], "{e}");
    let list = c.ok("file.sync.list", json!({})).await;
    assert_eq!(list[0]["pushed"], 2, "{list}");

    // The same for changes.
    for f in ["0bad1", "0bad2", "0bad3", "0bad4", "z.js"] {
        std::fs::write(dir.join(f), "1").unwrap();
    }
    arrives(&pushes, "z.js").await;
    assert!(!arrived(&pushes).iter().any(|a| a.starts_with("0bad")));

    std::fs::remove_file(&broken).unwrap();
    settles(&mut c).await;
    let arrived = arrived(&pushes);
    for f in ["x.js", "0bad1", "0bad4"] {
        assert!(arrived.contains(&f.into()), "{f}: {arrived:?}");
    }
    h.stop().await;
}

/// Regression: a folder that can't be scanned (too many files) failed its
/// whole batch, and every later one, as it was added to each.
#[tokio::test]
async fn a_folder_with_too_many_files_holds_up_nothing_else() {
    let h = Harness::start().await;
    let pushes = refusing_adb(&h, |_| false);
    let mut c = h.client().await;
    let mut sub = h.client().await;
    sub.ok("events.subscribe", json!({ "topics": ["file.sync."] }))
        .await;
    running_device(&mut c, "P").await;
    let dir = h.tmp.path().join("dist");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.js"), "1").unwrap();
    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "local": dir, "max_files": 2 }),
        )
        .await;
    let id = s["id"].clone();
    synced(&mut sub, &id, |_| true).await;

    // Moved in whole, so that no scan sees it half full.
    let big = h.tmp.path().join("big");
    std::fs::create_dir_all(&big).unwrap();
    for n in 0..3 {
        std::fs::write(big.join(format!("{n}.js")), "1").unwrap();
    }
    std::fs::rename(&big, dir.join("big")).unwrap();
    std::fs::write(dir.join("same_batch.js"), "1").unwrap();
    fails(&mut sub, &id).await;
    arrives(&pushes, "same_batch.js").await;
    std::fs::write(dir.join("later.js"), "1").unwrap();
    arrives(&pushes, "later.js").await;
    let list = c.ok("file.sync.list", json!({})).await;
    assert!(list[0]["last_error"].is_string(), "{list}");

    std::fs::remove_file(dir.join("big/0.js")).unwrap();
    settles(&mut c).await;
    let arrived = arrived(&pushes);
    assert!(arrived.contains(&"1.js".into()) && arrived.contains(&"2.js".into()));
    h.stop().await;
}

/// On a full device a round stops after a few failed pushes instead of trying
/// every file, and files that never copy don't keep the untried ones waiting.
#[tokio::test]
async fn a_full_device_costs_a_few_pushes_and_untried_files_go_first() {
    const FILES: usize = 300;
    let h = Harness::start().await;
    let full = h.tmp.path().join("full");
    std::fs::write(&full, "").unwrap();
    let flag = full.clone();
    let pushes = refusing_adb(&h, move |s| s.starts_with("0bad") || flag.exists());
    let mut c = h.client().await;
    let mut sub = h.client().await;
    sub.ok("events.subscribe", json!({ "topics": ["file.sync."] }))
        .await;
    running_device(&mut c, "P").await;
    let dir = h.tmp.path().join("dist");
    std::fs::create_dir_all(&dir).unwrap();
    for n in 0..3 {
        std::fs::write(dir.join(format!("0bad{n}")), "1").unwrap();
    }
    for n in 0..FILES {
        std::fs::write(dir.join(format!("f{n:03}")), "1").unwrap();
    }
    let s = c
        .ok("file.sync.start", json!({ "device": "P", "local": dir }))
        .await;
    let id = s["id"].clone();
    fails(&mut sub, &id).await;
    // One for the first 200 files, then three single ones.
    let log = std::fs::read_to_string(&pushes).unwrap();
    assert_eq!(log.lines().count(), 4, "{log}");

    std::fs::remove_file(&full).unwrap();
    // Not just the last one: a round that began on the full device leaves the
    // files it tried for later.
    for n in 0..FILES {
        arrives(&pushes, &format!("f{n:03}")).await;
    }
    assert!(!arrived(&pushes).iter().any(|a| a.starts_with("0bad")));
    h.stop().await;
}

#[tokio::test]
async fn stop_takes_an_id_prefix() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut c = h.client().await;
    running_device(&mut c, "P").await;
    let dir = folder(&h);
    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "local": dir, "remote": "/sdcard/www/" }),
        )
        .await;
    assert_eq!(s["remote"], "/sdcard/www");
    let id = s["id"].as_str().unwrap();
    let stopped = c.ok("file.sync.stop", json!({ "id": &id[..8] })).await;
    assert_eq!(stopped["id"], id);
    assert_eq!(c.ok("file.sync.list", json!({})).await, json!([]));
    let e = c.err("file.sync.stop", json!({ "id": id })).await;
    assert_eq!(e["data"]["code"], "not_found", "{e}");
    h.stop().await;
}

#[tokio::test]
async fn bad_starts_are_refused() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut c = h.client().await;
    let dir = folder(&h);
    c.ok("device.create", json!({ "name": "Off", "image": "35" }))
        .await;
    let e = c
        .err("file.sync.start", json!({ "device": "Off", "local": dir }))
        .await;
    assert_eq!(e["data"]["code"], "not_found", "a stopped device: {e}");

    running_device(&mut c, "P").await;
    for (params, why) in [
        (json!({ "device": "P", "local": "site" }), "a relative path"),
        (
            json!({ "device": "P", "local": dir.join("index.html") }),
            "a file",
        ),
        (
            json!({ "device": "P", "local": dir, "remote": "/" }),
            "the device root",
        ),
        (
            json!({ "device": "P", "local": dir, "max_files": 1 }),
            "too many files",
        ),
    ] {
        let e = c.err("file.sync.start", params).await;
        assert_eq!(e["data"]["code"], "usage", "{why}: {e}");
    }
    // Opting out of the default skips counts them again.
    let e = c
        .err(
            "file.sync.start",
            json!({ "device": "P", "local": dir, "no_default_ignore": true, "max_files": 3 }),
        )
        .await;
    assert!(
        e["message"].as_str().unwrap().contains("more than 3 files"),
        "{e}"
    );
    assert_eq!(c.ok("file.sync.list", json!({})).await, json!([]));
    h.stop().await;
}
