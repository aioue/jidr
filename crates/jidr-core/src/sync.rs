//! The pure rules of a synced folder (#27, D53), shared by the daemon's
//! `file.sync` engine and the client's watcher: which names a sync skips,
//! the debouncer that coalesces watcher events, the device folder, and a
//! listing of a host folder's files. No adb and no watcher here.
//!
//! Paths are relative to the synced host folder; the empty path is the
//! folder itself.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::{JidrError, JidrResult, display_path};

/// Skipped at any depth unless a sync opts out: version control and
/// dependency folders are big, rarely wanted on a device, and the cause of
/// most accidental huge syncs. `.DS_Store` is Finder's clutter.
pub const DEFAULT_IGNORE: [&str; 3] = [".git", "node_modules", ".DS_Store"];

/// A folder with more files than this (after skips) is refused unless the
/// caller raises `max_files`.
pub const DEFAULT_MAX_FILES: u64 = 10_000;

/// How long the folder must be quiet before a batch of changes goes out.
pub const QUIET: Duration = Duration::from_millis(300);

/// The longest a change waits while the folder keeps changing (a build
/// writing for minutes still reaches the device every 2 s).
pub const MAX_WAIT: Duration = Duration::from_secs(2);

/// File and folder names a sync skips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ignore {
    names: BTreeSet<String>,
}

impl Ignore {
    /// `defaults` adds [`DEFAULT_IGNORE`]; `extra` are more exact names.
    pub fn new(defaults: bool, extra: &[String]) -> Self {
        let mut names: BTreeSet<String> = extra
            .iter()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .collect();
        if defaults {
            names.extend(DEFAULT_IGNORE.iter().map(|n| n.to_string()));
        }
        Self { names }
    }

    pub fn names(&self) -> Vec<String> {
        self.names.iter().cloned().collect()
    }

    pub fn skips_name(&self, name: &OsStr) -> bool {
        name.to_str().is_some_and(|n| self.names.contains(n))
    }

    /// True when any part of `rel` is a skipped name.
    pub fn skips(&self, rel: &Path) -> bool {
        rel.components()
            .any(|c| matches!(c, Component::Normal(n) if self.skips_name(n)))
    }
}

/// Coalesces watcher events: a batch is due once the folder has been quiet
/// for [`QUIET`], or [`MAX_WAIT`] after its first change.
#[derive(Debug, Default)]
pub struct Debouncer {
    paths: BTreeSet<PathBuf>,
    first: Option<Instant>,
    last: Option<Instant>,
}

impl Debouncer {
    pub fn add(&mut self, rel: PathBuf, now: Instant) {
        self.paths.insert(rel);
        self.first.get_or_insert(now);
        self.last = Some(now);
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// When the pending batch is due; `None` when nothing is pending.
    pub fn deadline(&self) -> Option<Instant> {
        Some((self.last? + QUIET).min(self.first? + MAX_WAIT))
    }

    /// The pending paths, if they are due at `now`.
    pub fn take(&mut self, now: Instant) -> Option<BTreeSet<PathBuf>> {
        if self.deadline()? > now {
            return None;
        }
        self.first = None;
        self.last = None;
        Some(std::mem::take(&mut self.paths))
    }
}

/// The device folder: absolute, without `.`/`..` parts or a trailing `/`,
/// and not `/` itself.
pub fn device_folder(remote: Option<&str>, local: &Path) -> JidrResult<String> {
    let remote = match remote {
        Some(r) => r.trim().to_string(),
        None => {
            let name = local
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or_else(|| JidrError::usage("name the device folder with remote"))?;
            format!("/sdcard/Download/{name}")
        }
    };
    let bad = !remote.starts_with('/')
        || remote.contains(['\n', '\r', '\0'])
        || remote.split('/').any(|p| p == "." || p == "..");
    let trimmed = remote.trim_end_matches('/');
    if bad || trimmed.is_empty() {
        return Err(JidrError::usage(format!(
            "remote must be an absolute device folder other than /, without . or .. (got {remote:?})"
        )));
    }
    Ok(trimmed.to_string())
}

/// The `usage` error for a folder with more than `max_files` files.
pub fn too_many_files(root: &Path, max_files: u64, ignore: &Ignore) -> JidrError {
    JidrError::usage(format!(
        "{} has more than {} files (not counting {}); pick a smaller folder, skip more names, or raise max_files",
        display_path(root),
        max_files,
        ignore.names().join(", ")
    ))
    .with_data(json!({ "max_files": max_files }))
}

/// Every file under `root` that `ignore` doesn't skip, as paths relative to
/// `root`, sorted. Symlinks and other non-files are neither listed nor
/// followed; an unreadable subfolder is skipped. Fails with `usage` when
/// `root` can't be read or holds more than `max_files` files.
pub fn list_files(root: &Path, ignore: &Ignore, max_files: u64) -> JidrResult<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let abs = root.join(&rel);
        let entries = match std::fs::read_dir(&abs) {
            Ok(rd) => rd,
            Err(e) if rel.as_os_str().is_empty() => {
                return Err(JidrError::usage(format!(
                    "can't read {}: {e}",
                    display_path(&abs)
                )));
            }
            Err(_) => continue,
        };
        for e in entries.filter_map(Result::ok) {
            let name = e.file_name();
            if ignore.skips_name(&name) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(e.path()) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(rel.join(&name));
            } else if meta.is_file() {
                if out.len() as u64 >= max_files {
                    return Err(too_many_files(root, max_files, ignore));
                }
                out.push(rel.join(&name));
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn tree(files: &[&str]) -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        for f in files {
            let path = t.path().join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"12345").unwrap();
        }
        t
    }

    #[test]
    fn ignore_matches_any_component() {
        let i = Ignore::new(true, &["build".into(), " ".into()]);
        assert!(i.skips(&p("node_modules/x/y.js")));
        assert!(i.skips(&p("app/build/out.apk")));
        assert!(i.skips(&p("a/.git")));
        assert!(!i.skips(&p("src/git.rs")));
        assert!(!i.skips(&p("")));
        assert_eq!(
            i.names(),
            vec![".DS_Store", ".git", "build", "node_modules"]
        );
        assert!(!Ignore::new(false, &[]).skips(&p(".git/HEAD")));
    }

    #[test]
    fn debouncer_waits_for_quiet_but_not_forever() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut d = Debouncer::default();
        assert_eq!(d.deadline(), None);
        assert_eq!(d.take(ms(10_000)), None);
        d.add(p("a"), ms(0));
        d.add(p("a"), ms(100));
        d.add(p("b"), ms(200));
        assert_eq!(d.deadline(), Some(ms(500)));
        assert_eq!(d.take(ms(499)), None);
        assert_eq!(d.take(ms(500)).unwrap(), BTreeSet::from([p("a"), p("b")]));
        assert!(d.is_empty());
        assert_eq!(d.deadline(), None);
        // A folder that never goes quiet still flushes after MAX_WAIT.
        for i in 0..30 {
            d.add(p("log"), ms(1_000 + i * 100));
        }
        assert_eq!(d.deadline(), Some(ms(3_000)));
        assert!(d.take(ms(3_000)).is_some());
    }

    #[test]
    fn device_folders_are_absolute_and_tidy() {
        let local = Path::new("/Users/me/My Site");
        assert_eq!(
            device_folder(None, local).unwrap(),
            "/sdcard/Download/My Site"
        );
        assert_eq!(
            device_folder(Some(" /sdcard/www/ "), local).unwrap(),
            "/sdcard/www"
        );
        for bad in [
            "sdcard/x",
            "/",
            "///",
            "/sdcard/../data",
            "/sdcard/./x",
            "/a\nb",
        ] {
            assert!(device_folder(Some(bad), local).is_err(), "{bad:?}");
        }
        assert!(device_folder(None, Path::new("/")).is_err());
    }

    #[test]
    fn list_files_is_relative_sorted_and_skips_ignored_names() {
        let t = tree(&[
            "b.txt",
            "a/c.txt",
            "a/deep/d.txt",
            ".git/HEAD",
            "n/node_modules/x",
        ]);
        let got = list_files(t.path(), &Ignore::new(true, &[]), 100).unwrap();
        assert_eq!(got, vec![p("a/c.txt"), p("a/deep/d.txt"), p("b.txt")]);
        let all = list_files(t.path(), &Ignore::new(false, &[]), 100).unwrap();
        assert_eq!(all.len(), 5);
    }

    #[cfg(unix)]
    #[test]
    fn list_files_does_not_follow_symlinks() {
        let t = tree(&["a.txt", "sub/b.txt"]);
        std::os::unix::fs::symlink(t.path(), t.path().join("sub/loop")).unwrap();
        std::os::unix::fs::symlink(t.path().join("a.txt"), t.path().join("link")).unwrap();
        let got = list_files(t.path(), &Ignore::new(true, &[]), 100).unwrap();
        assert_eq!(got, vec![p("a.txt"), p("sub/b.txt")]);
    }

    #[test]
    fn list_files_refuses_too_many_files_and_unreadable_roots() {
        let t = tree(&["1", "2", "3", "node_modules/4"]);
        let ignore = Ignore::new(true, &[]);
        assert_eq!(list_files(t.path(), &ignore, 3).unwrap().len(), 3);
        let e = list_files(t.path(), &ignore, 2).unwrap_err();
        assert_eq!(e.code, crate::ErrorCode::Usage);
        assert!(e.message.contains("more than 2 files"), "{e}");
        assert_eq!(e.data.unwrap()["max_files"], 2);
        // The root is canonical, so verbatim on Windows (#175).
        let e = too_many_files(Path::new(r"\\?\C:\site"), 2, &ignore);
        assert!(e.message.starts_with(r"C:\site has"), "{e}");
        let e = list_files(&t.path().join("nope"), &ignore, 2).unwrap_err();
        assert_eq!(e.code, crate::ErrorCode::Usage);
    }
}
