#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Xcode moving under a long-running daemon (#179): a `simctl` that has gone
//! is looked for again (`xcode-select -p`, else `xcrun --find simctl`) and
//! the call runs once more.

use std::path::{Path, PathBuf};

use jidr_simctl::{Locator, Simctl};
use jidr_testkit::install_fake;
use serde_json::json;

/// A fake `simctl` in `<developer>/usr/bin` that answers `list devices -j`.
fn simctl_in(developer: &Path) -> PathBuf {
    install_fake(
        &developer.join("usr").join("bin"),
        "simctl",
        &json!([{ "stdout": r#"{"devices":{}}"# }]),
    )
    .unwrap()
}

/// A fake `xcode-select` and `xcrun` printing `select` and `find` (exit 1
/// when `None`).
fn locator(dir: &Path, select: Option<&Path>, find: Option<&Path>) -> Locator {
    let rule = |p: Option<&Path>| match p {
        Some(p) => json!([{ "stdout": format!("{}\n", p.display()) }]),
        None => json!([{ "stderr": "xcrun: error: unable to find utility\n", "exit": 1 }]),
    };
    let tools = dir.join("tools");
    Locator {
        xcode_select: install_fake(&tools, "xcode-select", &rule(select)).unwrap(),
        xcrun: install_fake(&tools, "xcrun", &rule(find)).unwrap(),
    }
}

/// Where the daemon found `simctl` before Xcode was renamed.
fn stale(dir: &Path) -> PathBuf {
    dir.join("Xcode-27.1.app/Contents/Developer/usr/bin")
        .join(format!("simctl{}", std::env::consts::EXE_SUFFIX))
}

#[tokio::test]
async fn a_moved_xcode_is_found_again_from_xcode_select() {
    let dir = tempfile::tempdir().unwrap();
    let developer = dir.path().join("Xcode.app/Contents/Developer");
    let moved = simctl_in(&developer);
    let simctl =
        Simctl::new(stale(dir.path())).with_locator(locator(dir.path(), Some(&developer), None));
    let other = simctl.clone();

    assert!(simctl.devices().await.unwrap().is_empty());
    assert_eq!(simctl.bin(), moved);
    assert_eq!(
        other.bin(),
        moved,
        "clones (the daemon's cached one) follow"
    );
}

#[tokio::test]
async fn xcrun_is_asked_when_xcode_select_names_no_simctl() {
    let dir = tempfile::tempdir().unwrap();
    let moved = simctl_in(&dir.path().join("Xcode.app/Contents/Developer"));
    let simctl = Simctl::new(stale(dir.path())).with_locator(locator(
        dir.path(),
        Some(&dir.path().join("Xcode-27.1.app/Contents/Developer")),
        Some(&moved),
    ));
    assert!(simctl.devices().await.unwrap().is_empty());
    assert_eq!(simctl.bin(), moved);
}

#[tokio::test]
async fn without_xcode_the_error_names_the_missing_simctl() {
    let dir = tempfile::tempdir().unwrap();
    let gone = stale(dir.path());
    let simctl = Simctl::new(&gone).with_locator(locator(dir.path(), None, None));
    let e = simctl.devices().await.unwrap_err();
    assert_eq!(e.code, jidr_core::ErrorCode::Sdk, "{e}");
    assert!(
        e.message
            .contains(&format!("cannot run simctl at {}", gone.display())),
        "{e}"
    );
    assert_eq!(simctl.bin(), gone);

    // No locator (`$JIDR_SIMCTL`, tests): no second look.
    let e = Simctl::new(&gone).devices().await.unwrap_err();
    assert!(e.message.contains("cannot run simctl at"), "{e}");
}
