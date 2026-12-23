//! `transfer.*` and the transfers folder (D53, decision 12), on the fake
//! backend.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use common::{Conn, Harness};
use jidr_daemon::transfers::{CHUNK_SIZE, EARLY_WAIT, WINDOW};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

async fn upload(c: &mut Conn, name: &str, bytes: &[u8]) -> Value {
    c.ok(
        "transfer.upload",
        json!({ "name": name, "size": bytes.len(), "sha256": sha(bytes) }),
    )
    .await
}

fn reason(e: &Value) -> &str {
    e["data"]["details"]["reason"].as_str().unwrap_or("")
}

fn code(e: &Value) -> &str {
    e["data"]["code"].as_str().unwrap_or("")
}

#[tokio::test]
async fn a_chunked_upload_finishes_with_the_right_hash_and_reads_back() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let bytes: Vec<u8> = (0..2500u32).map(|i| (i % 251) as u8).collect();
    let up = upload(&mut c, "app.bin", &bytes).await;
    assert_eq!(up["offset"], 0);
    assert_eq!(up["chunk_size"], 1024 * 1024);
    let id = up["id"].clone();
    let mut at = 0;
    for chunk in bytes.chunks(1000) {
        let r = c
            .ok(
                "transfer.write",
                json!({ "id": id, "offset": at, "data": b64(chunk) }),
            )
            .await;
        at += chunk.len();
        assert_eq!(r["offset"], at);
    }
    let done = c.ok("transfer.finish", json!({ "id": id })).await;
    assert_eq!(done["path"], up["path"]);
    assert_eq!(done["size"], 2500);
    let path = done["path"].as_str().unwrap();
    assert!(path.starts_with(h.paths.transfers_dir().to_str().unwrap()));
    assert_eq!(std::fs::read(path).unwrap(), bytes);

    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["files"][0]["path"], path);
    assert_eq!(list["files"][0]["sha256"], sha(&bytes));
    assert_eq!(list["uploads"], json!([]));

    // read in two parts: `len` is clamped, `eof` says when it ends.
    let r = c
        .ok(
            "transfer.read",
            json!({ "path": path, "offset": 0, "len": 2000 }),
        )
        .await;
    assert_eq!(r["eof"], false);
    let r2 = c
        .ok("transfer.read", json!({ "path": path, "offset": 2000 }))
        .await;
    assert_eq!(r2["eof"], true);
    let mut got = base64::engine::general_purpose::STANDARD
        .decode(r["data"].as_str().unwrap())
        .unwrap();
    got.extend(
        base64::engine::general_purpose::STANDARD
            .decode(r2["data"].as_str().unwrap())
            .unwrap(),
    );
    assert_eq!(got, bytes);
    h.stop().await;
}

#[tokio::test]
async fn a_wrong_hash_is_refused_and_leaves_nothing() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let up = c
        .ok(
            "transfer.upload",
            json!({ "name": "a.bin", "size": 3, "sha256": sha(b"abc") }),
        )
        .await;
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(b"xyz") }),
    )
    .await;
    let e = c.err("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(code(&e), "usage", "{e}");
    assert_eq!(reason(&e), "hash_mismatch", "{e}");
    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["files"], json!([]));
    assert_eq!(list["uploads"], json!([]));
    h.stop().await;
}

#[tokio::test]
async fn an_interrupted_upload_resumes_from_its_offset() {
    let h = Harness::start().await;
    let bytes = b"0123456789abcdef".to_vec();
    let mut first = h.client().await;
    let up = upload(&mut first, "r.bin", &bytes).await;
    first
        .ok(
            "transfer.write",
            json!({ "id": up["id"], "offset": 0, "data": b64(&bytes[..6]) }),
        )
        .await;
    drop(first);

    let mut c = h.client().await;
    let up = upload(&mut c, "r.bin", &bytes).await;
    assert_eq!(up["offset"], 6);
    // A chunk at the wrong offset names the right one.
    let e = c
        .err(
            "transfer.write",
            json!({ "id": up["id"], "offset": 0, "data": b64(&bytes[..6]) }),
        )
        .await;
    assert_eq!(reason(&e), "offset_mismatch", "{e}");
    assert_eq!(e["data"]["details"]["offset"], 6);
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 6, "data": b64(&bytes[6..]) }),
    )
    .await;
    let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(
        std::fs::read(done["path"].as_str().unwrap()).unwrap(),
        bytes
    );
    h.stop().await;
}

#[tokio::test]
async fn a_known_hash_answers_offset_equal_to_size() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let bytes = b"known content";
    let up = upload(&mut c, "k.txt", bytes).await;
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    c.ok("transfer.finish", json!({ "id": up["id"] })).await;

    let again = upload(&mut c, "k.txt", bytes).await;
    assert_eq!(again["offset"], bytes.len());
    let done = c.ok("transfer.finish", json!({ "id": again["id"] })).await;
    assert_eq!(done["path"], up["path"]);

    // Under another name the content is reused, not uploaded again.
    let other = upload(&mut c, "other.txt", bytes).await;
    assert_eq!(other["offset"], bytes.len());
    let done = c.ok("transfer.finish", json!({ "id": other["id"] })).await;
    assert_eq!(
        std::fs::read(done["path"].as_str().unwrap()).unwrap(),
        bytes
    );
    h.stop().await;
}

#[tokio::test]
async fn read_and_delete_refuse_paths_outside_the_folder() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let bytes = b"inside";
    let up = upload(&mut c, "in.txt", bytes).await;
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
    let inside = done["path"].as_str().unwrap().to_string();

    let outside = h.tmp.path().join("secret.txt");
    std::fs::write(&outside, "secret").unwrap();
    let dir = h.paths.transfers_dir();
    let dotdot = format!("{}/../secret.txt", dir.display());
    let sibling = format!("{}-evil/secret.txt", dir.display());
    for method in ["transfer.read", "transfer.delete"] {
        for path in [
            outside.to_str().unwrap(),
            "/etc/hosts",
            "relative/file.txt",
            "",
            dotdot.as_str(),
            sibling.as_str(),
        ] {
            let e = c.err(method, json!({ "path": path })).await;
            assert_eq!(code(&e), "usage", "{method} {path}: {e}");
        }
    }
    assert!(outside.exists());
    assert!(std::path::Path::new(&inside).exists());

    // The folder itself can't be deleted.
    let e = c
        .err("transfer.delete", json!({ "path": dir.to_str().unwrap() }))
        .await;
    assert_eq!(code(&e), "usage", "{e}");

    // A file of the folder can, and its empty folder goes with it.
    c.ok("transfer.delete", json!({ "path": inside })).await;
    assert!(!std::path::Path::new(&inside).exists());
    assert!(!std::path::Path::new(&inside).parent().unwrap().exists());
    h.stop().await;
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

/// Windows lets only an administrator, or anyone in Developer Mode, make
/// links (`ERROR_PRIVILEGE_NOT_HELD`).
fn may_not_link(e: &std::io::Error) -> bool {
    cfg!(windows) && e.raw_os_error() == Some(1314)
}

#[tokio::test]
async fn a_symlink_out_of_the_folder_is_refused() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let outside = h.tmp.path().join("secret.txt");
    std::fs::write(&outside, "secret").unwrap();
    let dir = h.paths.transfers_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let link = dir.join("link");
    match symlink(&outside, &link) {
        Err(e) if may_not_link(&e) => {
            eprintln!("skipped: this user may not make symlinks");
            h.stop().await;
            return;
        }
        made => made.unwrap(),
    }
    let dirlink = dir.join("dirlink");
    symlink(h.tmp.path(), &dirlink).unwrap();
    for path in [link, dirlink.join("secret.txt")] {
        for method in ["transfer.read", "transfer.delete"] {
            let e = c.err(method, json!({ "path": path })).await;
            assert_eq!(code(&e), "usage", "{method} {}: {e}", path.display());
        }
    }
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "secret");
    h.stop().await;
}

/// Regression (#188): a path that differs from the folder's only in letter
/// case was `usage` where the file system ignores case. Where case matters
/// it names another folder and stays refused, whatever is there.
#[tokio::test]
async fn a_path_in_another_case_is_inside_only_where_case_is_ignored() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let dir = h.paths.transfers_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("shot.png"), "inside").unwrap();
    let other = dir.with_file_name(
        dir.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_ascii_uppercase(),
    );
    let path = other.join("shot.png");
    if other.exists() {
        let r = c.ok("transfer.read", json!({ "path": path })).await;
        assert_eq!(r["data"], b64(b"inside"), "{r}");
        // A link, `..` or a sibling is no way out in this case either.
        let sibling = format!("{}-evil/shot.png", other.display());
        let dotdot = format!("{}/../secret.txt", other.display());
        for bad in [sibling, dotdot] {
            let e = c.err("transfer.read", json!({ "path": bad })).await;
            assert_eq!(code(&e), "usage", "{bad}: {e}");
        }
        c.ok("transfer.delete", json!({ "path": path })).await;
        assert!(!dir.join("shot.png").exists());
    } else {
        for there in [false, true] {
            if there {
                std::fs::create_dir(&other).unwrap();
                std::fs::write(&path, "outside").unwrap();
            }
            for method in ["transfer.read", "transfer.delete"] {
                let e = c.err(method, json!({ "path": path })).await;
                assert_eq!(code(&e), "usage", "{method}, there: {there}: {e}");
            }
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "outside");
    }
    h.stop().await;
}

/// Regression (#188): Windows doesn't replace or delete a file another
/// process has open (`adb push` shares it for reading only). That was
/// `unexpected`; it is `busy`, and the same call works once it is closed.
#[cfg(windows)]
#[tokio::test]
async fn a_file_open_elsewhere_is_busy_until_it_is_closed() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    let open = |path: &str| {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .unwrap()
    };
    let h = Harness::start().await;
    let mut c = h.client().await;
    let bytes = b"the apk";
    let up = upload(&mut c, "app.apk", bytes).await;
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    // The file is there before `finish` puts it there.
    let path = up["path"].as_str().unwrap();
    std::fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();

    let held = open(path);
    let e = c.err("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(code(&e), "busy", "{e}");
    drop(held);
    let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(done["path"], path);

    let held = open(path);
    let e = c.err("transfer.delete", json!({ "path": path })).await;
    assert_eq!(code(&e), "busy", "{e}");
    assert!(Path::new(path).exists());
    drop(held);
    c.ok("transfer.delete", json!({ "path": path })).await;
    assert!(!Path::new(path).exists());
    h.stop().await;
}

#[tokio::test]
async fn names_and_hashes_that_could_escape_are_usage_errors() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    for name in [
        "", ".", "..", "a/b", "../x", "a\\b", "a\nb", "C:x", "a:b", "x:stream", "a*b", "a?b",
    ] {
        let e = c
            .err(
                "transfer.upload",
                json!({ "name": name, "size": 1, "sha256": sha(b"x") }),
            )
            .await;
        assert_eq!(code(&e), "usage", "{name:?}: {e}");
    }
    for bad in ["", "abc", "../../etc", &"g".repeat(64)] {
        let e = c
            .err(
                "transfer.upload",
                json!({ "name": "x", "size": 1, "sha256": bad }),
            )
            .await;
        assert_eq!(code(&e), "usage", "{bad:?}: {e}");
    }
    h.stop().await;
}

#[tokio::test]
async fn an_upload_past_transfers_max_mb_is_refused() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("settings.set", json!({ "transfers_max_mb": 1 })).await;
    let big = vec![7u8; 1024 * 1024 + 1];
    let e = c
        .err(
            "transfer.upload",
            json!({ "name": "big", "size": big.len(), "sha256": sha(&big) }),
        )
        .await;
    assert_eq!(code(&e), "usage", "{e}");
    assert_eq!(reason(&e), "transfers_full", "{e}");

    // Under the cap alone, but a lying client can't grow past what is left.
    let half = vec![1u8; 700 * 1024];
    let a = upload(&mut c, "a", &half).await;
    c.ok(
        "transfer.write",
        json!({ "id": a["id"], "offset": 0, "data": b64(&half) }),
    )
    .await;
    let other = vec![2u8; 700 * 1024];
    let e = c
        .err(
            "transfer.upload",
            json!({ "name": "b", "size": other.len(), "sha256": sha(&other) }),
        )
        .await;
    assert_eq!(reason(&e), "transfers_full", "{e}");
    h.stop().await;
}

#[tokio::test]
async fn a_fifth_open_upload_on_one_connection_is_refused() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    for i in 0..4 {
        upload(&mut c, "f", format!("content {i}").as_bytes()).await;
    }
    let e = c
        .err(
            "transfer.upload",
            json!({ "name": "f", "size": 9, "sha256": sha(b"content 4") }),
        )
        .await;
    assert_eq!(code(&e), "usage", "{e}");
    assert_eq!(reason(&e), "too_many_uploads", "{e}");
    // Resuming one of the four isn't a fifth.
    let again = upload(&mut c, "f", b"content 0").await;
    assert_eq!(again["offset"], 0);
    // Another connection has its own four.
    let mut d = h.client().await;
    upload(&mut d, "f", b"content 4").await;
    h.stop().await;
}

#[tokio::test]
async fn the_expiry_pass_removes_every_file_older_than_a_day() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let old = b"an old output";
    let up = upload(&mut c, "old.bin", old).await;
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(old) }),
    )
    .await;
    let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
    let fresh = b"a fresh one";
    let kept = upload(&mut c, "fresh.bin", fresh).await;
    c.ok(
        "transfer.write",
        json!({ "id": kept["id"], "offset": 0, "data": b64(fresh) }),
    )
    .await;
    let kept = c.ok("transfer.finish", json!({ "id": kept["id"] })).await;
    // An unfinished upload goes too.
    let half = upload(&mut c, "half.bin", b"half of it").await;
    c.ok(
        "transfer.write",
        json!({ "id": half["id"], "offset": 0, "data": b64(b"half") }),
    )
    .await;

    let two_days = SystemTime::now() - Duration::from_secs(2 * 24 * 3600);
    let dir = h.paths.transfers_dir();
    let age = |p: &std::path::Path| {
        std::fs::OpenOptions::new()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(two_days)
            .unwrap();
    };
    age(std::path::Path::new(done["path"].as_str().unwrap()));
    age(&dir.join(format!("{}.part", sha(b"half of it"))));

    let removed = jidr_daemon::transfers::expire(&dir, SystemTime::now());
    assert_eq!(removed, 2);
    assert!(!std::path::Path::new(done["path"].as_str().unwrap()).exists());
    assert!(std::path::Path::new(kept["path"].as_str().unwrap()).exists());
    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["files"].as_array().unwrap().len(), 1);
    assert_eq!(list["uploads"], json!([]));
    // The folder an expired file sat in is gone with it.
    assert!(
        !std::path::Path::new(done["path"].as_str().unwrap())
            .parent()
            .unwrap()
            .exists()
    );
    // Its upload id is gone too: the client starts again.
    let e = c
        .err(
            "transfer.write",
            json!({ "id": half["id"], "offset": 4, "data": b64(b" of it") }),
        )
        .await;
    assert_eq!(code(&e), "not_found", "{e}");
    h.stop().await;
}

#[tokio::test]
async fn bad_chunks_are_usage_errors() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let up = upload(&mut c, "c", b"abcd").await;
    let e = c
        .err(
            "transfer.write",
            json!({ "id": up["id"], "offset": 0, "data": "not base64!" }),
        )
        .await;
    assert_eq!(code(&e), "usage", "{e}");
    let e = c
        .err(
            "transfer.write",
            json!({ "id": up["id"], "offset": 0, "data": b64(b"abcde") }),
        )
        .await;
    assert_eq!(reason(&e), "past_size", "{e}");
    let e = c.err("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(reason(&e), "incomplete", "{e}");
    let e = c
        .err(
            "transfer.write",
            json!({ "id": "00000000-0000-0000-0000-000000000000", "offset": 0, "data": "" }),
        )
        .await;
    assert_eq!(code(&e), "not_found", "{e}");
    h.stop().await;
}

#[tokio::test]
async fn a_planted_file_under_the_hash_folder_is_not_taken_for_the_content() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let bytes = b"the real bytes";
    let planted = h.paths.transfers_dir().join(sha(bytes));
    std::fs::create_dir_all(&planted).unwrap();
    std::fs::write(planted.join("x.apk"), b"xxxxxxxxxxxxxx").unwrap();
    for name in ["x.apk", "y.apk"] {
        let up = upload(&mut c, name, bytes).await;
        assert_eq!(up["offset"], 0, "{up}");
    }
    h.stop().await;
}

#[tokio::test]
async fn the_same_content_under_two_names_gets_two_ids_and_both_paths() {
    let h = Harness::start().await;
    let mut a = h.client().await;
    let mut b = h.client().await;
    let bytes = b"shared content";
    let up_a = upload(&mut a, "a.bin", bytes).await;
    let up_b = upload(&mut b, "b.bin", bytes).await;
    assert_ne!(up_a["id"], up_b["id"]);
    assert_ne!(up_a["path"], up_b["path"]);
    a.ok(
        "transfer.write",
        json!({ "id": up_a["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    let done = a.ok("transfer.finish", json!({ "id": up_a["id"] })).await;
    assert_eq!(
        std::fs::read(done["path"].as_str().unwrap()).unwrap(),
        bytes
    );
    // The second caller asks again: the content is known now, under a's name.
    let again = upload(&mut b, "b.bin", bytes).await;
    assert_eq!(again["offset"], bytes.len());
    let done = b.ok("transfer.finish", json!({ "id": again["id"] })).await;
    assert_eq!(done["path"], up_b["path"]);
    assert_eq!(
        std::fs::read(done["path"].as_str().unwrap()).unwrap(),
        bytes
    );
    h.stop().await;
}

/// Regression (#169): two connections uploading the same new file share one
/// copy, and the first to finish and delete it took it from the second.
#[tokio::test]
async fn two_connections_uploading_the_same_new_file_both_get_it() {
    let h = Harness::start().await;
    let mut a = h.client().await;
    let mut b = h.client().await;
    let bytes = b"one new file, two uploads at once";
    let up_a = upload(&mut a, "app.apk", bytes).await;
    let up_b = upload(&mut b, "app.apk", bytes).await;
    assert_eq!(up_a["id"], up_b["id"], "one upload, opened twice");
    assert_eq!(
        (up_a["offset"].clone(), up_b["offset"].clone()),
        (json!(0), json!(0))
    );

    a.ok(
        "transfer.write",
        json!({ "id": up_a["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    let done_a = a.ok("transfer.finish", json!({ "id": up_a["id"] })).await;
    // b is still writing: told the server holds it all, it goes on to finish.
    let e = b
        .err(
            "transfer.write",
            json!({ "id": up_b["id"], "offset": 0, "data": b64(bytes) }),
        )
        .await;
    assert_eq!(reason(&e), "offset_mismatch", "{e}");
    assert_eq!(e["data"]["details"]["offset"], bytes.len());
    let done_b = b.ok("transfer.finish", json!({ "id": up_b["id"] })).await;
    assert_eq!(done_a["path"], done_b["path"]);
    let path = done_a["path"].as_str().unwrap().to_owned();

    // a's command ended first: its delete leaves b's copy.
    let kept = a.ok("transfer.delete", json!({ "path": path })).await;
    assert_eq!(kept, json!({ "deleted": false, "in_use": true }));
    let read = b.ok("transfer.read", json!({ "path": path })).await;
    assert_eq!(read["data"], b64(bytes));
    // The last holder's delete removes it.
    let gone = b.ok("transfer.delete", json!({ "path": path })).await;
    assert_eq!(gone["deleted"], true);
    assert!(!std::path::Path::new(&path).exists());
    h.stop().await;
}

/// Regression (#169): uploads of one new content under two names share the
/// part; the first `finish` took it from the other, whose `write` and
/// `finish` were `not_found`.
#[tokio::test]
async fn two_names_uploaded_at_once_both_finish() {
    let h = Harness::start().await;
    let mut a = h.client().await;
    let mut b = h.client().await;
    let bytes = b"one content, two names";
    let up_a = upload(&mut a, "a.bin", bytes).await;
    let up_b = upload(&mut b, "b.bin", bytes).await;
    a.ok(
        "transfer.write",
        json!({ "id": up_a["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    a.ok("transfer.finish", json!({ "id": up_a["id"] })).await;
    let e = b
        .err(
            "transfer.write",
            json!({ "id": up_b["id"], "offset": 0, "data": b64(bytes) }),
        )
        .await;
    assert_eq!(reason(&e), "offset_mismatch", "{e}");
    let done = b.ok("transfer.finish", json!({ "id": up_b["id"] })).await;
    assert_eq!(done["path"], up_b["path"]);
    assert_eq!(
        std::fs::read(done["path"].as_str().unwrap()).unwrap(),
        bytes
    );
    h.stop().await;
}

/// Regression (#169): a file one connection deleted while another held it
/// goes when that one closes.
#[tokio::test]
async fn a_file_deleted_while_held_goes_when_its_last_holder_closes() {
    let h = Harness::start().await;
    let mut a = h.client().await;
    let mut b = h.client().await;
    let bytes = b"held by b";
    let up = upload(&mut a, "x.bin", bytes).await;
    a.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    let path = a.ok("transfer.finish", json!({ "id": up["id"] })).await["path"]
        .as_str()
        .unwrap()
        .to_owned();
    // b finds it known and holds it; it never deletes it itself.
    let known = upload(&mut b, "x.bin", bytes).await;
    assert_eq!(known["offset"], bytes.len());
    b.ok("transfer.finish", json!({ "id": known["id"] })).await;
    let kept = a.ok("transfer.delete", json!({ "path": path })).await;
    assert_eq!(kept["in_use"], true);
    assert!(std::path::Path::new(&path).exists());

    drop(b);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::path::Path::new(&path).exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the doomed file outlived its last holder"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // A file nobody else holds is deleted at once, as before.
    let bytes = b"only a's";
    let up = upload(&mut a, "y.bin", bytes).await;
    a.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    let path = a.ok("transfer.finish", json!({ "id": up["id"] })).await["path"]
        .as_str()
        .unwrap()
        .to_owned();
    let gone = a.ok("transfer.delete", json!({ "path": path })).await;
    assert_eq!(gone, json!({ "deleted": true }));
    h.stop().await;
}

/// Sends a `transfer.write` of `up` as request `id`, not waiting for its
/// answer. The pause lets the daemon handle it before what is sent next.
async fn send_write(c: &mut Conn, id: u64, up: &Value, offset: usize, chunk: &[u8]) {
    let req = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "transfer.write",
        "params": { "id": up["id"], "offset": offset, "data": b64(chunk) },
    });
    c.send_raw(&req.to_string()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
}

/// The next `n` answers, by request id.
async fn answers(c: &mut Conn, n: usize) -> BTreeMap<u64, Value> {
    let mut got = BTreeMap::new();
    while got.len() < n {
        let v = c.read().await;
        got.insert(v["id"].as_u64().unwrap(), v);
    }
    got
}

/// #180: chunks sent without waiting for each other can be handled in any
/// order. Here the worst: the last one first, and two uploads mixed.
#[tokio::test]
async fn chunks_handled_out_of_order_and_interleaved_give_the_right_files() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let a: Vec<u8> = (0..4000u32).map(|i| (i % 251) as u8).collect();
    let b: Vec<u8> = (0..4000u32).map(|i| (i % 241) as u8).collect();
    let up_a = upload(&mut c, "a.bin", &a).await;
    let up_b = upload(&mut c, "b.bin", &b).await;
    for k in [3, 2, 1] {
        let at = k * 1000;
        send_write(&mut c, 100 + k as u64, &up_a, at, &a[at..at + 1000]).await;
        send_write(&mut c, 200 + k as u64, &up_b, at, &b[at..at + 1000]).await;
    }
    // Held, not stored: nothing is written before its turn. Other commands
    // are answered meanwhile.
    let list = c.ok("transfer.list", json!({})).await;
    for up in list["uploads"].as_array().unwrap() {
        assert_eq!(up["offset"], 0, "{list}");
    }
    send_write(&mut c, 200, &up_b, 0, &b[..1000]).await;
    send_write(&mut c, 100, &up_a, 0, &a[..1000]).await;

    for (id, v) in answers(&mut c, 8).await {
        assert_eq!(v["result"]["offset"], (id % 100 + 1) * 1000, "{v}");
        assert_eq!(v["result"]["window"], WINDOW, "{v}");
    }
    for (up, bytes) in [(up_a, a), (up_b, b)] {
        let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
        let path = done["path"].as_str().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    h.stop().await;
}

/// #180: what the daemon holds is bounded in count, distance and time, and
/// giving up on it leaves the upload as it was.
#[tokio::test]
async fn chunks_whose_gap_is_never_filled_are_refused() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let up = c
        .ok(
            "transfer.upload",
            json!({ "name": "g.bin", "size": 8 * CHUNK_SIZE, "sha256": sha(b"never sent") }),
        )
        .await;
    let started = Instant::now();
    let far = (WINDOW - 1) * CHUNK_SIZE + 1;
    let e = c
        .err(
            "transfer.write",
            json!({ "id": up["id"], "offset": far, "data": b64(b"x") }),
        )
        .await;
    assert_eq!(reason(&e), "offset_mismatch", "too far ahead: {e}");

    for id in 0..WINDOW as u64 {
        send_write(&mut c, 100 + id, &up, 10 * (id as usize + 1), b"x").await;
    }
    let one_too_many = answers(&mut c, 1).await;
    assert!(started.elapsed() < EARLY_WAIT, "refused at once");
    let held = answers(&mut c, WINDOW - 1).await;
    assert!(started.elapsed() >= EARLY_WAIT, "the others were held");
    for v in one_too_many.values().chain(held.values()) {
        assert_eq!(reason(&v["error"]), "offset_mismatch", "{v}");
        assert_eq!(v["error"]["data"]["details"]["offset"], 0, "{v}");
    }

    // Their room is free again, and the upload goes on.
    send_write(&mut c, 201, &up, 3, b"def").await;
    send_write(&mut c, 200, &up, 0, b"abc").await;
    let v = answers(&mut c, 2).await;
    assert_eq!(v[&200]["result"]["offset"], 3, "{v:?}");
    assert_eq!(v[&201]["result"]["offset"], 6, "{v:?}");
    h.stop().await;
}

/// #180: held chunks count against `transfers_max_mb` when they are written,
/// and those behind a chunk that failed are refused at once.
#[tokio::test]
async fn a_failed_chunk_lets_the_ones_behind_it_go() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let part = 700 * 1024;
    let bytes: Vec<u8> = (0..3 * part).map(|i| (i % 251) as u8).collect();
    let before = c.ok("settings.get", json!({})).await["transfers_max_mb"].clone();
    let up = upload(&mut c, "f.bin", &bytes).await;
    c.ok("settings.set", json!({ "transfers_max_mb": 1 })).await;

    let started = Instant::now();
    for k in [2, 1, 0] {
        let at = k * part;
        send_write(&mut c, 100 + k as u64, &up, at, &bytes[at..at + part]).await;
    }
    let v = answers(&mut c, 3).await;
    assert!(
        started.elapsed() < EARLY_WAIT,
        "the last one waited in vain"
    );
    assert_eq!(v[&100]["result"]["offset"], part);
    assert_eq!(reason(&v[&101]["error"]), "transfers_full");
    assert_eq!(reason(&v[&102]["error"]), "offset_mismatch");
    assert_eq!(v[&102]["error"]["data"]["details"]["offset"], part);

    // With room again the upload resumes, and chunks are held as before.
    c.ok("settings.set", json!({ "transfers_max_mb": before }))
        .await;
    let up = upload(&mut c, "f.bin", &bytes).await;
    assert_eq!(up["offset"], part);
    for k in [2, 1] {
        let at = k * part;
        send_write(&mut c, 200 + k as u64, &up, at, &bytes[at..at + part]).await;
    }
    let v = answers(&mut c, 2).await;
    assert_eq!(v[&202]["result"]["offset"], 3 * part);
    let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
    let path = done["path"].as_str().unwrap();
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    h.stop().await;
}
