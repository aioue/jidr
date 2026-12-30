//! The command provider contract. Every action Jidr can take is a command
//! registered by a provider (the daemon core, `jidr-widgets`, `jidr-root`);
//! the GUI, CLI and MCP all call the same commands.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{Cancel, ConnectInfo, Device, JidrError, JidrPaths, JidrResult};

/// Which way a path param moves data (D53): `in` is read by the daemon,
/// `out` is written by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PathDir {
    In,
    Out,
}

/// A rule that applies to a command's path params as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PathNote {
    /// A folder on the daemon's machine that is never transferred.
    LocalFolder,
    /// The `in` path may be a folder (it is zipped before it is sent).
    MayBeFolder,
}

/// One command row, as listed by `commands.list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommandSpec {
    /// Method name, e.g. `device.start`.
    pub id: String,
    /// One-line description for humans and agents.
    pub label: String,
    /// JSON Schema of the params object.
    pub params: Value,
    /// Loses data or can't be undone (MCP policy, D5).
    pub destructive: bool,
    /// Runs as a job: the call returns `{job, pending: true}` (4b).
    pub long_running: bool,
    /// Takes the per-device single-writer lock on `params.device`.
    pub locks_device: bool,
    /// Params that hold a file path on the daemon's machine, with their
    /// direction. A param of type array declares every entry. Absent when the
    /// command takes no path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub paths: BTreeMap<String, PathDir>,
    /// A rule for those paths as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_note: Option<PathNote>,
}

impl CommandSpec {
    /// Builds a spec whose params schema comes from `P`.
    pub fn new<P: JsonSchema>(id: &str, label: &str) -> Self {
        let mut params = serde_json::to_value(schemars::schema_for!(P)).unwrap_or(Value::Null);
        // Drop schema noise that agents don't need.
        if let Some(obj) = params.as_object_mut() {
            obj.remove("$schema");
            obj.remove("title");
        }
        Self {
            id: id.to_string(),
            label: label.to_string(),
            params,
            destructive: false,
            long_running: false,
            locks_device: false,
            paths: BTreeMap::new(),
            path_note: None,
        }
    }

    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    pub fn long_running(mut self) -> Self {
        self.long_running = true;
        self
    }

    pub fn locks_device(mut self) -> Self {
        self.locks_device = true;
        self
    }

    /// Declares `param` as a path the daemon reads.
    pub fn path_in(mut self, param: &str) -> Self {
        self.paths.insert(param.to_string(), PathDir::In);
        self
    }

    /// Declares `param` as a path the daemon writes.
    pub fn path_out(mut self, param: &str) -> Self {
        self.paths.insert(param.to_string(), PathDir::Out);
        self
    }

    /// Sets a rule for all of the command's paths.
    pub fn path_note(mut self, note: PathNote) -> Self {
        self.path_note = Some(note);
        self
    }
}

/// Params of commands that take nothing.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoParams {}

/// Deserializes params; unknown keys and type errors become `usage` errors
/// that name the offending key. `null` counts as `{}`.
pub fn parse_params<T: DeserializeOwned>(params: Value) -> JidrResult<T> {
    let params = if params.is_null() {
        Value::Object(Default::default())
    } else {
        params
    };
    serde_json::from_value(params).map_err(|e| JidrError::usage(format!("invalid params: {e}")))
}

/// A change to a stored device (explicit `for<'a>` so async-trait keeps it
/// higher-ranked).
pub type DeviceUpdate = Box<dyn for<'a> FnOnce(&'a mut Device) + Send + 'static>;

/// Reports job progress: fraction (`None` = indeterminate) and a message.
pub type ProgressFn = Arc<dyn Fn(Option<f32>, &str) + Send + Sync>;

/// Reports job progress with the bytes done and expected of a download.
pub type BytesFn = Arc<dyn Fn(Option<f32>, &str, u64, u64) + Send + Sync>;

/// What a provider gets for each call.
#[derive(Clone)]
pub struct CallCtx {
    pub daemon: Arc<dyn DaemonContext>,
    pub progress: ProgressFn,
    pub bytes: BytesFn,
    pub cancel: Cancel,
    /// The client connection the call came on (`None` for the daemon's own
    /// calls). Pool leases are tied to it (D42).
    pub connection: Option<u64>,
    /// The call came on a remote connection (after `dial`, D53).
    pub remote: bool,
    /// Who the remote client is, the same on each of its connections, so a
    /// client that reconnects is recognised: `tls:<pin>` for a paired TLS
    /// key (D57), `ssh:<address>` for the source address `dial` reports
    /// (`ssh` when it reports none). `None` on a local connection.
    pub client: Option<String>,
    /// Where an output with no `path` goes instead of the host's capture
    /// folders: the transfers folder, on a remote connection with
    /// `remote_paths: confined` (D53). Also marks the connection as confined.
    pub capture_folder: Option<PathBuf>,
}

impl std::fmt::Debug for CallCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallCtx")
            .field("cancel", &self.cancel)
            .finish_non_exhaustive()
    }
}

impl CallCtx {
    pub fn new(daemon: Arc<dyn DaemonContext>) -> Self {
        Self {
            daemon,
            progress: Arc::new(|_, _| {}),
            bytes: Arc::new(|_, _, _, _| {}),
            cancel: Cancel::new(),
            connection: None,
            remote: false,
            client: None,
            capture_folder: None,
        }
    }

    /// The same context, for a call made on client connection `id`.
    pub fn on_connection(mut self, id: u64) -> Self {
        self.connection = Some(id);
        self
    }

    /// The same context, for a call on a remote connection (or not).
    pub fn remote(mut self, remote: bool) -> Self {
        self.remote = remote;
        self
    }

    /// The same context, for a call from remote client `client` (as in the
    /// `client` field).
    pub fn from_client(mut self, client: Option<String>) -> Self {
        self.client = client;
        self
    }

    /// The same context, with outputs that name no path going to `dir`.
    pub fn capture_folder(mut self, dir: Option<PathBuf>) -> Self {
        self.capture_folder = dir;
        self
    }

    /// True on a confined remote connection: it may only touch the transfers
    /// folder, so its output defaults land there (D53).
    pub fn confined(&self) -> bool {
        self.capture_folder.is_some()
    }

    /// The folder for a default output: the override, else `~/<sub>/Jidr`.
    pub fn capture_dir(&self, sub: &str) -> PathBuf {
        self.capture_folder
            .clone()
            .unwrap_or_else(|| crate::paths::capture_dir(sub))
    }

    pub fn report(&self, fraction: Option<f32>, message: &str) {
        (self.progress)(fraction, message);
    }

    /// Like [`report`](Self::report), with the bytes of the current download
    /// (`Job.bytes`, gap B5). A plain `report` clears them.
    pub fn report_bytes(&self, fraction: Option<f32>, message: &str, done: u64, total: u64) {
        (self.bytes)(fraction, message, done, total);
    }
}

/// Daemon services available to providers.
#[async_trait]
pub trait DaemonContext: Send + Sync {
    fn paths(&self) -> &JidrPaths;

    /// The `adb` binary of the SDK in use.
    fn adb_path(&self) -> JidrResult<PathBuf>;

    /// A device by name or id.
    async fn device(&self, selector: &str) -> JidrResult<Device>;

    async fn devices(&self) -> Vec<Device>;

    /// Connection details of a running device (`not_found` if stopped).
    async fn connect_info(&self, device: Uuid) -> JidrResult<ConnectInfo>;

    /// Saves the running device's memory and disk as snapshot `id`. The
    /// device doesn't count as hung meanwhile.
    async fn save_snapshot(&self, device: Uuid, id: &str) -> JidrResult<()>;

    /// Restores snapshot `id` in the running device, which doesn't count as
    /// hung meanwhile.
    async fn load_snapshot(&self, device: Uuid, id: &str) -> JidrResult<()>;

    /// Applies `f` to the stored device and saves it.
    async fn update_device(&self, device: Uuid, f: DeviceUpdate) -> JidrResult<Device>;

    /// Starts a device and waits for boot. Callers already hold its lock.
    async fn start_device(
        &self,
        device: Uuid,
        cold_boot: bool,
        cancel: &Cancel,
    ) -> JidrResult<Device>;

    /// Stops a device. Callers already hold its lock.
    async fn stop_device(&self, device: Uuid) -> JidrResult<Device>;

    /// Stops a device whose next start is a cold boot: Android shuts down
    /// first, so what it still buffers in memory (Wi-Fi saves its networks
    /// 10 s after a change) reaches disk, and no quick-boot snapshot is
    /// saved. Falls back to [`stop_device`](Self::stop_device) when the guest
    /// doesn't power off. Callers already hold its lock.
    async fn shut_down_device(&self, device: Uuid) -> JidrResult<Device>;

    /// Publishes an event to `events.subscribe` listeners.
    fn emit(&self, topic: &str, data: Value);
}

/// A set of commands.
#[async_trait]
pub trait CommandProvider: Send + Sync {
    /// Short provider name for logs, e.g. `core`, `widgets`, `root`.
    fn name(&self) -> &str;

    fn commands(&self) -> Vec<CommandSpec>;

    /// Runs `method` (one of this provider's ids) with raw params.
    async fn call(&self, ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value>;

    /// Called after every successful boot of a device, in registration order.
    async fn on_booted(&self, _ctx: &CallCtx, _device: &Device) -> JidrResult<()> {
        Ok(())
    }

    /// Called when client connection `conn` closes, for every provider, so
    /// what belongs to that connection can end (D53).
    fn connection_closed(&self, _conn: u64) {}
}

/// `{ "device": "<name or id>" }`, the most common params shape.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceParams {
    /// Device name or id.
    pub device: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct P {
        /// Device name or id.
        device: String,
        #[serde(default)]
        cold_boot: bool,
    }

    #[test]
    fn spec_schema_lists_params() {
        let s = CommandSpec::new::<P>("device.start", "Start a device")
            .long_running()
            .locks_device();
        assert_eq!(s.params["properties"]["device"]["type"], "string");
        assert_eq!(s.params["additionalProperties"], false);
        assert_eq!(s.params["required"][0], "device");
        let wire = serde_json::to_value(&s).unwrap();
        assert_eq!(wire["longRunning"], true);
        assert_eq!(wire["locksDevice"], true);
        assert!(wire["params"].get("$schema").is_none());
    }

    #[test]
    fn paths_are_skipped_when_empty_and_default_on_read() {
        let plain = CommandSpec::new::<P>("device.start", "Start");
        let wire = serde_json::to_value(&plain).unwrap();
        assert!(wire.get("paths").is_none() && wire.get("pathNote").is_none());
        let spec = CommandSpec::new::<P>("x.y", "X")
            .path_in("device")
            .path_out("out")
            .path_note(PathNote::MayBeFolder);
        let wire = serde_json::to_value(&spec).unwrap();
        assert_eq!(wire["paths"]["device"], "in");
        assert_eq!(wire["paths"]["out"], "out");
        assert_eq!(wire["pathNote"], "may_be_folder");
        let back: CommandSpec = serde_json::from_value(wire).unwrap();
        assert_eq!(back, spec);
        let old = serde_json::to_value(&plain).unwrap();
        let back: CommandSpec = serde_json::from_value(old).unwrap();
        assert!(back.paths.is_empty() && back.path_note.is_none());
    }

    #[test]
    fn unknown_keys_are_usage_errors_naming_the_key() {
        let err =
            parse_params::<P>(serde_json::json!({"device": "a", "colld_boot": true})).unwrap_err();
        assert_eq!(err.code, crate::ErrorCode::Usage);
        assert!(err.message.contains("colld_boot"), "{err}");
        let err = parse_params::<P>(serde_json::json!({})).unwrap_err();
        assert!(err.message.contains("device"), "{err}");
        assert!(parse_params::<NoParams>(Value::Null).is_ok());
    }
}
