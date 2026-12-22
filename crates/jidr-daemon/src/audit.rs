//! The audit log of remote connections (D53): `<logs>/audit.log`, one JSON
//! object per line.
//!
//! A destructive command is a line of its own, written before it runs. Only
//! a sync's deletes in its own staging folder are grouped (#182), since a
//! removed folder can be thousands of them: the first is a line like any
//! other, those that follow within [`GROUP_FOR`] are counted, and one line
//! with the sync, a `count` and `since` then stands for them. It is written
//! early when the sync or its connection ends or the daemon stops.

use std::collections::HashMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use jidr_core::rpc::DialParams;
use jidr_tls::Pin;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::state::lock;

/// How long a sync's staging deletes are counted before their line is
/// written: at most two lines per sync in this time, however many deletes.
pub(crate) const GROUP_FOR: Duration = Duration::from_secs(60);

/// Appends audit lines. A failed write is logged, never fatal.
#[derive(Debug)]
pub struct AuditLog {
    path: PathBuf,
    groups: Mutex<Groups>,
}

/// The staging deletes being counted.
#[derive(Debug, Default)]
struct Groups {
    /// By sync id; a sync belongs to one connection.
    open: HashMap<Uuid, Group>,
    /// The daemon is stopping: nothing would write a new group's line.
    closed: bool,
}

/// Deletes that have no line yet, after one that has.
#[derive(Debug)]
struct Group {
    conn: u64,
    remote: Arc<RemoteConn>,
    method: String,
    count: u64,
    /// When the first counted one came.
    since: Option<DateTime<Utc>>,
}

/// How a remote connection reached the daemon.
#[derive(Debug)]
pub(crate) enum Origin {
    /// Bridged by `jidr daemon dial` over `ssh`; the `dial` line's params.
    Ssh(DialParams),
    /// Accepted by the TLS listener (D57): the peer's address, its key's pin
    /// and, for a paired key, the client's name.
    Tls {
        peer: SocketAddr,
        pin: Pin,
        client: Option<String>,
    },
}

/// What the daemon knows about a remote connection: where it came from and,
/// after `hello`, what it calls itself.
#[derive(Debug)]
pub(crate) struct RemoteConn {
    pub(crate) origin: Origin,
    pub(crate) client: std::sync::OnceLock<String>,
}

impl RemoteConn {
    pub(crate) fn new(origin: Origin) -> Self {
        Self {
            origin,
            client: std::sync::OnceLock::new(),
        }
    }

    /// Who the client is, the same on each of its connections (a client
    /// that reconnects gets a new connection id): `tls:<pin>` for a TLS key,
    /// `ssh:<address>` for the client address `dial` reports
    /// (`SSH_CONNECTION`, else `SSH_CLIENT`), or `ssh` when it reports none
    /// (a `dial` run on the server itself). Every `ssh` key logs in as the
    /// server's one user and `dial` can't tell keys apart, so over ssh this
    /// is the client's address: clients behind one address are one client.
    pub(crate) fn identity(&self) -> String {
        match &self.origin {
            Origin::Tls { pin, .. } => format!("tls:{pin}"),
            Origin::Ssh(dial) => {
                let address = [&dial.ssh_connection, &dial.ssh_client]
                    .into_iter()
                    .flatten()
                    .find_map(|v| v.split_whitespace().next());
                match address {
                    Some(a) => format!("ssh:{a}"),
                    None => "ssh".to_owned(),
                }
            }
        }
    }

    fn entry(&self, event: &str, conn: u64) -> Value {
        let mut entry = json!({
            "time": chrono::Utc::now().to_rfc3339(),
            "event": event,
            "connection": conn,
            "client": self.client.get(),
        });
        let Some(obj) = entry.as_object_mut() else {
            return entry;
        };
        match &self.origin {
            Origin::Ssh(dial) => {
                obj.insert("transport".into(), json!("ssh"));
                obj.insert("ssh_client".into(), json!(dial.ssh_client));
                obj.insert("ssh_connection".into(), json!(dial.ssh_connection));
            }
            Origin::Tls { peer, pin, client } => {
                obj.insert("transport".into(), json!("tls"));
                obj.insert("peer".into(), json!(peer.to_string()));
                obj.insert("pin".into(), json!(pin.to_string()));
                obj.insert("client_name".into(), json!(client));
            }
        }
        entry
    }
}

impl AuditLog {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            groups: Mutex::default(),
        }
    }

    /// A remote connection said `hello`.
    pub(crate) fn connection(&self, conn: u64, remote: &RemoteConn) {
        self.append(&remote.entry("connection", conn));
    }

    /// A remote connection runs a destructive command.
    pub(crate) fn command(&self, conn: u64, remote: &RemoteConn, method: &str) {
        let mut entry = remote.entry("command", conn);
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("method".into(), json!(method));
        }
        self.append(&entry);
    }

    /// A remote connection runs `method`, a delete in the staging folder of
    /// its own sync `sync`. `false` when the command got its own line (it is
    /// the first of a group, or the daemon is stopping), `true` when it was
    /// only counted.
    pub(crate) fn staging_delete(
        self: &Arc<Self>,
        conn: u64,
        remote: &Arc<RemoteConn>,
        method: &str,
        sync: Uuid,
    ) -> bool {
        let opened = {
            let mut groups = lock(&self.groups);
            if let Some(g) = groups.open.get_mut(&sync) {
                g.count += 1;
                g.since.get_or_insert_with(Utc::now);
                return true;
            }
            if !groups.closed {
                groups.open.insert(
                    sync,
                    Group {
                        conn,
                        remote: remote.clone(),
                        method: method.to_owned(),
                        count: 0,
                        since: None,
                    },
                );
            }
            !groups.closed
        };
        self.command(conn, remote, method);
        if opened {
            let log = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(GROUP_FOR).await;
                log.sync_ended(sync);
            });
        }
        false
    }

    /// Writes the line of sync `sync`'s counted deletes: it ended, or they
    /// were counted for [`GROUP_FOR`].
    pub(crate) fn sync_ended(&self, sync: Uuid) {
        self.close_groups(&mut lock(&self.groups), |id, _| *id == sync);
    }

    /// Connection `conn` closed: writes the lines of its counted deletes.
    pub(crate) fn connection_closed(&self, conn: u64) {
        self.close_groups(&mut lock(&self.groups), |_, g| g.conn == conn);
    }

    /// The daemon stops: writes every group's line. A delete still in flight
    /// gets its own line from now on.
    pub(crate) fn close(&self) {
        let mut groups = lock(&self.groups);
        groups.closed = true;
        self.close_groups(&mut groups, |_, _| true);
    }

    /// Ends the groups `which` picks. Their lines are written under the
    /// lock, so when [`AuditLog::close`] returns none is still to come.
    fn close_groups(&self, groups: &mut Groups, which: impl Fn(&Uuid, &Group) -> bool) {
        groups.open.retain(|sync, g| {
            if !which(sync, g) {
                return true;
            }
            if g.count > 0 {
                let mut entry = g.remote.entry("command", g.conn);
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("method".into(), json!(g.method));
                    obj.insert("sync".into(), json!(sync));
                    obj.insert("count".into(), json!(g.count));
                    obj.insert("since".into(), json!(g.since.map(|t| t.to_rfc3339())));
                }
                self.append(&entry);
            }
            false
        });
    }

    /// A remote connection opened a stream (a shell pipe runs any command
    /// on the device; a screen stream shows it).
    pub(crate) fn stream(
        &self,
        conn: u64,
        remote: &RemoteConn,
        kind: &str,
        target: &str,
        device: &str,
    ) {
        let mut entry = remote.entry("stream", conn);
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("kind".into(), json!(kind));
            obj.insert("target".into(), json!(target));
            obj.insert("device".into(), json!(device));
        }
        self.append(&entry);
    }

    /// An unpaired TLS key paired as `name` (D57); `remote` is the
    /// connection's new, paired origin.
    pub(crate) fn paired(&self, conn: u64, remote: &RemoteConn, name: &str) {
        let mut entry = remote.entry("paired", conn);
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("name".into(), json!(name));
        }
        self.append(&entry);
    }

    /// A `pair` with a wrong, used or expired secret (D57). The secret is
    /// never written.
    pub(crate) fn pair_failed(&self, conn: u64, remote: &RemoteConn) {
        self.append(&remote.entry("pair_failed", conn));
    }

    /// `server.revoke` removed the paired TLS client `name` (D57) and closed
    /// `closed` of its connections. Run on the server itself, so the line has
    /// no connection.
    pub(crate) fn revoked(&self, name: &str, pin: &str, closed: usize) {
        self.append(&json!({
            "time": chrono::Utc::now().to_rfc3339(),
            "event": "revoked",
            "name": name,
            "pin": pin,
            "closed": closed,
        }));
    }

    fn append(&self, entry: &Value) {
        let result = (|| {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut line = entry.to_string();
            line.push('\n');
            let mut opts = std::fs::OpenOptions::new();
            opts.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            opts.open(&self.path)?.write_all(line.as_bytes())
        })();
        if let Err(e) = result {
            tracing::warn!("{}: {e}", self.path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssh(client: Option<&str>, connection: Option<&str>) -> RemoteConn {
        RemoteConn::new(Origin::Ssh(DialParams {
            ssh_client: client.map(str::to_owned),
            ssh_connection: connection.map(str::to_owned),
        }))
    }

    /// ST-22: a reconnected client has the same identity; another key or
    /// address hasn't.
    #[test]
    fn identity_is_the_tls_key_or_the_ssh_address() {
        let a = ssh(Some("10.0.0.2 5000 22"), Some("10.0.0.2 5000 10.0.0.1 22"));
        let again = ssh(Some("10.0.0.2 6000 22"), Some("10.0.0.2 6000 10.0.0.1 22"));
        assert_eq!(a.identity(), "ssh:10.0.0.2");
        assert_eq!(a.identity(), again.identity());
        assert_eq!(
            ssh(Some("10.0.0.2 5000 22"), None).identity(),
            "ssh:10.0.0.2"
        );
        assert_eq!(ssh(Some("fe80::1 5000 22"), None).identity(), "ssh:fe80::1");
        assert_ne!(a.identity(), ssh(Some("10.0.0.3 5000 22"), None).identity());
        assert_eq!(ssh(None, None).identity(), "ssh");
        assert_eq!(ssh(Some(" "), None).identity(), "ssh");

        let tls = |key: &[u8], port: u16| {
            RemoteConn::new(Origin::Tls {
                peer: SocketAddr::from(([127, 0, 0, 1], port)),
                pin: Pin::of(key),
                client: Some("laptop".into()),
            })
        };
        let laptop = tls(b"laptop", 4000);
        assert_eq!(laptop.identity(), format!("tls:{}", Pin::of(b"laptop")));
        // Another connection of the same key, from another port.
        assert_eq!(laptop.identity(), tls(b"laptop", 4001).identity());
        // Another key, even under the same name.
        assert_ne!(laptop.identity(), tls(b"box", 4000).identity());
        assert_ne!(laptop.identity(), a.identity());
    }

    const DELETE: &str = "transfer.delete";

    fn log() -> (tempfile::TempDir, Arc<AuditLog>) {
        let tmp = tempfile::tempdir().unwrap();
        let log = Arc::new(AuditLog::new(tmp.path().join("audit.log")));
        (tmp, log)
    }

    /// Each line's `count` (0 for a line without one).
    fn counts(log: &AuditLog) -> Vec<u64> {
        std::fs::read_to_string(&log.path)
            .unwrap_or_default()
            .lines()
            .map(|l| {
                let line: Value = serde_json::from_str(l).unwrap();
                assert_eq!(line["event"], "command", "{line}");
                assert_eq!(line["method"], DELETE, "{line}");
                line["count"].as_u64().unwrap_or(0)
            })
            .collect()
    }

    /// #182: a steady trickle shows up every [`GROUP_FOR`], in at most two
    /// lines, and no delete is lost.
    #[tokio::test(start_paused = true)]
    async fn a_trickle_of_staging_deletes_is_written_within_a_bounded_time() {
        let (_tmp, log) = log();
        let remote = Arc::new(ssh(None, None));
        let sync = Uuid::new_v4();
        assert!(!log.staging_delete(1, &remote, DELETE, sync));
        // The first is there at once.
        assert_eq!(counts(&log), [0]);
        for _ in 0..9 {
            tokio::time::sleep(GROUP_FOR / 20).await;
            assert!(log.staging_delete(1, &remote, DELETE, sync));
        }
        assert_eq!(counts(&log), [0]);
        tokio::time::sleep(GROUP_FOR).await;
        assert_eq!(counts(&log), [0, 9]);
        // The next one starts over; alone, it leaves no second line.
        assert!(!log.staging_delete(1, &remote, DELETE, sync));
        tokio::time::sleep(GROUP_FOR * 2).await;
        assert_eq!(counts(&log), [0, 9, 0]);
    }

    /// #182: a group's line is written when its sync or connection ends, or
    /// the daemon stops; after that nothing is only counted.
    #[tokio::test(start_paused = true)]
    async fn an_open_group_is_written_when_its_sync_connection_or_daemon_ends() {
        let (_tmp, log) = log();
        let remote = Arc::new(ssh(None, None));
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for (conn, sync, n) in [(1, a, 2), (1, b, 3), (2, c, 4)] {
            for _ in 0..=n {
                log.staging_delete(conn, &remote, DELETE, sync);
            }
        }
        assert_eq!(counts(&log), [0, 0, 0]);
        log.sync_ended(a);
        assert_eq!(counts(&log), [0, 0, 0, 2]);
        log.connection_closed(1);
        assert_eq!(counts(&log), [0, 0, 0, 2, 3]);
        log.close();
        assert_eq!(counts(&log), [0, 0, 0, 2, 3, 4]);
        for _ in 0..2 {
            assert!(!log.staging_delete(2, &remote, DELETE, c));
        }
        assert_eq!(counts(&log), [0, 0, 0, 2, 3, 4, 0, 0]);
    }
}
