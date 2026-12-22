//! The transfers folder and `transfer.*` (D53, decision 12).
//!
//! A remote client can't hand the daemon a path on its own disk, so it
//! uploads the file into `<data>/transfers/` and names the result. Layout:
//!
//! - `<hash>.part`: an unfinished upload, grown by `transfer.write`;
//! - `<id>.part`: an unfinished `transfer.put`, named after its upload id;
//! - `<hash>/<name>`: a finished upload, the `path` the commands take;
//! - `sync/<id>/`: a remote sync's staging folder (D53), which the sync
//!   provider owns: not expired, not listed, deleted in only by the
//!   connection that owns the sync, and removed at daemon start.
//!
//! The hash names the content, so a second upload of a known hash is
//! answered with `offset == size`, and an upload that was cut resumes from
//! the length of its `.part` file, even after a daemon restart.
//!
//! `transfer.put` uploads into a remote sync's staging folder at a relative
//! path. Its `.part` stays in the folder's root, so the sync's watcher never
//! sees a half-written file, and `finish` places the file in one rename (a
//! hard link, or a copy, to a temporary name in the root first). The content
//! is also kept in `<hash>/<name>`, so a later put of it is placed at once,
//! as is an empty file: such a put answers `placed: true` and opens nothing.
//! When a sync ends, its open puts (parts and entries) go with it.
//!
//! Clients upload the same content to the same `<hash>/<name>`, so one file
//! can serve commands of several connections (#169). An upload that several
//! connections open is one entry until each has finished it (or closed),
//! and the file is held for every connection that uploaded it: a
//! `transfer.delete` while another connection holds it only lets go of the
//! caller's hold, and the file goes when the last holder deletes it or
//! closes. Uploads of one content under other names share the `.part`, so
//! the first `finish` links the file to their names too.
//!
//! The requests of a connection run side by side, so chunks a client sends
//! without waiting for each answer can be handled out of order (#180). A
//! chunk that is early (the ones before it are still on their way) is held,
//! off the blocking threads, until they are stored: at most [`WINDOW`]` - 1`
//! chunks of an upload, for at most [`EARLY_WAIT`]. Whatever the order, a
//! chunk is only ever appended at the offset the part has.
//!
//! The `transfers_max_mb` cap is checked against a total of the folder that
//! is recounted at most every [`RECOUNT_EVERY`], plus what was written and
//! minus what was deleted since.
//!
//! `transfer.*` is safe on local connections too: nothing here touches a
//! path outside the folder, and `read`/`delete` refuse one after resolving
//! `..` and symlinks.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jidr_core::provider::{CallCtx, CommandProvider, CommandSpec, NoParams, parse_params};
use jidr_core::{ErrorCode, JidrError, JidrResult};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use uuid::Uuid;

use crate::state::{State, lock};
use crate::sync::{STAGING_DIR, Staging};

/// The size of a `transfer.write` and `transfer.read` chunk (decoded).
pub const CHUNK_SIZE: usize = 1024 * 1024;
/// How many `transfer.write`s of one upload may be in flight at once: the one
/// whose turn it is and those held until theirs.
pub const WINDOW: usize = 4;
/// How long an early chunk is held for the ones before it. They were sent
/// first, so they are normally a moment away.
pub const EARLY_WAIT: Duration = Duration::from_secs(5);
/// Open uploads one connection may hold.
pub const MAX_OPEN_UPLOADS: usize = 4;
/// Files older than this are removed by the expiry pass.
pub const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// How often the daemon runs the expiry pass.
pub const EXPIRE_EVERY: Duration = Duration::from_secs(60 * 60);
/// How old the folder's byte count may be before an upload recounts it.
pub const RECOUNT_EVERY: Duration = Duration::from_secs(5);
/// The SHA-256 of no bytes: an empty file's.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

// ---- params -------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UploadParams {
    /// The file's name: one path component, no separators.
    pub name: String,
    /// The file's size in bytes.
    pub size: u64,
    /// The file's SHA-256, 64 hex characters.
    pub sha256: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PutParams {
    /// The remote sync whose staging folder gets the file (its full id).
    pub sync: Uuid,
    /// Where in the staging folder: a relative path with `/` separators.
    pub path: String,
    /// The file's size in bytes.
    pub size: u64,
    /// The file's SHA-256, 64 hex characters.
    pub sha256: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteParams {
    /// The upload id from `transfer.upload` or `transfer.put`.
    pub id: Uuid,
    /// Where this chunk starts: the bytes stored so far, or up to 3 MiB past them while the chunks before it are in flight.
    pub offset: u64,
    /// The chunk, base64, at most 1 MiB decoded.
    pub data: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FinishParams {
    /// The upload id from `transfer.upload` or `transfer.put`.
    pub id: Uuid,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadParams {
    /// A file in the transfers folder (an absolute path).
    pub path: PathBuf,
    /// Where to start; default 0.
    #[serde(default)]
    pub offset: u64,
    /// How many bytes; default and most 1 MiB.
    #[serde(default)]
    pub len: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteParams {
    /// A file or folder in the transfers folder (an absolute path).
    pub path: PathBuf,
}

// ---- the folder ---------------------------------------------------------

/// An upload the daemon knows about, kept in memory only: after a restart
/// `transfer.upload` finds the `.part` file again.
#[derive(Debug, Clone)]
struct Upload {
    id: Uuid,
    /// The connection that opened it (`0` for the daemon's own calls); a
    /// put's owner.
    conn: u64,
    /// Every connection that opened it and hasn't finished it yet: an
    /// upload of one content by several connections stays until each has.
    users: BTreeSet<u64>,
    hash: String,
    size: u64,
    /// Where the finished content is kept: `<hash>/<name>`.
    path: PathBuf,
    part: PathBuf,
    /// The content was already in the folder: nothing to write (an upload
    /// only: a put placed at once has no entry).
    done: bool,
    /// A `transfer.put`: the staging file it ends as.
    place: Option<Place>,
    /// The chunk whose turn it was failed (a full folder, a disk error): the
    /// ones after it aren't held for it.
    refused: bool,
    turns: Arc<Turns>,
}

/// The chunks of an upload that wait for their turn.
#[derive(Debug)]
struct Turns {
    /// Sent to whenever a chunk was stored or refused. Dropped with the
    /// upload, which wakes them too.
    moved: watch::Sender<()>,
    /// One permit per chunk that may be held.
    room: Arc<Semaphore>,
}

/// A chunk that came before its turn: write it again once `moved` changes.
struct Early {
    moved: watch::Receiver<()>,
    _room: OwnedSemaphorePermit,
}

/// What a `transfer.write` came to.
enum Written {
    Stored(Value),
    Early(Early),
}

/// Where a `transfer.put` puts its file: `dest`, in sync `sync`'s staging
/// folder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    sync: Uuid,
    dest: PathBuf,
}

impl Upload {
    /// An upload not opened yet (no id or part): of `size` bytes hashing to
    /// `hash`, kept at `path` and, for a put, placed at `place`. `done`: the
    /// content is already there, nothing is to be written.
    fn new(
        conn: u64,
        hash: String,
        size: u64,
        path: PathBuf,
        place: Option<Place>,
        done: bool,
    ) -> Self {
        Self {
            id: Uuid::nil(),
            conn,
            users: BTreeSet::from([conn]),
            hash,
            size,
            path,
            part: PathBuf::new(),
            done,
            place,
            refused: false,
            turns: Arc::new(Turns {
                moved: watch::Sender::new(()),
                room: Arc::new(Semaphore::new(WINDOW - 1)),
            }),
        }
    }

    /// Holds a chunk at `offset` of an upload that has `have` bytes, if the
    /// chunks before it can still come. Called with the uploads locked, as
    /// every change it waits for is made, so none is missed.
    fn hold(&self, offset: u64, have: u64) -> Option<Early> {
        let reach = have.saturating_add(((WINDOW - 1) * CHUNK_SIZE) as u64);
        if self.refused || offset <= have || offset > reach || offset >= self.size {
            return None;
        }
        Some(Early {
            moved: self.turns.moved.subscribe(),
            _room: self.turns.room.clone().try_acquire_owned().ok()?,
        })
    }

    /// The file the client gets: the staging file of a put.
    fn target(&self) -> &Path {
        self.place.as_ref().map_or(&self.path, |p| &p.dest)
    }

    /// The file it stands for is still on disk.
    fn alive(&self) -> bool {
        if self.done {
            self.target().is_file()
        } else {
            self.part.is_file()
        }
    }

    /// Same content, kept and placed at the same places: a resume.
    fn same(&self, other: &Upload) -> bool {
        self.hash == other.hash
            && self.size == other.size
            && self.path == other.path
            && self.place == other.place
    }
}

/// The longest `transfer.put` path, in bytes.
const MAX_PUT_PATH: usize = 4096;

struct Folder {
    dir: PathBuf,
    uploads: Mutex<HashMap<Uuid, Upload>>,
    /// Finished uploads in use, by their path relative to the folder
    /// (`<hash>/<name>`). Always locked before `usage`, never with `uploads`.
    holds: Mutex<HashMap<PathBuf, Hold>>,
    usage: Mutex<Usage>,
}

/// Who holds an upload's file: the connections that uploaded it and haven't
/// deleted it or closed.
#[derive(Debug, Default)]
struct Hold {
    conns: BTreeSet<u64>,
    /// A holder deleted it while others still held it: it goes with the last.
    doomed: bool,
}

/// The folder's bytes, as last counted plus what was written since.
#[derive(Default)]
struct Usage {
    bytes: u64,
    /// When it was last counted; `None`: never.
    at: Option<Instant>,
}

fn io(what: &str, e: std::io::Error) -> JidrError {
    JidrError::unexpected(format!("{what}: {e}"))
}

/// [`io`] for replacing or deleting a file of the folder: `busy` when another
/// process has it open ([`held_open`]), so the client can try again.
fn blocked(what: &str, e: std::io::Error) -> JidrError {
    if held_open(&e, cfg!(windows)) {
        JidrError::busy(format!(
            "{what}: another process has the file open; try again ({e})"
        ))
    } else {
        io(what, e)
    }
}

/// On Windows, `e` says another process has the file open, or mapped, without
/// letting others replace or delete it: `ERROR_SHARING_VIOLATION`,
/// `ERROR_LOCK_VIOLATION` or `ERROR_USER_MAPPED_FILE`. "Access denied" isn't
/// one: it can be a permission, which trying again doesn't change. Elsewhere
/// an open file can be replaced and deleted, and the codes mean other things.
fn held_open(e: &std::io::Error, windows: bool) -> bool {
    windows && matches!(e.raw_os_error(), Some(32 | 33 | 1224))
}

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A `usage` error whose `details.reason` tells clients which rule it was.
fn reason(code: &str, message: String, extra: Value) -> JidrError {
    let mut data = json!({ "reason": code });
    if let (Some(d), Some(e)) = (data.as_object_mut(), extra.as_object()) {
        d.extend(e.clone());
    }
    JidrError::usage(message).with_data(data)
}

fn full(used: u64, max: u64) -> JidrError {
    reason(
        "transfers_full",
        format!(
            "the transfers folder is full ({} of {} MB used); delete files with transfer.delete or raise transfers_max_mb on the server",
            used / (1024 * 1024),
            max / (1024 * 1024)
        ),
        json!({ "max_mb": max / (1024 * 1024), "used_bytes": used }),
    )
}

fn gone(id: Uuid) -> JidrError {
    JidrError::not_found(format!(
        "no open upload {id}; call transfer.upload (or transfer.put, for a put) again to resume"
    ))
}

fn mismatch() -> JidrError {
    reason(
        "hash_mismatch",
        "the uploaded bytes don't match the sha256; upload the file again".into(),
        json!({}),
    )
}

/// A put's id is its connection's: another connection can't write to it or
/// finish it.
fn check_owner(up: &Upload, conn: u64) -> JidrResult<()> {
    if up.place.is_some() && up.conn != conn {
        return Err(JidrError::usage(format!(
            "upload {} is a put of another connection; only the connection that opened it can write or finish it",
            up.id
        )));
    }
    Ok(())
}

fn check_name(name: &str) -> JidrResult<()> {
    let bad = name.is_empty()
        || name.len() > 255
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':', '"', '<', '>', '|', '?', '*'])
        || name.chars().any(char::is_control)
        || !is_one_component(name);
    if bad {
        return Err(JidrError::usage(format!(
            "name must be one file name without separators, not {name:?}"
        )));
    }
    Ok(())
}

/// `name` is exactly one normal path component, on every OS (a drive-relative
/// name such as `C:x` is a prefix on Windows and would replace the whole path).
fn is_one_component(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(n)), None) if n == std::ffi::OsStr::new(name)
    )
}

/// A name Windows keeps for a device (`CON`, `NUL`, `COM1`, … with any
/// extension) or would silently change (a trailing dot or space).
fn windows_reserved(name: &str) -> bool {
    if name.ends_with(['.', ' ']) {
        return true;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| n.len() == 1 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A `transfer.put` path: relative, `/` between parts, each part a name
/// `transfer.upload` would take that every OS can hold. Returns it as a
/// relative path.
fn check_put_path(path: &str) -> JidrResult<PathBuf> {
    let bad = |why: String| {
        Err(JidrError::usage(format!(
            "path must be relative, with / between its parts ({why}), not {path:?}"
        )))
    };
    if path.is_empty() {
        return bad("it is empty".into());
    }
    if path.len() > MAX_PUT_PATH {
        return bad(format!("at most {MAX_PUT_PATH} bytes"));
    }
    if path.starts_with('/') {
        return bad("not absolute".into());
    }
    let mut rel = PathBuf::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return bad("no empty, . or .. parts".into());
        }
        if check_name(part).is_err() || windows_reserved(part) {
            return bad(format!("{part:?} isn't a file name every OS takes"));
        }
        rel.push(part);
    }
    Ok(rel)
}

/// Renames `from` over `to`. Where a rename can't replace a file (Windows,
/// when another process has it open: access denied), `to` is removed first
/// and the rename tried once more. When `to` can't be removed because it is
/// open, that is the error ([`held_open`]); any other failure is returned as
/// is.
fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    match fs::rename(from, to) {
        Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied => {
            match fs::remove_file(to) {
                Err(e) if held_open(&e, true) => Err(e),
                _ => fs::rename(from, to),
            }
        }
        done => done,
    }
}

/// `parent`'s nearest existing ancestor, resolved, is inside `folder` (a
/// resolved staging folder): a link there can't lead out of it.
fn stays_in(folder: &Path, parent: &Path) -> bool {
    parent
        .ancestors()
        .find_map(|a| fs::canonicalize(a).ok())
        .is_some_and(|real| real.starts_with(folder))
}

fn no_sync(sync: Uuid) -> JidrError {
    JidrError::not_found(format!(
        "no remote sync {sync} (it may have ended); start one with file.sync.start"
    ))
}

/// Sync `sync`'s staging folder, if connection `conn` started it: an
/// unknown (or ended) sync is `not_found`, another connection's `usage`.
fn own_staging(staging: &Staging, conn: u64, sync: Uuid) -> JidrResult<PathBuf> {
    let staged = staging.get(sync).ok_or_else(|| no_sync(sync))?;
    if staged.connection != conn {
        return Err(JidrError::usage(format!(
            "remote sync {sync} belongs to another connection; only the connection that started it can put files in it"
        )));
    }
    Ok(staged.folder)
}

fn check_hash(hash: &str) -> JidrResult<String> {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(JidrError::usage("sha256 must be 64 hex characters"));
    }
    Ok(hash.to_ascii_lowercase())
}

/// Bytes of every regular file under `dir` (symlinks aren't followed). A
/// file with two hard links in the folder counts twice.
pub(crate) fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

fn sha256_of(path: &Path) -> JidrResult<String> {
    let mut f = fs::File::open(path).map_err(|e| io("opening the upload", e))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = f.read(&mut buf).map_err(|e| io("reading the upload", e))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Puts `src`'s content at `dst` too, replacing what is there: a hard link,
/// or a copy where links fail. False when neither worked.
fn link(src: &Path, dst: &Path) -> bool {
    let _ = fs::remove_file(dst);
    fs::hard_link(src, dst)
        .or_else(|_| fs::copy(src, dst).map(|_| ()))
        .is_ok()
}

/// Lets go of connection `conn`'s holds on `rel` (a file, or a folder and
/// what is in it). True when no other connection holds any of it: its holds
/// are gone and it may be deleted. Else what others hold is doomed, to go
/// with its last holder.
fn let_go_under(holds: &mut HashMap<PathBuf, Hold>, rel: &Path, conn: u64) -> bool {
    let mut free = true;
    for (_, h) in holds.iter_mut().filter(|(p, _)| p.starts_with(rel)) {
        h.conns.remove(&conn);
        if !h.conns.is_empty() {
            h.doomed = true;
            free = false;
        }
    }
    holds.retain(|p, h| !p.starts_with(rel) || !h.conns.is_empty());
    free
}

/// Marks a file as just used, so the expiry pass leaves it be.
fn touch(path: &Path) {
    if let Ok(f) = fs::OpenOptions::new().write(true).open(path) {
        let _ = f.set_modified(SystemTime::now());
    }
}

/// `path` is written as a path under `dir` (`root` once resolved): it starts
/// with either, or with a spelling of either that differs only in letter case
/// and that the file system resolves to `root` (NTFS, APFS). The case is
/// never just ignored: where case matters, `TRANSFERS` is another folder.
fn written_under(dir: &Path, root: &Path, path: &Path) -> bool {
    let fold = |p: &Path| p.to_string_lossy().to_lowercase();
    path.starts_with(dir)
        || path.starts_with(root)
        || [dir, root].into_iter().any(|folder| {
            let start: PathBuf = path
                .components()
                .take(folder.components().count())
                .collect();
            // Rebuilt from its parts too, so both have the same separators.
            let folder: PathBuf = folder.components().collect();
            fold(&start) == fold(&folder) && fs::canonicalize(&start).is_ok_and(|s| s == root)
        })
}

/// `path` resolved, if it is inside `dir`: an absolute path with no `..`
/// whose real location (symlinks followed) is under the real `dir`. A path
/// outside is `usage` and is never looked up; one that isn't there is
/// `not_found`. The start of the path may differ from `dir` in letter case
/// where the file system ignores it ([`written_under`]).
pub fn resolve_inside(dir: &Path, path: &Path) -> JidrResult<PathBuf> {
    let outside = || {
        JidrError::usage(format!(
            "{} is outside the transfers folder",
            path.display()
        ))
    };
    if !path.is_absolute() {
        return Err(JidrError::usage(format!(
            "path must be absolute, not {}",
            path.display()
        )));
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(outside());
    }
    let missing = || JidrError::not_found(format!("no {} in the transfers folder", path.display()));
    let root = fs::canonicalize(dir).map_err(|_| missing())?;
    if !written_under(dir, &root, path) {
        return Err(outside());
    }
    let real = fs::canonicalize(path).map_err(|_| missing())?;
    if !real.starts_with(&root) {
        return Err(outside());
    }
    Ok(real)
}

/// True when `path` is inside the transfers folder `dir`, for a path param of
/// a command (D53): the rules of [`resolve_inside`], but a path that isn't
/// there yet (an `out` path, or an `in` one the provider will report) is
/// checked through its nearest existing parent, resolved.
pub fn is_inside(dir: &Path, path: &Path) -> bool {
    match resolve_inside(dir, path) {
        Ok(_) => true,
        Err(e) if e.code == ErrorCode::NotFound => {
            let Ok(root) = fs::canonicalize(dir) else {
                // No folder yet: it is empty, so a lexical path under it is inside.
                return path.is_absolute()
                    && path.starts_with(dir)
                    && !path.components().any(|c| c == Component::ParentDir);
            };
            for a in path.ancestors() {
                if let Ok(real) = fs::canonicalize(a) {
                    return real.starts_with(&root);
                }
                // A link that doesn't resolve could point anywhere.
                if fs::symlink_metadata(a).is_ok() {
                    return false;
                }
            }
            false
        }
        Err(_) => false,
    }
}

/// True when `path` (already known to be inside `dir`) is a name the folder
/// keeps for itself: a `<64 hex>` folder of finished uploads, a `*.part`
/// file of an open one, or `sync/`, remote syncs' staging folders. A remote
/// connection may not write there (D53).
pub fn is_reserved(dir: &Path, path: &Path) -> bool {
    // The path with its nearest existing parent resolved, so a link can't hide it.
    let resolved = path
        .ancestors()
        .find_map(|a| {
            let real = fs::canonicalize(a).ok()?;
            Some(real.join(path.strip_prefix(a).ok()?))
        })
        .unwrap_or_else(|| path.to_path_buf());
    let root = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let Ok(rest) = resolved
        .strip_prefix(&root)
        .or_else(|_| path.strip_prefix(dir))
    else {
        return false;
    };
    let Some(Component::Normal(first)) = rest.components().next() else {
        return false;
    };
    let first = first.to_string_lossy();
    first.eq_ignore_ascii_case(STAGING_DIR)
        || first.ends_with(".part")
        || (first.len() == 64 && first.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `name` is `sync`, the folder of staging folders, in any case: a volume
/// that ignores case (APFS, NTFS by default) takes `SYNC` for it.
fn is_staging_root(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|n| n.eq_ignore_ascii_case(STAGING_DIR))
}

/// Removes `<dir>/sync/`, remote syncs' staging folders. No sync outlives
/// the daemon, so at start every one there is a leftover (D53).
pub fn remove_staging(dir: &Path) {
    let staging = dir.join(STAGING_DIR);
    let removed = match fs::symlink_metadata(&staging) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(&staging),
        Ok(_) => fs::remove_file(&staging),
        Err(_) => return,
    };
    if let Err(e) = removed {
        tracing::warn!(
            "removing leftover staging folders {}: {e}",
            staging.display()
        );
    }
}

/// For a `path` (resolved) under `root` (the transfers folder, resolved):
/// the sync's id when it is inside a staging folder that connection `conn`
/// owns, `None` when it isn't under `sync/`. `sync/` itself, a staging folder
/// itself and a path in a staging folder of another connection, or of no
/// running sync, are `usage`.
fn in_own_staging(
    root: &Path,
    path: &Path,
    conn: u64,
    staging: &Staging,
) -> JidrResult<Option<Uuid>> {
    let Ok(rest) = path.strip_prefix(root) else {
        return Ok(None);
    };
    let mut parts = rest.components();
    if !matches!(parts.next(), Some(Component::Normal(n)) if is_staging_root(n)) {
        return Ok(None);
    }
    let Some(Component::Normal(name)) = parts.next() else {
        return Err(JidrError::usage(format!(
            "{} holds remote syncs' staging folders and can't be deleted",
            path.display()
        )));
    };
    let folder = root.join(STAGING_DIR).join(name);
    let owned = name
        .to_str()
        .and_then(|n| Uuid::parse_str(n).ok())
        .filter(|id| {
            staging
                .get(*id)
                .is_some_and(|s| s.connection == conn && s.folder == folder)
        });
    if owned.is_none() {
        return Err(JidrError::usage(format!(
            "{} is in a remote sync's staging folder; only the connection that started that sync can delete in it",
            path.display()
        )));
    }
    if parts.next().is_none() {
        return Err(JidrError::usage(
            "a staging folder itself can't be deleted; stop its sync with file.sync.stop",
        ));
    }
    Ok(owned)
}

/// The sync whose staging folder a `transfer.delete` with `params` deletes
/// in, when connection `conn` owns it: the audit log groups those (#182).
/// Links are resolved as [`Folder::delete`] resolves them. A path that isn't
/// there any more counts too (a client that reconnects deletes what went
/// meanwhile), by its nearest existing parent. `None` for any other path and
/// for every delete that will be refused.
pub(crate) fn own_staging_delete(
    dir: &Path,
    conn: u64,
    staging: &Staging,
    params: &Value,
) -> Option<Uuid> {
    let p = DeleteParams::deserialize(params).ok()?;
    let path = match resolve_inside(dir, &p.path) {
        Ok(path) => path,
        Err(e) if e.code == ErrorCode::NotFound => p.path.ancestors().find_map(|a| {
            match fs::canonicalize(a) {
                Ok(real) => Some(p.path.strip_prefix(a).ok().map(|rest| real.join(rest))),
                // A link that doesn't resolve could point anywhere.
                Err(_) => fs::symlink_metadata(a).is_ok().then_some(None),
            }
        })??,
        Err(_) => return None,
    };
    in_own_staging(&fs::canonicalize(dir).ok()?, &path, conn, staging).ok()?
}

/// Creates the transfers folder; on Unix it is readable by its owner only.
pub fn create_dir(dir: &Path) -> std::io::Result<()> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

/// Removes every file under `dir` last changed before `now - 24 h`, and the
/// folders that end up empty. Returns how many files went. An unfinished
/// upload counts as changed at its last write. `sync/`, remote syncs'
/// staging folders, is left alone: a staging file lives as long as its sync.
pub fn expire(dir: &Path, now: SystemTime) -> usize {
    fn walk(dir: &Path, now: SystemTime, root: bool) -> usize {
        let Ok(entries) = fs::read_dir(dir) else {
            return 0;
        };
        let mut removed = 0;
        for e in entries.flatten() {
            let path = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() && root && is_staging_root(&e.file_name()) => {}
                Ok(t) if t.is_dir() => removed += walk(&path, now, false),
                Ok(t) if t.is_file() => {
                    let old = e
                        .metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|m| now.duration_since(m).ok())
                        .is_some_and(|age| age > MAX_AGE);
                    if old && fs::remove_file(&path).is_ok() {
                        removed += 1;
                    }
                }
                _ => {}
            }
        }
        if !root {
            // Fails (and the folder stays) when it still holds something.
            let _ = fs::remove_dir(dir);
        }
        removed
    }
    walk(dir, now, true)
}

impl Folder {
    /// The folder's bytes: recounted when the count is older than
    /// [`RECOUNT_EVERY`] (never under the uploads lock), else the count plus
    /// what was written since.
    fn used(&self) -> u64 {
        {
            let u = lock(&self.usage);
            if u.at.is_some_and(|at| at.elapsed() < RECOUNT_EVERY) {
                return u.bytes;
            }
        }
        let bytes = dir_size(&self.dir);
        *lock(&self.usage) = Usage {
            bytes,
            at: Some(Instant::now()),
        };
        bytes
    }

    /// `n` bytes were written to the folder.
    fn charge(&self, n: u64) {
        let mut u = lock(&self.usage);
        u.bytes = u.bytes.saturating_add(n);
    }

    /// `n` bytes left the folder.
    fn release(&self, n: u64) {
        let mut u = lock(&self.usage);
        u.bytes = u.bytes.saturating_sub(n);
    }

    /// Connection `conn` lets go of its hold on `rel`; a doomed file goes
    /// with its last holder.
    fn let_go(&self, rel: &Path, conn: u64) {
        let mut holds = lock(&self.holds);
        let Some(h) = holds.get_mut(rel) else {
            return;
        };
        h.conns.remove(&conn);
        if h.conns.is_empty() {
            let doomed = h.doomed;
            holds.remove(rel);
            if doomed {
                self.remove_doomed(rel);
            }
        }
    }

    /// Deletes a doomed file once its last holder let go, and its folder if
    /// that is now empty. Called with `holds` locked.
    fn remove_doomed(&self, rel: &Path) {
        let path = self.dir.join(rel);
        let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if fs::remove_file(&path).is_ok() {
            self.release(len);
        }
        if let Some(parent) = path.parent().filter(|p| *p != self.dir) {
            let _ = fs::remove_dir(parent);
        }
    }

    /// Connection `conn` closed: its holds go (and the doomed files it was
    /// the last to hold), and it no longer keeps any upload open.
    fn connection_closed(&self, conn: u64) {
        {
            let mut holds = lock(&self.holds);
            let mut doomed = Vec::new();
            holds.retain(|rel, h| {
                h.conns.remove(&conn);
                if h.conns.is_empty() && h.doomed {
                    doomed.push(rel.clone());
                }
                !h.conns.is_empty()
            });
            for rel in doomed {
                self.remove_doomed(&rel);
            }
        }
        lock(&self.uploads).retain(|_, u| {
            u.users.remove(&conn);
            !(u.done && u.users.is_empty())
        });
    }

    /// Deletes an upload's part, counting it out of the folder.
    fn remove_part(&self, part: &Path) {
        let len = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        if fs::remove_file(part).is_ok() {
            self.release(len);
        }
    }

    fn upload(&self, conn: u64, max: u64, staging: &Staging, p: UploadParams) -> JidrResult<Value> {
        check_name(&p.name)?;
        let hash = check_hash(&p.sha256)?;
        create_dir(&self.dir).map_err(|e| io("creating the transfers folder", e))?;
        let path = self.dir.join(&hash).join(&p.name);
        // Held before it is looked up: a delete can't take it from under
        // this upload any more.
        let held = PathBuf::from(&hash).join(&p.name);
        let fresh = lock(&self.holds)
            .entry(held.clone())
            .or_default()
            .conns
            .insert(conn);
        // Hashed before the table is locked: it can take a while.
        let known = self.known(&hash, &path, p.size);
        if known {
            touch(&path);
        }
        let opened = self.open(
            max,
            staging,
            Upload::new(conn, hash, p.size, path, None, known),
        );
        if opened.is_err() && fresh {
            self.let_go(&held, conn);
        }
        opened
    }

    /// `transfer.put`: an upload into sync `p.sync`'s staging folder, which
    /// connection `conn` must own. Known content, and an empty file, is
    /// placed at once (`placed: true`) and leaves no entry in the table.
    fn put(&self, conn: u64, max: u64, staging: &Staging, p: PutParams) -> JidrResult<Value> {
        let rel = check_put_path(&p.path)?;
        let hash = check_hash(&p.sha256)?;
        let folder = own_staging(staging, conn, p.sync)?;
        create_dir(&self.dir).map_err(|e| io("creating the transfers folder", e))?;
        let name = rel.file_name().unwrap_or(rel.as_os_str());
        let path = self.dir.join(&hash).join(name);
        let place = Place {
            sync: p.sync,
            dest: folder.join(&rel),
        };
        // Hashed before the table is locked: it can take a while. An empty
        // file needs no source.
        let src = if p.size == 0 {
            if hash != EMPTY_SHA256 {
                return Err(mismatch());
            }
            Some(None)
        } else {
            self.find_known(&hash, &path, p.size).map(Some)
        };
        let up = Upload::new(conn, hash, p.size, path, Some(place.clone()), false);
        let Some(src) = src else {
            return self.open(max, staging, up);
        };
        if let Some(src) = &src {
            touch(src);
        }
        self.place(staging, conn, src.as_deref(), &place)?;
        // An open put of this content to this place is done too.
        let mut parts = Vec::new();
        lock(&self.uploads).retain(|_, u| {
            let same = u.same(&up);
            if same {
                parts.push(u.part.clone());
            }
            !same
        });
        for part in parts {
            self.remove_part(&part);
        }
        Ok(json!({
            "id": Uuid::new_v4(),
            "path": text(&place.dest),
            "chunk_size": CHUNK_SIZE,
            "offset": p.size,
            "placed": true,
        }))
    }

    /// Opens `up` (from [`Upload::new`]), or finds the same upload again:
    /// gives it its id and part, checks the limits and answers
    /// `{id, path, chunk_size, offset}` (and `placed: false` for a put).
    fn open(&self, max: u64, staging: &Staging, mut up: Upload) -> JidrResult<Value> {
        // Counted before the table is locked: a recount walks the folder.
        let used = if up.done { 0 } else { self.used() };
        let mut ups = lock(&self.uploads);
        ups.retain(|_, u| u.alive());
        // Checked under the lock: a sync that ended drops its puts after
        // its staging entry went, under this lock too.
        if let Some(place) = &up.place
            && staging.get(place.sync).is_none()
        {
            return Err(no_sync(place.sync));
        }
        let same = ups.values().find(|u| u.same(&up)).map(|u| u.id);
        let owned = ups
            .values()
            .filter(|u| u.users.contains(&up.conn) && Some(u.id) != same)
            .count();
        if owned >= MAX_OPEN_UPLOADS {
            return Err(reason(
                "too_many_uploads",
                format!("at most {MAX_OPEN_UPLOADS} uploads can be open on one connection"),
                json!({ "max": MAX_OPEN_UPLOADS }),
            ));
        }
        up.id = same.unwrap_or_else(Uuid::new_v4);
        // The connections that opened it before keep it open too.
        if let Some(before) = same.and_then(|id| ups.get(&id)) {
            up.users.extend(before.users.iter().copied());
            up.turns = before.turns.clone();
        }
        // A put's part is its own: puts of one content to several paths
        // don't share it.
        up.part = match up.place {
            Some(_) => self.dir.join(format!("{}.part", up.id)),
            None => self.dir.join(format!("{}.part", up.hash)),
        };
        let offset = if up.done {
            up.size
        } else {
            // A part longer than the declared size isn't this content: start again.
            let have = match fs::metadata(&up.part) {
                Ok(m) if m.is_file() && m.len() <= up.size => m.len(),
                _ => 0,
            };
            if used.saturating_add(up.size - have) > max {
                return Err(full(used, max));
            }
            fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(have == 0)
                .open(&up.part)
                .map_err(|e| io("creating the upload", e))?;
            have
        };
        let (id, target, put) = (up.id, text(up.target()), up.place.is_some());
        ups.insert(id, up);
        let mut answer = json!({
            "id": id,
            "path": target,
            "chunk_size": CHUNK_SIZE,
            "offset": offset,
        });
        if put {
            answer["placed"] = json!(false);
        }
        Ok(answer)
    }

    /// Sync `sync` ended: its open puts go, parts and entries.
    fn drop_puts(&self, sync: Uuid) {
        let mut parts = Vec::new();
        lock(&self.uploads).retain(|_, u| {
            let ours = u.place.as_ref().is_some_and(|p| p.sync == sync);
            if ours {
                parts.push(u.part.clone());
            }
            !ours
        });
        for part in parts {
            self.remove_part(&part);
        }
    }

    /// A file in the folder with this content: `path` itself, or another
    /// file in `<hash>/`. A file counts only when its bytes hash to `hash`.
    fn find_known(&self, hash: &str, path: &Path, size: u64) -> Option<PathBuf> {
        let verified = |p: &Path| {
            fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == size)
                && sha256_of(p).is_ok_and(|h| h == hash)
        };
        if verified(path) {
            return Some(path.to_path_buf());
        }
        fs::read_dir(self.dir.join(hash))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| p != path && verified(p))
    }

    /// The content is already in the folder: as `path`, or under another
    /// name (then it is linked, or copied, to `path`).
    fn known(&self, hash: &str, path: &Path, size: u64) -> bool {
        match self.find_known(hash, path, size) {
            Some(src) if src == path => true,
            Some(src) => link(&src, path),
            None => false,
        }
    }

    /// Puts `src`, complete and checked (`None`: an empty file), at
    /// `place.dest` in one rename: it is linked (or copied) to a temporary
    /// name in the folder's root, outside staging but on the same file
    /// system, then renamed over whatever is there. The sync must still be
    /// connection `conn`'s; parents are created, never through a link that
    /// leaves the staging folder.
    fn place(
        &self,
        staging: &Staging,
        conn: u64,
        src: Option<&Path>,
        place: &Place,
    ) -> JidrResult<()> {
        let folder = own_staging(staging, conn, place.sync)?;
        if !folder.is_dir() {
            return Err(no_sync(place.sync));
        }
        let outside = || {
            JidrError::usage(format!(
                "{} leaves the staging folder",
                place.dest.display()
            ))
        };
        let parent = place.dest.parent().unwrap_or(folder.as_path());
        if !stays_in(&folder, parent) {
            return Err(outside());
        }
        fs::create_dir_all(parent).map_err(|e| io("creating the file's folder", e))?;
        if !fs::canonicalize(parent).is_ok_and(|real| real.starts_with(&folder)) {
            return Err(outside());
        }
        if place.dest.is_dir() {
            return Err(JidrError::usage(format!(
                "{} is a folder in the staging folder",
                place.dest.display()
            )));
        }
        // A link counts once more in the folder's bytes; what it replaces
        // counts no more.
        let new = src
            .and_then(|s| fs::metadata(s).ok())
            .map_or(0, |m| m.len());
        let old = fs::metadata(&place.dest).map_or(0, |m| m.len());
        let tmp = self.dir.join(format!("{}.link.part", Uuid::new_v4()));
        let made = match src {
            Some(src) => fs::hard_link(src, &tmp).or_else(|_| fs::copy(src, &tmp).map(|_| ())),
            None => fs::File::create(&tmp).map(|_| ()),
        };
        let placed = made.and_then(|()| replace(&tmp, &place.dest));
        // Gone after a rename, except when `dest` already was this very file
        // (another link to it): then the rename did nothing.
        let _ = fs::remove_file(&tmp);
        placed.map_err(|e| blocked("placing the file", e))?;
        self.charge(new);
        self.release(old);
        // The sync ended meanwhile and its folder may be gone: don't leave
        // a new one behind.
        if staging.get(place.sync).is_none() {
            let _ = fs::remove_dir_all(&folder);
            return Err(no_sync(place.sync));
        }
        Ok(())
    }

    /// A put whose sync has ended: its part and entry go, and the caller
    /// gets `not_found`.
    fn ended(&self, staging: &Staging, up: &Upload) -> JidrResult<()> {
        match &up.place {
            Some(place) if staging.get(place.sync).is_none() => {
                self.remove_part(&up.part);
                lock(&self.uploads).remove(&up.id);
                Err(no_sync(place.sync))
            }
            _ => Ok(()),
        }
    }

    /// Appends a chunk at the offset the upload has. One that is early is
    /// not written: with `hold` it may be [`Written::Early`], else (or when
    /// it can't be held) it is an `offset_mismatch`.
    fn write(
        &self,
        conn: u64,
        max: u64,
        staging: &Staging,
        p: &WriteParams,
        hold: bool,
    ) -> JidrResult<Written> {
        if p.data.len() > CHUNK_SIZE.div_ceil(3) * 4 {
            return Err(JidrError::usage("a chunk is at most 1 MiB"));
        }
        let bytes = STANDARD
            .decode(p.data.as_bytes())
            .map_err(|e| JidrError::usage(format!("data isn't valid base64: {e}")))?;
        if bytes.len() > CHUNK_SIZE {
            return Err(JidrError::usage("a chunk is at most 1 MiB"));
        }
        let up = lock(&self.uploads)
            .get(&p.id)
            .cloned()
            .ok_or_else(|| gone(p.id))?;
        check_owner(&up, conn)?;
        self.ended(staging, &up)?;
        let used = self.used();
        let mut ups = lock(&self.uploads);
        // Looked up again: another connection may have finished it (#169).
        let Some(entry) = ups.get_mut(&p.id) else {
            return Err(gone(p.id));
        };
        if entry.done {
            return Err(reason(
                "offset_mismatch",
                format!("the upload is complete: it holds all {} bytes", entry.size),
                json!({ "offset": entry.size }),
            ));
        }
        let Ok(have) = fs::metadata(&up.part).map(|m| m.len()) else {
            ups.remove(&p.id);
            return Err(gone(p.id));
        };
        if p.offset != have {
            if hold && let Some(early) = entry.hold(p.offset, have) {
                return Ok(Written::Early(early));
            }
            return Err(reason(
                "offset_mismatch",
                format!("the upload holds {have} bytes, not {}", p.offset),
                json!({ "offset": have }),
            ));
        }
        let end = self.append(&up, have, &bytes, used, max);
        entry.refused = end.is_err();
        entry.turns.moved.send_replace(());
        Ok(Written::Stored(json!({ "offset": end?, "window": WINDOW })))
    }

    /// Appends `bytes` to the part of `up`, which has `have` bytes, and
    /// returns how many it has then. Called with the uploads locked.
    fn append(&self, up: &Upload, have: u64, bytes: &[u8], used: u64, max: u64) -> JidrResult<u64> {
        let end = have + bytes.len() as u64;
        if end > up.size {
            return Err(reason(
                "past_size",
                format!(
                    "the chunk ends at {end}, past the declared size {}",
                    up.size
                ),
                json!({ "size": up.size }),
            ));
        }
        if used.saturating_add(bytes.len() as u64) > max {
            return Err(full(used, max));
        }
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&up.part)
            .map_err(|e| io("opening the upload", e))?;
        f.write_all(bytes)
            .map_err(|e| io("writing the upload", e))?;
        self.charge(bytes.len() as u64);
        Ok(end)
    }

    fn finish(&self, conn: u64, staging: &Staging, p: FinishParams) -> JidrResult<Value> {
        let up = lock(&self.uploads)
            .get(&p.id)
            .cloned()
            .ok_or_else(|| gone(p.id))?;
        check_owner(&up, conn)?;
        self.ended(staging, &up)?;
        // Complete already, or finished by another connection that
        // uploaded the same content while this one did (#169).
        if let Some(done) = self.finished(p.id, conn) {
            return Ok(done);
        }
        let Ok(have) = fs::metadata(&up.part).map(|m| m.len()) else {
            return self.finished(p.id, conn).ok_or_else(|| gone(p.id));
        };
        if have != up.size {
            return Err(reason(
                "incomplete",
                format!("the upload holds {have} of {} bytes", up.size),
                json!({ "offset": have }),
            ));
        }
        // Hashed with the table unlocked: it can take a while.
        let hashed = sha256_of(&up.part);
        if let Some(done) = self.finished(p.id, conn) {
            return Ok(done);
        }
        if hashed? != up.hash {
            self.remove_part(&up.part);
            lock(&self.uploads).remove(&p.id);
            return Err(mismatch());
        }
        if let Some(place) = &up.place {
            return self.finish_put(staging, &up, place);
        }
        if let Some(parent) = up.path.parent() {
            fs::create_dir_all(parent).map_err(|e| io("creating the file's folder", e))?;
        }
        let mut ups = lock(&self.uploads);
        if !ups.get(&p.id).is_some_and(|u| !u.done) {
            drop(ups);
            return self.finished(p.id, conn).ok_or_else(|| gone(p.id));
        }
        // A file already there may be open in another process, which on
        // Windows is `busy`: the upload stays, to finish again.
        replace(&up.part, &up.path).map_err(|e| blocked("finishing the upload", e))?;
        // Uploads of this content under other names wrote the same part:
        // their files are this one too.
        for u in ups
            .values_mut()
            .filter(|u| u.place.is_none() && !u.done && u.part == up.part)
        {
            u.done = u.id == p.id || link(&up.path, &u.path);
        }
        drop(ups);
        Ok(self
            .finished(p.id, conn)
            .unwrap_or_else(|| json!({ "path": text(&up.path), "size": up.size })))
    }

    /// `finish`'s answer for an upload whose content is in place, which
    /// connection `conn` is now done with: the entry goes once every
    /// connection that opened it is. `None` when it isn't complete.
    fn finished(&self, id: Uuid, conn: u64) -> Option<Value> {
        let mut ups = lock(&self.uploads);
        let up = ups.get_mut(&id).filter(|u| u.done)?;
        let answer = json!({ "path": text(up.target()), "size": up.size });
        up.users.remove(&conn);
        if up.users.is_empty() {
            ups.remove(&id);
        }
        Some(answer)
    }

    /// The end of a checked put: the file goes into staging, then its
    /// content is kept as `<hash>/<name>` for later puts of it. A sync that
    /// ended meanwhile takes the part with it; another failure keeps the
    /// upload, to finish again.
    fn finish_put(&self, staging: &Staging, up: &Upload, place: &Place) -> JidrResult<Value> {
        if let Err(e) = self.place(staging, up.conn, Some(&up.part), place) {
            if e.code == ErrorCode::NotFound {
                self.remove_part(&up.part);
                lock(&self.uploads).remove(&up.id);
            }
            return Err(e);
        }
        let kept = up
            .path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| replace(&up.part, &up.path));
        if let Err(e) = kept {
            // The file is in place; only a later put of it costs more.
            tracing::warn!("keeping {}: {e}", up.path.display());
        }
        // Left by a failed rename, or one between two links to one file.
        let _ = fs::remove_file(&up.part);
        lock(&self.uploads).remove(&up.id);
        Ok(json!({ "path": text(&place.dest), "size": up.size }))
    }

    fn read(&self, p: ReadParams) -> JidrResult<Value> {
        let path = resolve_inside(&self.dir, &p.path)?;
        let mut f = fs::File::open(&path).map_err(|e| io("opening the file", e))?;
        let meta = f.metadata().map_err(|e| io("reading the file", e))?;
        if !meta.is_file() {
            return Err(JidrError::usage(format!(
                "{} is not a file",
                p.path.display()
            )));
        }
        let len = p.len.unwrap_or(CHUNK_SIZE as u64).min(CHUNK_SIZE as u64);
        f.seek(SeekFrom::Start(p.offset))
            .map_err(|e| io("reading the file", e))?;
        let mut buf = Vec::new();
        f.take(len)
            .read_to_end(&mut buf)
            .map_err(|e| io("reading the file", e))?;
        let eof = p.offset.saturating_add(buf.len() as u64) >= meta.len();
        Ok(json!({ "data": STANDARD.encode(&buf), "eof": eof }))
    }

    fn list(&self) -> Value {
        let mut files = Vec::new();
        for dir in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let file_type = dir.file_type();
            if file_type.as_ref().is_ok_and(|t| t.is_file()) {
                // A default output of a confined connection, at the folder's root.
                let name = dir.file_name().to_string_lossy().into_owned();
                if !name.ends_with(".part")
                    && let Ok(m) = dir.metadata()
                {
                    let modified = m.modified().ok().map(chrono::DateTime::<chrono::Utc>::from);
                    files.push(json!({
                        "path": text(&dir.path()),
                        "name": name,
                        "size": m.len(),
                        "sha256": Value::Null,
                        "modified": modified,
                    }));
                }
                continue;
            }
            // Remote syncs' staging folders aren't uploads.
            if !file_type.is_ok_and(|t| t.is_dir()) || is_staging_root(&dir.file_name()) {
                continue;
            }
            let hash = dir.file_name().to_string_lossy().into_owned();
            for e in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
                let Ok(m) = e.metadata() else { continue };
                if !m.is_file() {
                    continue;
                }
                let modified = m.modified().ok().map(chrono::DateTime::<chrono::Utc>::from);
                files.push(json!({
                    "path": text(&e.path()),
                    "name": e.file_name().to_string_lossy(),
                    "size": m.len(),
                    "sha256": hash,
                    "modified": modified,
                }));
            }
        }
        files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        let uploads: Vec<Value> = lock(&self.uploads)
            .values()
            .filter(|u| !u.done && u.alive())
            .map(|u| {
                let offset = fs::metadata(&u.part).map(|m| m.len()).unwrap_or(0);
                json!({ "id": u.id, "path": text(u.target()), "size": u.size, "offset": offset })
            })
            .collect();
        json!({ "files": files, "uploads": uploads })
    }

    /// Deletes `p.path` for connection `conn`. In a staging folder only its
    /// owner may, and an emptied folder there stays: the sync would delete
    /// it on the device, with any files that are only there. An upload that
    /// another connection holds stays (`deleted: false, in_use: true`) and
    /// goes with its last holder.
    fn delete(&self, conn: u64, staging: &Staging, p: DeleteParams) -> JidrResult<Value> {
        let path = resolve_inside(&self.dir, &p.path)?;
        let root = fs::canonicalize(&self.dir).map_err(|e| io("reading the folder", e))?;
        if path == root {
            return Err(JidrError::usage(
                "the transfers folder itself can't be deleted",
            ));
        }
        let staged = in_own_staging(&root, &path, conn, staging)?.is_some();
        // Locked through the deletion: no upload takes a hold meanwhile.
        let mut holds = lock(&self.holds);
        if !staged
            && let Ok(rel) = path.strip_prefix(&root)
            && !let_go_under(&mut holds, rel, conn)
        {
            return Ok(json!({ "deleted": false, "in_use": true }));
        }
        let gone = if path.is_dir() {
            let bytes = dir_size(&path);
            fs::remove_dir_all(&path).map(|()| bytes)
        } else {
            let bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            fs::remove_file(&path).map(|()| bytes)
        }
        .map_err(|e| blocked("deleting", e))?;
        self.release(gone);
        if let Some(parent) = path.parent().filter(|p| *p != root && !staged) {
            // Only if it is now empty.
            let _ = fs::remove_dir(parent);
        }
        Ok(json!({ "deleted": true }))
    }
}

// ---- provider -----------------------------------------------------------

pub struct TransfersProvider {
    state: Arc<State>,
    folder: Arc<Folder>,
    staging: Arc<Staging>,
}

impl TransfersProvider {
    pub fn new(state: Arc<State>, staging: Arc<Staging>) -> Self {
        let folder = Arc::new(Folder {
            dir: state.paths.transfers_dir(),
            uploads: Mutex::new(HashMap::new()),
            holds: Mutex::new(HashMap::new()),
            usage: Mutex::new(Usage::default()),
        });
        // A sync's open puts end with it.
        let puts = Arc::downgrade(&folder);
        staging.on_end(Box::new(move |sync| {
            if let Some(folder) = puts.upgrade() {
                folder.drop_puts(sync);
            }
        }));
        Self {
            state,
            folder,
            staging,
        }
    }

    /// Remote syncs' staging folders, shared with the sync provider: who
    /// owns which `sync/<id>` folder.
    pub fn staging(&self) -> &Arc<Staging> {
        &self.staging
    }

    /// `transfer.write`: a chunk that is early waits here, holding no
    /// thread, until the ones before it are stored or [`EARLY_WAIT`] is over.
    async fn write(&self, conn: u64, max: u64, p: WriteParams) -> JidrResult<Value> {
        let p = Arc::new(p);
        let until = tokio::time::Instant::now() + EARLY_WAIT;
        loop {
            let hold = tokio::time::Instant::now() < until;
            let (folder, staging, p) = (self.folder.clone(), self.staging.clone(), p.clone());
            match blocking(move || folder.write(conn, max, &staging, &p, hold)).await? {
                Written::Stored(answer) => return Ok(answer),
                // Whatever ended the wait, the next try says where it stands.
                Written::Early(mut early) => {
                    let _ = tokio::time::timeout_at(until, early.moved.changed()).await;
                }
            }
        }
    }
}

/// Runs blocking file work off the async runtime.
async fn blocking<T, F>(f: F) -> JidrResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> JidrResult<T> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| JidrError::unexpected(format!("transfer task: {e}")))?
}

#[async_trait]
impl CommandProvider for TransfersProvider {
    fn name(&self) -> &str {
        "transfers"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new::<UploadParams>(
                "transfer.upload",
                "Start (or resume) uploading a file into the transfers folder; a known sha256 answers offset == size",
            ),
            CommandSpec::new::<PutParams>(
                "transfer.put",
                "Start (or resume) uploading a file into a remote sync's staging folder at a relative path; known content or an empty file is placed at once (placed: true)",
            ),
            CommandSpec::new::<WriteParams>(
                "transfer.write",
                "Append one base64 chunk (at most 1 MiB) to an upload, at the offset it holds",
            ),
            CommandSpec::new::<FinishParams>(
                "transfer.finish",
                "Check an upload's sha256 and move it into place (a put's into its staging folder); returns its path",
            ),
            CommandSpec::new::<ReadParams>(
                "transfer.read",
                "Read a chunk (at most 1 MiB, base64) of a file in the transfers folder",
            ),
            CommandSpec::new::<NoParams>(
                "transfer.list",
                "Files in the transfers folder and the open uploads",
            ),
            CommandSpec::new::<DeleteParams>(
                "transfer.delete",
                "Delete a file or folder in the transfers folder",
            )
            .destructive(),
        ]
    }

    fn connection_closed(&self, conn: u64) {
        self.folder.connection_closed(conn);
    }

    async fn call(&self, ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value> {
        let conn = ctx.connection.unwrap_or(0);
        let max = u64::from(self.state.settings().transfers_max_mb) * 1024 * 1024;
        let folder = self.folder.clone();
        match method {
            "transfer.upload" => {
                let p = parse_params(params)?;
                let staging = self.staging.clone();
                blocking(move || folder.upload(conn, max, &staging, p)).await
            }
            "transfer.put" => {
                let p = parse_params(params)?;
                let staging = self.staging.clone();
                blocking(move || folder.put(conn, max, &staging, p)).await
            }
            "transfer.write" => self.write(conn, max, parse_params(params)?).await,
            "transfer.finish" => {
                let p = parse_params(params)?;
                let staging = self.staging.clone();
                blocking(move || folder.finish(conn, &staging, p)).await
            }
            "transfer.read" => {
                let p = parse_params(params)?;
                blocking(move || folder.read(p)).await
            }
            "transfer.list" => {
                parse_params::<NoParams>(params)?;
                blocking(move || Ok(folder.list())).await
            }
            "transfer.delete" => {
                let p = parse_params(params)?;
                let staging = self.staging.clone();
                blocking(move || folder.delete(conn, &staging, p)).await
            }
            other => Err(JidrError::usage(format!(
                "transfers provider has no command {other}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression (#188): these were `unexpected`, so no client tried again.
    #[test]
    fn a_file_held_open_is_told_from_other_failures_on_windows_only() {
        let held = |code, windows| held_open(&std::io::Error::from_raw_os_error(code), windows);
        for code in [32, 33, 1224] {
            assert!(held(code, true), "{code}");
            // 32 is a broken pipe on Unix.
            assert!(!held(code, false), "{code}");
        }
        assert!(!held(5, true), "access denied may be a permission");
        let other = std::io::Error::other("no code");
        assert!(!held_open(&other, true));
        assert_eq!(blocked("deleting", other).code, ErrorCode::Unexpected);
        let e = blocked("deleting", std::io::Error::from_raw_os_error(32));
        let want = if cfg!(windows) {
            ErrorCode::Busy
        } else {
            ErrorCode::Unexpected
        };
        assert_eq!(e.code, want, "{e:?}");
    }
}
