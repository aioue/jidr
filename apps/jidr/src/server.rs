//! `jidr server`: set up and check a computer that serves its devices to
//! remote hosts (D53). The report is built from commands the daemon already
//! has (`daemon.status`, `sdk.status`, `host.budget`, `simulator.runtimes`),
//! so it describes the daemon the client is connected to, here or on a
//! `--host`.

use std::ffi::{OsStr, OsString};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use jidr_client::Client;
use jidr_client::hosts::DEFAULT_TLS_PORT;
use jidr_core::{JidrError, JidrResult};
use serde::Serialize;
use serde_json::{Value, json};

use crate::output::{self, Out};

/// `jidr server status`: asks the daemon and puts the answers together.
pub async fn status(c: &Client) -> JidrResult<Value> {
    let daemon = c.call("daemon.status", json!({})).await?;
    let sdk = c.call("sdk.status", json!({})).await?;
    let budget = c.call("host.budget", json!({})).await?;
    // Xcode only matters on a Mac: simulators need its `simctl`.
    let xcode = if daemon["os"] == "macos" {
        Some(
            c.call("simulator.runtimes", json!({}))
                .await
                .map_err(|e| e.message),
        )
    } else {
        None
    };
    // Only a server daemon answers it on its own machine (D57): `null` over
    // `--host`, on a plain daemon, on Windows and on an older daemon.
    let paired = c
        .call("server.clients", json!({}))
        .await
        .ok()
        .and_then(|v| v.as_array().map(Vec::len));
    let mut r = report(&daemon, &sdk, &budget, xcode, paired);
    // A server daemon that isn't accepting may still be trying the address
    // in its `listen.json` (D57), as `jidr server listen` shows.
    r["listen_trying"] = if daemon["server"] == true && daemon["listen"].is_null() {
        c.call("server.listen", json!({}))
            .await
            .ok()
            .filter(|v| v["listening"] == false)
            .map_or(Value::Null, |v| v["addr"].clone())
    } else {
        Value::Null
    };
    Ok(r)
}

/// Puts the daemon's answers into the report. `xcode` is `None` off macOS,
/// else the result of `simulator.runtimes` or its error message.
/// `paired_clients` is how many TLS clients are paired, when known.
pub fn report(
    daemon: &Value,
    sdk: &Value,
    budget: &Value,
    xcode: Option<Result<Value, String>>,
    paired_clients: Option<usize>,
) -> Value {
    // A daemon from before D53 lacks `os` and `server`: both are unknown then.
    let older = daemon.get("os").is_none() || daemon.get("server").is_none();
    let hypervisor = json!({
        "kind": match daemon["os"].as_str() {
            Some("macos") => "hvf",
            Some("windows") => "whpx",
            Some(_) => "kvm",
            None => "unknown",
        },
        "ready": sdk["hypervisor"].as_bool().unwrap_or(false),
        "problem": sdk["hypervisor_problem"],
    });
    let xcode = match xcode {
        None => Value::Null,
        Some(Ok(runtimes)) => json!({
            "ready": true,
            "problem": null,
            "runtimes": runtimes.as_array().map_or(0, Vec::len),
        }),
        Some(Err(message)) => json!({ "ready": false, "problem": message, "runtimes": 0 }),
    };
    let mut r = json!({
        "daemon": {
            "version": daemon["version"],
            "pid": daemon["pid"],
            "uptime_s": daemon["uptime_s"],
            "socket": daemon["socket"],
            "os": daemon["os"],
        },
        "server": daemon["server"].as_bool().map_or(Value::Null, Value::Bool),
        "hypervisor": hypervisor,
        "xcode": xcode,
        "sdk": {
            "tools_sdk": sdk["tools_sdk"],
            "emulator_version": sdk["emulator_version"],
            "installed_images": sdk["installed_images"],
        },
        "budget": budget,
        "remote_connections": daemon["remote_connections"],
        "listen": daemon["listen"],
        "paired_clients": paired_clients,
        "transfers": daemon["transfers"],
        "gui_session": daemon["gui_session"],
    });
    let mut w = warnings(&r);
    if older {
        w.insert(0, "The jidr on that machine is older than this one: its daemon.status doesn't report the operating system or server mode, so those checks are skipped. Update jidr there".to_owned());
    }
    r["warnings"] = json!(w);
    r
}

fn warnings(r: &Value) -> Vec<String> {
    let mut w = Vec::new();
    if r["server"] == false {
        w.push(
            "The daemon isn't in server mode, so it exits when idle; run `jidr daemon --server`"
                .to_owned(),
        );
    }
    if r["hypervisor"]["ready"] != true {
        let kind = r["hypervisor"]["kind"].as_str().unwrap_or("kvm");
        let problem = r["hypervisor"]["problem"].as_str().unwrap_or("");
        w.push(
            format!("Hardware virtualization ({kind}) isn't usable. {problem}")
                .trim()
                .to_owned(),
        );
    }
    if r["xcode"]["ready"] == false {
        w.push(format!(
            "Xcode's simulator tools aren't usable: {}",
            r["xcode"]["problem"].as_str().unwrap_or("unknown error")
        ));
    }
    if r["sdk"]["tools_sdk"].is_null() {
        w.push("No Android SDK with an emulator: run `jidr sdk install`".to_owned());
    } else if r["sdk"]["installed_images"]
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        w.push("No system image is installed: run `jidr image install`".to_owned());
    }
    if r["gui_session"] == false {
        w.push(
            "The daemon has no GUI session: emulators and simulators need a logged-in user on this Mac (log in, or turn on automatic login)"
                .to_owned(),
        );
    }
    let (bytes, max) = (
        r["transfers"]["bytes"].as_u64().unwrap_or(0),
        r["transfers"]["max_bytes"].as_u64().unwrap_or(0),
    );
    if max > 0 && bytes >= max {
        w.push(
            "The transfers folder is full: uploads are refused until files are deleted or `transfers_max_mb` is raised"
                .to_owned(),
        );
    }
    w
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

fn mb(bytes: &Value) -> String {
    format!("{} MB", bytes.as_u64().unwrap_or(0) / (1024 * 1024))
}

pub fn text(r: &Value) -> String {
    let mut lines = vec![
        format!(
            "Daemon: {} (pid {}, up {} s, {})",
            r["daemon"]["version"].as_str().unwrap_or("?"),
            r["daemon"]["pid"],
            r["daemon"]["uptime_s"],
            r["daemon"]["os"].as_str().unwrap_or("?"),
        ),
        format!(
            "Server mode: {}",
            r["server"].as_bool().map_or("unknown", yes_no)
        ),
    ];
    let h = &r["hypervisor"];
    lines.push(format!(
        "Hypervisor ({}): {}",
        h["kind"].as_str().unwrap_or("?"),
        if h["ready"] == true {
            "ready"
        } else {
            "not usable"
        }
    ));
    if !r["xcode"].is_null() {
        lines.push(format!(
            "Xcode: {}",
            if r["xcode"]["ready"] == true {
                format!("ready ({} simulator runtimes)", r["xcode"]["runtimes"])
            } else {
                "not usable".to_owned()
            }
        ));
    }
    lines.push(format!(
        "Android SDK: {}",
        match r["sdk"]["tools_sdk"].as_str() {
            Some(p) => match r["sdk"]["emulator_version"].as_str() {
                Some(v) => format!("{p} (emulator {v})"),
                None => p.to_owned(),
            },
            None => "not installed".to_owned(),
        }
    ));
    let images: Vec<&str> = r["sdk"]["installed_images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    lines.push(if images.is_empty() {
        "Images: none installed".to_owned()
    } else {
        format!("Images: {}", images.join(", "))
    });
    lines.push(
        output::budget(&r["budget"])
            .lines()
            .next()
            .unwrap_or("")
            .to_owned(),
    );
    lines.push(format!("Remote connections: {}", r["remote_connections"]));
    // An older daemon's status has no `listen`, a plain daemon's no clients.
    if r["server"] == true {
        lines.push(match r["listen"]["addr"].as_str() {
            Some(addr) => format!(
                "TLS listener: {addr} (key {})",
                r["listen"]["pin"].as_str().unwrap_or("?")
            ),
            None => match r["listen_trying"].as_str() {
                Some(addr) => format!("TLS listener: not accepting yet (retrying {addr})"),
                None => "TLS listener: off".to_owned(),
            },
        });
    }
    if let Some(n) = r["paired_clients"].as_u64() {
        lines.push(format!("Paired clients: {n}"));
    }
    lines.push(format!(
        "Transfers folder: {} of {}",
        mb(&r["transfers"]["bytes"]),
        mb(&r["transfers"]["max_bytes"])
    ));
    if let Some(g) = r["gui_session"].as_bool() {
        lines.push(format!("GUI session: {}", yes_no(g)));
    }
    for w in r["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(format!("Warning: {w}"));
    }
    lines.join("\n")
}

// ---- `jidr server listen`, `pair` and `clients` (D57) -----------------

/// `--addr` as `server.listen` takes it: an IP alone gets the default port.
pub fn listen_addr(addr: &str) -> String {
    let addr = addr.trim();
    match addr.parse::<IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, DEFAULT_TLS_PORT).to_string(),
        Err(_) => addr.to_owned(),
    }
}

/// The warning for a listener on every interface (`0.0.0.0`, `::`).
pub fn wildcard_warning(addr: &str) -> Option<String> {
    let addr: SocketAddr = addr.parse().ok()?;
    addr.ip().is_unspecified().then(|| {
        format!(
            "warning: the TLS listener on {addr} accepts connections on every network interface. Prefer a Tailscale or VPN address, and never open its port to the internet"
        )
    })
}

/// `jidr server listen [--addr <ip:port> | --off]`.
pub async fn listen(c: &Client, out: Out, addr: Option<&str>, off: bool) -> JidrResult<()> {
    let mut params = json!({});
    if let Some(addr) = addr {
        params["addr"] = json!(listen_addr(addr));
    }
    if off {
        params["off"] = json!(true);
    }
    let v = c.call("server.listen", params).await?;
    if v["listening"] == true
        && let Some(w) = v["addr"].as_str().and_then(wildcard_warning)
    {
        eprintln!("{w}");
    }
    out.ok(&v, listen_text);
    Ok(())
}

fn listen_text(v: &Value) -> String {
    match (v["listening"] == true, v["addr"].as_str()) {
        (true, Some(addr)) => format!(
            "Listening on {addr} (key {}).\nPair a client with `jidr server pair`.",
            v["pin"].as_str().unwrap_or("?")
        ),
        (false, Some(addr)) => format!(
            "The TLS listener isn't accepting yet: the daemon keeps trying {addr} every 30 s (see its log)."
        ),
        _ => "The TLS listener is off. Start it with `jidr server listen --addr <ip:port>`."
            .to_owned(),
    }
}

/// `jidr server pair`: a one-time token and the line to run on the client.
pub async fn pair(
    c: &Client,
    out: Out,
    name: Option<&str>,
    ttl_s: Option<u64>,
    address: Option<&str>,
) -> JidrResult<()> {
    let mut params = json!({});
    if let Some(name) = name {
        params["name"] = json!(name);
    }
    if let Some(ttl_s) = ttl_s {
        params["ttl_s"] = json!(ttl_s);
    }
    if let Some(address) = address {
        params["address"] = json!(address);
    }
    let v = c.call("server.pair", params).await?;
    out.ok(&v, pair_text);
    Ok(())
}

fn pair_text(v: &Value) -> String {
    format!(
        "On the client, run:\n\n  {}\n\nThe token works once, until {}. Keep it private: whoever has it can pair with this server.",
        v["command"].as_str().unwrap_or("?"),
        v["expires_at"].as_str().unwrap_or("?"),
    )
}

/// `jidr server clients`: the paired TLS clients.
pub async fn clients(c: &Client, out: Out) -> JidrResult<()> {
    let v = c.call("server.clients", json!({})).await?;
    out.ok(&v, clients_text);
    Ok(())
}

fn clients_text(v: &Value) -> String {
    let s = |v: &Value| v.as_str().unwrap_or("-").to_owned();
    let rows: Vec<Vec<String>> = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            vec![
                s(&c["name"]),
                s(&c["pin"]),
                s(&c["paired_at"]),
                s(&c["last_seen"]),
                yes_no(c["connected"] == true).to_owned(),
            ]
        })
        .collect();
    if rows.is_empty() {
        return "No paired clients. Pair one with `jidr server pair`.".into();
    }
    output::table(&["NAME", "KEY", "PAIRED", "LAST SEEN", "CONNECTED"], rows)
}

/// `jidr server clients rm <name>`: unpairs a client and closes its connections.
pub async fn remove_client(c: &Client, out: Out, name: &str) -> JidrResult<()> {
    let v = c.call("server.revoke", json!({ "name": name })).await?;
    out.ok(&v, |v| {
        format!(
            "Removed client {name}; closed {} open connections.",
            v["closed"]
        )
    });
    Ok(())
}

// ---- `jidr server install` and `uninstall` (D53) ----------------------

/// The launchd service of a Mac server.
pub const LAUNCHD_LABEL: &str = "ly.jidr.daemon";
/// Names the `launchctl` program (tests point it at a fake).
pub const LAUNCHCTL_ENV: &str = "JIDR_LAUNCHCTL";
/// Overrides the operating system `install` and `uninstall` set up for
/// (`linux`, `macos`; anything else is refused). Tests use it to run both
/// flows on any machine.
pub const SERVER_OS_ENV: &str = "JIDR_SERVER_OS";
const SYSTEMCTL_ENV: &str = "JIDR_SYSTEMCTL";
const LOGINCTL_ENV: &str = "JIDR_LOGINCTL";
const FDESETUP_ENV: &str = "JIDR_FDESETUP";
const DEFAULTS_ENV: &str = "JIDR_DEFAULTS";
const ID_ENV: &str = "JIDR_ID";
const KVM_DEVICE_ENV: &str = "JIDR_KVM_DEVICE";
const UNIT_NAME: &str = "jidr.service";

/// The service manager of the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Macos,
}

impl Platform {
    /// The platform for `os` (`std::env::consts::OS`, or `JIDR_SERVER_OS`).
    pub fn parse(os: &str) -> JidrResult<Self> {
        match os {
            "linux" => Ok(Self::Linux),
            "macos" => Ok(Self::Macos),
            other => Err(JidrError::usage(format!(
                "servers are Linux and macOS: `jidr server install` and `uninstall` don't support {other}"
            ))),
        }
    }

    /// This machine's platform, or the one `JIDR_SERVER_OS` names.
    pub fn current() -> JidrResult<Self> {
        match std::env::var(SERVER_OS_ENV) {
            Ok(os) if !os.is_empty() => Self::parse(&os),
            _ => Self::parse(std::env::consts::OS),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Macos => "macos",
        }
    }
}

/// The programs `install` and `uninstall` run, each overridable by an
/// environment variable (tests point them at fakes).
#[derive(Debug, Clone)]
pub struct Tools {
    pub systemctl: OsString,
    pub loginctl: OsString,
    pub launchctl: OsString,
    /// `fdesetup status`: is FileVault on?
    pub fdesetup: OsString,
    /// `defaults read … autoLoginUser`: is automatic login on?
    pub defaults: OsString,
    /// `id -nG`: the user's groups.
    pub id: OsString,
    /// The KVM device; world-writable means no group is needed.
    pub kvm_device: PathBuf,
}

impl Tools {
    pub fn from_env() -> Self {
        let tool = |var: &str, default: &str| {
            std::env::var_os(var)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| default.into())
        };
        Self {
            systemctl: tool(SYSTEMCTL_ENV, "systemctl"),
            loginctl: tool(LOGINCTL_ENV, "loginctl"),
            launchctl: tool(LAUNCHCTL_ENV, "launchctl"),
            fdesetup: tool(FDESETUP_ENV, "fdesetup"),
            defaults: tool(DEFAULTS_ENV, "defaults"),
            id: tool(ID_ENV, "id"),
            kvm_device: PathBuf::from(tool(KVM_DEVICE_ENV, "/dev/kvm")),
        }
    }
}

/// What `install` or `uninstall` did.
#[derive(Debug, Clone, Serialize)]
pub struct SetupReport {
    pub platform: &'static str,
    /// The unit file or the plist.
    pub file: PathBuf,
    /// `installed`, `updated`, `unchanged`, `removed` or `not_installed`.
    pub action: &'static str,
    pub warnings: Vec<String>,
}

/// The systemd user unit that runs `exe daemon --server`. `KillMode=process`
/// and the plist's `AbandonProcessGroup` keep the emulators, which the daemon
/// spawns into its own process group, running when the service stops (D4).
/// `Restart=on-failure` and `KeepAlive` `SuccessfulExit` false both restart a
/// crash but not the clean exit of `jidr daemon stop`.
pub fn render_unit(exe: &Path) -> String {
    format!(
        "[Unit]\n\
         Description=Jidr daemon (server mode)\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={} daemon --server\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         KillMode=process\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        systemd_word(&exe.to_string_lossy())
    )
}

/// Quotes `s` for an `ExecStart=` line when it needs it.
fn systemd_word(s: &str) -> String {
    if s.chars()
        .any(|c| c.is_whitespace() || "\"'\\%$".contains(c))
    {
        let escaped = s
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$");
        format!("\"{escaped}\"")
    } else {
        s.to_owned()
    }
}

/// The LaunchAgent plist that runs `exe daemon --server` in the user's GUI
/// session and restarts it after a crash (see [`render_unit`]). launchd
/// throttles the CPU and I/O of an agent whose `ProcessType` isn't
/// `Interactive` (launchd.plist(5)).
pub fn render_plist(exe: &Path) -> String {
    let exe = exe
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \x20 <key>Label</key>\n\
         \x20 <string>{LAUNCHD_LABEL}</string>\n\
         \x20 <key>ProgramArguments</key>\n\
         \x20 <array>\n\
         \x20   <string>{exe}</string>\n\
         \x20   <string>daemon</string>\n\
         \x20   <string>--server</string>\n\
         \x20 </array>\n\
         \x20 <key>RunAtLoad</key>\n\
         \x20 <true/>\n\
         \x20 <key>KeepAlive</key>\n\
         \x20 <dict>\n\
         \x20   <key>SuccessfulExit</key>\n\
         \x20   <false/>\n\
         \x20 </dict>\n\
         \x20 <key>AbandonProcessGroup</key>\n\
         \x20 <true/>\n\
         \x20 <key>ProcessType</key>\n\
         \x20 <string>Interactive</string>\n\
         </dict>\n\
         </plist>\n"
    )
}

/// Where the service file lives under `home`.
pub fn service_file(platform: Platform, home: &Path) -> PathBuf {
    match platform {
        Platform::Linux => home
            .join(".config")
            .join("systemd")
            .join("user")
            .join(UNIT_NAME),
        Platform::Macos => home
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{LAUNCHD_LABEL}.plist")),
    }
}

/// The uid of the owner of `home`, which is the user whose `gui/<uid>`
/// launchd domain holds the agent (as `daemon dial` does).
#[cfg(unix)]
pub fn home_uid(home: &Path) -> JidrResult<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(home)
        .map(|m| m.uid())
        .map_err(|e| JidrError::unexpected(format!("reading {}: {e}", home.display())))
}

#[cfg(not(unix))]
pub fn home_uid(_home: &Path) -> JidrResult<u32> {
    Err(JidrError::usage("servers are Linux and macOS"))
}

/// Runs a service tool; a failure carries its stderr and `hint`.
fn run_tool(program: &OsStr, args: &[&str], hint: &str) -> JidrResult<()> {
    let shown = format!("{} {}", program.to_string_lossy(), args.join(" "));
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| JidrError::unexpected(format!("cannot run {shown}: {e}")))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(JidrError::unexpected(format!(
        "{shown} failed: {}{hint}",
        stderr.trim()
    )))
}

/// The stdout of a probe program, `None` when it can't run or fails.
fn probe(program: &OsStr, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Installs the service for `exe` under `home` and starts it. A second call
/// with the same `exe` changes nothing.
pub fn install(
    platform: Platform,
    home: &Path,
    exe: &Path,
    tools: &Tools,
) -> JidrResult<SetupReport> {
    let file = service_file(platform, home);
    let content = match platform {
        Platform::Linux => render_unit(exe),
        Platform::Macos => render_plist(exe),
    };
    let existing = std::fs::read_to_string(&file).ok();
    let warnings = install_warnings(platform, exe, tools);
    if existing.as_deref() == Some(content.as_str()) {
        return Ok(SetupReport {
            platform: platform.name(),
            file,
            action: "unchanged",
            warnings,
        });
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| JidrError::unexpected(format!("creating {}: {e}", dir.display())))?;
    }
    std::fs::write(&file, &content)
        .map_err(|e| JidrError::unexpected(format!("writing {}: {e}", file.display())))?;
    if let Err(e) = start(platform, home, &file, existing.is_some(), tools) {
        // Otherwise a second `install` would take the file for a finished one.
        match &existing {
            None => {
                let _ = std::fs::remove_file(&file);
            }
            Some(old) => {
                let _ = std::fs::write(&file, old);
            }
        }
        reload_after_rollback(platform, home, &file, existing.is_some(), tools);
        return Err(e);
    }
    Ok(SetupReport {
        platform: platform.name(),
        file,
        action: if existing.is_some() {
            "updated"
        } else {
            "installed"
        },
        warnings,
    })
}

/// How often `launchctl bootstrap` is tried after a `bootout`, and the pause
/// between tries: launchd may still be tearing the old agent down.
const BOOTSTRAP_TRIES: u32 = 5;
const BOOTSTRAP_PAUSE: std::time::Duration = std::time::Duration::from_millis(500);

/// Loads and starts the service whose file was just written.
fn start(
    platform: Platform,
    home: &Path,
    file: &Path,
    replacing: bool,
    tools: &Tools,
) -> JidrResult<()> {
    match platform {
        Platform::Linux => {
            let hint = " (`systemctl --user` needs a login session of this user: log in over ssh or at the console and try again)";
            run_tool(&tools.systemctl, &["--user", "daemon-reload"], hint)?;
            // Before the unit starts, so a failure leaves nothing running.
            run_tool(&tools.loginctl, &["enable-linger"], "")?;
            run_tool(
                &tools.systemctl,
                &["--user", "enable", "--now", UNIT_NAME],
                hint,
            )?;
            if replacing {
                run_tool(&tools.systemctl, &["--user", "restart", UNIT_NAME], hint)?;
            }
            Ok(())
        }
        Platform::Macos => {
            let domain = format!("gui/{}", home_uid(home)?);
            if replacing {
                // Unloads the old definition; it may not be loaded at all.
                let _ = run_tool(
                    &tools.launchctl,
                    &["bootout", &format!("{domain}/{LAUNCHD_LABEL}")],
                    "",
                );
            }
            let hint = " (the agent loads into the user's GUI session: log in to the Mac, or turn on automatic login, then run `jidr server install` again)";
            let tries = if replacing { BOOTSTRAP_TRIES } else { 1 };
            let mut last = Ok(());
            for attempt in 0..tries {
                if attempt > 0 {
                    std::thread::sleep(BOOTSTRAP_PAUSE);
                }
                last = run_tool(
                    &tools.launchctl,
                    &["bootstrap", &domain, &file.to_string_lossy()],
                    hint,
                );
                if last.is_ok() {
                    break;
                }
            }
            last
        }
    }
}

/// After a failed start whose file was put back (or removed), tells the
/// service manager what is on disk again, as far as it can: Linux reloads its
/// units, and a Mac loads the previous agent again, which `bootout` took
/// down. Failures here are ignored; the start's error is what the user sees.
fn reload_after_rollback(
    platform: Platform,
    home: &Path,
    file: &Path,
    restored: bool,
    tools: &Tools,
) {
    match platform {
        Platform::Linux => {
            let _ = run_tool(&tools.systemctl, &["--user", "daemon-reload"], "");
        }
        Platform::Macos => {
            if restored && let Ok(uid) = home_uid(home) {
                let _ = run_tool(
                    &tools.launchctl,
                    &["bootstrap", &format!("gui/{uid}"), &file.to_string_lossy()],
                    "",
                );
            }
        }
    }
}

/// Stops the service and removes its file. Nothing installed is a no-op.
/// Linux keeps lingering on (other services of the user may rely on it).
pub fn uninstall(platform: Platform, home: &Path, tools: &Tools) -> JidrResult<SetupReport> {
    let file = service_file(platform, home);
    let mut report = SetupReport {
        platform: platform.name(),
        file: file.clone(),
        action: "not_installed",
        warnings: Vec::new(),
    };
    if !file.is_file() {
        return Ok(report);
    }
    match platform {
        Platform::Linux => {
            // Not enabled or not running is fine; the file goes either way.
            let _ = run_tool(
                &tools.systemctl,
                &["--user", "disable", "--now", UNIT_NAME],
                "",
            );
            remove(&file)?;
            let _ = run_tool(&tools.systemctl, &["--user", "daemon-reload"], "");
            report.warnings.push(
                "Lingering is still on for this user; turn it off with `loginctl disable-linger` if nothing else needs it"
                    .to_owned(),
            );
        }
        Platform::Macos => {
            let target = format!("gui/{}/{LAUNCHD_LABEL}", home_uid(home)?);
            let _ = run_tool(&tools.launchctl, &["bootout", &target], "");
            remove(&file)?;
        }
    }
    report.action = "removed";
    Ok(report)
}

fn remove(file: &Path) -> JidrResult<()> {
    std::fs::remove_file(file)
        .map_err(|e| JidrError::unexpected(format!("removing {}: {e}", file.display())))
}

/// What would stop the service from working unattended, from probes that
/// are skipped when they can't run.
fn install_warnings(platform: Platform, exe: &Path, tools: &Tools) -> Vec<String> {
    let mut w = Vec::new();
    w.extend(ssh_path_warning(platform, exe));
    match platform {
        Platform::Linux => {
            if let Some(groups) = probe(&tools.id, &["-nG"]) {
                w.extend(kvm_group_warning(&groups, device_mode(&tools.kvm_device)));
            }
        }
        Platform::Macos => {
            if probe(&tools.fdesetup, &["status"]).is_some_and(|s| s.contains("FileVault is On")) {
                w.push("FileVault is on: after a restart the Mac waits for a password at the console before anything (ssh, the agent) starts. Turn FileVault off for an unattended server".to_owned());
            }
            let auto_login = probe(
                &tools.defaults,
                &[
                    "read",
                    "/Library/Preferences/com.apple.loginwindow",
                    "autoLoginUser",
                ],
            );
            if auto_login.is_none_or(|u| u.is_empty()) {
                w.push("Automatic login is off: after a restart the agent doesn't load until someone logs in at the Mac (System Settings > Users & Groups > Automatic login)".to_owned());
            }
        }
    }
    w
}

/// The permission bits of the device at `path`, `None` when it isn't there.
#[cfg(unix)]
fn device_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn device_mode(_path: &Path) -> Option<u32> {
    None
}

/// A warning when the user (whose `groups` are given) isn't in the `kvm`
/// group, unless the device is readable and writable by everyone
/// (`kvm_mode`, its permission bits). With lingering on, the user's systemd
/// manager outlives logins, so it must be restarted to learn the new group.
pub fn kvm_group_warning(groups: &str, kvm_mode: Option<u32>) -> Option<String> {
    if groups.split_whitespace().any(|g| g == "kvm") || kvm_mode.is_some_and(|m| m & 0o006 == 0o006)
    {
        return None;
    }
    Some("This user isn't in the kvm group, so emulators can't use KVM: run `sudo usermod -aG kvm $USER`, then restart your user manager (`sudo systemctl restart user@$(id -u).service`) or reboot; logging out and in again isn't enough while lingering keeps it running".to_owned())
}

/// The `PATH` a non-interactive `ssh host command` gets by default. macOS is
/// what gate 0a (2026-12-07) saw on an M1 Mac. Linux is the usual
/// Debian/Ubuntu default as documented: gate 0a only checked that
/// `/usr/local/bin` is on it, not the rest.
fn default_ssh_path(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Macos => &["/usr/bin", "/bin", "/usr/sbin", "/sbin"],
        Platform::Linux => &[
            "/usr/local/sbin",
            "/usr/local/bin",
            "/usr/sbin",
            "/usr/bin",
            "/sbin",
            "/bin",
        ],
    }
}

/// The path to pin the service to. `current_exe()` is the real file (on
/// Linux `/proc/self/exe` resolves symlinks), so a symlinked install such as
/// `/usr/local/bin/jidr` would otherwise be pinned to a versioned path that
/// moves on upgrade. This prefers a `jidr` entry of a default ssh `PATH`
/// folder, then of `path_dirs`, that `canonical` resolves to the same file as
/// `current`; else `current`.
pub fn choose_exe(
    platform: Platform,
    current: &Path,
    path_dirs: &[PathBuf],
    canonical: impl Fn(&Path) -> Option<PathBuf>,
) -> PathBuf {
    let Some(real) = canonical(current) else {
        return current.to_path_buf();
    };
    // Servers are Linux and macOS, so the binary is `jidr` whatever the host
    // running this (a Windows test run included).
    default_ssh_path(platform)
        .iter()
        .map(PathBuf::from)
        .chain(path_dirs.iter().cloned())
        .map(|dir| dir.join("jidr"))
        .find(|c| canonical(c).is_some_and(|r| r == real))
        .unwrap_or_else(|| current.to_path_buf())
}

/// [`choose_exe`] for the running `jidr`, with the real `PATH`.
pub fn service_exe(platform: Platform) -> JidrResult<PathBuf> {
    let current = std::env::current_exe()
        .map_err(|e| JidrError::unexpected(format!("finding this jidr: {e}")))?;
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    Ok(choose_exe(platform, &current, &dirs, |p| {
        std::fs::canonicalize(p).ok()
    }))
}

/// A warning when the folder of `exe` isn't on the default non-interactive
/// `ssh` `PATH`: `ssh host jidr daemon dial` (and so `remote add`) then
/// reports `no_jidr`, though the service itself runs fine.
pub fn ssh_path_warning(platform: Platform, exe: &Path) -> Option<String> {
    let dir = exe.parent()?;
    if default_ssh_path(platform)
        .iter()
        .any(|p| Path::new(p) == dir)
    {
        return None;
    }
    let (dir, exe) = (dir.display(), exe.display());
    let fix = match platform {
        Platform::Macos => format!("add `export PATH=\"{dir}:$PATH\"` to ~/.zshenv"),
        Platform::Linux => format!(
            "add `export PATH=\"{dir}:$PATH\"` to ~/.bashrc, above its early return for non-interactive shells"
        ),
    };
    Some(format!(
        "{dir} isn't on the PATH of a non-interactive ssh session, so `ssh <host> jidr daemon dial` won't find jidr: {fix}, or use the absolute path in the key's forced command: command=\"{exe} daemon dial\",restrict"
    ))
}

pub fn setup_text(r: &SetupReport) -> String {
    let mut lines = vec![match r.action {
        "installed" => format!(
            "Installed and started the Jidr server: {}",
            r.file.display()
        ),
        "updated" => format!(
            "Updated the Jidr server to this jidr and restarted it: {}",
            r.file.display()
        ),
        "unchanged" => format!(
            "The Jidr server is already installed for this jidr: {} (nothing changed)",
            r.file.display()
        ),
        "removed" => format!("Stopped and removed the Jidr server: {}", r.file.display()),
        _ => format!(
            "The Jidr server isn't installed ({} doesn't exist)",
            r.file.display()
        ),
    }];
    lines.extend(r.warnings.iter().map(|w| format!("Warning: {w}")));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daemon(os: &str, server: bool, gui: Value) -> Value {
        json!({
            "version": "1.0.0", "pid": 7, "uptime_s": 3, "socket": "/s", "os": os,
            "server": server, "remote_connections": 2,
            "transfers": { "bytes": 3 * 1024 * 1024, "max_bytes": 8192u64 * 1024 * 1024 },
            "gui_session": gui,
        })
    }

    fn sdk(ready: bool) -> Value {
        json!({
            "tools_sdk": "/sdk", "emulator_version": "35.1",
            "hypervisor": ready,
            "hypervisor_problem": if ready { Value::Null } else { json!("add yourself to the kvm group") },
            "installed_images": ["system-images;android-35;google_apis;arm64-v8a"],
        })
    }

    #[test]
    fn a_healthy_linux_server_has_no_warnings() {
        let budget = json!({ "used_mb": 0, "budget_mb": 1024, "budget_percent": 75, "total_mb": 2048, "available_mb": 1024 });
        let r = report(
            &daemon("linux", true, Value::Null),
            &sdk(true),
            &budget,
            None,
            None,
        );
        assert_eq!(r["warnings"], json!([]), "{r}");
        assert_eq!(r["hypervisor"]["kind"], "kvm");
        assert!(r["xcode"].is_null());
        let t = text(&r);
        assert!(t.contains("Server mode: yes"), "{t}");
        assert!(t.contains("Remote connections: 2"), "{t}");
        assert!(t.contains("TLS listener: off"), "{t}");
        assert!(!t.contains("Paired clients"), "{t}");
        assert!(t.contains("Transfers folder: 3 MB of 8192 MB"), "{t}");
        assert!(!t.contains("GUI session"), "{t}");
    }

    #[test]
    fn status_shows_the_listener_and_the_paired_clients() {
        let mut d = daemon("linux", true, Value::Null);
        d["listen"] = json!({ "addr": "100.64.0.5:7444", "pin": "sha256:ab" });
        let r = report(&d, &sdk(true), &json!({}), None, Some(3));
        assert_eq!(r["listen"]["addr"], "100.64.0.5:7444");
        assert_eq!(r["paired_clients"], 3);
        let t = text(&r);
        assert!(
            t.contains("TLS listener: 100.64.0.5:7444 (key sha256:ab)"),
            "{t}"
        );
        assert!(t.contains("Paired clients: 3"), "{t}");
    }

    #[test]
    fn status_shows_an_address_the_daemon_keeps_trying() {
        let mut r = report(
            &daemon("linux", true, Value::Null),
            &sdk(true),
            &json!({}),
            None,
            None,
        );
        r["listen_trying"] = json!("100.64.0.5:7444");
        let t = text(&r);
        assert!(
            t.contains("TLS listener: not accepting yet (retrying 100.64.0.5:7444)"),
            "{t}"
        );
    }

    #[test]
    fn a_bare_ip_listens_on_the_default_port() {
        assert_eq!(listen_addr("100.64.0.5"), "100.64.0.5:7444");
        assert_eq!(listen_addr("::1"), "[::1]:7444");
        assert_eq!(listen_addr("127.0.0.1:0"), "127.0.0.1:0");
        // Anything else goes to the daemon as it is, which says what's wrong.
        assert_eq!(listen_addr("mini:7444"), "mini:7444");
    }

    #[test]
    fn only_a_wildcard_listener_is_warned_about() {
        for addr in ["0.0.0.0:7444", "[::]:7444"] {
            let w = wildcard_warning(addr).unwrap();
            assert!(w.contains("every network interface"), "{w}");
        }
        assert!(wildcard_warning("100.64.0.5:7444").is_none());
        assert!(wildcard_warning("127.0.0.1:7444").is_none());
    }

    #[test]
    fn pair_and_clients_text() {
        let t = pair_text(&json!({
            "command": "jidr remote add mini jidr://100.64.0.5:7444 --pair jidr-pair-1.x.y",
            "expires_at": "2026-12-08T12:00:00Z",
        }));
        assert!(
            t.contains("  jidr remote add mini jidr://100.64.0.5:7444 --pair"),
            "{t}"
        );
        assert!(t.contains("2026-12-08T12:00:00Z"), "{t}");
        assert!(clients_text(&json!([])).contains("No paired clients"));
        let t = clients_text(&json!([{
            "name": "laptop", "pin": "sha256:ab", "paired_at": "2026-12-08T11:00:00Z",
            "last_seen": null, "connected": true,
        }]));
        assert!(t.starts_with("NAME"), "{t}");
        assert!(t.contains("laptop") && t.contains("yes"), "{t}");
        assert!(
            listen_text(&json!({ "listening": false, "addr": null, "pin": null }))
                .contains("is off")
        );
    }

    #[test]
    fn an_older_daemon_status_is_unknown_not_a_plain_linux_daemon() {
        let old = json!({ "version": "0.9.0", "pid": 7, "uptime_s": 3, "socket": "/s" });
        let r = report(&old, &sdk(true), &json!({}), None, None);
        assert!(r["server"].is_null(), "{r}");
        assert_eq!(r["hypervisor"]["kind"], "unknown");
        let w = r["warnings"].to_string();
        assert!(w.contains("older than this one"), "{w}");
        assert!(!w.contains("server mode, so it exits"), "{w}");
        assert!(text(&r).contains("Server mode: unknown"));
    }

    #[test]
    fn the_kvm_warning_needs_no_group_when_the_device_is_open_to_everyone() {
        assert!(kvm_group_warning("me staff", None).is_some());
        assert!(kvm_group_warning("me staff", Some(0o660)).is_some());
        assert!(kvm_group_warning("me staff", Some(0o666)).is_none());
        assert!(kvm_group_warning("me kvm", Some(0o660)).is_none());
        let w = kvm_group_warning("me", None).unwrap();
        assert!(w.contains("user@"), "{w}");
    }

    #[test]
    fn the_service_pins_the_symlink_on_path_not_its_target() {
        let real = PathBuf::from("/opt/jidr/1.2.3/jidr");
        let link = PathBuf::from("/usr/local/bin/jidr");
        let canonical = |p: &Path| {
            let p = p.to_path_buf();
            (p == real || p == link).then(|| real.clone())
        };
        // The symlink in a default ssh folder wins over the real file.
        assert_eq!(choose_exe(Platform::Linux, &real, &[], canonical), link);
        // A folder of $PATH counts too.
        let elsewhere = [PathBuf::from("/usr/local/bin")];
        assert_eq!(
            choose_exe(Platform::Macos, &real, &elsewhere, canonical),
            link
        );
        // No entry points at it: the running file.
        let none = |p: &Path| (p == real).then(|| real.clone());
        assert_eq!(choose_exe(Platform::Linux, &real, &elsewhere, none), real);
        // Nothing resolves (a deleted binary): the running file, unchecked.
        assert_eq!(choose_exe(Platform::Linux, &real, &[], |_| None), real);
    }

    #[test]
    fn warns_when_jidr_is_off_the_default_ssh_path() {
        let w = ssh_path_warning(Platform::Macos, Path::new("/opt/homebrew/bin/jidr")).unwrap();
        assert!(w.contains("~/.zshenv"), "{w}");
        assert!(
            w.contains("command=\"/opt/homebrew/bin/jidr daemon dial\",restrict"),
            "{w}"
        );
        let w = ssh_path_warning(Platform::Linux, Path::new("/home/u/.cargo/bin/jidr")).unwrap();
        assert!(w.contains("~/.bashrc"), "{w}");
    }

    #[test]
    fn no_ssh_path_warning_in_the_default_path() {
        assert!(ssh_path_warning(Platform::Macos, Path::new("/usr/bin/jidr")).is_none());
        assert!(ssh_path_warning(Platform::Linux, Path::new("/usr/local/bin/jidr")).is_none());
        // /usr/local/bin is not on a Mac's default ssh PATH.
        assert!(ssh_path_warning(Platform::Macos, Path::new("/usr/local/bin/jidr")).is_some());
    }

    #[test]
    fn warns_about_a_plain_daemon_a_missing_gui_session_and_a_broken_hypervisor() {
        let r = report(
            &daemon("macos", false, json!(false)),
            &sdk(false),
            &json!({}),
            Some(Err("no simctl".into())),
            None,
        );
        let w = r["warnings"].to_string();
        for needle in ["server mode", "hvf", "Xcode", "GUI session"] {
            assert!(w.contains(needle), "{needle} in {w}");
        }
        assert!(text(&r).contains("Warning: The daemon has no GUI session"));
    }
}
