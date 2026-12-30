//! The hosts one MCP server serves (D58): this machine and every host in
//! `hosts.json`, each connected on first use, or only X under `--host X`.
//!
//! A device name routes by its `host/` prefix (`Hosts::resolve`): `mini/Pixel`
//! goes to `mini` as `Pixel`, any other name stays on this machine (or on X).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_client::resolve::Resolved;
use jidr_client::ssh::SshOptions;
use jidr_core::{JidrError, JidrPaths, JidrResult};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

/// The client name MCP gives the connections it opens.
const CLIENT_NAME: &str = "mcp";

/// Told about a saved host's client once, right after its first connect
/// (MCP starts the host's lease renewal there).
pub type OnConnect = Box<dyn Fn(&str, &Arc<Client>) + Send + Sync>;

/// Told about a saved host whose client was dropped because the host is gone
/// from `hosts.json` or has another URL now (MCP forgets what it knew about
/// the old server there).
pub type OnDrop = Box<dyn Fn(&str) + Send + Sync>;

/// The clients one MCP server calls, by host.
pub struct Targets {
    /// This machine's client: where plain names and the machine-wide tools
    /// go. `None` under `--host X`. [`Targets::single`] puts its one client
    /// here.
    local: Option<Arc<Client>>,
    /// `--host X`: the only host served.
    only: Option<String>,
    /// The saved hosts; `None` for [`Targets::single`], which never reads
    /// `hosts.json`.
    saved: Option<Saved>,
    /// Called with each saved host's client when its cell is first filled
    /// by a connect (not for X's, which [`Targets::only`] is given).
    on_connect: Option<OnConnect>,
    /// Called with each saved host whose cell [`reload`](Self::reload)
    /// dropped.
    on_drop: Option<OnDrop>,
}

struct Saved {
    paths: JidrPaths,
    ssh: SshOptions,
    /// The last copy of `hosts.json` that loaded; `None` until a name first
    /// needs it (or while the file has never loaded).
    hosts: Mutex<Option<Hosts>>,
    /// One cell per saved host. The mutex is held only to get, insert or
    /// drop a cell, never across a connect; racing calls share the cell's
    /// one connect, and a failed connect leaves it empty, so the next call
    /// retries.
    remote: Mutex<HashMap<String, Cell>>,
}

/// A saved host's client, connected on first use.
struct Cell {
    /// The URL `hosts.json` gave the host when the cell was made: a cell
    /// whose host is gone from the file, or has another URL now, is dropped.
    /// `None` for X under `--host X`, which is never dropped.
    url: Option<String>,
    client: Arc<OnceCell<Arc<Client>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl std::fmt::Debug for Targets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Targets")
            .field("local", &self.local.is_some())
            .field("only", &self.only)
            .finish_non_exhaustive()
    }
}

impl Targets {
    /// Serves `client` alone with no saved hosts: every name goes to it as
    /// given, a `host/` prefix included (MCP before D58).
    pub fn single(client: Client) -> Self {
        Self {
            local: Some(Arc::new(client)),
            only: None,
            saved: None,
            on_connect: None,
            on_drop: None,
        }
    }

    /// This machine (`local`) and every host saved in `paths`' `hosts.json`,
    /// each connected with `ssh` on first use.
    pub fn all(local: Client, paths: JidrPaths, ssh: SshOptions) -> Self {
        Self {
            local: Some(Arc::new(local)),
            only: None,
            saved: Some(Saved::new(paths, ssh)),
            on_connect: None,
            on_drop: None,
        }
    }

    /// Only the saved host `host` (`jidr mcp --host X`), through `client`,
    /// already connected to it.
    pub fn only(host: &str, client: Client, paths: JidrPaths) -> Self {
        let saved = Saved::new(paths, SshOptions::default());
        lock(&saved.remote).insert(
            host.to_owned(),
            Cell {
                url: None,
                client: Arc::new(OnceCell::new_with(Some(Arc::new(client)))),
            },
        );
        Self {
            local: None,
            only: Some(host.to_owned()),
            saved: Some(saved),
            on_connect: None,
            on_drop: None,
        }
    }

    /// Calls `f` with each saved host's client right after its first
    /// connect, once per host.
    pub(crate) fn on_connect(&mut self, f: OnConnect) {
        self.on_connect = Some(f);
    }

    /// Calls `f` with each saved host whose client is dropped because the
    /// host was removed from `hosts.json` or re-pointed ([`reload`](Self::reload)).
    pub(crate) fn on_drop(&mut self, f: OnDrop) {
        self.on_drop = Some(f);
    }

    /// Where `device` goes: `(host, name)` with the `host/` prefix removed;
    /// `host: None` is this machine. Under `--host X` every name goes to X,
    /// and a prefix naming another saved host is `usage`. A name with a `/`
    /// reads `hosts.json` again ([`reload`](Self::reload)), so a host saved
    /// while MCP runs is reached and one removed is not; a file that fails
    /// to load fails this call. A name with a `:` and no `/` is checked
    /// against the copy held (read once when there is none): `mini:x` is
    /// `usage` only when that copy knows `mini`, and a file that fails to
    /// load never fails such a name (an adb-over-Wi-Fi serial is local).
    pub fn route(&self, device: &str) -> JidrResult<(Option<String>, String)> {
        let plain = (self.only.clone(), device.to_owned());
        let Some(saved) = &self.saved else {
            return Ok(plain);
        };
        // Only a `/` or a `:` can name a host: other names never read the file.
        let hosts = if device.contains('/') {
            self.reload(saved)?
        } else if device.contains(':') {
            let held = lock(&saved.hosts).clone();
            match held.map_or_else(|| self.reload(saved), Ok) {
                Ok(hosts) => hosts,
                Err(_) => return Ok(plain),
            }
        } else {
            return Ok(plain);
        };
        match hosts.resolve(device)? {
            Resolved::Local(name) => Ok((self.only.clone(), name.to_owned())),
            Resolved::Remote { host, device } => match &self.only {
                Some(only) if *only != host.name => Err(serves_only(only)),
                _ => Ok((Some(host.name.clone()), device.to_owned())),
            },
        }
    }

    /// The client of `host`, connecting on first use; `None` is this
    /// machine (X under `--host X`).
    pub async fn client(&self, host: Option<&str>) -> JidrResult<Arc<Client>> {
        let host = match (host, &self.local) {
            (None, Some(local)) => return Ok(local.clone()),
            (None, None) => self.only.as_deref().unwrap_or_default(),
            (Some(h), _) => h,
        };
        if let Some(only) = &self.only
            && only != host
        {
            return Err(serves_only(only));
        }
        let Some(saved) = &self.saved else {
            return Err(JidrError::not_found(format!("no host named '{host}'")));
        };
        // X's cell is filled from the start. Any other host is looked up in
        // `hosts.json` as it is now, and gets a cell only when it is saved.
        let only = match self.only.as_deref() {
            Some(only) if only == host => lock(&saved.remote).get(host).map(|c| c.client.clone()),
            _ => None,
        };
        let cell = match only {
            Some(cell) => cell,
            None => {
                let hosts = self.reload(saved)?;
                let url = hosts
                    .get(host)
                    .ok_or_else(|| JidrError::not_found(format!("no host named '{host}'")))?
                    .url
                    .clone();
                lock(&saved.remote)
                    .entry(host.to_owned())
                    .or_insert_with(|| Cell {
                        url: Some(url),
                        client: Arc::default(),
                    })
                    .client
                    .clone()
            }
        };
        cell.get_or_try_init(|| async {
            let client = Arc::new(
                Client::connect_host_with(&saved.paths, host, CLIENT_NAME, &saved.ssh).await?,
            );
            if let Some(f) = &self.on_connect {
                f(host, &client);
            }
            Ok(client)
        })
        .await
        .cloned()
    }

    /// [`client`](Self::client) with the connect in a task of its own: a
    /// caller that stops waiting (a timeout) leaves the connect to finish
    /// and fill the host's cell for the next call, instead of killing its
    /// `ssh` half way.
    pub async fn client_detached(self: &Arc<Self>, host: Option<&str>) -> JidrResult<Arc<Client>> {
        let targets = self.clone();
        let host = host.map(str::to_owned);
        tokio::spawn(async move { targets.client(host.as_deref()).await })
            .await
            .map_err(|e| JidrError::unexpected(format!("connecting the host failed: {e}")))?
    }

    /// Reads `hosts.json` again and keeps the copy. A saved host that is
    /// gone from it, or whose URL changed, loses its client: the cell is
    /// dropped (its `ssh` and lease watcher end once no call uses it), so
    /// routing, [`served`](Self::served) and the next connect follow the
    /// file, and [`on_drop`](Self::on_drop) is told. X under `--host X`
    /// keeps its client.
    fn reload(&self, saved: &Saved) -> JidrResult<Hosts> {
        let hosts = Hosts::load(&saved.paths)?;
        let mut dropped = Vec::new();
        lock(&saved.remote).retain(|name, cell| {
            let keep = match &cell.url {
                None => true,
                Some(url) => hosts.get(name).is_some_and(|h| h.url == *url),
            };
            if !keep {
                dropped.push(name.clone());
            }
            keep
        });
        *lock(&saved.hosts) = Some(hosts.clone());
        if let Some(f) = &self.on_drop {
            for name in &dropped {
                f(name);
            }
        }
        Ok(hosts)
    }

    /// Saved hosts only, no local client: routing and the host maps need no
    /// connection.
    #[cfg(test)]
    pub(crate) fn saved_only(paths: JidrPaths, only: Option<&str>) -> Self {
        Self {
            local: None,
            only: only.map(str::to_owned),
            saved: Some(Saved::new(paths, SshOptions::default())),
            on_connect: None,
            on_drop: None,
        }
    }

    /// Gives saved host `host` a cell under its URL in `hosts.json`, as its
    /// first [`client`](Self::client) call does, without connecting.
    #[cfg(test)]
    pub(crate) fn open_cell(&self, host: &str) {
        let Some(saved) = &self.saved else { return };
        let Ok(hosts) = self.reload(saved) else {
            return;
        };
        let Some(h) = hosts.get(host) else { return };
        lock(&saved.remote).insert(
            host.to_owned(),
            Cell {
                url: Some(h.url.clone()),
                client: Arc::default(),
            },
        );
    }

    /// The client that holds this session's leases and runs the
    /// machine-wide tools: this machine's, or X's under `--host X`.
    pub fn home(&self) -> Option<Arc<Client>> {
        if let Some(local) = &self.local {
            return Some(local.clone());
        }
        let only = self.only.as_deref()?;
        let saved = self.saved.as_ref()?;
        lock(&saved.remote).get(only)?.client.get().cloned()
    }

    /// The saved host the home client reaches: X under `--host X`, `None`
    /// when home is this machine.
    pub fn home_host(&self) -> Option<&str> {
        self.only.as_deref()
    }

    /// The host a tool's `host` param names: `None` when it isn't given is
    /// home ([`home_host`](Self::home_host)); `"local"` is this machine
    /// (`None`; `usage` under `--host X`); a saved host's name is that host.
    /// `"any"` is `usage`: only `pool_get` and `simulator_lease` place.
    /// Both words are matched ignoring ASCII case, as `jidr remote add`
    /// reserves them.
    pub fn host_param(&self, host: Option<&str>) -> JidrResult<Option<String>> {
        match host {
            None => Ok(self.only.clone()),
            Some(h) if h.eq_ignore_ascii_case("any") => Err(JidrError::usage(
                "host \"any\" only places pool_get and simulator_lease; name a saved host, or \"local\" for this machine",
            )),
            Some(h) if h.eq_ignore_ascii_case("local") => match &self.only {
                Some(only) => Err(serves_only(only)),
                None => Ok(None),
            },
            Some(h) => Ok(Some(h.to_owned())),
        }
    }

    /// Whether `name` is a host in `hosts.json`, served or not.
    pub fn is_saved(&self, name: &str) -> bool {
        self.saved
            .as_ref()
            .and_then(|s| self.reload(s).ok())
            .is_some_and(|hosts| hosts.get(name).is_some())
    }

    /// Whether this server serves this machine: not under `--host X`.
    pub fn serves_this_machine(&self) -> bool {
        self.local.is_some()
    }

    /// The saved hosts this server serves, by name: X under `--host X`, else
    /// every host in `hosts.json`, read again ([`reload`](Self::reload)) so
    /// a host saved while MCP runs is in and one removed is out; none for
    /// [`Targets::single`]. Never connects.
    pub fn served(&self) -> JidrResult<Vec<String>> {
        if let Some(only) = &self.only {
            return Ok(vec![only.clone()]);
        }
        let Some(saved) = &self.saved else {
            return Ok(Vec::new());
        };
        let hosts = self.reload(saved)?;
        Ok(hosts.list().iter().map(|h| h.name.clone()).collect())
    }

    /// The saved hosts that have a client (connected once), by name, whether
    /// or not the link is up now; under `--host X`, X. `hosts.json` is read
    /// again first ([`reload`](Self::reload)), so a host removed from it is
    /// left out; a file that fails to load leaves the clients as they are.
    /// Never connects.
    pub fn opened(&self) -> Vec<(String, Arc<Client>)> {
        let Some(saved) = &self.saved else {
            return Vec::new();
        };
        if let Err(e) = self.reload(saved) {
            tracing::debug!("hosts.json not read again: {e}");
        }
        let mut opened: Vec<(String, Arc<Client>)> = lock(&saved.remote)
            .iter()
            .filter_map(|(name, cell)| Some((name.clone(), cell.client.get()?.clone())))
            .collect();
        opened.sort_by(|a, b| a.0.cmp(&b.0));
        opened
    }

    /// Whether `host` (`None`: this machine) has a client whose connection
    /// is up now. A host never connected is not.
    pub fn connected(&self, host: Option<&str>) -> bool {
        let client = match host {
            None => self.home(),
            Some(h) => self
                .saved
                .as_ref()
                .and_then(|s| lock(&s.remote).get(h)?.client.get().cloned()),
        };
        client.is_some_and(|c| c.is_connected())
    }
}

impl Saved {
    fn new(paths: JidrPaths, ssh: SshOptions) -> Self {
        Self {
            paths,
            ssh,
            hosts: Mutex::new(None),
            remote: Mutex::new(HashMap::new()),
        }
    }
}

/// Whether a tool's `host` param asks MCP to pick the host (`"any"`,
/// ignoring ASCII case, like [`Targets::host_param`]).
pub fn is_any(host: Option<&str>) -> bool {
    host.is_some_and(|h| h.eq_ignore_ascii_case("any"))
}

/// A host other than X named under `--host X`.
fn serves_only(only: &str) -> JidrError {
    JidrError::usage(format!(
        "this MCP server serves only {only}; start `jidr mcp` without --host for every host"
    ))
}

/// `e` with `data.host`, so the agent knows which host answered. An existing
/// `data.host` (an `ssh` error has one) is kept; a `data` that isn't an
/// object is left as it is.
pub fn on_host(mut e: JidrError, host: &str) -> JidrError {
    match &mut e.data {
        None => e.data = Some(json!({ "host": host })),
        Some(Value::Object(o)) => {
            o.entry("host").or_insert_with(|| json!(host));
        }
        Some(_) => {}
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_say_which_host() {
        let e = on_host(JidrError::not_found("no device"), "mini");
        assert_eq!(e.data, Some(json!({ "host": "mini" })));
        let e = on_host(
            JidrError::unexpected("x").with_data(json!({ "ssh": "auth" })),
            "mini",
        );
        assert_eq!(e.data, Some(json!({ "ssh": "auth", "host": "mini" })));
        let e = on_host(
            JidrError::unexpected("x").with_data(json!({ "host": "lab" })),
            "mini",
        );
        assert_eq!(e.data, Some(json!({ "host": "lab" })), "kept");
    }

    fn saved(dir: &std::path::Path, names: &[&str]) -> JidrPaths {
        let paths = JidrPaths::under(dir);
        let mut hosts = Hosts::default();
        for n in names {
            hosts.add(n, &format!("ssh://me@{n}.test")).unwrap();
        }
        hosts.save(&paths).unwrap();
        paths
    }

    /// Routing never connects, so a `Targets` without a local client is
    /// enough: [`Targets::only`] needs one, so these use the saved hosts alone.
    fn targets(paths: JidrPaths, only: Option<&str>) -> Targets {
        Targets::saved_only(paths, only)
    }

    #[test]
    fn routes_names_by_their_host_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = saved(tmp.path(), &["mini", "lab"]);
        let t = targets(paths.clone(), None);
        let r = |d: &str| t.route(d);
        assert_eq!(r("Pixel").unwrap(), (None, "Pixel".into()));
        assert_eq!(
            r("mini/Pixel").unwrap(),
            (Some("mini".into()), "Pixel".into())
        );
        assert_eq!(r("lab/R5CT").unwrap(), (Some("lab".into()), "R5CT".into()));
        assert_eq!(r("nohost/x").unwrap(), (None, "nohost/x".into()));
        assert_eq!(r("10.0.0.5:5555").unwrap(), (None, "10.0.0.5:5555".into()));
        assert_eq!(
            r("mini:Pixel").unwrap_err().code,
            jidr_core::ErrorCode::Usage
        );

        // Saved later: found once its prefix isn't in the copy held.
        let mut hosts = Hosts::load(&paths).unwrap();
        hosts.add("late", "ssh://me@late.test").unwrap();
        hosts.save(&paths).unwrap();
        assert_eq!(r("late/x").unwrap(), (Some("late".into()), "x".into()));

        // Removed later: its prefix is a plain name again, although the copy
        // held knew it.
        let mut hosts = Hosts::load(&paths).unwrap();
        hosts.remove("lab").unwrap();
        hosts.save(&paths).unwrap();
        assert_eq!(r("lab/R5CT").unwrap(), (None, "lab/R5CT".into()));

        // A broken file fails the `/` names, which need it, not plain names
        // nor `:` names, which go by the copy held.
        std::fs::write(paths.hosts_file(), "{").unwrap();
        assert!(r("other/x").is_err());
        assert!(r("mini/Pixel").is_err());
        assert_eq!(r("Pixel").unwrap(), (None, "Pixel".into()));
        assert_eq!(r("10.0.0.5:5555").unwrap(), (None, "10.0.0.5:5555".into()));
        assert_eq!(
            r("mini:Pixel").unwrap_err().code,
            jidr_core::ErrorCode::Usage
        );
    }

    /// A `hosts.json` that never loaded fails no name with a `:` and no `/`:
    /// with no copy to go by, `mini:x` is a local name too.
    #[test]
    fn colon_names_never_fail_on_a_broken_file() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = saved(tmp.path(), &["mini"]);
        std::fs::write(paths.hosts_file(), "{").unwrap();
        let t = targets(paths, None);
        for name in ["10.0.0.5:5555", "mini:Pixel"] {
            assert_eq!(t.route(name).unwrap(), (None, name.into()), "{name}");
        }
        assert!(t.route("mini/Pixel").is_err());
    }

    /// A `host` that isn't a saved host is `not_found` and leaves no cell
    /// behind, so names an agent makes up don't grow the map.
    #[tokio::test]
    async fn unknown_hosts_get_no_cell() {
        let tmp = tempfile::tempdir().unwrap();
        let t = targets(saved(tmp.path(), &["mini"]), None);
        for name in ["nope", "other"] {
            let e = t.client(Some(name)).await.unwrap_err();
            assert_eq!(e.code, jidr_core::ErrorCode::NotFound, "{e:?}");
        }
        let cells = t.saved.as_ref().map(|s| lock(&s.remote).len());
        assert_eq!(cells, Some(0));
    }

    /// A saved host that is re-pointed or removed loses its cell, and
    /// `on_drop` hears of it once; a host whose URL is unchanged keeps it
    /// (#171).
    #[test]
    fn a_repointed_or_removed_host_is_reported_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = saved(tmp.path(), &["mini", "lab", "pi"]);
        let mut t = targets(paths.clone(), None);
        let dropped = Arc::new(Mutex::new(Vec::new()));
        let heard = dropped.clone();
        t.on_drop(Box::new(move |h| lock(&heard).push(h.to_owned())));
        for h in ["mini", "lab", "pi"] {
            t.open_cell(h);
        }
        let cells = |t: &Targets| {
            let mut c: Vec<String> = t
                .saved
                .as_ref()
                .map(|s| lock(&s.remote).keys().cloned().collect())
                .unwrap_or_default();
            c.sort();
            c
        };
        assert_eq!(cells(&t), ["lab", "mini", "pi"]);

        let mut hosts = Hosts::load(&paths).unwrap();
        hosts.remove("mini").unwrap();
        hosts.add("mini", "ssh://me@elsewhere.test").unwrap();
        hosts.save(&paths).unwrap();
        t.served().unwrap();
        assert_eq!(*lock(&dropped), ["mini"]);
        assert_eq!(cells(&t), ["lab", "pi"]);

        let mut hosts = Hosts::load(&paths).unwrap();
        hosts.remove("lab").unwrap();
        hosts.save(&paths).unwrap();
        t.served().unwrap();
        t.served().unwrap();
        assert_eq!(*lock(&dropped), ["mini", "lab"], "told once each");
        assert_eq!(cells(&t), ["pi"]);
    }

    #[test]
    fn routes_everything_to_the_only_host() {
        let tmp = tempfile::tempdir().unwrap();
        let t = targets(saved(tmp.path(), &["mini", "lab"]), Some("mini"));
        assert_eq!(
            t.route("Pixel").unwrap(),
            (Some("mini".into()), "Pixel".into())
        );
        assert_eq!(
            t.route("mini/Pixel").unwrap(),
            (Some("mini".into()), "Pixel".into())
        );
        let e = t.route("lab/Pixel").unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::Usage);
        assert!(e.message.contains("serves only mini"), "{e:?}");
    }

    #[test]
    fn host_params_name_this_machine_or_a_saved_host() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = saved(tmp.path(), &["mini", "lab"]);
        let all = targets(paths.clone(), None);
        assert_eq!(all.host_param(None).unwrap(), None);
        assert_eq!(all.host_param(Some("local")).unwrap(), None);
        assert_eq!(all.host_param(Some("Local")).unwrap(), None);
        assert_eq!(all.host_param(Some("mini")).unwrap(), Some("mini".into()));
        for any in ["any", "ANY"] {
            let e = all.host_param(Some(any)).unwrap_err();
            assert_eq!(e.code, jidr_core::ErrorCode::Usage);
            assert!(e.message.contains("pool_get"), "{e:?}");
        }

        assert!(is_any(Some("Any")) && !is_any(Some("mini")) && !is_any(None));

        let only = targets(paths, Some("mini"));
        assert_eq!(only.home_host(), Some("mini"));
        assert_eq!(only.host_param(None).unwrap(), Some("mini".into()));
        let e = only.host_param(Some("local")).unwrap_err();
        assert!(e.message.contains("serves only mini"), "{e:?}");
        assert!(only.opened().is_empty(), "nothing connected yet");
    }

    #[test]
    fn serves_every_saved_host_or_only_x() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = saved(tmp.path(), &["mini", "lab"]);
        let all = targets(paths.clone(), None);
        assert_eq!(all.served().unwrap(), ["mini", "lab"]);
        assert!(!all.serves_this_machine(), "no local client here");

        // Saved later: served at once.
        let mut hosts = Hosts::load(&paths).unwrap();
        hosts.add("late", "ssh://me@late.test").unwrap();
        hosts.save(&paths).unwrap();
        assert_eq!(all.served().unwrap(), ["mini", "lab", "late"]);

        assert_eq!(targets(paths, Some("mini")).served().unwrap(), ["mini"]);
    }
}
