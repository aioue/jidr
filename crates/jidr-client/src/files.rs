//! Files for commands on a remote host (D53). A command that takes a path
//! names a file on the daemon's machine, so on a remote connection the client
//! uploads each `in` path through `transfer.*` first, hands the command the
//! path inside the server's transfers folder, and downloads each `out` path
//! afterwards. Which params are paths comes from `commands.list` (`paths`).
//! On a local connection none of this happens.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures::StreamExt as _;
use futures::stream::FuturesOrdered;
use jidr_core::provider::{PathDir, PathNote};
use jidr_core::{ErrorCode, JidrError, JidrResult, Job, ResultExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::{Client, is_lost};

/// SHA-256 of no bytes: the probe that finds the transfers folder.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
/// How often an upload or download starts over after the connection broke.
const ATTEMPTS: usize = 5;
/// How many chunks of a file are sent ahead of their answers (#180), when
/// the server's `window` allows it: enough to keep a WAN link busy, few
/// enough that another command on the connection doesn't queue for long.
const IN_FLIGHT: u64 = 3;

/// What a client remembers about its server between calls.
#[derive(Debug, Default)]
pub(crate) struct FileState {
    specs: OnceCell<BTreeMap<String, PathSpec>>,
    checked: OnceCell<()>,
    /// The server's transfers folder. A server path, so a `String` joined
    /// with `/` whatever this client's OS is.
    dir: OnceCell<String>,
}

/// What `commands.list` says about a command's paths. Read leniently: a
/// newer server may add a direction or a note this client doesn't know, and
/// that must not break the commands that have none of it.
#[derive(Debug, Clone, Default)]
struct PathSpec {
    paths: BTreeMap<String, PathDir>,
    note: Option<PathNote>,
}

impl PathSpec {
    /// The `paths` and `pathNote` of every command in a `commands.list`
    /// result. A direction that isn't known makes that param "not a file"; a
    /// note that isn't known is ignored.
    fn decode(list: &Value) -> BTreeMap<String, PathSpec> {
        let direction = |v: &Value| match v.as_str() {
            Some("in") => Some(PathDir::In),
            Some("out") => Some(PathDir::Out),
            _ => None,
        };
        list.as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let id = c.get("id")?.as_str()?.to_owned();
                let paths = c
                    .get("paths")
                    .and_then(Value::as_object)
                    .map(|o| {
                        o.iter()
                            .filter_map(|(k, v)| Some((k.clone(), direction(v)?)))
                            .collect()
                    })
                    .unwrap_or_default();
                let note = match c.get("pathNote").and_then(Value::as_str) {
                    Some("local_folder") => Some(PathNote::LocalFolder),
                    Some("may_be_folder") => Some(PathNote::MayBeFolder),
                    _ => None,
                };
                Some((id, PathSpec { paths, note }))
            })
            .collect()
    }
}

/// A command's params once its `in` files are on the server, and what is left
/// to do when it has run: [`finish`](Self::finish) fetches the `out` files and
/// removes every copy from the server's transfers folder.
#[derive(Debug, Default)]
pub struct Prepared {
    params: Value,
    uploads: Vec<String>,
    outputs: Vec<Output>,
}

#[derive(Debug)]
enum Output {
    /// The caller named a local file: the command wrote `server`.
    Given { server: String, local: PathBuf },
    /// The caller named none: the server picked a file, named in the result.
    Omitted { key: String },
}

impl Prepared {
    /// The params to send: the same as given on a local connection, with
    /// server paths for the files on a remote one.
    pub fn params(&self) -> &Value {
        &self.params
    }

    /// The server paths of the `out` files the caller named, for a command
    /// that is still running: they stay there (until the 24 h expiry) and can
    /// be fetched with `transfer.get`.
    pub fn server_outputs(&self) -> Vec<String> {
        self.outputs
            .iter()
            .filter_map(|o| match o {
                Output::Given { server, .. } => Some(server.clone()),
                Output::Omitted { .. } => None,
            })
            .collect()
    }

    /// Whether the command writes files that [`finish`](Self::finish)
    /// fetches: named by the caller or left to the server. A caller that
    /// stops waiting for the command keeps this to fetch them once it ends.
    pub fn has_outputs(&self) -> bool {
        !self.outputs.is_empty()
    }

    /// Fetches the `out` files to the local paths the caller gave (or, for an
    /// output the caller left out, into the client's own capture folder under
    /// the server's file name), deletes the server's copies that were sent or
    /// fetched, and returns `result` with those paths made local. An output
    /// that could not be fetched stays on the server (its expiry removes it
    /// later): the error names its server path.
    pub async fn finish(self, client: &Client, mut result: Value) -> JidrResult<Value> {
        let mut stale = self.uploads;
        let mut kept = Vec::new();
        let mut failure = None;
        for output in self.outputs {
            let (server, local) = match output {
                Output::Given { server, local } => (server, local),
                Output::Omitted { key } => {
                    let Some((_, server)) = result_path(&result, &key) else {
                        continue;
                    };
                    let local = capture_local(&server);
                    (server, local)
                }
            };
            if failure.is_some() {
                kept.push(server);
                continue;
            }
            match client.download(&server, &local).await {
                Ok(()) => {
                    if let Some(fields) = result.as_object_mut() {
                        // The result may name the file under another key
                        // than the param (`device.logs`: `output` / `path`).
                        for field in fields.values_mut() {
                            if field.as_str() == Some(server.as_str()) {
                                *field = json!(local);
                            }
                        }
                    }
                    stale.push(server);
                }
                Err(e) => {
                    kept.push(server);
                    failure = Some(e);
                }
            }
        }
        client.delete_all(&stale).await;
        match failure {
            None => Ok(result),
            Some(mut e) => {
                e.message = format!(
                    "{}; the file is still on the server at {} (it is removed after 24 hours)",
                    e.message,
                    kept.join(", ")
                );
                Err(e)
            }
        }
    }

    /// Removes the server's copies when the command failed or never ran.
    pub async fn discard(self, client: &Client) {
        let mut stale = self.uploads;
        for output in &self.outputs {
            if let Output::Given { server, .. } = output {
                stale.push(server.clone());
            }
        }
        client.delete_all(&stale).await;
    }
}

impl Client {
    /// Runs `method` like [`run`](Self::run), moving its files: on a remote
    /// host each `in` path in `params` (a file, a folder, which is zipped, or
    /// an array of them) is uploaded first, and each `out` path is downloaded
    /// to the local path in `params` afterwards. An `out` path left out is
    /// saved to the client's own capture folder under the server's file name.
    /// The returned result names the local files. The server's copies, uploads
    /// included, are deleted when the command or its job has ended. On a local
    /// connection this is `run`.
    pub async fn run_with_files(
        &self,
        method: &str,
        params: Value,
        on_progress: impl Fn(&Job),
    ) -> JidrResult<Value> {
        let prepared = self.prepare_files(method, params).await?;
        match self
            .run(method, prepared.params().clone(), on_progress)
            .await
        {
            Ok(result) => prepared.finish(self, result).await,
            Err(e) => {
                prepared.discard(self).await;
                Err(e)
            }
        }
    }

    /// The first half of [`run_with_files`](Self::run_with_files), for a
    /// command the caller follows and stops itself (`media.record` and the
    /// other `record` commands): send `prepared.params()`, and when the
    /// command has ended pass its result to [`Prepared::finish`] (or call
    /// [`Prepared::discard`] if it failed).
    pub async fn prepare_files(&self, method: &str, params: Value) -> JidrResult<Prepared> {
        let mut prepared = Prepared::default();
        let spec = if self.is_remote() {
            self.command_specs()
                .await?
                .get(method)
                .filter(|s| !s.paths.is_empty() && s.note != Some(PathNote::LocalFolder))
                .cloned()
        } else {
            None
        };
        let Some(spec) = spec else {
            prepared.params = params;
            return Ok(prepared);
        };
        let mut params = params;
        let moved = self
            .move_in(method, &spec, &mut params, &mut prepared)
            .await;
        prepared.params = params;
        match moved {
            Ok(()) => Ok(prepared),
            Err(e) => {
                prepared.discard(self).await;
                Err(e)
            }
        }
    }

    /// `commands.list`, read once per client.
    async fn command_specs(&self) -> JidrResult<&BTreeMap<String, PathSpec>> {
        self.files
            .specs
            .get_or_try_init(|| async {
                let list = self.call("commands.list", json!({})).await?;
                Ok(PathSpec::decode(&list))
            })
            .await
    }

    /// Uploads the `in` params and points the `out` params into the server's
    /// transfers folder.
    async fn move_in(
        &self,
        method: &str,
        spec: &PathSpec,
        params: &mut Value,
        prepared: &mut Prepared,
    ) -> JidrResult<()> {
        // A folder on the device comes back from `adb pull` as a folder,
        // which `transfer.read` can't send.
        if method == "file.pull"
            && params
                .get("remote")
                .and_then(Value::as_str)
                .is_some_and(|r| r.ends_with('/'))
        {
            return Err(JidrError::usage(
                "pulling a folder from a device to a remote host is not supported yet",
            ));
        }
        let folders = spec.note == Some(PathNote::MayBeFolder);
        let given = |params: &Value, param: &str| {
            params
                .get(param)
                .filter(|v| !v.is_null())
                .cloned()
                .map(|v| (param.to_owned(), v))
        };
        let wanted = spec
            .paths
            .iter()
            .any(|(p, d)| *d == PathDir::Out || given(params, p).is_some());
        if !wanted {
            return Ok(());
        }
        // An older server gets the "needs server version …" message.
        self.files
            .checked
            .get_or_try_init(|| self.require_command("transfer.upload"))
            .await?;
        for (param, dir) in &spec.paths {
            match (dir, given(params, param)) {
                (PathDir::In, Some((_, value))) => {
                    params[param.as_str()] = self.send_value(value, folders, prepared).await?;
                }
                (PathDir::Out, Some((_, Value::String(local)))) => {
                    // The daemon refuses to record over an existing path, but
                    // here it gets a new one on its own disk, so this machine's
                    // path is checked the same way, before anything runs.
                    if method == "media.record" && Path::new(&local).exists() {
                        return Err(JidrError::usage(format!("{local} already exists")));
                    }
                    let dir = self.transfers_dir().await?;
                    // Into a folder: as locally, `<folder>/<the device file's name>`.
                    let mut local = PathBuf::from(local);
                    if local.is_dir() {
                        local.push(device_file_name(params));
                    }
                    let name = local
                        .file_name()
                        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
                    let server = format!(
                        "{}/{}-{name}",
                        dir.trim_end_matches('/'),
                        Uuid::new_v4().simple()
                    );
                    params[param.as_str()] = json!(server);
                    prepared.outputs.push(Output::Given { server, local });
                }
                (PathDir::Out, None) => prepared
                    .outputs
                    .push(Output::Omitted { key: param.clone() }),
                _ => {}
            }
        }
        Ok(())
    }

    /// A path param's value with every local path replaced by its server
    /// path (an array is handled per entry).
    async fn send_value(
        &self,
        value: Value,
        folders: bool,
        prepared: &mut Prepared,
    ) -> JidrResult<Value> {
        match value {
            Value::String(local) => Ok(json!(
                self.send_path(Path::new(&local), folders, prepared).await?
            )),
            Value::Array(entries) => {
                let mut sent = Vec::with_capacity(entries.len());
                for entry in entries {
                    sent.push(match entry {
                        Value::String(local) => {
                            json!(self.send_path(Path::new(&local), folders, prepared).await?)
                        }
                        other => other,
                    });
                }
                Ok(Value::Array(sent))
            }
            other => Ok(other),
        }
    }

    /// Uploads a file, or a folder zipped first when the command takes one
    /// (`folders`), and returns its server path.
    async fn send_path(
        &self,
        local: &Path,
        folders: bool,
        prepared: &mut Prepared,
    ) -> JidrResult<String> {
        let meta = std::fs::metadata(local).map_err(|e| open_error(local, &e))?;
        let (file, _zip) = if meta.is_dir() {
            if !folders {
                return Err(JidrError::usage(format!(
                    "{} is a folder: pushing a folder to a remote host is not supported yet",
                    local.display()
                )));
            }
            let local = local.to_owned();
            let zipped = tokio::task::spawn_blocking(move || zip_folder(&local))
                .await
                .ctx(ErrorCode::Unexpected, "zipping a folder")??;
            (zipped.file.clone(), Some(zipped))
        } else {
            (local.to_owned(), None)
        };
        let (server, shared) = self.upload(&file).await?;
        // A file the server already held may be in use by another command
        // of another client: it is left to the server's expiry.
        if !shared {
            prepared.uploads.push(server.clone());
        }
        Ok(server)
    }

    /// `transfer.upload`, `write`s from the offset the server holds, `finish`.
    /// A connection that breaks meanwhile resumes where the server stopped.
    /// Returns the server path, and whether the server held the whole file
    /// before this client wrote anything.
    async fn upload(&self, file: &Path) -> JidrResult<(String, bool)> {
        let name = upload_name(file);
        let path = file.to_owned();
        let (size, sha256) = tokio::task::spawn_blocking(move || hash_file(&path))
            .await
            .ctx(ErrorCode::Unexpected, "hashing a file")??;
        let mut attempt = 1;
        loop {
            match self.upload_once(file, &name, size, &sha256).await {
                Err(e) if is_lost(&e) && attempt < ATTEMPTS => {
                    attempt += 1;
                    self.wait_connected().await?;
                }
                // Only the first attempt tells what the server held: after a
                // break, the bytes on the server are this client's own.
                done => return done.map(|up| (up.path, attempt == 1 && up.held)),
            }
        }
    }

    async fn upload_once(
        &self,
        file: &Path,
        name: &str,
        size: u64,
        sha256: &str,
    ) -> JidrResult<Uploaded> {
        let up = self
            .call(
                "transfer.upload",
                json!({ "name": name, "size": size, "sha256": sha256 }),
            )
            .await?;
        let field = |k: &str| up.get(k).cloned().unwrap_or(Value::Null);
        let (Some(id), Some(path)) = (field("id").as_str().map(str::to_owned), up["path"].as_str())
        else {
            return Err(JidrError::unexpected("bad transfer.upload reply"));
        };
        if let Some(dir) = transfers_of(path) {
            let _ = self.files.dir.set(dir);
        }
        let chunk = field("chunk_size").as_u64().unwrap_or(1 << 20).max(1);
        let offset = field("offset").as_u64().unwrap_or(0);
        let held = offset >= size;
        self.write_upload(file, &id, size, offset, chunk).await?;
        let done = self.call("transfer.finish", json!({ "id": id })).await?;
        Ok(Uploaded {
            path: done["path"].as_str().unwrap_or(path).to_owned(),
            held,
        })
    }

    /// `transfer.write`s `file` to upload `id` from `offset` until `size`, in
    /// chunks of `chunk` bytes (`transfer.upload` and `transfer.put` alike).
    /// The first chunk goes alone. Its answer's `window` says how many the
    /// server takes at once, and up to [`IN_FLIGHT`] follow without waiting
    /// for each other; an older server, which would refuse one that overtook
    /// another, answers none and gets them one by one.
    ///
    /// When the server holds another amount than this client thinks, it goes
    /// on from there. Returns the offset reached. Whatever happens, every
    /// call sent is waited for: one dropped halfway would leave half a line
    /// on the connection.
    pub(crate) async fn write_upload(
        &self,
        file: &Path,
        id: &str,
        size: u64,
        mut offset: u64,
        chunk: u64,
    ) -> JidrResult<u64> {
        // Nothing to read (and no file) when the server already has it all.
        if offset >= size {
            return Ok(offset);
        }
        let mut f = tokio::fs::File::open(file)
            .await
            .map_err(|e| open_error(file, &e))?;
        let mut calls = FuturesOrdered::new();
        let mut window = 1;
        // Set by an `offset_mismatch`: the most the server said it holds.
        let mut resume: Option<u64> = None;
        let mut failed = None;
        loop {
            while failed.is_none()
                && resume.is_none()
                && offset < size
                && (calls.len() as u64) < window
            {
                let len = chunk.min(size - offset);
                match read_chunk(&mut f, offset, len as usize).await {
                    Ok(data) => {
                        let params = json!({ "id": id, "offset": offset, "data": data });
                        offset += len;
                        let end = offset;
                        calls.push_back(
                            async move { (end, self.call("transfer.write", params).await) },
                        );
                    }
                    Err(e) => {
                        failed = Some(JidrError::unexpected(format!(
                            "reading {}: {e}",
                            file.display()
                        )));
                    }
                }
            }
            let Some((end, answer)) = calls.next().await else {
                // Every call has answered.
                if let Some(e) = failed {
                    return Err(e);
                }
                match resume.take() {
                    Some(held) => offset = held,
                    None => return Ok(offset),
                }
                continue;
            };
            match answer {
                Ok(v) => {
                    window = v["window"].as_u64().unwrap_or(1).clamp(1, IN_FLIGHT);
                    let held = v["offset"].as_u64().unwrap_or(end);
                    resume = resume.map(|r| r.max(held));
                }
                Err(e) => match mismatch_offset(&e) {
                    Some(held) => resume = Some(resume.map_or(held, |r| r.max(held))),
                    // The first failure is the reason; those behind it only
                    // follow from it.
                    None => failed = failed.or(Some(e)),
                },
            }
        }
    }

    /// The server's transfers folder: from an upload's path, else found with
    /// an upload of no bytes (its file removed again).
    async fn transfers_dir(&self) -> JidrResult<String> {
        self.files
            .dir
            .get_or_try_init(|| async {
                let probe = self
                    .upload_once(Path::new(""), "probe", 0, EMPTY_SHA256)
                    .await?
                    .path;
                let dir = transfers_of(&probe)
                    .ok_or_else(|| JidrError::unexpected("bad transfer.finish reply"))?;
                // Only the probe's own file: the folder of the empty hash
                // may hold another client's zero-byte upload.
                self.delete_all(&[probe]).await;
                Ok(dir)
            })
            .await
            .cloned()
    }

    /// `transfer.read` until `eof` into `local` (through a part file), after a
    /// break from the offset reached.
    async fn download(&self, server: &str, local: &Path) -> JidrResult<()> {
        let part = part_path(local);
        let done = self.download_into(server, local, &part).await;
        if done.is_err() {
            let _ = tokio::fs::remove_file(&part).await;
        }
        done
    }

    async fn download_into(&self, server: &str, local: &Path, part: &Path) -> JidrResult<()> {
        let write = |what: &str| format!("{what} {}", local.display());
        if let Some(dir) = local.parent().filter(|d| !d.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(dir)
                .await
                .ctx(ErrorCode::Usage, write("creating the folder of"))?;
        }
        let mut f = tokio::fs::File::create(part)
            .await
            .ctx(ErrorCode::Usage, write("creating"))?;
        let mut offset = 0u64;
        let mut attempt = 1;
        loop {
            let read = self
                .call("transfer.read", json!({ "path": server, "offset": offset }))
                .await;
            let v = match read {
                Ok(v) => v,
                Err(e) if is_lost(&e) && attempt < ATTEMPTS => {
                    attempt += 1;
                    self.wait_connected().await?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let data = STANDARD
                .decode(v["data"].as_str().unwrap_or_default())
                .ctx(ErrorCode::Unexpected, "decoding transfer.read")?;
            f.write_all(&data)
                .await
                .ctx(ErrorCode::Unexpected, write("writing"))?;
            offset += data.len() as u64;
            if v["eof"].as_bool().unwrap_or(false) {
                break;
            }
            if data.is_empty() {
                return Err(JidrError::unexpected("transfer.read answered no bytes"));
            }
        }
        f.flush()
            .await
            .ctx(ErrorCode::Unexpected, write("writing"))?;
        drop(f);
        tokio::fs::rename(part, local)
            .await
            .ctx(ErrorCode::Unexpected, write("writing"))
    }

    /// Best effort: a copy that is already gone, or a server that went away,
    /// leaves the hourly cleanup of the folder to do it.
    async fn delete_all(&self, paths: &[String]) {
        for path in paths {
            let _ = self.call("transfer.delete", json!({ "path": path })).await;
        }
    }
}

/// `len` bytes of `f` from `offset`, as `transfer.write` takes them.
async fn read_chunk(f: &mut tokio::fs::File, offset: u64, len: usize) -> std::io::Result<String> {
    let mut buf = vec![0; len];
    f.seek(std::io::SeekFrom::Start(offset)).await?;
    f.read_exact(&mut buf).await?;
    Ok(STANDARD.encode(&buf))
}

/// The bytes the server holds, when `e` says a chunk started elsewhere.
fn mismatch_offset(e: &JidrError) -> Option<u64> {
    let d = e.data.as_ref()?;
    (d["reason"].as_str() == Some("offset_mismatch"))
        .then(|| d["offset"].as_u64())
        .flatten()
}

/// What `transfer.upload` and `transfer.finish` made of one file.
struct Uploaded {
    path: String,
    /// The server held every byte before this client wrote any.
    held: bool,
}

/// The transfers folder of an upload's server path, `<dir>/<hash>/<name>`.
/// Server paths always use `/`, whatever this client's OS is.
fn transfers_of(path: &str) -> Option<String> {
    let (hash_dir, _) = path.rsplit_once('/')?;
    let (dir, _) = hash_dir.rsplit_once('/')?;
    (!dir.is_empty()).then(|| dir.to_owned())
}

/// The file name of the device path a command acts on (`remote`), for an
/// `out` path given as a folder; `file` when there is none.
fn device_file_name(params: &Value) -> String {
    params
        .get("remote")
        .and_then(Value::as_str)
        .and_then(|r| r.rsplit('/').find(|s| !s.is_empty()))
        .unwrap_or("file")
        .to_owned()
}

/// The server path in `result` that an omitted output left, and its key: the
/// param's own name, else `path`.
fn result_path(result: &Value, param: &str) -> Option<(String, String)> {
    [param, "path"].into_iter().find_map(|key| {
        let path = result.get(key)?.as_str()?;
        Some((key.to_owned(), path.to_owned()))
    })
}

/// Where an omitted output is saved: the client's own capture folder for its
/// kind of file, under the server's file name.
fn capture_local(server: &str) -> PathBuf {
    let name = Path::new(server)
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    let ext = Path::new(&name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let sub = match ext.as_str() {
        "png" | "jpg" | "jpeg" => "Pictures",
        "mp4" | "mov" | "webm" if cfg!(target_os = "macos") => "Movies",
        "mp4" | "mov" | "webm" => "Videos",
        _ => "Downloads",
    };
    unused_name(&jidr_core::paths::capture_dir(sub), &name)
}

/// `dir/name`, or `dir/<stem> 2.<ext>` and so on when that file exists.
fn unused_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match Path::new(name).extension() {
        Some(e) => (
            Path::new(name)
                .file_stem()
                .map_or_else(String::new, |s| s.to_string_lossy().into_owned()),
            format!(".{}", e.to_string_lossy()),
        ),
        None => (name.to_owned(), String::new()),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} {n}{ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

fn part_path(local: &Path) -> PathBuf {
    let name = local
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    local.with_file_name(format!(".{name}.jidr-part"))
}

fn open_error(path: &Path, e: &std::io::Error) -> JidrError {
    if e.kind() == std::io::ErrorKind::NotFound {
        JidrError::not_found(format!("{} does not exist", path.display()))
    } else {
        JidrError::unexpected(format!("cannot read {}: {e}", path.display()))
    }
}

/// The file's name as `transfer.upload` takes it: one component without the
/// characters the server refuses.
fn upload_name(file: &Path) -> String {
    let name: String = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '"' | '<' | '>' | '|' | '?' | '*') || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    if name.is_empty() || name == "." || name == ".." {
        "file".to_owned()
    } else {
        name
    }
}

/// The size and SHA-256 of a file.
pub(crate) fn hash_file(path: &Path) -> JidrResult<(u64, String)> {
    let mut f = std::fs::File::open(path).map_err(|e| open_error(path, &e))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .ctx(ErrorCode::Unexpected, format!("reading {}", path.display()))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, hex::encode(hash.finalize())))
}

/// A zip of a folder in a folder of its own, removed when dropped.
#[derive(Debug)]
struct Zipped {
    file: PathBuf,
    dir: PathBuf,
}

impl Drop for Zipped {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Zips `folder` as `<name>.zip`, keeping the folder's own name as the top
/// entry (`Foo.app/…`), so `simulator.install` finds the `.app` in it.
/// Entries are sorted and carry no time, so the same folder zips to the same
/// bytes and a second upload is skipped by its hash.
fn zip_folder(folder: &Path) -> JidrResult<Zipped> {
    // A folder given through a link (`Latest.app`) is zipped for what it
    // points at, under the name it was given.
    let root = folder.canonicalize().map_err(|e| open_error(folder, &e))?;
    let top = folder
        .file_name()
        .or_else(|| root.file_name())
        .map_or_else(|| "folder".into(), |n| n.to_string_lossy().into_owned());
    let dir = std::env::temp_dir().join(format!("jidr-upload-{}", Uuid::new_v4().simple()));
    create_private_dir(&dir).ctx(ErrorCode::Unexpected, "creating a temporary folder")?;
    let file = dir.join(format!("{}.zip", upload_name(Path::new(&top))));
    let zipped = Zipped {
        file: file.clone(),
        dir,
    };
    let out = std::fs::File::create(&file).ctx(ErrorCode::Unexpected, "creating the zip")?;
    let mut zip = zip::ZipWriter::new(out);
    zip_entry(&mut zip, &root, &root, &top)?;
    zip.finish().ctx(ErrorCode::Unexpected, "writing the zip")?;
    Ok(zipped)
}

/// Creates `dir` readable by this user only (mode `0700` on Unix).
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)
}

/// The target to write in the zip of the folder `root` for its link at `link`,
/// with `/` between its parts whatever this OS writes: a relative one as it
/// is, an absolute one inside `root` made relative (`root` is elsewhere on
/// the host). `None` when it leaves `root`: on the host it would be missing,
/// or another file of the host's own.
fn link_target(root: &Path, link: &Path, target: &Path) -> Option<String> {
    let from = link.parent()?.strip_prefix(root).ok()?;
    let inside;
    let (mut depth, rest, up) = if target.is_absolute() {
        // `root` is resolved; the target may be written through a link.
        inside = match target.strip_prefix(root) {
            Ok(rest) => rest.to_owned(),
            Err(_) => {
                let real = target.canonicalize().ok()?;
                real.strip_prefix(root).ok()?.to_owned()
            }
        };
        (0, inside.as_path(), from.components().count())
    } else {
        (from.components().count(), target, 0)
    };
    let mut parts = vec!["..".to_owned(); up];
    for part in rest.components() {
        match part {
            Component::Normal(name) => {
                depth += 1;
                parts.push(name.to_string_lossy().into_owned());
            }
            Component::CurDir => parts.push(".".into()),
            Component::ParentDir => {
                depth = depth.checked_sub(1)?;
                parts.push("..".into());
            }
            // Windows: another drive, or the root of this one.
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        parts.push(".".into());
    }
    Some(parts.join("/"))
}

/// Adds `path`, in the folder `root` (resolved), as `name`.
fn zip_entry(
    zip: &mut zip::ZipWriter<std::fs::File>,
    root: &Path,
    path: &Path,
    name: &str,
) -> JidrResult<()> {
    let what = |e: &dyn std::fmt::Display| format!("zipping {}: {e}", path.display());
    let meta = std::fs::symlink_metadata(path).map_err(|e| open_error(path, &e))?;
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default());
    #[cfg(unix)]
    let opts = {
        use std::os::unix::fs::PermissionsExt;
        opts.unix_permissions(meta.permissions().mode() & 0o7777)
    };
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).map_err(|e| JidrError::unexpected(what(&e)))?;
        let Some(inside) = link_target(root, path, &target) else {
            return Err(JidrError::usage(format!(
                "{} links to {}, outside the folder, which a remote host doesn't have; replace the link with what it points at",
                path.display(),
                target.display()
            )));
        };
        zip.add_symlink(name, inside, opts)
            .map_err(|e| JidrError::unexpected(what(&e)))?;
    } else if meta.is_dir() {
        zip.add_directory(format!("{name}/"), opts)
            .map_err(|e| JidrError::unexpected(what(&e)))?;
        let mut children = std::fs::read_dir(path)
            .and_then(|d| {
                d.map(|e| e.map(|e| e.file_name()))
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|e| JidrError::unexpected(what(&e)))?;
        children.sort();
        for child in children {
            let child_name = format!("{name}/{}", child.to_string_lossy());
            zip_entry(zip, root, &path.join(&child), &child_name)?;
        }
    } else if meta.is_file() {
        zip.start_file(name, opts)
            .map_err(|e| JidrError::unexpected(what(&e)))?;
        let mut f = std::fs::File::open(path).map_err(|e| open_error(path, &e))?;
        std::io::copy(&mut f, zip).map_err(|e| JidrError::unexpected(what(&e)))?;
    } else {
        // A pipe would block the zip for ever; a socket or device has no bytes to send.
        return Err(JidrError::usage(format!(
            "{} is not a file, folder or link (a pipe, socket or device?), so it can't be sent to a remote host",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_omitted_output_keeps_the_servers_name() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            unused_name(tmp.path(), "Pixel 2026.png"),
            tmp.path().join("Pixel 2026.png")
        );
        std::fs::write(tmp.path().join("Pixel 2026.png"), b"x").unwrap();
        assert_eq!(
            unused_name(tmp.path(), "Pixel 2026.png"),
            tmp.path().join("Pixel 2026 2.png")
        );
        let local = capture_local("/srv/transfers/Pixel 2026.png");
        assert!(local.starts_with(jidr_core::paths::capture_dir("Pictures")));
    }

    #[test]
    fn the_result_key_is_the_param_then_path() {
        let r = json!({ "path": "/t/a.png", "local": "/t/b" });
        assert_eq!(
            result_path(&r, "local"),
            Some(("local".into(), "/t/b".into()))
        );
        assert_eq!(
            result_path(&r, "output"),
            Some(("path".into(), "/t/a.png".into()))
        );
        assert_eq!(result_path(&json!({ "inline": 1 }), "path"), None);
    }

    #[test]
    fn upload_names_are_one_safe_component() {
        assert_eq!(upload_name(Path::new("/a/b:c?.apk")), "b-c-.apk");
        assert_eq!(upload_name(Path::new("..")), "file");
    }

    #[test]
    fn server_paths_split_on_slashes_only() {
        assert_eq!(
            transfers_of("/data/transfers/ab12/app.apk").as_deref(),
            Some("/data/transfers")
        );
        assert_eq!(transfers_of("transfers\\ab12\\app.apk"), None);
        assert_eq!(transfers_of("/ab12/app.apk"), None);
    }

    #[test]
    fn an_out_folder_is_named_after_the_device_file() {
        let name = |remote: &str| device_file_name(&json!({ "remote": remote }));
        assert_eq!(name("/sdcard/Download/a.txt"), "a.txt");
        assert_eq!(name("/sdcard/DCIM/"), "DCIM");
        assert_eq!(device_file_name(&json!({})), "file");
    }

    /// Regression: a newer server's unknown direction or note broke every
    /// remote command.
    #[test]
    fn commands_with_an_unknown_direction_or_note_are_read_anyway() {
        let list = json!([
            { "id": "input.tap", "label": "Tap" },
            { "id": "file.pull", "paths": { "local": "out", "remote": "sideways" }, "pathNote": "may_be_url" },
            { "id": "simulator.install", "paths": { "app": "in" }, "pathNote": "may_be_folder" },
            { "id": "sync.start", "paths": { "folder": "in" }, "pathNote": "local_folder" },
            { "label": "no id" },
        ]);
        let specs = PathSpec::decode(&list);
        assert_eq!(specs.len(), 4);
        assert!(specs["input.tap"].paths.is_empty());
        let pull = &specs["file.pull"];
        assert_eq!(pull.paths.len(), 1, "the unknown direction is not a file");
        assert_eq!(pull.paths["local"], PathDir::Out);
        assert_eq!(pull.note, None);
        assert_eq!(specs["simulator.install"].note, Some(PathNote::MayBeFolder));
        assert_eq!(specs["sync.start"].note, Some(PathNote::LocalFolder));
    }

    #[cfg(unix)]
    fn names_in(zip: &Zipped) -> Vec<String> {
        let mut z = zip::ZipArchive::new(std::fs::File::open(&zip.file).unwrap()).unwrap();
        let mut names: Vec<String> = (0..z.len())
            .map(|i| z.by_index(i).unwrap().name().unwrap().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Regression: a folder given as a link (`Latest.app`) zipped as one
    /// symlink entry.
    #[cfg(unix)]
    #[test]
    fn a_folder_given_through_a_link_is_zipped_under_the_given_name() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("Build-42.app");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        std::fs::write(real.join("sub/a.txt"), b"a").unwrap();
        let link = tmp.path().join("Latest.app");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let zipped = zip_folder(&link).unwrap();
        assert_eq!(
            names_in(&zipped),
            ["Latest.app/", "Latest.app/sub/", "Latest.app/sub/a.txt"]
        );
        let mode = std::fs::metadata(&zipped.dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "the staging folder is private");
        let dir = zipped.dir.clone();
        drop(zipped);
        assert!(!dir.exists(), "the staging folder is removed on drop");
    }

    #[test]
    fn a_link_in_a_folder_may_only_point_inside_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let target = |link: &str, to: &Path| link_target(&root, &root.join(link), to);
        let relative = |link: &str, to: &str| target(link, Path::new(to));

        // Relative ones stay as they are, with `/` on every OS.
        let deep: PathBuf = ["Versions", "Current", "Lib"].iter().collect();
        assert_eq!(target("Lib", &deep).unwrap(), "Versions/Current/Lib");
        assert_eq!(relative("Versions/Current", "A").unwrap(), "A");
        assert_eq!(relative("a/b/link", "../../c").unwrap(), "../../c");
        assert_eq!(relative("a/link", "..").unwrap(), "..");
        // Out of the folder, also on the way to a place in it.
        assert_eq!(relative("link", "../secret"), None);
        assert_eq!(relative("a/link", "../../x/a"), None);
        assert_eq!(relative("a/link", "b/../../../x"), None);

        // Absolute ones inside become relative; others are refused.
        assert_eq!(target("a/b/link", &root.join("c")).unwrap(), "../../c");
        assert_eq!(target("link", &root.join("c")).unwrap(), "c");
        assert_eq!(target("link", &root).unwrap(), ".");
        assert_eq!(target("link", &root.join("..").join("x")), None);
        assert_eq!(target("link", root.parent().unwrap()), None);
        // A drive-relative or rooted target on Windows, absolute on Unix.
        assert_eq!(relative("link", "/etc/hosts"), None);
        if cfg!(windows) {
            assert_eq!(relative("link", r"C:x"), None);
            assert_eq!(relative("link", r"C:\Windows"), None);
        }
    }

    /// Regression (#188): links were zipped with the target they had here,
    /// so an absolute one, or one that left the folder, named a file of the
    /// host's.
    #[cfg(unix)]
    #[test]
    fn links_are_zipped_relative_and_one_that_leaves_the_folder_is_refused() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("F.app");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        std::fs::write(folder.join("a.txt"), b"a").unwrap();
        symlink("../a.txt", folder.join("sub/relative")).unwrap();
        symlink(folder.join("a.txt"), folder.join("sub/absolute")).unwrap();

        let zipped = zip_folder(&folder).unwrap();
        let mut z = zip::ZipArchive::new(std::fs::File::open(&zipped.file).unwrap()).unwrap();
        for name in ["F.app/sub/relative", "F.app/sub/absolute"] {
            let mut entry = z.by_name(name).unwrap();
            assert!(entry.is_symlink(), "{name}");
            let mut target = String::new();
            entry.read_to_string(&mut target).unwrap();
            assert_eq!(target, "../a.txt", "{name}");
        }

        symlink("../../outside.txt", folder.join("sub/escape")).unwrap();
        let e = zip_folder(&folder).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage);
        assert!(e.message.contains("sub/escape"), "{}", e.message);
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_in_a_folder_is_refused_not_zipped() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("F");
        std::fs::create_dir(&folder).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(folder.join("s")).unwrap();
        let e = zip_folder(&folder).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage);
        assert!(
            e.message.contains("not a file, folder or link"),
            "{}",
            e.message
        );
    }
}
