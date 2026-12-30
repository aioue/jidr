//! The pure part of `file.sync` (#27): which host paths a sync skips, the
//! adb batches of a mirror with its file-count guard, the debouncer that
//! coalesces watcher events, and the plan that turns changed paths into
//! device operations. No adb and no watcher here, so it's unit-tested on
//! temp folders.
//!
//! Paths are relative to the synced host folder; the empty path is the
//! folder itself.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use jidr_core::sync::{Ignore, too_many_files};
use jidr_core::{JidrError, JidrResult, display_path};

/// Source paths per `adb push`, so a command line stays well under the
/// host's argument limit.
pub const PUSH_CHUNK: usize = 200;

/// Bytes per device shell script; old adb shell protocols cap a command at
/// 4 KiB.
pub const SCRIPT_LIMIT: usize = 4000;

/// One `adb push` (in [`PUSH_CHUNK`]s): `sources` (absolute host paths,
/// files or whole folders) into the device folder `dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    /// Relative to the synced folder.
    pub dir: PathBuf,
    pub sources: Vec<PathBuf>,
    /// Files the sources hold, for progress.
    pub files: u64,
    /// `adb push --sync`: skip files the device already has at least as new.
    pub newer_only: bool,
}

/// How to copy a host folder to the device: create `mkdirs`, then run the
/// batches. A folder without anything skipped inside goes as one source of
/// its parent's batch, so a clean tree costs one `adb push`; only folders
/// holding something skipped are walked into.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mirror {
    pub files: u64,
    pub bytes: u64,
    pub mkdirs: Vec<PathBuf>,
    pub batches: Vec<Batch>,
}

/// Plans copying `sub` (relative to `root`, empty for all of it). Fails
/// with `usage` past `max_files` files, without walking further.
pub fn scan(root: &Path, sub: &Path, ignore: &Ignore, max_files: u64) -> JidrResult<Mirror> {
    let abs = root.join(sub);
    let mut walk = Walk {
        root,
        ignore,
        max_files,
        files: 0,
        bytes: 0,
    };
    let dir = walk.dir(&abs, sub, true)?;
    Ok(Mirror {
        files: walk.files,
        bytes: walk.bytes,
        mkdirs: dir.mkdirs,
        batches: dir.batches,
    })
}

struct Walk<'a> {
    root: &'a Path,
    ignore: &'a Ignore,
    max_files: u64,
    files: u64,
    bytes: u64,
}

/// A walked folder: `clean` when nothing inside was skipped.
struct Walked {
    clean: bool,
    files: u64,
    mkdirs: Vec<PathBuf>,
    batches: Vec<Batch>,
}

impl Walk<'_> {
    fn count(&mut self, len: u64) -> JidrResult<()> {
        self.files += 1;
        self.bytes += len;
        if self.files > self.max_files {
            return Err(too_many_files(self.root, self.max_files, self.ignore));
        }
        Ok(())
    }

    fn dir(&mut self, abs: &Path, rel: &Path, top: bool) -> JidrResult<Walked> {
        let entries = match std::fs::read_dir(abs) {
            Ok(rd) => rd,
            Err(e) if top => {
                return Err(JidrError::usage(format!(
                    "can't read {}: {e}",
                    display_path(abs)
                )));
            }
            Err(e) => {
                tracing::warn!(path = %abs.display(), "file.sync skips an unreadable folder: {e}");
                return Ok(Walked {
                    clean: false,
                    files: 0,
                    mkdirs: Vec::new(),
                    batches: Vec::new(),
                });
            }
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        let mut clean = true;
        let mut files = 0;
        let mut sources = Vec::new();
        let mut in_sources = 0;
        let mut mkdirs = vec![rel.to_path_buf()];
        let mut nested = Vec::new();
        for e in entries {
            let name = e.file_name();
            if self.ignore.skips_name(&name) {
                clean = false;
                continue;
            }
            let path = e.path();
            // Not followed: a link could leave the folder or loop.
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                clean = false;
                continue;
            };
            if meta.is_dir() {
                let d = self.dir(&path, &rel.join(&name), false)?;
                files += d.files;
                if d.clean {
                    sources.push(path);
                    in_sources += d.files;
                } else {
                    clean = false;
                    mkdirs.extend(d.mkdirs);
                    nested.extend(d.batches);
                }
            } else if meta.is_file() {
                self.count(meta.len())?;
                files += 1;
                sources.push(path);
                in_sources += 1;
            } else {
                clean = false;
            }
        }
        let mut batches = Vec::new();
        if !sources.is_empty() {
            batches.push(Batch {
                dir: rel.to_path_buf(),
                sources,
                files: in_sources,
                newer_only: false,
            });
        }
        batches.extend(nested);
        Ok(Walked {
            clean,
            files,
            mkdirs,
            batches,
        })
    }
}

/// What a changed path is on the host now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Now {
    Gone,
    File,
    Dir,
    /// A symlink, socket or pipe: not synced.
    Other,
}

/// What [`plan`] asks the device to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Remove(PathBuf),
    PushFile(PathBuf),
    PushDir(PathBuf),
}

/// Turns changed paths into device operations by what each one is now (the
/// event kinds aren't trusted: FSEvents merges them, and a rename arrives as
/// its two paths). Gone → `Remove`, a file → `PushFile`, a folder →
/// `PushDir`. Paths inside a folder that is removed or pushed whole are
/// dropped, as are skipped names; but not one that is gone from a pushed
/// folder, since a push deletes nothing. The folder itself is never removed: a
/// sync whose folder is gone stops instead.
pub fn plan(changed: &BTreeSet<PathBuf>, ignore: &Ignore, now: impl Fn(&Path) -> Now) -> Vec<Op> {
    let mut ops = Vec::new();
    // Ancestors sort before their descendants (Path orders by component).
    let mut removed: Vec<&Path> = Vec::new();
    let mut pushed: Vec<&Path> = Vec::new();
    for rel in changed {
        if ignore.skips(rel) || removed.iter().any(|w| rel.starts_with(w)) {
            continue;
        }
        let is = now(rel);
        if is != Now::Gone && pushed.iter().any(|w| rel.starts_with(w)) {
            continue;
        }
        match is {
            Now::Gone if rel.as_os_str().is_empty() => {}
            Now::Gone => {
                removed.push(rel);
                ops.push(Op::Remove(rel.clone()));
            }
            Now::Dir => {
                pushed.push(rel);
                ops.push(Op::PushDir(rel.clone()));
            }
            Now::File => ops.push(Op::PushFile(rel.clone())),
            Now::Other => {}
        }
    }
    ops
}

/// What `rel` under `root` is now, without following a symlink.
pub fn probe(root: &Path, rel: &Path) -> Now {
    match std::fs::symlink_metadata(root.join(rel)) {
        Err(_) => Now::Gone,
        Ok(m) if m.is_dir() => Now::Dir,
        Ok(m) if m.is_file() => Now::File,
        Ok(_) => Now::Other,
    }
}

/// `base` on the device joined with `rel` (always `/`-separated).
pub fn remote_path(base: &str, rel: &Path) -> String {
    let mut out = base.trim_end_matches('/').to_string();
    for c in rel.components() {
        if let Component::Normal(n) = c {
            out.push('/');
            out.push_str(&n.to_string_lossy());
        }
    }
    if out.is_empty() { "/".into() } else { out }
}

/// `cmd 'a' 'b' …` as few commands as fit in `limit` bytes each.
pub fn pack(cmd: &str, args: &[String], limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for a in args {
        let q = jidr_adb::shell_quote(a);
        if !cur.is_empty() && cur.len() + 1 + q.len() > limit {
            out.push(std::mem::take(&mut cur));
        }
        if cur.is_empty() {
            cur.push_str(cmd);
        }
        cur.push(' ');
        cur.push_str(&q);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Joins commands into `set -e` scripts of at most `limit` bytes (a longer
/// single command gets a script of its own).
pub fn scripts(commands: &[String], limit: usize) -> Vec<String> {
    const HEAD: &str = "set -e";
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in commands {
        if !cur.is_empty() && cur.len() + 2 + c.len() > limit {
            out.push(std::mem::take(&mut cur));
        }
        if cur.is_empty() {
            cur.push_str(HEAD);
        }
        cur.push_str("; ");
        cur.push_str(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The device commands that prepare `ops`: removals, a file where a folder
/// was (and the reverse), and the folders pushes land in. `mkdirs` are the
/// folders of the `PushDir` scans. `limit` is [`pack`]'s: 0 gives each path a
/// command of its own.
pub fn prepare(remote: &str, ops: &[Op], mkdirs: &[PathBuf], limit: usize) -> Vec<String> {
    let mut commands = Vec::new();
    let removes: Vec<String> = ops
        .iter()
        .filter_map(|o| match o {
            Op::Remove(r) => Some(remote_path(remote, r)),
            _ => None,
        })
        .collect();
    commands.extend(pack("rm -rf", &removes, limit));
    let mut dirs = BTreeSet::new();
    for o in ops {
        match o {
            Op::PushFile(r) => {
                let q = jidr_adb::shell_quote(&remote_path(remote, r));
                commands.push(format!("{{ [ ! -d {q} ] || rm -rf {q}; }}"));
                dirs.insert(remote_path(remote, r.parent().unwrap_or(Path::new(""))));
            }
            Op::PushDir(r) => {
                let q = jidr_adb::shell_quote(&remote_path(remote, r));
                commands.push(format!("{{ [ -d {q} ] || rm -f {q}; }}"));
            }
            Op::Remove(_) => {}
        }
    }
    dirs.extend(mkdirs.iter().map(|d| remote_path(remote, d)));
    let dirs: Vec<String> = dirs.into_iter().collect();
    commands.extend(pack("mkdir -p", &dirs, limit));
    commands
}

/// What must hold on the device before the pushes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Need {
    /// Deleted.
    Gone(PathBuf),
    /// Not a folder: a file is pushed there, and would land inside it.
    NoFolder(PathBuf),
    /// A folder: files are pushed into it.
    Folder(PathBuf),
}

/// What [`prepare`] is to bring about for `ops`, `mkdirs` and `batches`.
pub fn needs(ops: &[Op], mkdirs: &[PathBuf], batches: &[Batch]) -> Vec<Need> {
    let dirs: BTreeSet<&PathBuf> = mkdirs
        .iter()
        .chain(batches.iter().map(|b| &b.dir))
        .collect();
    // Shared storage ignores case: after `Web` became `web`, `Web` is still
    // there, and removing it again would delete the new folder.
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let made: Vec<PathBuf> = dirs.iter().map(|d| lower(d)).collect();
    let ops = ops.iter().filter_map(|o| match o {
        Op::Remove(r) => {
            let gone = lower(r);
            let renamed = made.iter().any(|d| d.starts_with(&gone));
            (!renamed).then(|| Need::Gone(r.clone()))
        }
        Op::PushFile(r) => Some(Need::NoFolder(r.clone())),
        Op::PushDir(_) => None,
    });
    ops.chain(dirs.iter().map(|d| Need::Folder((*d).clone())))
        .collect()
}

/// Device commands that print the index of each of `needs` that doesn't hold.
pub fn checks(remote: &str, needs: &[Need]) -> Vec<String> {
    let check = |(i, need): (usize, &Need)| {
        let (test, path) = match need {
            Need::Gone(p) => ("! -e", p),
            Need::NoFolder(p) => ("! -d", p),
            Need::Folder(p) => ("-d", p),
        };
        let q = jidr_adb::shell_quote(&remote_path(remote, path));
        format!("[ {test} {q} ] || echo {i}")
    };
    needs.iter().enumerate().map(check).collect()
}

/// The batches that push `ops`' files, grouped by device folder.
pub fn file_batches(root: &Path, ops: &[Op]) -> Vec<Batch> {
    let mut batches: Vec<Batch> = Vec::new();
    for o in ops {
        let Op::PushFile(r) = o else { continue };
        let dir = r.parent().unwrap_or(Path::new("")).to_path_buf();
        match batches.iter_mut().find(|b| b.dir == dir) {
            Some(b) => {
                b.sources.push(root.join(r));
                b.files += 1;
            }
            None => batches.push(Batch {
                dir,
                sources: vec![root.join(r)],
                files: 1,
                newer_only: false,
            }),
        }
    }
    batches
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
            if f.ends_with('/') {
                std::fs::create_dir_all(&path).unwrap();
            } else {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"12345").unwrap();
            }
        }
        t
    }

    #[test]
    fn a_clean_tree_is_one_push() {
        let t = tree(&["a.txt", "img/b.png", "img/deep/c.png", "empty/"]);
        let m = scan(t.path(), Path::new(""), &Ignore::new(true, &[]), 100).unwrap();
        assert_eq!(m.files, 3);
        assert_eq!(m.bytes, 15);
        assert_eq!(m.mkdirs, vec![p("")]);
        assert_eq!(m.batches.len(), 1);
        assert_eq!(m.batches[0].dir, p(""));
        assert_eq!(m.batches[0].files, 3);
        assert_eq!(
            m.batches[0].sources,
            vec![
                t.path().join("a.txt"),
                t.path().join("empty"),
                t.path().join("img")
            ]
        );
    }

    #[test]
    fn skipped_names_split_their_folders_only() {
        let t = tree(&[
            "README.md",
            ".git/HEAD",
            "web/node_modules/x/index.js",
            "web/src/app.js",
            "web/package.json",
            "docs/a.md",
        ]);
        let m = scan(t.path(), Path::new(""), &Ignore::new(true, &[]), 100).unwrap();
        assert_eq!(m.files, 4, "{m:?}");
        assert_eq!(m.mkdirs, vec![p(""), p("web")]);
        assert_eq!(
            m.batches,
            vec![
                Batch {
                    dir: p(""),
                    sources: vec![t.path().join("README.md"), t.path().join("docs")],
                    files: 2,
                    newer_only: false,
                },
                Batch {
                    dir: p("web"),
                    sources: vec![t.path().join("web/package.json"), t.path().join("web/src")],
                    files: 2,
                    newer_only: false,
                },
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_followed() {
        let t = tree(&["a.txt", "sub/b.txt"]);
        std::os::unix::fs::symlink(t.path(), t.path().join("sub/loop")).unwrap();
        let m = scan(t.path(), Path::new(""), &Ignore::new(true, &[]), 100).unwrap();
        assert_eq!(m.files, 2);
        assert_eq!(m.mkdirs, vec![p(""), p("sub")]);
    }

    #[test]
    fn too_many_files_is_refused_with_the_limit() {
        let t = tree(&["1", "2", "3", "node_modules/4", "node_modules/5"]);
        let ignore = Ignore::new(true, &[]);
        assert_eq!(scan(t.path(), Path::new(""), &ignore, 3).unwrap().files, 3);
        let e = scan(t.path(), Path::new(""), &ignore, 2).unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::Usage);
        assert!(e.message.contains("more than 2 files"), "{e}");
        assert!(e.message.contains("node_modules"), "{e}");
        assert_eq!(e.data.unwrap()["max_files"], 2);
    }

    #[test]
    fn scanning_a_subfolder_keeps_its_relative_place() {
        let t = tree(&["a/b/c.txt", "a/b/.DS_Store"]);
        let m = scan(t.path(), Path::new("a/b"), &Ignore::new(true, &[]), 10).unwrap();
        assert_eq!(m.mkdirs, vec![p("a/b")]);
        assert_eq!(m.batches[0].dir, p("a/b"));
        assert_eq!(m.batches[0].sources, vec![t.path().join("a/b/c.txt")]);
        assert!(scan(t.path(), Path::new("nope"), &Ignore::new(true, &[]), 10).is_err());
    }

    #[test]
    fn plan_follows_what_paths_are_now() {
        let changed = BTreeSet::from([
            p("old.txt"),
            p("new.txt"),
            p("moved"),
            p("moved/inner.txt"),
            p("gone"),
            p("gone/x/y.txt"),
            p("node_modules/z.js"),
            p("link"),
        ]);
        let ops = plan(&changed, &Ignore::new(true, &[]), |r| {
            match r.to_str().unwrap() {
                "new.txt" | "moved/inner.txt" => Now::File,
                "moved" => Now::Dir,
                "link" => Now::Other,
                _ => Now::Gone,
            }
        });
        assert_eq!(
            ops,
            vec![
                Op::Remove(p("gone")),
                Op::PushDir(p("moved")),
                Op::PushFile(p("new.txt")),
                Op::Remove(p("old.txt")),
            ]
        );
    }

    /// Regression: a file deleted from a folder that was pushed in the same
    /// batch stayed on the device.
    #[test]
    fn a_deletion_inside_a_pushed_folder_still_deletes() {
        let t = tree(&["d/new.txt"]);
        let changed = BTreeSet::from([p("d"), p("d/new.txt"), p("d/old"), p("d/old/x.txt")]);
        let ops = plan(&changed, &Ignore::new(true, &[]), |r| probe(t.path(), r));
        assert_eq!(ops, vec![Op::PushDir(p("d")), Op::Remove(p("d/old"))]);
    }

    /// A rename (`a.txt` → `b.txt`) arrives as both paths: the old one is
    /// removed and the new one pushed.
    #[test]
    fn a_rename_removes_the_old_path_and_pushes_the_new() {
        let t = tree(&["b.txt"]);
        let changed = BTreeSet::from([p("a.txt"), p("b.txt")]);
        let ops = plan(&changed, &Ignore::new(true, &[]), |r| probe(t.path(), r));
        assert_eq!(ops, vec![Op::Remove(p("a.txt")), Op::PushFile(p("b.txt"))]);
    }

    #[test]
    fn the_root_is_never_removed_and_a_rescan_covers_all() {
        let ignore = Ignore::new(true, &[]);
        let changed = BTreeSet::from([p(""), p("a")]);
        // The folder itself is skipped; what was inside it still goes.
        assert_eq!(
            plan(&changed, &ignore, |_| Now::Gone),
            vec![Op::Remove(p("a"))]
        );
        assert!(plan(&BTreeSet::from([p("")]), &ignore, |_| Now::Gone).is_empty());
        assert_eq!(
            plan(&changed, &ignore, |_| Now::Dir),
            vec![Op::PushDir(p(""))]
        );
    }

    #[test]
    fn remote_paths_join_with_slashes() {
        assert_eq!(remote_path("/sdcard/x/", Path::new("")), "/sdcard/x");
        assert_eq!(
            remote_path("/sdcard/x", Path::new("a/b c")),
            "/sdcard/x/a/b c"
        );
        assert_eq!(remote_path("/", Path::new("")), "/");
    }

    #[test]
    fn pack_and_scripts_stay_under_the_limit() {
        let args: Vec<String> = (0..50).map(|i| format!("/sdcard/dir/{i:03}")).collect();
        let cmds = pack("mkdir -p", &args, 100);
        assert!(cmds.len() > 1);
        assert!(
            cmds.iter()
                .all(|c| c.len() <= 100 && c.starts_with("mkdir -p '"))
        );
        assert_eq!(cmds.join(" ").matches("/sdcard/dir/").count(), 50);
        assert!(pack("rm -rf", &[], 100).is_empty());
        let s = scripts(&cmds, 250);
        assert!(
            s.iter()
                .all(|c| c.len() <= 250 && c.starts_with("set -e; "))
        );
        assert_eq!(s.join("").matches("mkdir -p").count(), cmds.len());
    }

    #[test]
    fn prepare_quotes_and_handles_type_changes() {
        let ops = vec![
            Op::Remove(p("it's")),
            Op::PushFile(p("d/f.txt")),
            Op::PushDir(p("e")),
        ];
        let cmds = prepare("/sdcard/s", &ops, &[p("e"), p("e/sub")], 2000);
        assert_eq!(
            cmds,
            vec![
                r"rm -rf '/sdcard/s/it'\''s'".to_string(),
                "{ [ ! -d '/sdcard/s/d/f.txt' ] || rm -rf '/sdcard/s/d/f.txt'; }".into(),
                "{ [ -d '/sdcard/s/e' ] || rm -f '/sdcard/s/e'; }".into(),
                "mkdir -p '/sdcard/s/d' '/sdcard/s/e' '/sdcard/s/e/sub'".into(),
            ]
        );
    }

    #[test]
    fn file_batches_group_by_folder() {
        let root = Path::new("/h");
        let ops = vec![
            Op::PushFile(p("a.txt")),
            Op::PushFile(p("d/b.txt")),
            Op::Remove(p("x")),
            Op::PushFile(p("c.txt")),
        ];
        let b = file_batches(root, &ops);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].dir, p(""));
        assert_eq!(b[0].sources, vec![p("/h/a.txt"), p("/h/c.txt")]);
        assert_eq!(b[0].files, 2);
        assert_eq!(b[1].dir, p("d"));
    }

    /// The scripts in a real shell: a file where a folder's parent should be
    /// makes one `mkdir` fail, and only that folder is reported.
    #[cfg(unix)]
    #[test]
    fn a_failed_prepare_names_what_is_not_ready() {
        let device = tree(&["blocked", "old/x", "was_dir/x", "was_file"]);
        let remote = device.path().to_str().unwrap();
        let ops = [
            Op::Remove(p("old")),
            Op::PushFile(p("was_dir")),
            Op::PushDir(p("was_file")),
        ];
        let mkdirs = [p("blocked/sub"), p("was_file"), p("new/it's")];
        let sh = |commands: &[String]| {
            let script = scripts(commands, SCRIPT_LIMIT).concat();
            let out = std::process::Command::new("sh")
                .args(["-c", &script])
                .output()
                .unwrap();
            let said = String::from_utf8(out.stdout).unwrap();
            (out.status.success(), said)
        };
        assert!(!sh(&prepare(remote, &ops, &mkdirs, SCRIPT_LIMIT)).0);
        let alone: Vec<String> = prepare(remote, &ops, &mkdirs, 0)
            .iter()
            .map(|c| format!("{c} 2>&1 || :"))
            .collect();
        let (ok, why) = sh(&alone);
        // Not every `mkdir` names the path.
        assert!(ok && why.contains("mkdir"), "{why}");
        let needs = needs(&ops, &mkdirs, &[]);
        let (ok, unmet) = sh(&checks(remote, &needs));
        assert!(ok);
        let unmet: Vec<&Need> = unmet
            .lines()
            .map(|l| &needs[l.parse::<usize>().unwrap()])
            .collect();
        assert_eq!(unmet, [&Need::Folder(p("blocked/sub"))]);
        assert!(device.path().join("new/it's").is_dir());
    }

    #[test]
    fn a_folder_renamed_only_in_case_is_not_removed_again() {
        let ops = [
            Op::Remove(p("Web")),
            Op::Remove(p("old")),
            Op::PushDir(p("web")),
        ];
        assert_eq!(
            needs(&ops, &[p("web/sub")], &[]),
            [Need::Gone(p("old")), Need::Folder(p("web/sub"))]
        );
    }
}
