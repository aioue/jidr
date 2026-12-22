//! The watcher of a synced folder (#27, #181), shared by the daemon's
//! `file.sync` engine and the client's remote sync.
//!
//! Where one recursive watch covers a whole tree for the price of one
//! (FSEvents on macOS, `ReadDirectoryChangesW` on Windows), the root gets
//! one, and the sync drops the events of ignored paths. inotify (Linux, and
//! kqueue elsewhere) has no such watch: `notify`'s recursive mode adds one
//! per subfolder, ignored ones included, and a tree with a big
//! `node_modules` can use up `fs.inotify.max_user_watches`. There each
//! folder the ignore rules keep gets a watch of its own, and
//! [`FolderWatcher::follow`] adds the folders that appear later (and
//! forgets those that go) as their events come in.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use notify::{Event, EventHandler, EventKind, RecursiveMode, Watcher as _};

use crate::sync::Ignore;
use crate::{JidrError, JidrResult, display_path};

/// One recursive watch on the root costs one watch, whatever the tree.
const ONE_WATCH_PER_TREE: bool = cfg!(any(target_os = "macos", windows));

/// A watched folder and, on inotify, its kept subfolders. Events go to the
/// handler given to [`start`](Self::start); pass each one to
/// [`follow`](Self::follow) as it is taken. Dropping it stops the watch.
pub struct FolderWatcher {
    watcher: notify::RecommendedWatcher,
    root: PathBuf,
    ignore: Ignore,
    /// The folders watched one by one, relative to the root (the root is
    /// the empty path); `None` when one recursive watch covers the tree.
    folders: Option<BTreeSet<PathBuf>>,
}

impl std::fmt::Debug for FolderWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderWatcher")
            .field("root", &self.root)
            .field("folders", &self.folders.as_ref().map(BTreeSet::len))
            .finish_non_exhaustive()
    }
}

impl FolderWatcher {
    /// Watches `root` and what is in it, but no folder that `ignore` skips.
    /// Fails with `unexpected` ("can't watch …") when a watch can't be
    /// added, the OS's limit of watches included.
    pub fn start(root: &Path, ignore: Ignore, handler: impl EventHandler) -> JidrResult<Self> {
        Self::start_as(root, ignore, !ONE_WATCH_PER_TREE, handler)
    }

    /// [`start`](Self::start), watching folder by folder when `per_folder`
    /// whatever the OS (for tests).
    fn start_as(
        root: &Path,
        ignore: Ignore,
        per_folder: bool,
        handler: impl EventHandler,
    ) -> JidrResult<Self> {
        let watcher = notify::recommended_watcher(handler).map_err(|e| cant_watch(root, &e))?;
        let mut me = Self {
            watcher,
            root: root.to_owned(),
            ignore,
            folders: per_folder.then(BTreeSet::new),
        };
        if per_folder {
            me.watch_tree(Path::new(""), true)?;
        } else {
            me.watcher
                .watch(root, RecursiveMode::Recursive)
                .map_err(|e| cant_watch(root, &e))?;
        }
        Ok(me)
    }

    /// The folders with a watch of their own, relative to the root: the
    /// root alone where one recursive watch covers the tree.
    pub fn watched(&self) -> Vec<PathBuf> {
        match &self.folders {
            Some(folders) => folders.iter().cloned().collect(),
            None => vec![PathBuf::new()],
        }
    }

    /// Keeps the watches in step with an event: a kept folder that appeared
    /// is watched with the kept folders in it, one that went is forgotten,
    /// and a rescan request looks for folders missed. Call it before the
    /// event's paths are synced, so a folder's files are looked for after
    /// it is watched. Fails like [`start`](Self::start) when a new folder
    /// can't be watched; the others stay watched.
    pub fn follow(&mut self, ev: &Event) -> JidrResult<()> {
        if self.folders.is_none() || matches!(ev.kind, EventKind::Access(_)) {
            return Ok(());
        }
        if ev.need_rescan() {
            self.watch_tree(Path::new(""), true)?;
        }
        // A folder that was removed or renamed may be back under its name:
        // its old watch is stale either way.
        let moved = matches!(
            ev.kind,
            EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))
        );
        for path in &ev.paths {
            let Ok(rel) = path.strip_prefix(&self.root) else {
                continue;
            };
            if rel.as_os_str().is_empty() || self.ignore.skips(rel) {
                continue;
            }
            let is_dir = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
            if moved || !is_dir {
                self.forget(rel);
            }
            if is_dir {
                self.watch_tree(rel, false)?;
            }
        }
        Ok(())
    }

    /// Watches `rel` and every kept folder under it that has no watch yet.
    /// `all`: also looks inside folders already watched. A folder that went
    /// meanwhile is skipped.
    fn watch_tree(&mut self, rel: &Path, all: bool) -> JidrResult<()> {
        let Self {
            watcher,
            root,
            ignore,
            folders,
        } = self;
        let Some(folders) = folders else {
            return Ok(());
        };
        let mut stack = vec![rel.to_path_buf()];
        while let Some(rel) = stack.pop() {
            let abs = root.join(&rel);
            if !folders.contains(&rel) {
                match watcher.watch(&abs, RecursiveMode::NonRecursive) {
                    Ok(()) => {
                        folders.insert(rel.clone());
                    }
                    Err(e) if is_gone(&e) && !rel.as_os_str().is_empty() => continue,
                    Err(e) => return Err(cant_watch(&abs, &e)),
                }
            } else if !all {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&abs) else {
                continue;
            };
            for e in entries.flatten() {
                // Not followed through a link, as the sync doesn't.
                if e.file_type().is_ok_and(|t| t.is_dir()) && !ignore.skips_name(&e.file_name()) {
                    stack.push(rel.join(e.file_name()));
                }
            }
        }
        Ok(())
    }

    /// Drops the watches of `rel` and the folders under it.
    fn forget(&mut self, rel: &Path) {
        let Some(folders) = self.folders.as_mut() else {
            return;
        };
        let gone: Vec<PathBuf> = folders
            .iter()
            .filter(|f| f.starts_with(rel))
            .cloned()
            .collect();
        for f in gone {
            folders.remove(&f);
            // Already gone when inotify dropped it with its folder.
            let _ = self.watcher.unwatch(&self.root.join(&f));
        }
    }
}

fn is_gone(e: &notify::Error) -> bool {
    match &e.kind {
        notify::ErrorKind::PathNotFound => true,
        notify::ErrorKind::Io(io) => io.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

fn cant_watch(path: &Path, e: &notify::Error) -> JidrError {
    let hint = if matches!(e.kind, notify::ErrorKind::MaxFilesWatch) {
        " (the system's limit of watched folders; skip big folders with ignore, or raise fs.inotify.max_user_watches)"
    } else {
        ""
    };
    JidrError::unexpected(format!("can't watch {}: {e}{hint}", display_path(path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, RemoveKind};

    fn tree(dirs: &[&str]) -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        for d in dirs {
            std::fs::create_dir_all(t.path().join(d)).unwrap();
        }
        t
    }

    fn rels(w: &FolderWatcher) -> Vec<String> {
        w.watched()
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    /// A big `node_modules` and `.git`: hundreds of folders nobody syncs.
    fn big_tree() -> tempfile::TempDir {
        let mut dirs = vec!["src/a/b", "assets"];
        let ignored: Vec<String> = (0..200)
            .flat_map(|i| {
                [
                    format!("node_modules/p{i}/lib"),
                    format!(".git/objects/{i:02x}"),
                ]
            })
            .collect();
        dirs.extend(ignored.iter().map(String::as_str));
        tree(&dirs)
    }

    /// Regression (#181): every subfolder got a watch, ignored ones too.
    #[test]
    fn a_large_ignored_folder_gets_no_watches() {
        let t = big_tree();
        let root = t.path().canonicalize().unwrap();
        let w = FolderWatcher::start_as(&root, Ignore::new(true, &[]), true, |_| {}).unwrap();
        assert_eq!(rels(&w), ["", "assets", "src", "src/a", "src/a/b"]);

        // What this OS does: folder by folder where watches are per folder.
        let w = FolderWatcher::start(&root, Ignore::new(true, &[]), |_| {}).unwrap();
        let watched = rels(&w);
        assert!(
            watched
                .iter()
                .all(|p| !p.starts_with("node_modules") && !p.starts_with(".git")),
            "{watched:?}"
        );
        if ONE_WATCH_PER_TREE {
            assert_eq!(watched, [""]);
        } else {
            assert_eq!(watched.len(), 5, "{watched:?}");
        }
    }

    #[test]
    fn folders_that_appear_are_watched_and_those_that_go_forgotten() {
        let t = tree(&["src"]);
        let root = t.path().canonicalize().unwrap();
        let mut w = FolderWatcher::start_as(&root, Ignore::new(true, &[]), true, |_| {}).unwrap();
        std::fs::create_dir_all(root.join("src/new/deep")).unwrap();
        std::fs::create_dir_all(root.join("src/node_modules/x")).unwrap();
        for dir in ["src/new", "src/node_modules"] {
            let ev = Event::new(EventKind::Create(CreateKind::Folder)).add_path(root.join(dir));
            w.follow(&ev).unwrap();
        }
        assert_eq!(rels(&w), ["", "src", "src/new", "src/new/deep"]);

        std::fs::remove_dir_all(root.join("src/new")).unwrap();
        let ev = Event::new(EventKind::Remove(RemoveKind::Folder)).add_path(root.join("src/new"));
        w.follow(&ev).unwrap();
        assert_eq!(rels(&w), ["", "src"]);

        // A rescan finds what no event named.
        std::fs::create_dir_all(root.join("lost/found")).unwrap();
        let ev = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        w.follow(&ev).unwrap();
        assert_eq!(rels(&w), ["", "lost", "lost/found", "src"]);
    }

    /// With real inotify events: a file in a folder made after the start is
    /// reported, once its folder's event was followed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_in_a_new_folder_is_reported() {
        use std::sync::mpsc;
        use std::time::Duration;

        let t = tree(&[]);
        let root = t.path().canonicalize().unwrap();
        let (tx, rx) = mpsc::channel();
        let mut w = FolderWatcher::start(&root, Ignore::new(true, &[]), tx).unwrap();
        std::fs::create_dir(root.join("new")).unwrap();
        let file = root.join("new/a.txt");
        let mut written = false;
        loop {
            let ev: Event = rx
                .recv_timeout(Duration::from_secs(10))
                .expect("an event")
                .unwrap();
            w.follow(&ev).unwrap();
            if ev.paths.contains(&file) {
                break;
            }
            if !written && w.watched().contains(&PathBuf::from("new")) {
                std::fs::write(&file, b"x").unwrap();
                written = true;
            }
        }
        assert_eq!(rels(&w), ["", "new"]);
    }
}
