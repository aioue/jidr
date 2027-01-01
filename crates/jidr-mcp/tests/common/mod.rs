//! An rmcp client talking to an in-process `JidrMcp` over a duplex pipe, and
//! [`hosts::MultiHost`]: daemons on several fake hosts.
#![allow(dead_code)]

use std::time::Instant;

use jidr_mcp::{JidrMcp, McpOptions, Targets};
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, Tool};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::Value;

pub struct Mcp {
    client: RunningService<RoleClient, ()>,
    _server: tokio::task::JoinHandle<()>,
    /// (tool, milliseconds) of every call, for the latency report.
    pub timings: std::sync::Mutex<Vec<(String, u128)>>,
}

impl Mcp {
    pub async fn connect(jidr: jidr_client::Client, opts: McpOptions) -> Self {
        Self::serve(JidrMcp::new(jidr, opts)).await
    }

    /// An MCP server over several hosts (D58).
    pub async fn connect_targets(targets: Targets, opts: McpOptions) -> Self {
        Self::serve(JidrMcp::with_targets(targets, opts)).await
    }

    async fn serve(mcp: JidrMcp) -> Self {
        let (server_io, client_io) = tokio::io::duplex(8 << 20);
        let server = tokio::spawn(async move {
            if let Ok(running) = mcp.serve(server_io).await {
                let _ = running.waiting().await;
            }
        });
        let client = ().serve(client_io).await.unwrap();
        Self {
            client,
            _server: server,
            timings: Default::default(),
        }
    }

    pub async fn tools(&self) -> Vec<Tool> {
        self.client.list_all_tools().await.unwrap()
    }

    /// Calls a tool; returns the result (errors are results with is_error).
    pub async fn call(&self, name: &str, args: Value) -> CallToolResult {
        let params = CallToolRequestParams::new(name.to_string())
            .with_arguments(args.as_object().cloned().unwrap_or_default());
        let t = Instant::now();
        let r = self.client.call_tool(params).await.unwrap();
        self.timings
            .lock()
            .unwrap()
            .push((name.to_string(), t.elapsed().as_millis()));
        r
    }

    /// A successful call's answer: structured where the tool has an output
    /// schema, else its text, which is JSON.
    pub async fn ok(&self, name: &str, args: Value) -> Value {
        let r = self.call(name, args.clone()).await;
        assert_ne!(r.is_error, Some(true), "{name} {args} failed: {}", text(&r));
        answer(&r)
    }

    /// A failed call's structured error `{code, message, data}`.
    pub async fn err(&self, name: &str, args: Value) -> Value {
        let r = self.call(name, args.clone()).await;
        assert_eq!(
            r.is_error,
            Some(true),
            "{name} {args} unexpectedly succeeded: {}",
            text(&r)
        );
        r.structured_content.clone().unwrap_or(Value::Null)
    }

    pub fn report(&self) {
        let t = self.timings.lock().unwrap();
        let mut by: std::collections::BTreeMap<&str, Vec<u128>> = Default::default();
        for (n, ms) in t.iter() {
            by.entry(n).or_default().push(*ms);
        }
        println!("MCP tool latency (ms), not gated:");
        for (n, mut v) in by {
            v.sort_unstable();
            println!(
                "  {n:<14} calls {:>3}  median {:>6}  max {:>6}",
                v.len(),
                v[v.len() / 2],
                v[v.len() - 1]
            );
        }
    }
}

/// What a successful call answered: its structured content, or its text as
/// JSON (a tool sends only one of them, or the same twice).
pub fn answer(r: &CallToolResult) -> Value {
    let text = serde_json::from_str(&text(r)).unwrap_or(Value::Null);
    match &r.structured_content {
        Some(v) => {
            assert_eq!(*v, text, "both say the same");
            v.clone()
        }
        None => text,
    }
}

/// All text content of a result.
pub fn text(r: &CallToolResult) -> String {
    r.content
        .iter()
        .filter_map(|c| match c {
            ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// This machine's daemon and named remote ones (D58), each a `TestDaemon`
/// with its own fake SDK (so its own fake `adb`) and RAM, behind one fake
/// `ssh` that picks the daemon by destination. Unix only: the fake `ssh`
/// bridges to a Unix socket.
#[cfg(unix)]
pub mod hosts {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use jidr_client::Client;
    use jidr_client::hosts::Hosts;
    use jidr_client::ssh::SshOptions;
    use jidr_core::rpc::{PROTOCOL_VERSION, Request, Response};
    use jidr_core::{Endpoint, JidrPaths, JidrResult};
    use jidr_daemon::testing::TestDaemon;
    use jidr_mcp::{McpOptions, Targets};
    use jidr_sdk::host::HostMemory;
    use jidr_testkit::{FakeSsh, install_fake_ssh_hosts};
    use jidr_tls::KeyPair;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    /// What `jidr daemon dial` sends first: marks the connection remote.
    pub const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

    /// How long a call waits for a broken connection to come back: short, so
    /// a call to a broken host fails quickly, long enough for a reconnect.
    pub const RECONNECT_WAIT: Duration = Duration::from_secs(3);

    /// One remote host to start.
    #[derive(Debug, Clone)]
    pub struct HostSpec {
        /// Its name in `hosts.json`; its URL is `ssh://me@<name>.test`.
        pub name: String,
        /// Its RAM (`TestDaemon::start_with_memory`, half of it available);
        /// `None`: `TestDaemon::start`'s 1 TB.
        pub total_mb: Option<u64>,
        /// Whether `hosts.json` lists it from the start ([`MultiHost::list`]
        /// adds it later).
        pub listed: bool,
        /// Whether its `ssh` fails from the start ([`MultiHost::break_host`]).
        pub broken: bool,
    }

    impl HostSpec {
        /// A listed, working host with 1 TB of RAM.
        pub fn new(name: &str) -> Self {
            Self {
                name: name.to_owned(),
                total_mb: None,
                listed: true,
                broken: false,
            }
        }

        pub fn memory(mut self, total_mb: u64) -> Self {
            self.total_mb = Some(total_mb);
            self
        }

        pub fn unlisted(mut self) -> Self {
            self.listed = false;
            self
        }

        pub fn broken(mut self) -> Self {
            self.broken = true;
            self
        }
    }

    /// A started remote host.
    #[derive(Debug)]
    pub struct RemoteHost {
        pub name: String,
        /// `me@<name>.test`, the `ssh` destination the fake matches on.
        pub destination: String,
        pub daemon: TestDaemon,
        /// The daemon's socket, which the fake `ssh` bridges to.
        pub socket: PathBuf,
        /// Creating it kills this host's running `ssh` (only that one); the
        /// fake removes it, so the reconnect works again.
        pub stop_file: PathBuf,
    }

    /// The daemons, the client's folder and the fake `ssh` to reach them.
    #[derive(Debug)]
    pub struct MultiHost {
        /// This machine's daemon.
        pub local: TestDaemon,
        pub remotes: Vec<RemoteHost>,
        /// The client's own folder: its `hosts.json` lists the remotes.
        pub paths: JidrPaths,
        /// The fake `ssh`, already in `opts.program`.
        pub ssh: PathBuf,
        /// Short reconnect backoff and [`RECONNECT_WAIT`].
        pub opts: SshOptions,
        broken: Mutex<BTreeSet<String>>,
    }

    impl MultiHost {
        /// Starts this machine's daemon (`local_mb` of RAM, else 1 TB) and
        /// one per spec, all under `root`, and installs the fake `ssh`.
        pub async fn start(root: &Path, local_mb: Option<u64>, remotes: Vec<HostSpec>) -> Self {
            let local = start_daemon(&root.join("local"), local_mb).await;
            let paths = JidrPaths::under(root.join("client"));
            let mut hosts = Hosts::default();
            let mut started = Vec::new();
            let mut broken = BTreeSet::new();
            for spec in remotes {
                let daemon = start_daemon(&root.join(&spec.name), spec.total_mb).await;
                let Endpoint::Unix(socket) = daemon.paths.endpoint() else {
                    panic!("a Unix socket");
                };
                let destination = format!("me@{}.test", spec.name);
                if spec.listed {
                    hosts
                        .add(&spec.name, &format!("ssh://{destination}"))
                        .unwrap();
                }
                if spec.broken {
                    broken.insert(spec.name.clone());
                }
                started.push(RemoteHost {
                    stop_file: root.join(format!("stop-{}", spec.name)),
                    name: spec.name,
                    destination,
                    daemon,
                    socket,
                });
            }
            hosts.save(&paths).unwrap();
            let ssh = root.join("bin").join("ssh");
            let opts = SshOptions {
                program: Some(ssh.clone()),
                reconnect_start: Some(Duration::from_millis(50)),
                reconnect_max: Some(Duration::from_millis(200)),
                reconnect_wait: Some(RECONNECT_WAIT),
            };
            let multi = Self {
                local,
                remotes: started,
                paths,
                ssh,
                opts,
                broken: Mutex::new(broken),
            };
            multi.install_ssh();
            multi
        }

        /// The remote host `name`.
        pub fn remote(&self, name: &str) -> &RemoteHost {
            self.remotes
                .iter()
                .find(|r| r.name == name)
                .unwrap_or_else(|| panic!("no remote host {name}"))
        }

        /// The daemon of `host`; `None` is this machine.
        pub fn daemon(&self, host: Option<&str>) -> &TestDaemon {
            host.map_or(&self.local, |h| &self.remote(h).daemon)
        }

        /// A client of host `name` through the fake `ssh`.
        pub async fn connect(&self, name: &str, client: &str) -> JidrResult<Client> {
            Client::connect_host_with(&self.paths, name, client, &self.opts).await
        }

        /// What `jidr mcp` serves: this machine and every saved host.
        pub async fn targets(&self) -> Targets {
            let local = Client::connect(&self.local.paths.endpoint(), "mcp")
                .await
                .unwrap();
            Targets::all(local, self.paths.clone(), self.opts.clone())
        }

        /// What `jidr mcp --host <name>` serves.
        pub async fn only(&self, name: &str) -> Targets {
            let client = self.connect(name, "mcp").await.unwrap();
            Targets::only(name, client, self.paths.clone())
        }

        /// An MCP server over [`targets`](Self::targets).
        pub async fn mcp(&self) -> super::Mcp {
            super::Mcp::connect_targets(self.targets().await, McpOptions::default()).await
        }

        /// Kills the running `ssh` of `name` only (its stop file).
        pub fn kill_ssh(&self, name: &str) {
            std::fs::write(&self.remote(name).stop_file, b"").unwrap();
        }

        /// Makes every later `ssh` to `name` fail like an unreachable host
        /// (exit 255). A running one keeps going: [`kill_ssh`](Self::kill_ssh)
        /// it too to break a connected client.
        pub fn break_host(&self, name: &str) {
            self.remote(name);
            self.broken.lock().unwrap().insert(name.to_owned());
            self.install_ssh();
        }

        /// Undoes [`break_host`](Self::break_host).
        pub fn mend_host(&self, name: &str) {
            self.broken.lock().unwrap().remove(name);
            self.install_ssh();
        }

        /// Adds an unlisted host to `hosts.json` (a host saved while a
        /// client runs).
        pub fn list(&self, name: &str) {
            let r = self.remote(name);
            let mut hosts = Hosts::load(&self.paths).unwrap();
            hosts
                .add(name, &format!("ssh://{}", r.destination))
                .unwrap();
            hosts.save(&self.paths).unwrap();
        }

        /// Stops every daemon.
        pub async fn stop(self) {
            self.local.stop().await;
            for r in self.remotes {
                r.daemon.stop().await;
            }
        }

        /// (Re)writes the fake `ssh`'s rules: a bridge per working host, an
        /// exit 255 per broken one.
        fn install_ssh(&self) {
            let broken = self.broken.lock().unwrap().clone();
            let refused: Vec<String> = self
                .remotes
                .iter()
                .map(|r| {
                    format!(
                        "ssh: connect to host {}.test port 22: Connection refused\n",
                        r.name
                    )
                })
                .collect();
            let shapes: Vec<(&str, FakeSsh<'_>)> = self
                .remotes
                .iter()
                .zip(&refused)
                .map(|(r, stderr)| {
                    let shape = if broken.contains(&r.name) {
                        FakeSsh::Fail { stderr }
                    } else {
                        FakeSsh::Bridge {
                            socket: &r.socket,
                            first_line: Some(DIAL),
                            stop_file: Some(&r.stop_file),
                        }
                    };
                    (r.destination.as_str(), shape)
                })
                .collect();
            let dir = self.ssh.parent().unwrap();
            assert_eq!(install_fake_ssh_hosts(dir, &shapes).unwrap(), self.ssh);
        }
    }

    /// A saved `jidr://` host (D57): a TLS responder whose answers the test
    /// gives. `hello` is answered like a daemon of this release.
    #[derive(Debug)]
    pub struct TlsHost {
        calls: Arc<Mutex<Vec<(String, Value)>>>,
    }

    impl TlsHost {
        /// Starts it and saves it as `name` in `paths`' `hosts.json`.
        /// `answer` gives a method's result; `None` closes the connection
        /// instead of answering.
        pub async fn start(
            paths: &JidrPaths,
            name: &str,
            answer: impl Fn(&str, &Value) -> Option<Value> + Send + Sync + 'static,
        ) -> Self {
            let key = KeyPair::generate().unwrap();
            let acceptor = TlsAcceptor::from(jidr_tls::server_config(&key).unwrap());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("jidr://{}", listener.local_addr().unwrap());
            let mut hosts = Hosts::load(paths).unwrap();
            hosts.add_paired(name, &url, &key.pin()).unwrap();
            hosts.save(paths).unwrap();

            let calls = Arc::new(Mutex::new(Vec::new()));
            let seen = calls.clone();
            let answer = Arc::new(answer);
            // Ends with the test's runtime.
            tokio::spawn(async move {
                while let Ok((tcp, _)) = listener.accept().await {
                    let (acceptor, seen, answer) = (acceptor.clone(), seen.clone(), answer.clone());
                    tokio::spawn(async move {
                        let (r, mut w) = tokio::io::split(acceptor.accept(tcp).await.unwrap());
                        let mut lines = BufReader::new(r).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let req: Request = serde_json::from_str(&line).unwrap();
                            let result = if req.method == "hello" {
                                Some(json!({
                                    "version": jidr_client::VERSION,
                                    "protocol": PROTOCOL_VERSION,
                                    "pid": 1,
                                }))
                            } else {
                                let result = answer(&req.method, &req.params);
                                seen.lock().unwrap().push((req.method, req.params));
                                result
                            };
                            let Some(result) = result else { return };
                            let reply = Response::ok(req.id.unwrap(), result);
                            let line = serde_json::to_string(&reply).unwrap() + "\n";
                            if w.write_all(line.as_bytes()).await.is_err()
                                || w.flush().await.is_err()
                            {
                                return;
                            }
                        }
                    });
                }
            });
            Self { calls }
        }

        /// The params of each `method` call so far.
        pub fn calls(&self, method: &str) -> Vec<Value> {
            let calls = self.calls.lock().unwrap();
            calls
                .iter()
                .filter(|(m, _)| m == method)
                .map(|(_, params)| params.clone())
                .collect()
        }
    }

    async fn start_daemon(root: &Path, total_mb: Option<u64>) -> TestDaemon {
        match total_mb {
            Some(total_mb) => TestDaemon::start_with_memory(
                root,
                HostMemory {
                    total_mb,
                    available_mb: total_mb / 2,
                },
            )
            .await
            .unwrap(),
            None => TestDaemon::start(root).await.unwrap(),
        }
    }
}
