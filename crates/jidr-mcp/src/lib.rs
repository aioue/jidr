//! MCP server exposing Jidr to AI agents (`jidr mcp`, stdio).
//!
//! Generic tools cover every protocol command (`command_list`,
//! `command_run`, `jobs_*`); typed tools cover the hot paths of driving a
//! device (`screenshot`, `tap`, `swipe`, `type_text`, `press_key`, `ui_dump`,
//! `logcat_tail`) and of a proxy for security testing (`proxy_set`,
//! `proxy_clear`, `ca_cert_install`). `simulator_lease` gives each agent
//! session its own iOS simulator (D50), and the device tools take its UDID.
//! Destructive commands follow D5.
//!
//! One server serves this machine and every saved host (D58, [`Targets`]):
//! the device tools route by the `host/` prefix of `device`.

pub mod device;
pub mod hosts;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use base64::Engine;
use chrono::{DateTime, Utc};
use jidr_client::Client;
use jidr_client::files::Prepared;
use jidr_client::pick;
use jidr_client::placement::{self, Candidate, Want};
use jidr_core::provider::CommandSpec;
use jidr_core::{
    ConnectInfo, Device, ErrorCode, JidrError, JidrResult, Job, JobState, PhoneConnectInfo,
    SimConnectInfo,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceExt};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::device::{DeviceIo, Kind};
pub use crate::hosts::Targets;

/// Methods that only make sense on a raw protocol connection.
const NOT_CALLABLE: &[&str] = &[
    "hello",
    "events.subscribe",
    "logcat.follow",
    "daemon.shutdown",
];
const DEFAULT_RUN_TIMEOUT_S: u64 = 900;
/// How long `jobs_list` waits for each host's answer (D58).
const JOBS_LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `hosts_list` and `host: "any"` placement wait for each host,
/// its connect included (D58).
const HOST_TIMEOUT: Duration = Duration::from_secs(10);
/// The `pool.get` wait of a placed lease's first call when another host also
/// fits: a host that filled up since it was probed answers
/// `resource_exhausted` quickly, and the next one is tried (D58).
const FIRST_TRY_TIMEOUT_S: u64 = 5;
/// `skipped` for a host that can't be reached in time.
const UNREACHABLE: &str = "unreachable";
const UI_DUMP_LIMIT: usize = 400_000;
/// The lines `logcat_tail` returns unless asked: about 3,000 tokens.
const LOG_LINES: u32 = 100;
/// How long a client may reuse the tool list, which never changes while the
/// server runs.
const TOOLS_TTL_MS: u64 = 3_600_000;
/// How long a TTL lease stays recorded past the `expires_at` its server gave,
/// so a clock here that runs behind the server's doesn't forget it early
/// (#172).
const EXPIRY_SLACK_S: i64 = 300;
/// How long each `jobs.wait` of a pending job's follower lasts.
const FOLLOW_WAIT: Duration = Duration::from_secs(10);
/// The pause before a follower asks again after its host's link broke.
const FOLLOW_RETRY: Duration = Duration::from_secs(1);
/// The longest `jobs.wait` of `command_run` and `jobs_wait` between checks
/// of their deadline.
const FOLLOW_STEP: Duration = Duration::from_secs(5);
/// What a pending job's answer says to do next.
const PENDING_NOTE: &str = "still running: jobs_wait waits for it (and fetches the files it writes), jobs_list shows it, jobs_cancel cancels it";
/// How long an ended job stays recorded, so `jobs_cancel {job}` still finds
/// its host: as long as a server keeps the files of a job (#172).
const ENDED_KEPT: Duration = Duration::from_secs(24 * 3600);
/// How many ended jobs stay recorded: a daemon keeps its last 200 finished
/// jobs, so an older one isn't found there anyway (#172).
const ENDED_MAX: usize = 200;
/// The machine the emulator runs on, as the emulator sees it: where Burp or
/// mitmproxy listens.
const PROXY_HOST: &str = "10.0.2.2";
/// The tools that take a `device`, which routes them to its host (D58).
const DEVICE_TOOLS: &[&str] = &[
    "screenshot",
    "tap",
    "swipe",
    "type_text",
    "press_key",
    "ui_dump",
    "logcat_tail",
    "proxy_set",
    "proxy_clear",
    "ca_cert_install",
];

#[derive(Debug, Clone, Default)]
pub struct McpOptions {
    /// Allow destructive commands on devices the agent doesn't own (D5).
    pub allow_destructive: bool,
}

/// How [`follow`] left a job.
enum Followed {
    /// It ended: succeeded, failed or cancelled.
    Ended(Job),
    /// Still running at the deadline: the job as last seen (its id alone
    /// when the link was down then).
    Running(Value),
    /// The link broke and did not come back.
    Lost(JidrError),
}

/// How `command_run` left a command.
enum Ran {
    Done(Value),
    /// Still running at `timeout_s`: the job's id and what to return.
    Pending(uuid::Uuid, Value),
    /// The link broke and did not come back: the job may still be running and
    /// using its files, so they are left to the server.
    Lost(JidrError),
}

pub struct JidrMcp {
    /// The clients, by host (D58); shared with the tasks that ask every
    /// host at once.
    targets: Arc<Targets>,
    opts: McpOptions,
    /// The leases this session took, each with its host (D58); the
    /// connection leases on a remote host are renewed after its client
    /// reconnects (D53).
    leases: Held,
    /// Commands each remote server is known to have, for every device tool.
    checked: Checks,
    /// The jobs `command_run` left running, each with its host, for
    /// `jobs_cancel {job}` (D58).
    jobs: Pending,
}

/// The host a call goes to: its client and the commands it is known to have.
struct On {
    client: Arc<Client>,
    checked: device::Checked,
    /// The saved host (X under `--host X`); `None` is this machine.
    host: Option<String>,
}

/// A lease taken through MCP: a pool clone or an iOS simulator, on the host
/// it was taken on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeldLease {
    id: String,
    simulator: bool,
    /// The saved host (X under `--host X`); `None` is this machine.
    host: Option<String>,
    /// Held by the connection (no `ttl_s`), so renewed after a reconnect. A
    /// TTL lease is kept only so a release by lease finds its host.
    connection: bool,
    /// When a TTL lease ends, by its server's clock: it is forgotten
    /// [`EXPIRY_SLACK_S`] after, unless renewed through MCP before (#172).
    /// `None` for a connection lease.
    expires: Option<DateTime<Utc>>,
}

/// The leases this session holds, on every host.
type Held = Arc<Mutex<Vec<HeldLease>>>;

/// The commands each host's server is known to have, by host (X under
/// `--host X`; `None` is this machine). A host's entry is forgotten when its
/// client reconnects or is dropped (it is re-pointed or removed), since the
/// server there may run another release (#171).
type Checks = Arc<Mutex<HashMap<Option<String>, device::Checked>>>;

/// Forgets what `host`'s server was known to have.
fn forget_checks(checked: &Checks, host: Option<&str>) {
    checked
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&host.map(str::to_owned));
}

impl HeldLease {
    fn renew_command(&self) -> &'static str {
        if self.simulator {
            "simulator.renew"
        } else {
            "pool.renew"
        }
    }
}

/// The leases held, the TTL leases that have ended left out (and
/// forgotten).
fn held(leases: &Mutex<Vec<HeldLease>>) -> MutexGuard<'_, Vec<HeldLease>> {
    let mut held = leases.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Utc::now().timestamp();
    held.retain(|l| {
        l.expires
            .is_none_or(|end| now <= end.timestamp() + EXPIRY_SLACK_S)
    });
    held
}

/// When a TTL lease (`lease`, as `pool.get`, `pool.renew` and the simulator
/// commands return it) ends; `None` for a connection lease.
fn ttl_end(lease: &Value) -> Option<DateTime<Utc>> {
    if lease["holder"]["kind"] == "connection" {
        return None;
    }
    serde_json::from_value(lease.get("expires_at")?.clone()).ok()
}

/// A job `command_run` left running at `timeout_s` (D58).
struct PendingJob {
    /// The saved host it runs on (X under `--host X`); `None` is this
    /// machine.
    host: Option<String>,
    /// Its client's reconnect count when the command was sent: a lease the
    /// job takes is moved to the current connection when it is recorded
    /// after a reconnect (#183).
    reconnects: u64,
    /// Its files on the server: the `in` copies, deleted when it ends, and
    /// the `out` files `jobs_wait` fetches; taken out once settled.
    files: Prepared,
    /// When it was seen to end: it is forgotten [`ENDED_KEPT`] later (its
    /// server's expiry has removed its files by then), or sooner when more
    /// than [`ENDED_MAX`] have ended ([`prune`]).
    ended: Option<Instant>,
}

/// The jobs `command_run` left running, by id, each with a follower task
/// that settles it when it ends ([`follow_job`], #172, #183).
type Pending = Arc<Mutex<HashMap<String, PendingJob>>>;

fn pending(
    jobs: &Mutex<HashMap<String, PendingJob>>,
) -> MutexGuard<'_, HashMap<String, PendingJob>> {
    jobs.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Forgets the jobs that ended more than [`ENDED_KEPT`] before `now`, and
/// the oldest ended ones beyond [`ENDED_MAX`]. Running jobs stay.
fn prune(jobs: &mut HashMap<String, PendingJob>, now: Instant) {
    jobs.retain(|_, j| {
        j.ended
            .is_none_or(|t| now.saturating_duration_since(t) < ENDED_KEPT)
    });
    let mut ended: Vec<(Instant, String)> = jobs
        .iter()
        .filter_map(|(id, j)| Some((j.ended?, id.clone())))
        .collect();
    if ended.len() > ENDED_MAX {
        ended.sort();
        for (_, id) in ended.iter().take(ended.len() - ENDED_MAX) {
            jobs.remove(id);
        }
    }
}

/// Follows job `job` on `client` until it ends, then settles it
/// ([`settle`]): a lease it took is recorded, and its `in` copies are
/// deleted, as are its outputs when it failed (those of a job that
/// succeeded stay for `jobs_wait`). A job its server no longer knows, or
/// whose client is gone (its host was re-pointed or removed), is forgotten.
/// Holds the client only while asking, so a dropped host's `ssh` ends.
async fn follow_job(client: Weak<Client>, job: uuid::Uuid, jobs: Pending, leases: Held) {
    let id = job.to_string();
    loop {
        let Some(c) = client.upgrade() else {
            break;
        };
        match c.wait_job(job, Some(FOLLOW_WAIT)).await {
            Ok(j) if j.state.is_terminal() => {
                if let Some(files) = settle(&jobs, &leases, &c, &j, false) {
                    files.discard(&c).await;
                }
                return;
            }
            Ok(_) => {}
            Err(e) if jidr_client::is_lost(&e) => {
                drop(c);
                tokio::time::sleep(FOLLOW_RETRY).await;
            }
            Err(e) => {
                tracing::debug!(%job, "job no longer followed: {e}");
                break;
            }
        }
    }
    pending(&jobs).remove(&id);
}

/// Settles ended job `job`: the first to see it end (its follower or
/// `jobs_wait`) records a lease it took ([`record_lease`]). Returns its
/// files for the caller to fetch or delete (none left once taken); with
/// `take` false, the outputs of a job that succeeded stay for `jobs_wait`
/// instead (#183). `None` when MCP didn't leave it running.
fn settle(
    jobs: &Pending,
    leases: &Held,
    client: &Arc<Client>,
    job: &Job,
    take: bool,
) -> Option<Prepared> {
    let id = job.id.to_string();
    let (record, files) = {
        let mut map = pending(jobs);
        let entry = map.get_mut(&id)?;
        let record = entry
            .ended
            .is_none()
            .then(|| (entry.host.clone(), entry.reconnects));
        entry.ended.get_or_insert_with(Instant::now);
        let keep = !take && job.state == JobState::Succeeded && entry.files.has_outputs();
        let files = (!keep).then(|| std::mem::take(&mut entry.files));
        prune(&mut map, Instant::now());
        (record, files)
    };
    if let (Some((host, reconnects)), JobState::Succeeded, Some(result)) =
        (record, job.state, &job.result)
    {
        let reconnected = *client.subscribe_reconnects().borrow() != reconnects;
        record_lease(
            client,
            leases,
            &job.kind,
            result,
            host.as_deref(),
            reconnected,
        );
    }
    files
}

/// Records the lease `command` returned on `host` (or forgets the one it
/// ended there). A connection lease taken before the link came back
/// (`reconnected`) is moved to the new connection now: the watcher renewed
/// the host's leases at the reconnect, before this one was recorded, so it
/// may still be bound to the old connection, which the server reaps after
/// its grace period.
fn record_lease(
    client: &Arc<Client>,
    leases: &Held,
    command: &str,
    result: &Value,
    host: Option<&str>,
    reconnected: bool,
) {
    let recorded = track_lease(leases, command, result, host);
    if let Some(lease) = recorded.filter(|l| l.connection && reconnected) {
        let (client, leases) = (client.clone(), leases.clone());
        tokio::spawn(async move { renew_lease(&client, &leases, &lease).await });
    }
}

/// Follows `job` on `client` until it ends or `deadline` passes, through a
/// dropped link: it waits for the reconnect and asks for the same job again,
/// like `Client::run`.
async fn follow(client: &Client, job: uuid::Uuid, deadline: Instant) -> JidrResult<Followed> {
    loop {
        let step = deadline
            .saturating_duration_since(Instant::now())
            .min(FOLLOW_STEP);
        let j = match client.wait_job(job, Some(step)).await {
            Ok(j) => j,
            // A remote link broke: the job runs on.
            Err(e) if jidr_client::is_lost(&e) => {
                let left = deadline.saturating_duration_since(Instant::now());
                match tokio::time::timeout(left, client.wait_connected()).await {
                    Ok(Ok(())) => continue,
                    Ok(Err(e)) => return Ok(Followed::Lost(e)),
                    Err(_) => return Ok(Followed::Running(json!(job))),
                }
            }
            Err(e) => return Err(e),
        };
        if j.state.is_terminal() {
            return Ok(Followed::Ended(j));
        }
        if Instant::now() >= deadline {
            return Ok(Followed::Running(json!(j)));
        }
    }
}

/// An ended job's result, or its error.
fn outcome(j: Job) -> JidrResult<Value> {
    match j.state {
        JobState::Succeeded => Ok(j.result.unwrap_or(Value::Null)),
        JobState::Cancelled => Err(jidr_core::cancel::cancelled()),
        _ => Err(j
            .error
            .unwrap_or_else(|| JidrError::unexpected(format!("{} failed", j.kind)))),
    }
}

/// The answer for a job still running: `job` as last seen.
fn pending_answer(job: Value) -> Value {
    json!({ "job": job, "pending": true, "note": PENDING_NOTE })
}

/// Forgets what MCP knew about saved host `host` once its client is dropped
/// (it was re-pointed or removed): what its server has (#171), and the jobs
/// left running and the leases taken there, which the next server at that
/// name doesn't have (#172).
fn forget_host(checked: &Checks, jobs: &Pending, leases: &Held, host: &str) {
    forget_checks(checked, Some(host));
    pending(jobs).retain(|_, j| j.host.as_deref() != Some(host));
    held(leases).retain(|l| l.host.as_deref() != Some(host));
}

/// A renew refused as `busy` (the server hasn't noticed the old connection is
/// gone yet) is retried, pausing longer each time, until the lease's grace
/// period (the server's `GRACE`, 120 s) would have ended.
const RENEW_GIVE_UP: Duration = Duration::from_secs(120);
const RENEW_PAUSE_START: Duration = Duration::from_millis(300);
const RENEW_PAUSE_MAX: Duration = Duration::from_secs(5);

/// Renews `host`'s leases each time `client` reconnects, and forgets what its
/// server was known to have, until the client is gone. Holds only a [`Weak`]
/// reference: a dropped client ends its `ssh`. A local connection never
/// reconnects: nothing to watch.
fn watch_reconnects(client: &Arc<Client>, host: Option<String>, leases: Held, checked: Checks) {
    if !client.is_remote() {
        return;
    }
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => {
            rt.spawn(renew_after_reconnects(
                Arc::downgrade(client),
                client.subscribe_reconnects(),
                leases,
                checked,
                host,
            ));
        }
        Err(_) => tracing::warn!("no async runtime: leases are not renewed after a reconnect"),
    }
}

/// Renews `host`'s leases each time the client reconnects, until it is gone.
async fn renew_after_reconnects(
    client: Weak<Client>,
    mut reconnects: tokio::sync::watch::Receiver<u64>,
    leases: Held,
    checked: Checks,
    host: Option<String>,
) {
    while reconnects.changed().await.is_ok() {
        let Some(client) = client.upgrade() else {
            return;
        };
        // The server may have been replaced by another release meanwhile.
        forget_checks(&checked, host.as_deref());
        renew_leases(&client, &leases, host.as_deref()).await;
    }
}

/// Moves every connection lease held on `host` to the client's new
/// connection. Renews without `ttl_s`, so a lease in its grace period is
/// re-bound (R6); one the server no longer has is forgotten.
async fn renew_leases(client: &Client, leases: &Mutex<Vec<HeldLease>>, host: Option<&str>) {
    let all: Vec<HeldLease> = held(leases)
        .iter()
        .filter(|l| l.connection && l.host.as_deref() == host)
        .cloned()
        .collect();
    if all.iter().any(|l| l.simulator)
        && let Err(e) = client.require_command("simulator.renew").await
    {
        tracing::warn!("simulator leases not renewed after the reconnect: {e}");
    }
    for lease in all {
        renew_lease(client, leases, &lease).await;
    }
}

/// Moves one connection lease to the client's current connection, retrying
/// `busy` until the grace period would have ended; one the server no longer
/// has is forgotten.
async fn renew_lease(client: &Client, leases: &Mutex<Vec<HeldLease>>, lease: &HeldLease) {
    let give_up = Instant::now() + RENEW_GIVE_UP;
    let mut pause = RENEW_PAUSE_START;
    loop {
        match client
            .call(lease.renew_command(), json!({ "lease": lease.id }))
            .await
        {
            Ok(_) => return,
            Err(e) if e.code == ErrorCode::Busy && Instant::now() < give_up => {
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(RENEW_PAUSE_MAX);
            }
            Err(e) => {
                tracing::warn!(lease = %lease.id, "lease not renewed after the reconnect: {e}");
                if e.code == ErrorCode::NotFound {
                    held(leases).retain(|l| l != lease);
                }
                return;
            }
        }
    }
}

impl std::fmt::Debug for JidrMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JidrMcp")
            .field("opts", &self.opts)
            .finish_non_exhaustive()
    }
}

/// Serves MCP on stdin/stdout for `targets` until the client disconnects.
pub async fn serve_stdio_with(targets: Targets, opts: McpOptions) -> JidrResult<()> {
    let service = JidrMcp::with_targets(targets, opts)
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| JidrError::unexpected(format!("MCP initialize failed: {e}")))?;
    service
        .waiting()
        .await
        .map_err(|e| JidrError::unexpected(format!("MCP server: {e}")))?;
    Ok(())
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CommandListArgs {
    /// Only commands whose id starts with this, e.g. `device.`.
    #[serde(default)]
    prefix: Option<String>,
    /// Only commands with all these words in their id, description or params,
    /// e.g. `install apk`.
    #[serde(default)]
    query: Option<String>,
    /// A saved host's name, or `"local"` (default: this machine, or the one
    /// `jidr mcp --host` serves).
    #[serde(default)]
    host: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CommandRunArgs {
    /// Command id from command_list, e.g. `device.start`.
    command: String,
    /// Params object matching the command's schema.
    #[serde(default)]
    params: Option<Value>,
    /// A saved host's name, or `"local"`. `host/device` in `params.device`
    /// does the same (default: this machine, or the one `jidr mcp --host`
    /// serves).
    #[serde(default)]
    host: Option<String>,
    /// For long-running commands: wait at most this long (default 900 s),
    /// then return the job so it can be checked with jobs_list.
    #[serde(default)]
    timeout_s: Option<u64>,
    /// Return only these fields of the result (of each entry of a list), e.g.
    /// `["name", "status.state"]`. Without it you get all of it, which can be
    /// long.
    #[serde(default)]
    fields: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PoolGetArgs {
    /// Base name or id (`command_run base.list`).
    base: String,
    /// A saved host's name, `"local"`, or `"any"` for the one with the base
    /// and the most free RAM (default: this machine, or the one `jidr mcp
    /// --host` serves).
    #[serde(default)]
    host: Option<String>,
    /// Lease lifetime in seconds. Without it the device is yours until this
    /// MCP session ends (plus 2 minutes).
    #[serde(default)]
    ttl_s: Option<u64>,
    /// How long to wait for room when the machine is full (default 120 s).
    #[serde(default)]
    timeout_s: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PoolReleaseArgs {
    /// The lease id from pool_get: released on the host it came from.
    #[serde(default)]
    lease: Option<String>,
    /// Or the pool device's name: pool_get's `device_ref` (`host/name` on a
    /// saved host).
    #[serde(default)]
    device: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SimLeaseArgs {
    /// Device type, e.g. `iPhone 17 Pro` or `iPad Air 11-inch (M3)`
    /// (default: the newest iPhone; `command_run simulator.device_types`).
    #[serde(default)]
    device_type: Option<String>,
    /// iOS version or runtime name, e.g. `26.1` (default: the newest).
    #[serde(default)]
    runtime: Option<String>,
    /// A saved Mac's name, `"local"`, or `"any"` for the one with the most
    /// free RAM (default: this machine, or the one `jidr mcp --host`
    /// serves).
    #[serde(default)]
    host: Option<String>,
    /// Lease lifetime in seconds. Without it the simulator is yours until
    /// this MCP session ends (plus 2 minutes).
    #[serde(default)]
    ttl_s: Option<u64>,
    /// Turn off background services an app test doesn't need, for about 1 GB
    /// of RAM instead of 4 (default true; iOS 18.5 or later). Pass false to
    /// test push from APNs, StoreKit, iCloud or Siri.
    #[serde(default)]
    slim: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SimReleaseArgs {
    /// The lease id from simulator_lease: released on the host it came from.
    #[serde(default)]
    lease: Option<String>,
    /// Or the simulator's UDID: simulator_lease's `device_ref` (`host/UDID`
    /// on a saved host).
    #[serde(default)]
    device: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct JobsListArgs {
    /// Include finished jobs.
    #[serde(default)]
    all: bool,
    /// Only this host's jobs: a saved host's name or `"local"` for this
    /// machine (default: this machine and every host already connected).
    #[serde(default)]
    host: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct JobArgs {
    /// Job id.
    job: String,
    /// A saved host's name, or `"local"` (default: where command_run started
    /// it, else this machine).
    #[serde(default)]
    host: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct JobWaitArgs {
    /// Job id, from a command_run that returned `pending`.
    job: String,
    /// A saved host's name, or `"local"` (default: where command_run started
    /// it, else this machine).
    #[serde(default)]
    host: Option<String>,
    /// Seconds to wait for it to end (default 900); 0 only checks it.
    #[serde(default)]
    timeout_s: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeviceArgs {
    /// Name, id, phone serial or simulator UDID; `host/device` on a saved host.
    device: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UiDumpArgs {
    /// Name, id, phone serial or simulator UDID; `host/device` on a saved host.
    device: String,
    /// Everything as the device reports it, in device pixels: uiautomator's
    /// XML, or XCTest's tree as JSON. About ten times as long.
    #[serde(default)]
    full: bool,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Coords {
    /// Pixels of the screenshot tool's image (default).
    #[default]
    Screenshot,
    /// Raw device pixels.
    Device,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TapArgs {
    /// Name, id, phone serial or simulator UDID; `host/device` on a saved host.
    device: String,
    x: f64,
    y: f64,
    /// Coordinate space of x/y (default: the screenshot image).
    #[serde(default)]
    coords: Coords,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SwipeArgs {
    /// Name, id, phone serial or simulator UDID; `host/device` on a saved host.
    device: String,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    /// Gesture duration in ms (default 300).
    #[serde(default)]
    duration_ms: Option<u32>,
    #[serde(default)]
    coords: Coords,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TypeArgs {
    /// Name, id, phone serial or simulator UDID; `host/device` on a saved host.
    device: String,
    /// Text to type into the focused field (ASCII is reliable).
    text: String,
    /// Press Enter afterwards.
    #[serde(default)]
    enter: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeyArgs {
    /// Name, id, phone serial or simulator UDID; `host/device` on a saved host.
    device: String,
    /// `GoHome`, `GoBack`, `AppSwitch`, `Enter`, `Power`, `AudioVolumeUp`,
    /// `AudioVolumeDown`, `Tab`, `Backspace`, `ArrowUp`/`Down`/`Left`/`Right`.
    key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LogcatArgs {
    /// Name, id, phone serial or simulator UDID; `host/device` on a saved host.
    device: String,
    /// Number of recent lines (default 100).
    #[serde(default)]
    lines: Option<u32>,
    /// logcat filter specs, e.g. `["ActivityManager:I", "*:S"]`.
    #[serde(default)]
    filter: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProxyArgs {
    /// Device name or id; `host/device` for one on a saved host.
    device: String,
    /// Proxy host as the device sees it, not a saved host's name (default
    /// `10.0.2.2`, the machine the device runs on).
    #[serde(default)]
    host: Option<String>,
    /// Proxy port, e.g. 8080 for Burp.
    port: u16,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CaCertArgs {
    /// A running Full-root (Magisk) device; `host/device` for one on a
    /// saved host.
    device: String,
    /// Path on this machine to the CA certificate, PEM or DER (Burp's
    /// `cacert.der`, `~/.mitmproxy/mitmproxy-ca-cert.pem`).
    path: String,
}

fn schema<T: JsonSchema>() -> JsonObject {
    let mut v = serde_json::to_value(schemars::schema_for!(T))
        .unwrap_or_else(|_| json!({ "type": "object" }));
    if let Some(o) = v.as_object_mut() {
        o.remove("$schema");
        o.remove("title");
    }
    trim_schema(&mut v);
    match v {
        Value::Object(o) => o,
        _ => JsonObject::new(),
    }
}

/// Takes out what tells a model nothing: that an optional param may also be
/// `null`, and Rust's integer widths.
fn trim_schema(v: &mut Value) {
    match v {
        Value::Object(o) => {
            if o.get("default").is_some_and(Value::is_null) {
                o.remove("default");
            }
            if o.get("format").is_some_and(Value::is_string) {
                o.remove("format");
            }
            if let Some(Value::Array(types)) = o.get_mut("type") {
                types.retain(|t| t != "null");
                if let [only] = types.as_slice() {
                    let only = only.clone();
                    o.insert("type".into(), only);
                }
            }
            o.values_mut().for_each(trim_schema);
        }
        Value::Array(a) => a.iter_mut().for_each(trim_schema),
        _ => {}
    }
}

fn tool<T: JsonSchema>(name: &'static str, desc: &'static str, ann: ToolAnnotations) -> Tool {
    Tool::new(name, desc, Arc::new(schema::<T>())).with_annotations(ann)
}

/// An output schema: `properties`, of which `always` are in every answer.
/// More fields may come, so a client must not refuse those.
fn returns(properties: Value, always: &[&str]) -> Arc<JsonObject> {
    let mut o = JsonObject::new();
    o.insert("type".into(), json!("object"));
    o.insert("properties".into(), properties);
    if !always.is_empty() {
        o.insert("required".into(), json!(always));
    }
    Arc::new(o)
}

/// What `pool_get` and `simulator_lease` return: `more` of their own, the
/// lease, and where the device is ([`placed`]), or the job when it is still
/// starting.
fn returns_lease(more: Value) -> Arc<JsonObject> {
    let mut properties = json!({
        "device_ref": { "type": "string", "description": "Pass this as `device` to the other tools." },
        "host": { "type": ["string", "null"], "description": "null: this machine." },
        "lease": { "type": "object" },
        "placed": { "type": "object" },
        "pending": { "type": "boolean" },
        "job": {},
    });
    if let (Value::Object(p), Value::Object(more)) = (&mut properties, more) {
        p.extend(more);
    }
    returns(properties, &[])
}

fn read_only() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(true)
        .destructive(false)
        .idempotent(true)
        .open_world(false)
}

fn interacts() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(false)
        .destructive(false)
        .idempotent(false)
        .open_world(false)
}

fn idempotent() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(false)
        .destructive(false)
        .idempotent(true)
        .open_world(false)
}

fn parse<T: serde::de::DeserializeOwned>(args: Option<JsonObject>) -> JidrResult<T> {
    jidr_core::provider::parse_params(Value::Object(args.unwrap_or_default()))
}

/// Whether a Jidr device, running or not, has this name or id, by the
/// daemon's own rule (`DeviceStore::find`). Such a selector never falls back
/// to a phone or a simulator.
async fn is_jidr_device(client: &Client, selector: &str) -> JidrResult<bool> {
    let id = uuid::Uuid::parse_str(selector).ok();
    let devices: Vec<Device> = client.call_as("device.list", json!({})).await?;
    Ok(devices
        .iter()
        .any(|d| Some(d.id) == id || d.name.eq_ignore_ascii_case(selector)))
}

/// A `physical.*` refusal for a phone that exists but isn't ready
/// (unauthorized, offline…): its message says what to do.
fn phone_not_ready(e: &JidrError) -> bool {
    e.data.as_ref().and_then(|d| d.get("state")).is_some()
}

/// A `simulator.*` refusal for a simulator that exists but isn't booted.
fn sim_not_booted(e: &JidrError) -> bool {
    e.data.as_ref().and_then(|d| d.get("udid")).is_some()
}

/// `5CB58484-F3D8-4482-A8CA-6A979D33FB66`: try simulators first.
fn looks_like_udid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(p, n)| p.len() == n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// A Jidr error as a tool result the agent can read and act on. Its `data`
/// (what uses the RAM, which command to run) is in the text too: several
/// clients, Claude Code among them, show the model only the text of an error.
fn tool_error(e: &JidrError) -> CallToolResult {
    let mut text = format!("{}: {}", e.code, e.message);
    if let Some(data) = e.data.as_ref().filter(|d| !d.is_null()) {
        text.push_str(&format!("\ndata: {data}"));
    }
    let mut r = CallToolResult::error(vec![ContentBlock::text(text)]);
    r.structured_content = Some(error_json(e));
    r
}

/// `e` with `data.host` when `host` is a saved host ([`hosts::on_host`]).
fn from_host(host: Option<&str>, e: JidrError) -> JidrError {
    match host {
        Some(h) => hosts::on_host(e, h),
        None => e,
    }
}

/// A host that took longer than its limit ([`JOBS_LIST_TIMEOUT`],
/// [`HOST_TIMEOUT`]).
fn not_in_time() -> JidrError {
    JidrError::unexpected("the host did not answer in time")
}

/// The jobs of one `jobs.list` answer, each with the `host` it runs on
/// (`null`: this machine).
fn tag_jobs(list: Value, host: Option<&str>) -> Vec<Value> {
    let Value::Array(jobs) = list else {
        return Vec::new();
    };
    jobs.into_iter()
        .map(|mut j| {
            if let Some(o) = j.as_object_mut() {
                o.insert("host".into(), json!(host));
            }
            j
        })
        .collect()
}

/// A lease result with where its device is: `host` (`null`: this machine)
/// and `device_ref`, the value at `name` (the clone's name, the simulator's
/// UDID) prefixed `host/` on a saved host, which the agent passes back as
/// `device`. A job still pending already carries its `host`.
fn placed(mut v: Value, host: Option<&str>, name: &str) -> Value {
    if v["pending"] == true {
        return v;
    }
    let device_ref = v.pointer(name).and_then(Value::as_str).map(|n| match host {
        Some(h) => format!("{h}/{n}"),
        None => n.to_owned(),
    });
    if let Some(o) = v.as_object_mut() {
        // How a player reaches the emulator's own gRPC, token included: no
        // tool needs it, so it stays out of the conversation.
        o.remove("connect");
        o.insert("host".into(), json!(host));
        if let Some(r) = device_ref {
            o.insert("device_ref".into(), json!(r));
        }
    }
    v
}

/// Remembers the lease `command` returned on `host` and returns it, or
/// forgets the one it ended there.
fn track_lease(
    leases: &Mutex<Vec<HeldLease>>,
    command: &str,
    result: &Value,
    host: Option<&str>,
) -> Option<HeldLease> {
    let simulator = command.starts_with("simulator.");
    match command {
        "pool.get" | "simulator.lease" => {
            let lease = &result["lease"];
            let recorded = HeldLease {
                id: lease["id"].as_str()?.to_string(),
                simulator,
                host: host.map(str::to_owned),
                // A TTL lease is not tied to the connection.
                connection: lease["holder"]["kind"] == "connection",
                expires: ttl_end(lease),
            };
            held(leases).push(recorded.clone());
            Some(recorded)
        }
        // A renew answers with the lease as it is now: a TTL lease's new end.
        "pool.renew" | "simulator.renew" => {
            let id = result["id"].as_str()?;
            for l in held(leases)
                .iter_mut()
                .filter(|l| l.id == id && l.simulator == simulator && l.host.as_deref() == host)
            {
                l.connection = result["holder"]["kind"] == "connection";
                l.expires = ttl_end(result);
            }
            None
        }
        "pool.release" | "simulator.release" => {
            if let Some(id) = result["released"].as_str() {
                held(leases).retain(|l| {
                    l.id != id || l.simulator != simulator || l.host.as_deref() != host
                });
            }
            None
        }
        _ => None,
    }
}

/// The lease command `command_run` sends with `params.lease`: whether it is a
/// simulator's. `None` for any other command.
fn lease_command(command: &str) -> Option<bool> {
    match command {
        "pool.renew" | "pool.release" => Some(false),
        "simulator.renew" | "simulator.release" => Some(true),
        _ => None,
    }
}

/// The host a recorded lease was taken on (`Some(None)`: this machine);
/// `None` when this session didn't record it.
fn lease_host(leases: &Mutex<Vec<HeldLease>>, id: &str, simulator: bool) -> Option<Option<String>> {
    held(leases)
        .iter()
        .find(|l| l.id == id && l.simulator == simulator)
        .map(|l| l.host.clone())
}

/// The hosts `host: "any"` calls (D58): the best ranked candidate
/// ([`placement::rank`]), and, when another one's known need also fits, that
/// one, tried once if the first can't take the lease ([`JidrMcp::place`]).
/// `None` when no candidate is eligible.
fn attempts(cands: &[Candidate]) -> Option<(&Candidate, Option<&Candidate>)> {
    let fits = |c: &&Candidate| matches!((c.need_mb, c.free_mb), (Some(n), Some(f)) if n <= f);
    let mut ranked = placement::rank(cands)
        .into_iter()
        .filter_map(|i| cands.get(i));
    let first = ranked.next()?;
    let next = if fits(&first) {
        ranked.find(fits)
    } else {
        None
    };
    Some((first, next))
}

/// A host's error as `{code, message, data}`.
fn error_json(e: &JidrError) -> Value {
    json!({ "code": e.code, "message": e.message, "data": e.data })
}

/// The answer of a tool without an output schema: compact JSON, once. Sent
/// as `structuredContent` too, clients that give the model both would pay
/// for it twice.
fn reply(v: &Value) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(v.to_string())])
}

/// The answer of a tool with an output schema ([`returns`]), as the MCP
/// specification wants it: structured, and the same as text for clients that
/// read only that.
fn structured(v: Value) -> CallToolResult {
    let mut r = reply(&v);
    r.structured_content = Some(v);
    r
}

/// `v` cut to `fields`, when some were asked for. A job still running comes
/// whole.
fn only(v: Value, fields: &[String]) -> Value {
    if fields.is_empty() || v["pending"] == true {
        return v;
    }
    pick::fields(&v, fields)
}

/// Cut to [`UI_DUMP_LIMIT`] bytes, saying so.
fn cut(mut text: String) -> String {
    if text.len() > UI_DUMP_LIMIT {
        let end = (0..=UI_DUMP_LIMIT)
            .rev()
            .find(|i| text.is_char_boundary(*i))
            .unwrap_or(0);
        text.truncate(end);
        text.push_str("\n<!-- truncated -->");
    }
    text
}

impl JidrMcp {
    /// Serves `client` alone ([`Targets::single`]).
    pub fn new(client: Client, opts: McpOptions) -> Self {
        Self::with_targets(Targets::single(client), opts)
    }

    /// Serves `targets`: this machine and the saved hosts, or only X.
    pub fn with_targets(mut targets: Targets, opts: McpOptions) -> Self {
        let leases = Held::default();
        let checked = Checks::default();
        // One watcher per remote client: home's now (X under `--host X`, or
        // `single`'s remote client), each saved host's at its first connect.
        if let Some(client) = targets.home() {
            let home = targets.home_host().map(str::to_owned);
            watch_reconnects(&client, home, leases.clone(), checked.clone());
        }
        let (held, checks) = (leases.clone(), checked.clone());
        targets.on_connect(Box::new(move |host, client| {
            watch_reconnects(client, Some(host.to_owned()), held.clone(), checks.clone());
        }));
        // A re-pointed or removed host's next client reaches another server.
        let jobs = Pending::default();
        let (checks, pending, held) = (checked.clone(), jobs.clone(), leases.clone());
        targets.on_drop(Box::new(move |host| {
            forget_host(&checks, &pending, &held, host);
        }));
        Self {
            targets: Arc::new(targets),
            opts,
            leases,
            checked,
            jobs,
        }
    }

    /// The client of `host` (`None`: this machine, or X) and what it is
    /// known to have.
    async fn on(&self, host: Option<&str>) -> JidrResult<On> {
        let client = self.targets.client(host).await?;
        let host = host.or(self.targets.home_host()).map(str::to_owned);
        let checked = self
            .checked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(host.clone())
            .or_default()
            .clone();
        Ok(On {
            client,
            checked,
            host,
        })
    }

    /// The host `command_run` goes to (`None`: this machine): its `host`
    /// param, or the `host/` prefix of `params.device`, which is taken off.
    /// Both naming different hosts is `usage`, worded like the CLI's
    /// `--host` with another host's device. With neither, a lease command's
    /// `params.lease` goes to the host this session recorded it on, as
    /// `pool_release {lease}` does.
    fn run_host(&self, a: &mut CommandRunArgs) -> JidrResult<Option<String>> {
        let given = self.targets.host_param(a.host.as_deref())?;
        let default = |a: &CommandRunArgs| match (&a.host, self.recorded_lease_host(a)) {
            (None, Some(recorded)) => recorded,
            _ => given.clone(),
        };
        let Some(Value::String(device)) = a.params.as_mut().and_then(|p| p.get_mut("device"))
        else {
            return Ok(default(a));
        };
        let (named, name) = self.targets.route(device)?;
        // No host prefix: the name goes as given.
        if name == *device {
            return Ok(default(a));
        }
        *device = name;
        match &a.host {
            Some(flag) if named != given => Err(JidrError::usage(format!(
                "host {flag} conflicts with {}/…; use one or the other",
                named.unwrap_or_default()
            ))),
            _ => Ok(named),
        }
    }

    /// The host (`Some(None)`: this machine) this session recorded the lease
    /// of a `pool.renew` / `pool.release` / `simulator.renew` /
    /// `simulator.release` call on; `None` for another command or a lease it
    /// didn't record.
    fn recorded_lease_host(&self, a: &CommandRunArgs) -> Option<Option<String>> {
        let simulator = lease_command(&a.command)?;
        let lease = a.params.as_ref()?.get("lease")?.as_str()?;
        lease_host(&self.leases, lease, simulator)
    }

    /// The host (`Some(None)`: this machine) `command_run` left job `job`
    /// running on; `None` for a job it didn't leave running, or one
    /// forgotten since ([`prune`]).
    fn job_host(&self, job: &str) -> Option<Option<String>> {
        pending(&self.jobs).get(job).map(|j| j.host.clone())
    }

    /// Records job `job`, which `command_run` left running on `on`'s host
    /// with `files` on the server, and follows it until it ends
    /// ([`follow_job`]). `reconnects` is the client's reconnect count when
    /// the command was sent.
    fn remember_job(&self, job: uuid::Uuid, on: &On, files: Prepared, reconnects: u64) {
        let mut jobs = pending(&self.jobs);
        prune(&mut jobs, Instant::now());
        jobs.insert(
            job.to_string(),
            PendingJob {
                host: on.host.clone(),
                reconnects,
                files,
                ended: None,
            },
        );
        drop(jobs);
        let follow = follow_job(
            Arc::downgrade(&on.client),
            job,
            self.jobs.clone(),
            self.leases.clone(),
        );
        tokio::spawn(follow);
    }

    /// `jobs_wait`: follows `job` on its host (`host`, else the one
    /// `command_run` left it running on, else home) for up to `timeout_s`,
    /// then answers as `command_run` would have: once it succeeded, its
    /// result, with the `out` files it wrote fetched and a lease it took
    /// recorded (and placed, for `pool.get` and `simulator.lease`); once it
    /// failed, its error; while it runs, `{job, pending, host}` (#183).
    async fn jobs_wait(&self, a: JobWaitArgs) -> JidrResult<Value> {
        let id = uuid::Uuid::parse_str(&a.job)
            .map_err(|_| JidrError::usage(format!("{} is not a job id", a.job)))?;
        let host = match (&a.host, self.job_host(&a.job)) {
            (None, Some(recorded)) => recorded,
            _ => self.targets.host_param(a.host.as_deref())?,
        };
        async {
            let on = self.on(host.as_deref()).await?;
            let deadline =
                Instant::now() + Duration::from_secs(a.timeout_s.unwrap_or(DEFAULT_RUN_TIMEOUT_S));
            let j = match follow(&on.client, id, deadline).await {
                Ok(Followed::Ended(j)) => j,
                Ok(Followed::Running(j)) => {
                    let mut v = pending_answer(j);
                    v["host"] = json!(on.host);
                    return Ok(v);
                }
                Ok(Followed::Lost(e)) => return Err(e),
                Err(e) => {
                    // The server doesn't know the job (any more).
                    if e.code == ErrorCode::NotFound {
                        pending(&self.jobs).remove(&a.job);
                    }
                    return Err(e);
                }
            };
            let files = settle(&self.jobs, &self.leases, &on.client, &j, true);
            let kind = j.kind.clone();
            let v = match (outcome(j), files) {
                (Ok(v), Some(files)) => files.finish(&on.client, v).await?,
                (Ok(v), None) => v,
                (Err(e), Some(files)) => {
                    files.discard(&on.client).await;
                    return Err(e);
                }
                (Err(e), None) => return Err(e),
            };
            Ok(match kind.as_str() {
                "pool.get" => placed(v, on.host.as_deref(), "/device/name"),
                "simulator.lease" => placed(v, on.host.as_deref(), "/udid"),
                _ => v,
            })
        }
        .await
        .map_err(|e| from_host(host.as_deref(), e))
    }

    /// `host`'s jobs (`None`: this machine), each carrying its `host`,
    /// within [`JOBS_LIST_TIMEOUT`], its connect included; a connect still
    /// going then goes on for the next call. Errors carry `data.host`.
    async fn jobs_on(&self, host: Option<&str>, all: bool) -> JidrResult<Vec<Value>> {
        let asked = tokio::time::timeout(JOBS_LIST_TIMEOUT, async {
            self.targets
                .client_detached(host)
                .await?
                .call("jobs.list", json!({ "all": all }))
                .await
        })
        .await
        .unwrap_or_else(|_| Err(not_in_time()));
        asked
            .map(|list| tag_jobs(list, host))
            .map_err(|e| from_host(host, e))
    }

    /// `jobs_list`: with `host`, that host's jobs. Without, this machine's
    /// (X's under `--host X`) and those of every saved host already
    /// connected, asked at once, [`JOBS_LIST_TIMEOUT`] each; it never
    /// connects a host (GAPS AG-2). A saved host that fails is listed under
    /// `unreachable` (`{host, error}`), as `jidr device list --all-hosts`
    /// does. Each job carries its `host` (`null`: this machine).
    async fn jobs_list(&self, a: JobsListArgs) -> JidrResult<Value> {
        if a.host.is_some() {
            let host = self.targets.host_param(a.host.as_deref())?;
            return Ok(json!({ "jobs": self.jobs_on(host.as_deref(), a.all).await? }));
        }
        let home = self.targets.home_host();
        let mut asking = tokio::task::JoinSet::new();
        let mut names = Vec::new();
        for (name, client) in self.targets.opened() {
            if home == Some(name.as_str()) {
                continue;
            }
            names.push(name.clone());
            asking.spawn(async move {
                let asked = tokio::time::timeout(
                    JOBS_LIST_TIMEOUT,
                    client.call("jobs.list", json!({ "all": a.all })),
                )
                .await
                .unwrap_or_else(|_| Err(not_in_time()));
                (name, asked)
            });
        }
        let mut jobs = self.jobs_on(home, a.all).await?;
        let mut answers = HashMap::new();
        while let Some(joined) = asking.join_next().await {
            if let Ok((name, asked)) = joined {
                answers.insert(name, asked);
            }
        }
        let mut unreachable = Vec::new();
        for name in names {
            let asked = answers
                .remove(&name)
                .unwrap_or_else(|| Err(JidrError::unexpected("asking the host failed")));
            match asked {
                Ok(list) => jobs.extend(tag_jobs(list, Some(&name))),
                Err(e) => unreachable.push(json!({
                    "host": name,
                    "error": { "code": e.code, "message": e.message, "data": e.data },
                })),
            }
        }
        Ok(json!({ "jobs": jobs, "unreachable": unreachable }))
    }

    /// Runs a lease command on `host` (from [`Targets::host_param`]) and
    /// says where its device is ([`placed`]); the lease is recorded under
    /// that host. `sent` is as in [`run_on`](Self::run_on).
    async fn lease_on(
        &self,
        host: Option<String>,
        run: CommandRunArgs,
        name: &str,
        sent: &mut bool,
    ) -> JidrResult<Value> {
        async {
            let on = self.on(host.as_deref()).await?;
            let v = self.run_on(&on, run, sent).await?;
            Ok(placed(v, on.host.as_deref(), name))
        }
        .await
        .map_err(|e| from_host(host.as_deref(), e))
    }

    /// `pool.release` / `simulator.release` where the lease is: a lease on
    /// the host it was recorded on (one this session didn't record: this
    /// machine, or X), a device on the host its `host/` prefix names.
    async fn release(
        &self,
        command: &str,
        lease: Option<String>,
        device: Option<String>,
    ) -> JidrResult<Value> {
        let simulator = command.starts_with("simulator.");
        let (host, params) = match (lease, device) {
            (Some(l), None) => (
                lease_host(&self.leases, &l, simulator)
                    .unwrap_or_else(|| self.targets.home_host().map(str::to_owned)),
                json!({ "lease": l }),
            ),
            (None, Some(d)) => {
                let (host, d) = self.targets.route(&d)?;
                (host, json!({ "device": d }))
            }
            _ => return Err(JidrError::usage("give either lease or device")),
        };
        let run = CommandRunArgs {
            command: command.into(),
            params: Some(params),
            host: None,
            timeout_s: None,
            fields: Vec::new(),
        };
        async {
            self.command_run(&self.on(host.as_deref()).await?, run)
                .await
        }
        .await
        .map_err(|e| from_host(host.as_deref(), e))
    }

    /// This machine (`None`, when served) and every host this server serves.
    fn every_host(&self) -> JidrResult<Vec<Option<String>>> {
        let mut hosts = Vec::new();
        if self.targets.serves_this_machine() {
            hosts.push(None);
        }
        hosts.extend(self.targets.served()?.into_iter().map(Some));
        Ok(hosts)
    }

    /// Runs `ask` with each host's client at once, connecting the ones not
    /// connected yet, [`HOST_TIMEOUT`] each with the connect included. The
    /// limit stops only the waiting: a connect still going goes on
    /// ([`Targets::client_detached`]), so a slow host is connected for the
    /// next call. The answers come in the order of `hosts`; a host that fails
    /// to connect or is late is its error, with `data.host`.
    async fn on_each<T, F, Fut>(&self, hosts: &[Option<String>], ask: F) -> Vec<JidrResult<T>>
    where
        T: Send + 'static,
        F: Fn(Arc<Client>, Option<String>) -> Fut + Clone + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        let mut asking = tokio::task::JoinSet::new();
        for (i, host) in hosts.iter().cloned().enumerate() {
            let targets = self.targets.clone();
            let ask = ask.clone();
            asking.spawn(async move {
                let name = host.clone();
                let answer = tokio::time::timeout(HOST_TIMEOUT, async move {
                    let client = targets.client_detached(name.as_deref()).await?;
                    Ok(ask(client, name).await)
                })
                .await
                .unwrap_or_else(|_| Err(not_in_time()))
                .map_err(|e| from_host(host.as_deref(), e));
                (i, answer)
            });
        }
        let mut answers: Vec<Option<JidrResult<T>>> = hosts.iter().map(|_| None).collect();
        while let Some(joined) = asking.join_next().await {
            if let Ok((i, answer)) = joined
                && let Some(slot) = answers.get_mut(i)
            {
                *slot = Some(answer);
            }
        }
        answers
            .into_iter()
            .map(|a| a.unwrap_or_else(|| Err(JidrError::unexpected("asking the host failed"))))
            .collect()
    }

    /// `hosts_list`: this machine (when served) and every host this server
    /// serves, asked at once ([`on_each`](Self::on_each)): connection state,
    /// OS, arch, version and RAM budget. A host's failure is its `error`,
    /// never the tool's.
    async fn hosts_list(&self) -> JidrResult<Value> {
        let hosts = self.every_host()?;
        // Before `on_each` connects them: whether each was connected already.
        let connected: Vec<bool> = hosts
            .iter()
            .map(|h| self.targets.connected(h.as_deref()))
            .collect();
        let answers = self
            .on_each(&hosts, |client, _| async move {
                let budget = client.call("host.budget", json!({})).await;
                (client, budget)
            })
            .await;
        let list: Vec<Value> = hosts
            .iter()
            .zip(connected)
            .zip(answers)
            .map(|((host, connected), asked)| self.host_entry(host.as_deref(), connected, asked))
            .collect();
        Ok(json!({ "hosts": list }))
    }

    /// One `hosts_list` entry; `connected` is whether the host was connected
    /// before this call. `local` is this machine's own daemon: the one
    /// client of [`Targets::single`] may be remote.
    fn host_entry(
        &self,
        host: Option<&str>,
        connected: bool,
        asked: JidrResult<(Arc<Client>, JidrResult<Value>)>,
    ) -> Value {
        let local = host.is_none() && self.targets.home().is_some_and(|c| !c.is_remote());
        let mut entry = serde_json::Map::new();
        entry.insert("host".into(), json!(host));
        entry.insert("local".into(), json!(local));
        entry.insert("connected".into(), json!(connected));
        let budget = match asked {
            Ok((client, budget)) => {
                let hello = client.daemon();
                if let Some(h) = &hello.host {
                    entry.insert("os".into(), json!(h.os));
                    entry.insert("arch".into(), json!(h.arch));
                }
                entry.insert("version".into(), json!(hello.version));
                budget.map_err(|e| from_host(host, e))
            }
            Err(e) => Err(e),
        };
        match budget {
            Ok(b) => {
                let (total, used) = (
                    b["budget_mb"].as_u64().unwrap_or(0),
                    b["used_mb"].as_u64().unwrap_or(0),
                );
                entry.insert(
                    "budget".into(),
                    json!({ "budget_mb": total, "used_mb": used, "free_mb": total.saturating_sub(used) }),
                );
            }
            Err(e) => {
                entry.insert("error".into(), error_json(&e));
            }
        }
        Value::Object(entry)
    }

    /// Every host that could take `want`, probed at once
    /// ([`placement::probe`] through [`on_each`](Self::on_each)). A host that
    /// can't be connected in time, or whose link broke, is
    /// `skipped: "unreachable"`.
    async fn candidates(&self, want: &Want) -> JidrResult<Vec<Candidate>> {
        let hosts = self.every_host()?;
        let want = want.clone();
        let answers = self
            .on_each(&hosts, move |client, host| {
                let want = want.clone();
                async move {
                    let mut c = placement::probe(&client, host.as_deref(), &want).await;
                    if c.skipped.is_some() && !client.is_connected() {
                        c.skipped = Some(UNREACHABLE.into());
                    }
                    c
                }
            })
            .await;
        Ok(hosts
            .into_iter()
            .zip(answers)
            .map(|(host, probed)| {
                probed.unwrap_or_else(|_| Candidate {
                    host,
                    free_mb: None,
                    need_mb: None,
                    skipped: Some(UNREACHABLE.into()),
                })
            })
            .collect())
    }

    /// `pool_get` / `simulator_lease` with `host: "any"` (D58): leases on the
    /// best candidate ([`attempts`]) and says where and why in `placed`
    /// (`{host, free_mb, need_mb, candidates}`). `run` builds the call for a
    /// `pool.get` wait: the first call waits [`FIRST_TRY_TIMEOUT_S`] when
    /// another candidate also fits, and that one gets the call with the
    /// agent's `timeout_s` if the first answers `resource_exhausted`, or if
    /// its connection fails before the lease command was sent (after that it
    /// may hold a lease, so nothing else is tried); else the first gets
    /// `timeout_s`. Nothing eligible: `not_found` for a base,
    /// `sdk` for a simulator, with `data.candidates`.
    async fn place(
        &self,
        want: Want,
        timeout_s: Option<u64>,
        run: impl Fn(Option<u64>) -> CommandRunArgs,
        name: &str,
    ) -> JidrResult<Value> {
        let cands = self.candidates(&want).await?;
        let Some((first, next)) = attempts(&cands) else {
            let e = match &want {
                Want::Pool { base } => JidrError::not_found(format!("no host has base {base}")),
                Want::Simulator { .. } => JidrError::sdk("no host can lease an iOS simulator"),
            };
            return Err(e.with_data(json!({ "candidates": cands })));
        };
        let quick =
            next.map(|_| timeout_s.map_or(FIRST_TRY_TIMEOUT_S, |t| t.min(FIRST_TRY_TIMEOUT_S)));
        let mut chosen = first;
        let mut sent = false;
        let mut got = self
            .lease_on(
                first.host.clone(),
                run(quick.or(timeout_s)),
                name,
                &mut sent,
            )
            .await;
        if let (Err(e), Some(next)) = (&got, next)
            && (e.code == ErrorCode::ResourceExhausted
                || !sent
                    && (jidr_client::is_lost(e) || !self.targets.connected(first.host.as_deref())))
        {
            chosen = next;
            got = self
                .lease_on(next.host.clone(), run(timeout_s), name, &mut false)
                .await;
        }
        let mut v = got?;
        if let Some(o) = v.as_object_mut() {
            o.insert(
                "placed".into(),
                json!({
                    "host": chosen.host,
                    "free_mb": chosen.free_mb,
                    "need_mb": chosen.need_mb,
                    "candidates": cands,
                }),
            );
        }
        Ok(v)
    }

    pub fn tools() -> Vec<Tool> {
        vec![
            tool::<CommandListArgs>(
                "command_list",
                "Find a Jidr command for command_run: devices, apps, files, images, root, sensors, network, snapshots… With `query` or `prefix` matching 10 or fewer, each comes with its params (`?`: optional); otherwise one line each. [job]: takes a while, [destructive]: see command_run.",
                read_only(),
            ),
            tool::<CommandRunArgs>(
                "command_run",
                "Run any Jidr command by id, e.g. {\"command\":\"device.start\",\"params\":{\"device\":\"Phone\"}}. command_list shows a command's params. Long-running commands are waited for. On a saved host: `host`, or `host/device` in params.device. Destructive commands only work on devices you created (agent-owned) unless the server allows them.",
                ToolAnnotations::new()
                    .read_only(false)
                    .destructive(true)
                    .idempotent(false)
                    .open_world(false),
            ),
            tool::<jidr_core::provider::NoParams>(
                "hosts_list",
                "This machine and every saved host this server serves: whether each was connected before this call, its OS, arch, Jidr version and RAM budget (budget_mb, used_mb, free_mb). A host that doesn't answer in 10 s has `error` instead. Device names on a saved host are `host/device`.",
                read_only(),
            )
            .with_raw_output_schema(returns(
                json!({ "hosts": { "type": "array", "items": {
                    "type": "object",
                    "properties": {
                        "host": { "type": ["string", "null"], "description": "null: this machine." },
                        "local": { "type": "boolean" },
                        "connected": { "type": "boolean" },
                        "os": { "type": "string" },
                        "arch": { "type": "string" },
                        "version": { "type": "string" },
                        "budget": { "type": "object", "properties": {
                            "budget_mb": { "type": "integer" },
                            "used_mb": { "type": "integer" },
                            "free_mb": { "type": "integer" },
                        } },
                        "error": { "type": "object" },
                    },
                    "required": ["host", "local", "connected"],
                } } }),
                &["hosts"],
            )),
            tool::<PoolGetArgs>(
                "pool_get",
                "Get your own throwaway Android device: a fresh clone of a base, booted in seconds, on this machine, on the saved host `host`, or with host \"any\" on the host that has the base and the most free RAM (`placed` says where and why). Returns its serial, its `host` and its `device_ref`: pass device_ref as `device` to the other tools. Use that device, never the user's (e.g. not emulator-5554). Call pool_release when done.",
                interacts(),
            )
            .with_raw_output_schema(returns_lease(json!({
                "serial": { "type": "string", "description": "For adb, Flutter or Gradle." },
                "device": { "type": "object" },
            }))),
            tool::<PoolReleaseArgs>(
                "pool_release",
                "Give back a device from pool_get: it is stopped and deleted.",
                ToolAnnotations::new()
                    .read_only(false)
                    .destructive(true)
                    .idempotent(true)
                    .open_world(false),
            )
            .with_raw_output_schema(returns(json!({ "released": { "type": "string" } }), &["released"])),
            tool::<SimLeaseArgs>(
                "simulator_lease",
                "Get your own fresh iOS simulator (needs Xcode on this Mac, on the saved Mac `host`, or with host \"any\" on the Mac with the most free RAM): created and booted for you, with input ready (a few minutes; longer the first time or on a busy Mac). Returns its UDID, its `host` and its `device_ref`; pass device_ref as `device` to screenshot/tap/swipe/type_text/press_key/ui_dump, never another simulator's. It's deleted when this session ends; call simulator_release when done. Other simulator.* commands (install, launch, open_url, location, appearance, privacy…) go through command_run.",
                interacts(),
            )
            .with_raw_output_schema(returns_lease(json!({
                "udid": { "type": "string" },
                "simulator": { "type": "object" },
                "input": {},
            }))),
            tool::<SimReleaseArgs>(
                "simulator_release",
                "Give back a simulator from simulator_lease: it is shut down and deleted.",
                ToolAnnotations::new()
                    .read_only(false)
                    .destructive(true)
                    .idempotent(true)
                    .open_world(false),
            )
            .with_raw_output_schema(returns(json!({ "released": { "type": "string" } }), &["released"])),
            tool::<JobsListArgs>(
                "jobs_list",
                "Long-running operations (boots, installs) and their progress, each with its host: on this machine and every saved host already connected, or only `host`.",
                read_only(),
            ),
            tool::<JobWaitArgs>(
                "jobs_wait",
                "Wait for a job that command_run returned as pending, on the host it runs on, up to timeout_s (0: just check it). Returns what command_run would have: the result once it succeeds (files the command wrote fetched to your paths, a pool.get or simulator.lease lease recorded, with its device_ref), its error once it fails, or the job again while it runs.",
                idempotent(),
            ),
            tool::<JobArgs>(
                "jobs_cancel",
                "Cancel a running job; the device stays as it was before.",
                idempotent(),
            ),
            tool::<DeviceArgs>(
                "screenshot",
                "PNG of a running device's screen, fitted in 1024×1024. tap/swipe take coordinates in this image by default.",
                read_only(),
            ),
            tool::<TapArgs>("tap", "Tap a point on a running device.", interacts())
            .with_raw_output_schema(returns(
                json!({ "tapped": { "type": "object", "properties": {
                    "x": { "type": "integer" }, "y": { "type": "integer" },
                }, "description": "In device pixels." } }),
                &["tapped"],
            )),
            tool::<SwipeArgs>(
                "swipe",
                "Swipe/drag between two points (scroll, open the app drawer, …).",
                interacts(),
            )
            .with_raw_output_schema(returns(
                json!({ "swiped": { "type": "object", "properties": {
                    "from": { "type": "array", "items": { "type": "integer" } },
                    "to": { "type": "array", "items": { "type": "integer" } },
                }, "description": "In device pixels." } }),
                &["swiped"],
            )),
            tool::<TypeArgs>(
                "type_text",
                "Type text into the focused field of a running device.",
                interacts(),
            )
            .with_raw_output_schema(returns(
                json!({ "typed": { "type": "integer", "description": "Characters." } }),
                &["typed"],
            )),
            tool::<KeyArgs>(
                "press_key",
                "Press a device key: GoHome, GoBack, AppSwitch, Enter, Power, volume…",
                interacts(),
            )
            .with_raw_output_schema(returns(json!({ "pressed": { "type": "string" } }), &["pressed"])),
            tool::<UiDumpArgs>(
                "ui_dump",
                "What is on a running device's screen, one line per element that has a text or can be used: type, text, #id, state and its center, in the coordinates tap takes. Use it to find what to tap. Take a screenshot to see how the screen looks, or when an app draws its own (games, maps).",
                read_only(),
            ),
            tool::<LogcatArgs>(
                "logcat_tail",
                "Recent device log lines, optionally filtered.",
                read_only(),
            ),
            tool::<ProxyArgs>(
                "proxy_set",
                "Send a running device's HTTP(S) traffic through a proxy (Burp, mitmproxy): host defaults to 10.0.2.2, the machine the device runs on.",
                idempotent(),
            ),
            tool::<DeviceArgs>(
                "proxy_clear",
                "Remove a running device's HTTP proxy.",
                idempotent(),
            ),
            tool::<CaCertArgs>(
                "ca_cert_install",
                "Trust a CA certificate (Burp, mitmproxy) as a system cert on a running Full-root device, so apps accept the proxy. Restarts the device (about a minute) and verifies; root.cacert.list / .remove through command_run.",
                idempotent(),
            ),
        ]
    }

    async fn specs(client: &Client) -> JidrResult<Vec<CommandSpec>> {
        client.call_as("commands.list", json!({})).await
    }

    async fn device(client: &Client, selector: &str) -> JidrResult<Device> {
        let d: Value = client
            .call("device.details", json!({ "device": selector }))
            .await?;
        serde_json::from_value(d["device"].clone())
            .map_err(|e| JidrError::unexpected(e.to_string()))
    }

    /// A booted iOS simulator by UDID or name (D50).
    async fn simulator(on: &On, selector: &str) -> JidrResult<DeviceIo> {
        let info: SimConnectInfo = on
            .client
            .call_as("simulator.connect_info", json!({ "device": selector }))
            .await?;
        Ok(DeviceIo::new(
            on.client.clone(),
            Kind::Simulator,
            info.udid,
            on.checked.clone(),
        ))
    }

    /// A running Jidr device, else a ready USB phone by serial (#92), else a
    /// booted iOS simulator (D50). The `connect_info` calls only tell which
    /// kind of device the name is; the tools then go through the daemon's
    /// commands (D53).
    async fn io(on: &On, selector: &str) -> JidrResult<DeviceIo> {
        if looks_like_udid(selector)
            && let Ok(io) = Self::simulator(on, selector).await
        {
            return Ok(io);
        }
        let e = match on
            .client
            .call_as::<_, ConnectInfo>("device.connect_info", json!({ "device": selector }))
            .await
        {
            Ok(info) => {
                return Ok(DeviceIo::new(
                    on.client.clone(),
                    Kind::Emulator,
                    info.device.to_string(),
                    on.checked.clone(),
                ));
            }
            Err(e) if e.code == ErrorCode::NotFound => e,
            Err(e) => return Err(e),
        };
        // A stopped Jidr device keeps its name: its error, not a phone whose
        // model happens to be that name.
        if is_jidr_device(&on.client, selector).await? {
            return Err(e);
        }
        match on
            .client
            .call_as::<_, PhoneConnectInfo>("physical.connect_info", json!({ "device": selector }))
            .await
        {
            Ok(phone) => Ok(DeviceIo::new(
                on.client.clone(),
                Kind::Phone,
                phone.serial,
                on.checked.clone(),
            )),
            // A phone that isn't ready says what to do; otherwise the
            // device's own error.
            Err(pe) if phone_not_ready(&pe) => Err(pe),
            Err(_) => match Self::simulator(on, selector).await {
                Ok(io) => Ok(io),
                // A simulator that isn't booted says so.
                Err(se) if sim_not_booted(&se) => Err(se),
                Err(_) => Err(e),
            },
        }
    }

    /// D5: destructive commands need `--allow-destructive` or an agent-owned
    /// device, asked of the host the call goes to; `server.*` (the TLS
    /// listener and pairing, D57) and destructive `physical.*` commands (a
    /// phone is never agent-owned) always need `--allow-destructive`. So does
    /// changing who owns a device, or an agent could lift the policy itself.
    ///
    /// Puts the id of the agent-owned device it found in `params.device`: by
    /// the time the command runs, another device may have the name.
    async fn check_policy(
        &self,
        client: &Client,
        spec: &CommandSpec,
        params: &mut Value,
    ) -> JidrResult<()> {
        let server = spec.id.starts_with("server.");
        let ownership =
            spec.id == "device.edit" && params.get("agent_owned").is_some_and(|v| !v.is_null());
        if !(spec.destructive || server || ownership) || self.opts.allow_destructive {
            return Ok(());
        }
        if ownership {
            return Err(JidrError::usage(
                "an agent can't change `agent_owned`: the user has to mark the device (`jidr device edit <name> --agent-owned true`), or start `jidr mcp --allow-destructive`",
            )
            .with_data(json!({ "policy": "D5", "command": spec.id })));
        }
        if server {
            return Err(JidrError::usage(format!(
                "{} manages this host's TLS listener or paired clients; ask the user to run it, or to start `jidr mcp --allow-destructive`",
                spec.id
            ))
            .with_data(json!({ "policy": "D5", "command": spec.id })));
        }
        // `device` names a phone here, by serial or model: a Jidr device of
        // the same name says nothing about who owns the phone.
        if spec.id.starts_with("physical.") {
            return Err(JidrError::usage(format!(
                "{} is destructive and a phone is never agent-owned; ask the user to run it, or to start `jidr mcp --allow-destructive`",
                spec.id
            ))
            .with_data(json!({ "policy": "D5", "command": spec.id })));
        }
        let selector = params.get("device").and_then(Value::as_str);
        // A simulator is agent-owned when an agent created or leased it (D50).
        if let Some(sel) = selector {
            let owned = if spec.id.starts_with("simulator.") {
                client
                    .call("simulator.details", json!({ "device": sel }))
                    .await
                    .ok()
                    .filter(|s| s["agent_owned"] == true)
                    .map(|s| s["udid"].clone())
            } else {
                Self::device(client, sel)
                    .await
                    .ok()
                    .filter(|d| d.agent_owned)
                    .map(|d| json!(d.id))
            };
            if let Some(id) = owned {
                params["device"] = id;
                return Ok(());
            }
        }
        Err(JidrError::usage(format!(
            "{} is destructive and {} isn't agent-owned; ask the user to run it, to start `jidr mcp --allow-destructive`, or to mark the device agent-owned (`jidr device edit <name> --agent-owned true`)",
            spec.id,
            selector.unwrap_or("the target")
        ))
        .with_data(json!({ "policy": "D5", "command": spec.id })))
    }

    /// Runs `args.command` on `on`'s host (`args.host` is already applied).
    /// A job still running at `timeout_s` comes back with its `host`, which
    /// is recorded for `jobs_cancel`.
    async fn command_run(&self, on: &On, args: CommandRunArgs) -> JidrResult<Value> {
        self.run_on(on, args, &mut false).await
    }

    /// [`command_run`](Self::command_run), setting `sent` right before the
    /// command itself goes out: an error with `sent` false means the host
    /// never got it.
    async fn run_on(&self, on: &On, args: CommandRunArgs, sent: &mut bool) -> JidrResult<Value> {
        let client = on.client.as_ref();
        if NOT_CALLABLE.contains(&args.command.as_str()) {
            return Err(JidrError::usage(format!(
                "{} can't be called through MCP",
                args.command
            )));
        }
        let specs = Self::specs(client).await?;
        let spec = specs.iter().find(|s| s.id == args.command).ok_or_else(|| {
            let close = pick::similar(&specs, &args.command);
            let mean = if close.is_empty() {
                String::new()
            } else {
                format!("did you mean {}? ", close.join(", "))
            };
            let family = args.command.split('.').next().unwrap_or_default();
            let find = if specs.iter().any(|s| s.id.split('.').next() == Some(family)) {
                format!("command_list {{prefix: \"{family}.\"}} lists the {family} commands")
            } else {
                "command_list {query} finds one by words".into()
            };
            JidrError::usage(format!("unknown command {}; {mean}{find}", args.command))
        })?;
        let mut params = args.params.unwrap_or_else(|| json!({}));
        // Devices an agent creates are its own (D5), unless it says otherwise.
        if (spec.id == "device.create" || spec.id == "simulator.create")
            && let Some(o) = params.as_object_mut()
        {
            o.entry("agent_owned").or_insert(json!(true));
        }
        self.check_policy(client, spec, &mut params).await?;
        // On a remote host `in` files go up first and `out` files come down
        // after (D53); on a local connection `prepared` is `params` as given.
        let prepared = client.prepare_files(&spec.id, params).await?;
        let reconnects = client.subscribe_reconnects();
        let before = *reconnects.borrow();
        *sent = true;
        match Self::run_command(client, &spec.id, prepared.params().clone(), args.timeout_s).await {
            Ok(Ran::Done(v)) => {
                let reconnected = *reconnects.borrow() != before;
                let host = on.host.as_deref();
                record_lease(&on.client, &self.leases, &spec.id, &v, host, reconnected);
                prepared.finish(client, v).await
            }
            // The job still uses its files, so they stay, with the job, until
            // it ends: its follower then deletes the `in` copies, and
            // `jobs_wait` fetches the `out` files.
            Ok(Ran::Pending(job, mut v)) => {
                let outputs = prepared.server_outputs();
                if !outputs.is_empty() {
                    v["output_on_server"] = json!(outputs);
                }
                v["host"] = json!(on.host);
                self.remember_job(job, on, prepared, before);
                Ok(v)
            }
            Ok(Ran::Lost(e)) => Err(e),
            Err(mut e) => {
                prepared.discard(client).await;
                // Say what it takes, so the next call can be right.
                if e.code == ErrorCode::Usage && e.message.starts_with("invalid params") {
                    e.message = format!("{}\n{}", e.message, pick::describe(spec));
                }
                Err(e)
            }
        }
    }

    /// Sends `command`; a job it starts is followed for at most `timeout_s`.
    async fn run_command(
        client: &Client,
        command: &str,
        params: Value,
        timeout_s: Option<u64>,
    ) -> JidrResult<Ran> {
        let v = client.call(command, params).await?;
        let Some(job) = jidr_client::pending_job(&v) else {
            return Ok(Ran::Done(v));
        };
        let deadline =
            Instant::now() + Duration::from_secs(timeout_s.unwrap_or(DEFAULT_RUN_TIMEOUT_S));
        match follow(client, job, deadline).await? {
            Followed::Ended(j) => outcome(j).map(Ran::Done),
            Followed::Running(j) => Ok(Ran::Pending(job, pending_answer(j))),
            Followed::Lost(e) => Ok(Ran::Lost(e)),
        }
    }

    /// `at` in device pixels. The screen size is read once for all of them,
    /// so the ends of a swipe can't fall in two rotations.
    async fn points<const N: usize>(
        io: &DeviceIo,
        at: [(f64, f64); N],
        coords: Coords,
    ) -> JidrResult<[(u32, u32); N]> {
        Ok(match coords {
            Coords::Device => {
                at.map(|(x, y)| (x.max(0.0).round() as u32, y.max(0.0).round() as u32))
            }
            Coords::Screenshot => {
                let screen = io.screen_size().await?;
                at.map(|p| device::to_device(p, screen))
            }
        })
    }

    async fn dispatch(&self, name: &str, args: Option<JsonObject>) -> JidrResult<CallToolResult> {
        if DEVICE_TOOLS.contains(&name) {
            let mut args = args.unwrap_or_default();
            // Without a string `device`, `parse` says what's wrong.
            let host = match args.get("device").and_then(Value::as_str) {
                Some(device) => {
                    let (host, device) = self.targets.route(device)?;
                    args.insert("device".into(), json!(device));
                    host
                }
                None => None,
            };
            let tag = |e: JidrError| from_host(host.as_deref(), e);
            let on = self.on(host.as_deref()).await.map_err(tag)?;
            return self.device_tool(&on, name, args).await.map_err(tag);
        }
        // Every other tool goes to the host it names (D58); a release goes to
        // the host of its lease or device.
        match name {
            "command_list" => {
                let a: CommandListArgs = parse(args)?;
                let host = self.targets.host_param(a.host.as_deref())?;
                let specs = async { Self::specs(&self.on(host.as_deref()).await?.client).await }
                    .await
                    .map_err(|e| from_host(host.as_deref(), e))?;
                let found: Vec<&CommandSpec> =
                    pick::search(&specs, a.query.as_deref().unwrap_or_default())
                        .into_iter()
                        .filter(|s| a.prefix.as_deref().is_none_or(|p| s.id.starts_with(p)))
                        .collect();
                Ok(CallToolResult::success(vec![ContentBlock::text(
                    pick::list(&found, &specs, "`prefix` or `query`"),
                )]))
            }
            "command_run" => {
                let mut a: CommandRunArgs = parse(args)?;
                let host = self.run_host(&mut a)?;
                let fields = std::mem::take(&mut a.fields);
                let v = async { self.command_run(&self.on(host.as_deref()).await?, a).await }
                    .await
                    .map_err(|e| from_host(host.as_deref(), e))?;
                Ok(reply(&only(v, &fields)))
            }
            "hosts_list" => {
                let _: jidr_core::provider::NoParams = parse(args)?;
                Ok(structured(self.hosts_list().await?))
            }
            "pool_get" => {
                let a: PoolGetArgs = parse(args)?;
                // `timeout_s`: how long pool.get waits for room.
                let run = |timeout_s: Option<u64>| {
                    let mut params = json!({ "base": a.base });
                    if let Some(t) = a.ttl_s {
                        params["ttl_s"] = json!(t);
                    }
                    if let Some(t) = timeout_s {
                        params["timeout_s"] = json!(t);
                    }
                    CommandRunArgs {
                        command: "pool.get".into(),
                        params: Some(params),
                        host: None,
                        timeout_s: timeout_s.map(|t| t + 300),
                        fields: Vec::new(),
                    }
                };
                let v = if hosts::is_any(a.host.as_deref()) {
                    let want = Want::Pool {
                        base: a.base.clone(),
                    };
                    self.place(want, a.timeout_s, run, "/device/name").await?
                } else {
                    let host = self.targets.host_param(a.host.as_deref())?;
                    self.lease_on(host, run(a.timeout_s), "/device/name", &mut false)
                        .await?
                };
                Ok(structured(v))
            }
            "pool_release" => {
                let a: PoolReleaseArgs = parse(args)?;
                Ok(structured(
                    self.release("pool.release", a.lease, a.device).await?,
                ))
            }
            "simulator_lease" => {
                let a: SimLeaseArgs = parse(args)?;
                let slim = a.slim.unwrap_or(true);
                // simulator.lease has no wait for room: placement's wait is unused.
                let run = |_: Option<u64>| CommandRunArgs {
                    command: "simulator.lease".into(),
                    params: Some(json!({
                        "device_type": a.device_type,
                        "runtime": a.runtime,
                        "ttl_s": a.ttl_s,
                        "slim": slim,
                    })),
                    host: None,
                    timeout_s: Some(900),
                    fields: Vec::new(),
                };
                let v = if hosts::is_any(a.host.as_deref()) {
                    self.place(Want::Simulator { slim }, None, run, "/udid")
                        .await?
                } else {
                    let host = self.targets.host_param(a.host.as_deref())?;
                    self.lease_on(host, run(None), "/udid", &mut false).await?
                };
                Ok(structured(v))
            }
            "simulator_release" => {
                let a: SimReleaseArgs = parse(args)?;
                Ok(structured(
                    self.release("simulator.release", a.lease, a.device).await?,
                ))
            }
            "jobs_list" => Ok(reply(&self.jobs_list(parse(args)?).await?)),
            "jobs_wait" => Ok(reply(&self.jobs_wait(parse(args)?).await?)),
            "jobs_cancel" => {
                let a: JobArgs = parse(args)?;
                // `host`, else where command_run left the job, else home.
                let host = match (&a.host, self.job_host(&a.job)) {
                    (None, Some(recorded)) => recorded,
                    _ => self.targets.host_param(a.host.as_deref())?,
                };
                let v = async {
                    self.on(host.as_deref())
                        .await?
                        .client
                        .call("jobs.cancel", json!({ "job": a.job }))
                        .await
                }
                .await
                .map_err(|e| from_host(host.as_deref(), e))?;
                Ok(reply(&v))
            }
            other => Err(JidrError::usage(format!("unknown tool {other}"))),
        }
    }

    /// A tool of [`DEVICE_TOOLS`] on the host its `device` named; `args`
    /// carries the name without its `host/` prefix.
    async fn device_tool(
        &self,
        on: &On,
        name: &str,
        args: JsonObject,
    ) -> JidrResult<CallToolResult> {
        let args = Some(args);
        let client = &on.client;
        match name {
            "screenshot" => {
                let a: DeviceArgs = parse(args)?;
                let io = Self::io(on, &a.device).await?;
                let shot = io.screenshot().await?;
                let (w, h, screen) = (shot.width, shot.height, shot.screen);
                let b64 = base64::engine::general_purpose::STANDARD.encode(&shot.png);
                let note = format!(
                    "Screenshot {w}×{h} of a {}×{} screen (×{:.3} to device pixels). tap/swipe use this image's coordinates by default.",
                    screen.0,
                    screen.1,
                    device::shot_scale(screen.0, screen.1)
                );
                // No structuredContent: a client that prefers it would drop the
                // note, which says what the coordinates mean.
                Ok(CallToolResult::success(vec![
                    ContentBlock::image(b64, "image/png"),
                    ContentBlock::text(note),
                ]))
            }
            "tap" => {
                let a: TapArgs = parse(args)?;
                let io = Self::io(on, &a.device).await?;
                let [(x, y)] = Self::points(&io, [(a.x, a.y)], a.coords).await?;
                io.tap(x, y).await?;
                Ok(structured(json!({ "tapped": { "x": x, "y": y } })))
            }
            "swipe" => {
                let a: SwipeArgs = parse(args)?;
                let io = Self::io(on, &a.device).await?;
                let ends = [(a.x1, a.y1), (a.x2, a.y2)];
                let [from, to] = Self::points(&io, ends, a.coords).await?;
                io.swipe(from, to, a.duration_ms.unwrap_or(300).clamp(10, 10_000))
                    .await?;
                Ok(structured(
                    json!({ "swiped": { "from": [from.0, from.1], "to": [to.0, to.1] } }),
                ))
            }
            "type_text" => {
                let a: TypeArgs = parse(args)?;
                let io = Self::io(on, &a.device).await?;
                io.type_text(&a.text).await?;
                if a.enter {
                    io.press_key("Enter").await?;
                }
                Ok(structured(json!({ "typed": a.text.chars().count() })))
            }
            "press_key" => {
                let a: KeyArgs = parse(args)?;
                Self::io(on, &a.device).await?.press_key(&a.key).await?;
                Ok(structured(json!({ "pressed": a.key })))
            }
            "ui_dump" => {
                let a: UiDumpArgs = parse(args)?;
                let io = Self::io(on, &a.device).await?;
                let text = if a.full {
                    io.ui_dump().await?
                } else {
                    io.ui_outline().await?
                };
                Ok(CallToolResult::success(vec![ContentBlock::text(cut(text))]))
            }
            "logcat_tail" => {
                let a: LogcatArgs = parse(args)?;
                let lines = a.lines.unwrap_or(LOG_LINES);
                let params = json!({ "device": a.device, "lines": lines, "filter": a.filter });
                let v = match client.call("logcat.dump", params.clone()).await {
                    Err(e)
                        if e.code == ErrorCode::NotFound
                            && !is_jidr_device(client, &a.device).await? =>
                    {
                        match client.call("physical.logcat", params).await {
                            Ok(v) => v,
                            Err(pe) if phone_not_ready(&pe) => return Err(pe),
                            // An iOS simulator: its unified log, last 5 minutes.
                            Err(_) => client
                                .call(
                                    "simulator.log",
                                    json!({ "device": a.device, "lines": lines, "seconds": 300 }),
                                )
                                .await
                                .map_err(|se| if sim_not_booted(&se) { se } else { e })?,
                        }
                    }
                    other => other?,
                };
                Ok(CallToolResult::success(vec![ContentBlock::text(
                    v["text"].as_str().unwrap_or_default(),
                )]))
            }
            "proxy_set" => {
                let a: ProxyArgs = parse(args)?;
                let host = a.host.as_deref().unwrap_or(PROXY_HOST);
                let mut v = client
                    .call(
                        "network.proxy.set",
                        json!({ "device": a.device, "host": host, "port": a.port }),
                    )
                    .await?;
                if self.targets.is_saved(host)
                    && let Some(o) = v.as_object_mut()
                {
                    o.insert(
                        "warning".into(),
                        json!(format!(
                            "{host} is also a saved host's name, but `host` here is the proxy's address as the device sees it; for a device on that host pass device \"{host}/<device>\", and leave `host` out for a proxy on the machine the device runs on"
                        )),
                    );
                }
                Ok(reply(&v))
            }
            "proxy_clear" => {
                let a: DeviceArgs = parse(args)?;
                Ok(reply(
                    &client
                        .call("network.proxy.clear", json!({ "device": a.device }))
                        .await?,
                ))
            }
            "ca_cert_install" => {
                let a: CaCertArgs = parse(args)?;
                Ok(reply(
                    &self
                        .command_run(
                            on,
                            CommandRunArgs {
                                command: "root.cacert.install".into(),
                                params: Some(json!({ "device": a.device, "path": a.path })),
                                host: None,
                                timeout_s: None,
                                fields: Vec::new(),
                            },
                        )
                        .await?,
                ))
            }
            other => Err(JidrError::usage(format!("unknown tool {other}"))),
        }
    }
}

impl ServerHandler for JidrMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("jidr", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Jidr runs Android emulators (optionally rooted) and iOS simulators, and reaches USB phones.\n\
                 A device of your own: pool_get {base} (command_run base.list shows the bases) gives a throwaway \
                 Android device in seconds, simulator_lease an iOS simulator (macOS with Xcode). Pass the device_ref \
                 they return as device to the other tools, never a device of the user's, and call pool_release or \
                 simulator_release when done. For a device that must persist: command_run device.create {name, \
                 image: \"35\", profile: \"agent-lean\"}, then device.start. Devices you create are yours to delete.\n\
                 Driving it: ui_dump lists what is on screen and where to tap it; screenshot shows it. Then \
                 tap/swipe/type_text/press_key, and ui_dump again. They also take the serial of a USB phone the user \
                 named (command_run physical.list).\n\
                 Everything else (install, launch, files, root, location, network, snapshots, physical.*, \
                 simulator.*) is command_run: command_list {query: \"install apk\"} finds the command and its \
                 params, and fields keeps the answer short.\n\
                 resource_exhausted means the machine is full: wait, or release or hibernate (device.hibernate) a \
                 device you own. hosts_list shows the other machines this server reaches: name a device there \
                 host/device, or give pool_get or simulator_lease host \"any\" for the one with the most free RAM.",
            )
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, McpError>> + Send + '_ {
        std::future::ready(Ok(
            ListToolsResult::with_all_items(Self::tools()).with_ttl_ms(TOOLS_TTL_MS)
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.to_string();
        if !Self::tools().iter().any(|t| t.name == name) {
            return Err(McpError::invalid_params(
                format!("unknown tool {name}"),
                None,
            ));
        }
        let started = Instant::now();
        let result = match self.dispatch(&name, request.arguments).await {
            Ok(r) => r,
            Err(e) => tool_error(&e),
        };
        tracing::debug!(tool = %name, ms = started.elapsed().as_millis() as u64, "tool call");
        Ok(CallToolResponse::Complete(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A saved host re-pointed in `hosts.json` loses what its old server
    /// was known to have; the other hosts keep theirs (#171).
    #[test]
    fn a_dropped_host_forgets_its_known_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = jidr_core::JidrPaths::under(tmp.path());
        let mut saved = jidr_client::hosts::Hosts::default();
        saved.add("mini", "ssh://me@mini.test").unwrap();
        saved.add("lab", "ssh://me@lab.test").unwrap();
        saved.save(&paths).unwrap();
        let targets = Targets::saved_only(paths.clone(), None);
        targets.open_cell("mini");
        targets.open_cell("lab");
        let mcp = JidrMcp::with_targets(targets, McpOptions::default());
        let knows = |host: &str| {
            mcp.checked
                .lock()
                .unwrap()
                .get(&Some(host.to_owned()))
                .is_some_and(|c| c.lock().unwrap().contains("input.tap"))
        };
        for host in ["mini", "lab"] {
            let checked = device::Checked::default();
            checked.lock().unwrap().insert("input.tap");
            mcp.checked
                .lock()
                .unwrap()
                .insert(Some(host.to_owned()), checked);
        }
        assert!(knows("mini") && knows("lab"));

        for (job, host) in [("j-mini", "mini"), ("j-lab", "lab")] {
            pending(&mcp.jobs).insert(
                job.into(),
                PendingJob {
                    host: Some(host.into()),
                    reconnects: 0,
                    files: Prepared::default(),
                    ended: None,
                },
            );
            track_lease(
                &mcp.leases,
                "pool.get",
                &leased(job, "connection"),
                Some(host),
            );
        }

        saved.remove("mini").unwrap();
        saved.add("mini", "ssh://me@older.test").unwrap();
        saved.save(&paths).unwrap();
        mcp.targets.served().unwrap();
        assert!(!knows("mini"), "re-pointed: checked again");
        assert!(knows("lab"));
        // Its jobs and leases are the old server's: forgotten (#172).
        assert_eq!(mcp.job_host("j-mini"), None);
        assert_eq!(lease_host(&mcp.leases, "j-mini", false), None);
        assert_eq!(mcp.job_host("j-lab"), Some(Some("lab".into())));
        assert_eq!(
            lease_host(&mcp.leases, "j-lab", false),
            Some(Some("lab".into()))
        );
    }

    /// A TTL lease is forgotten some minutes after it ends, unless a renew
    /// through MCP moved its end; a connection lease never ends this way
    /// (#172).
    #[test]
    fn ttl_leases_are_forgotten_once_they_end() {
        let ttl = |id: &str, end: &str| json!({ "lease": { "id": id, "holder": { "kind": "ttl" }, "expires_at": end } });
        let leases = Mutex::new(Vec::new());
        let gone = "2020-01-01T00:00:00Z";
        let later = (Utc::now() + chrono::TimeDelta::hours(2)).to_rfc3339();
        track_lease(&leases, "pool.get", &ttl("old", gone), Some("mini"));
        track_lease(&leases, "pool.get", &ttl("new", &later), Some("mini"));
        track_lease(
            &leases,
            "pool.get",
            &leased("conn", "connection"),
            Some("mini"),
        );
        // In its grace period: still the connection's.
        let mut graced = leased("graced", "connection");
        graced["lease"]["expires_at"] = json!(gone);
        track_lease(&leases, "simulator.lease", &graced, None);
        assert_eq!(lease_host(&leases, "old", false), None, "ended");
        assert_eq!(lease_host(&leases, "new", false), Some(Some("mini".into())));
        assert_eq!(
            lease_host(&leases, "conn", false),
            Some(Some("mini".into()))
        );
        assert_eq!(lease_host(&leases, "graced", true), Some(None));

        // A renew that ended it at once (another host's lease of the same
        // id is left alone), then one that gives it time again.
        track_lease(
            &leases,
            "pool.renew",
            &ttl("new", gone)["lease"],
            Some("lab"),
        );
        assert_eq!(lease_host(&leases, "new", false), Some(Some("mini".into())));
        track_lease(
            &leases,
            "pool.renew",
            &ttl("new", gone)["lease"],
            Some("mini"),
        );
        assert_eq!(lease_host(&leases, "new", false), None);
        assert_eq!(held(&leases).len(), 2, "conn and graced");
    }

    /// Ended jobs are forgotten a day after they ended, and the oldest go
    /// first past [`ENDED_MAX`]; running jobs stay (#172).
    #[test]
    fn ended_jobs_are_pruned() {
        let now = Instant::now();
        let job = |ended: Option<Instant>| PendingJob {
            host: None,
            reconnects: 0,
            files: Prepared::default(),
            ended,
        };
        let mut jobs = HashMap::new();
        jobs.insert("running".to_owned(), job(None));
        jobs.insert("ended".to_owned(), job(Some(now)));
        prune(&mut jobs, now + ENDED_KEPT / 2);
        assert_eq!(jobs.len(), 2);
        prune(&mut jobs, now + ENDED_KEPT);
        assert!(jobs.contains_key("running") && !jobs.contains_key("ended"));

        for i in 0..ENDED_MAX + 5 {
            let at = now + Duration::from_secs(i as u64);
            jobs.insert(format!("j{i}"), job(Some(at)));
        }
        prune(&mut jobs, now + Duration::from_secs(3600));
        assert_eq!(jobs.len(), ENDED_MAX + 1, "the running one and 200 ended");
        assert!(jobs.contains_key("running"));
        assert!(
            !jobs.contains_key("j4") && jobs.contains_key("j5"),
            "oldest first"
        );
    }

    /// A job `command_run` leaves running is recorded with its host, and
    /// noted as ended by its follower; it then stays until pruned (#172).
    #[tokio::test]
    async fn a_pending_job_is_noted_when_it_ends() {
        let tmp = tempfile::tempdir().unwrap();
        let d = jidr_daemon::testing::TestDaemon::start(tmp.path())
            .await
            .unwrap();
        let client = Client::connect(&d.paths.endpoint(), "mcp").await.unwrap();
        let mcp = JidrMcp::new(client, McpOptions::default());
        let run = |args: Value| mcp.dispatch("command_run", args.as_object().cloned());
        run(json!({ "command": "device.create", "params": { "name": "Bot", "image": "35" } }))
            .await
            .unwrap();
        let gate = d.backend.gate_starts();
        let r = run(
            json!({ "command": "device.start", "params": { "device": "Bot" }, "timeout_s": 1 }),
        )
        .await
        .unwrap();
        let v: Value = match &r.content[..] {
            [ContentBlock::Text(t)] => serde_json::from_str(&t.text).unwrap(),
            other => panic!("{other:?}"),
        };
        assert_eq!(v["pending"], true, "{v}");
        let job = v["job"]["id"].as_str().unwrap().to_owned();
        assert_eq!(mcp.job_host(&job), Some(None), "this machine's");

        assert!(pending(&mcp.jobs)[&job].ended.is_none());

        gate.add_permits(1);
        tokio::time::timeout(Duration::from_secs(30), async {
            while pending(&mcp.jobs)[&job].ended.is_none() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the job noted as ended");
        assert_eq!(mcp.job_host(&job), Some(None), "still routed");
    }

    #[test]
    fn udids_route_to_simulators() {
        assert!(looks_like_udid("5CB58484-F3D8-4482-A8CA-6A979D33FB66"));
        assert!(!looks_like_udid("emulator-5554"));
        assert!(!looks_like_udid("Pixel 8"));
    }

    fn leased(id: &str, kind: &str) -> Value {
        json!({ "lease": { "id": id, "holder": { "kind": kind } } })
    }

    /// Leases are recorded and released per host (D58): a release on one
    /// host never forgets another host's lease with the same id.
    #[test]
    fn leases_on_host_are_tracked_per_host() {
        let leases = Mutex::new(Vec::new());
        track_lease(
            &leases,
            "pool.get",
            &leased("a", "connection"),
            Some("mini"),
        );
        track_lease(&leases, "pool.get", &leased("b", "connection"), Some("lab"));
        track_lease(&leases, "pool.get", &leased("c", "ttl"), None);
        track_lease(&leases, "simulator.lease", &leased("a", "connection"), None);
        assert_eq!(lease_host(&leases, "a", false), Some(Some("mini".into())));
        assert_eq!(lease_host(&leases, "a", true), Some(None));
        assert_eq!(
            lease_host(&leases, "c", false),
            Some(None),
            "a TTL lease too"
        );
        assert_eq!(lease_host(&leases, "z", false), None);
        assert!(!held(&leases)[2].connection);

        // Released on lab: mini's "a" stays.
        track_lease(
            &leases,
            "pool.release",
            &json!({ "released": "a" }),
            Some("lab"),
        );
        assert_eq!(lease_host(&leases, "a", false), Some(Some("mini".into())));
        // By device on mini: the result names the lease, so it's forgotten.
        let by_device = json!({ "released": "a", "device": "x", "name": "Base-1" });
        track_lease(&leases, "pool.release", &by_device, Some("mini"));
        assert_eq!(lease_host(&leases, "a", false), None);
        assert_eq!(
            lease_host(&leases, "a", true),
            Some(None),
            "the simulator's stays"
        );
        assert_eq!(lease_host(&leases, "b", false), Some(Some("lab".into())));
    }

    #[test]
    fn lease_results_say_where_the_device_is() {
        let got = json!({ "lease": {}, "device": { "name": "Base-1" }, "serial": "emulator-5554",
            "connect": { "grpc_port": 8554 } });
        let v = placed(got.clone(), Some("mini"), "/device/name");
        assert_eq!(
            (&v["host"], &v["device_ref"]),
            (&json!("mini"), &json!("mini/Base-1"))
        );
        assert!(v.get("connect").is_none(), "{v}");
        let v = placed(got, None, "/device/name");
        assert_eq!(
            (&v["host"], &v["device_ref"]),
            (&Value::Null, &json!("Base-1"))
        );
        let v = placed(json!({ "udid": "U" }), Some("mini"), "/udid");
        assert_eq!(v["device_ref"], "mini/U");
        let pending = json!({ "job": {}, "pending": true, "host": "mini" });
        assert_eq!(placed(pending.clone(), Some("mini"), "/udid"), pending);
    }

    fn cand(host: &str, free: u64, need: Option<u64>) -> Candidate {
        Candidate {
            host: Some(host.to_owned()),
            free_mb: Some(free),
            need_mb: need,
            skipped: None,
        }
    }

    /// `host: "any"` tries a second host only when it fits too.
    #[test]
    fn placement_tries_a_second_host_only_when_it_fits() {
        let host = |c: Option<&Candidate>| c.and_then(|c| c.host.clone());
        let both = [
            cand("lab", 8000, Some(4096)),
            cand("mini", 20000, Some(4096)),
        ];
        let (first, next) = attempts(&both).unwrap();
        assert_eq!(
            (host(Some(first)), host(next)),
            (Some("mini".into()), Some("lab".into()))
        );

        let one = [
            cand("lab", 1000, Some(4096)),
            cand("mini", 20000, Some(4096)),
        ];
        let (first, next) = attempts(&one).unwrap();
        assert_eq!((host(Some(first)), next), (Some("mini".into()), None));

        let none = [
            cand("lab", 1000, Some(4096)),
            cand("mini", 2000, Some(4096)),
        ];
        let (first, next) = attempts(&none).unwrap();
        assert_eq!((host(Some(first)), next), (Some("mini".into()), None));

        let old = [cand("mini", 20000, Some(4096)), cand("old", 90000, None)];
        assert_eq!(
            attempts(&old).unwrap().1,
            None,
            "an unknown need isn't a fit"
        );

        let mut down = cand("mini", 20000, Some(4096));
        down.skipped = Some(UNREACHABLE.into());
        assert!(attempts(&[down]).is_none());
    }

    #[test]
    fn unbooted_simulators_are_recognised() {
        let e = JidrError::not_found("x isn't booted")
            .with_data(json!({ "udid": "A", "state": "shutdown" }));
        assert!(sim_not_booted(&e));
        assert!(!sim_not_booted(&JidrError::not_found("no simulator")));
    }
}
