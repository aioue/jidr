//! `jidr uninstall [--purge]` (D31): stop everything, remove Jidr's MCP
//! entries, caches and logs, and with `--purge` all Jidr data. Android
//! Studio's SDK and `~/.android` are never touched.

use std::path::{Path, PathBuf};
use std::time::Duration;

use jidr_backend::aosp::process_alive;
use jidr_core::process::NoConsole;
use jidr_core::{ErrorCode, JidrError, JidrPaths, JidrResult, ResultExt};
use jidr_sdk::host::process::{self, Kill};
use serde::Serialize;
use serde_json::Value;

/// MCP client configs Jidr may have added itself to. `appdata` is
/// `%APPDATA%` on Windows, where Claude Desktop keeps its config (D54).
pub fn mcp_config_paths(home: &Path, appdata: Option<&Path>) -> Vec<PathBuf> {
    let mut v = vec![home.join(".claude.json"), home.join(".cursor/mcp.json")];
    v.push(claude_desktop_config(
        jidr_sdk::host::host_os(),
        home,
        appdata,
    ));
    v
}

/// Claude Desktop's config on `os` (`host::host_os()`). On Windows it's in
/// `%APPDATA%\Claude`, which defaults to `AppData\Roaming` in the home folder.
pub fn claude_desktop_config(os: &str, home: &Path, appdata: Option<&Path>) -> PathBuf {
    let file = "claude_desktop_config.json";
    match os {
        "macosx" => home.join("Library/Application Support/Claude").join(file),
        "windows" => appdata
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Claude")
            .join(file),
        _ => home.join(".config/Claude").join(file),
    }
}

/// Whether an MCP `command` runs the `jidr` binary: `jidr`, or `jidr.exe` on
/// Windows (any case there). Both separators count, so a Windows path
/// reads the same on every OS.
pub fn runs_jidr(command: &str) -> bool {
    let name = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let stem = name
        .len()
        .checked_sub(4)
        .filter(|&i| name.is_char_boundary(i) && name[i..].eq_ignore_ascii_case(".exe"))
        .map_or(name, |i| &name[..i]);
    stem == "jidr" || (cfg!(windows) && stem.eq_ignore_ascii_case("jidr"))
}

/// An entry is Jidr's if it's named `jidr` or runs `jidr mcp`.
pub fn is_jidr_server(name: &str, server: &Value) -> bool {
    if name == "jidr" {
        return true;
    }
    let runs_jidr = server
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(runs_jidr);
    let mcp_arg = server
        .get("args")
        .and_then(Value::as_array)
        .is_some_and(|a| a.first().and_then(Value::as_str) == Some("mcp"));
    runs_jidr && mcp_arg
}

fn strip(servers: Option<&mut Value>, prefix: &str, removed: &mut Vec<String>) {
    let Some(map) = servers.and_then(Value::as_object_mut) else {
        return;
    };
    let names: Vec<String> = map
        .iter()
        .filter(|(n, v)| is_jidr_server(n, v))
        .map(|(n, _)| n.clone())
        .collect();
    for n in names {
        map.shift_remove(&n);
        removed.push(format!("{prefix}{n}"));
    }
}

/// Removes Jidr's servers from `mcpServers` and (Claude Code) from every
/// `projects.<dir>.mcpServers`. Returns what was removed.
pub fn remove_jidr_entries(doc: &mut Value) -> Vec<String> {
    let mut removed = Vec::new();
    strip(doc.get_mut("mcpServers"), "", &mut removed);
    if let Some(projects) = doc.get_mut("projects").and_then(Value::as_object_mut) {
        for (dir, project) in projects.iter_mut() {
            strip(
                project.get_mut("mcpServers"),
                &format!("{dir}: "),
                &mut removed,
            );
        }
    }
    removed
}

#[derive(Debug, Clone, Serialize)]
pub struct McpCleanup {
    pub file: PathBuf,
    pub removed: Vec<String>,
    pub backup: PathBuf,
}

/// Cleans every known MCP config under `home` (and `appdata`, see
/// [`mcp_config_paths`]), backing each changed file up to
/// `<file>.jidr-backup` first. Unparseable files are left alone.
pub fn clean_mcp_configs(home: &Path, appdata: Option<&Path>) -> Vec<McpCleanup> {
    let mut out = Vec::new();
    for file in mcp_config_paths(home, appdata) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Ok(mut doc) = serde_json::from_str::<Value>(&text) else {
            tracing::warn!(file = %file.display(), "not JSON; left alone");
            continue;
        };
        let removed = remove_jidr_entries(&mut doc);
        if removed.is_empty() {
            continue;
        }
        let backup = PathBuf::from(format!("{}.jidr-backup", file.display()));
        let Ok(pretty) = serde_json::to_string_pretty(&doc) else {
            continue;
        };
        if write_private(&backup, &text).is_ok() && std::fs::write(&file, pretty + "\n").is_ok() {
            out.push(McpCleanup {
                file,
                removed,
                backup,
            });
        }
    }
    out
}

/// Writes `text` to a new file at `path`, replacing an old one. On Unix only
/// its owner can read it: an MCP config can hold other servers' tokens.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    std::io::Write::write_all(&mut opts.open(path)?, text.as_bytes())
}

/// Refuses to delete anything that isn't plainly a Jidr directory.
/// `local_data` is the real `%LOCALAPPDATA%` (Windows,
/// `jidr_sdk::sdk::local_data_dir`), which can sit outside `home`; it and
/// its `Android` folder are protected too.
pub fn safe_to_remove(p: &Path, home: &Path, local_data: Option<&Path>) -> bool {
    safe_to_remove_on(p, home, local_data, cfg!(windows))
}

/// [`safe_to_remove`] for `windows` or not, so the rules run on every OS.
/// Windows paths compare case-insensitively.
fn safe_to_remove_on(p: &Path, home: &Path, local_data: Option<&Path>, windows: bool) -> bool {
    let fold = |x: &Path| {
        if windows {
            PathBuf::from(x.to_string_lossy().to_lowercase())
        } else {
            x.to_path_buf()
        }
    };
    // The Windows Android SDK default is `%LOCALAPPDATA%\Android\Sdk`.
    let locals: Vec<PathBuf> = std::iter::once(home.join("AppData").join("Local"))
        .chain(local_data.map(Path::to_path_buf))
        .collect();
    let mut protected = vec![
        PathBuf::from("/"),
        home.to_path_buf(),
        home.join("Library"),
        home.join("Library/Android"),
        home.join(".android"),
        home.join("AppData"),
    ];
    protected.extend(locals.iter().cloned());
    let mut android = vec![
        home.join("Library/Android"),
        home.join(".android"),
        home.join("Android"),
    ];
    android.extend(locals.iter().map(|l| l.join("Android")));
    let protected: Vec<PathBuf> = protected.iter().map(|x| fold(x)).collect();
    let android: Vec<PathBuf> = android.iter().map(|x| fold(x)).collect();
    let (p, home) = (fold(p), fold(home));
    // A drive prefix isn't a folder level: `C:\Windows` is as shallow as `/usr`.
    let depth = p
        .components()
        .filter(|c| !matches!(c, std::path::Component::Prefix(_)))
        .count();
    p.is_absolute()
        && depth > 2
        && home.parent() != Some(p.as_path())
        && !protected.contains(&p)
        && !android
            .iter()
            .any(|a| p.starts_with(a) || a.starts_with(&p))
}

fn remove(
    p: &Path,
    home: &Path,
    local_data: Option<&Path>,
    removed: &mut Vec<PathBuf>,
) -> JidrResult<()> {
    if !p.exists() {
        return Ok(());
    }
    if !safe_to_remove(p, home, local_data) {
        return Err(JidrError::unexpected(format!(
            "refusing to delete {}",
            p.display()
        )));
    }
    std::fs::remove_dir_all(p).ctx(ErrorCode::Unexpected, format!("deleting {}", p.display()))?;
    removed.push(p.to_path_buf());
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    pub stopped_devices: Vec<String>,
    pub daemon_stopped: bool,
    /// The server's service file `jidr server uninstall` removed first.
    pub server_service: Option<PathBuf>,
    pub killed_emulators: Vec<u32>,
    /// iOS simulators Jidr had created, deleted by `--purge`.
    pub deleted_simulators: Vec<String>,
    /// Those `--purge` couldn't delete; Jidr's record of them goes with its
    /// data.
    pub left_simulators: Vec<String>,
    pub mcp: Vec<McpCleanup>,
    /// The skills `jidr skill --out` wrote to the user's own folders.
    pub skills: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
    pub purged: bool,
}

async fn kill(pid: u32, how: Kill) {
    let _ = tokio::task::spawn_blocking(move || process::terminate(pid, how)).await;
}

/// Stops the adb server. On Windows it inherits the daemon's handles and
/// would keep `daemon.log` open, so the logs couldn't be deleted.
async fn stop_adb_server(paths: &JidrPaths) {
    let Ok(sdk) = jidr_sdk::SdkSet::discover(paths).tools().cloned() else {
        return;
    };
    let run = tokio::process::Command::new(sdk.adb())
        .no_console()
        .arg("kill-server")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let _ = tokio::time::timeout(Duration::from_secs(10), run).await;
}

pub async fn run(paths: &JidrPaths, home: &Path, purge: bool) -> JidrResult<Report> {
    let mut report = Report {
        purged: purge,
        ..Default::default()
    };
    let endpoint = paths.endpoint();

    // 1. Stop devices gracefully through the daemon, then the daemon.
    if endpoint.exists() {
        if let Ok(client) = jidr_client::Client::connect(&endpoint, "cli").await
            && let Ok(list) = client.call("device.list", serde_json::json!({})).await
        {
            for d in list.as_array().into_iter().flatten() {
                let (Some(name), Some(state)) = (d["name"].as_str(), d["status"]["state"].as_str())
                else {
                    continue;
                };
                if !matches!(state, "stopped" | "crashed")
                    && client
                        .call("device.stop", serde_json::json!({ "device": name }))
                        .await
                        .is_ok()
                {
                    report.stopped_devices.push(name.to_string());
                }
            }
        }
        report.daemon_stopped = jidr_client::shutdown_daemon(&endpoint).await.is_ok();
        if let jidr_core::Endpoint::Unix(path) = &endpoint {
            let _ = std::fs::remove_file(path);
        }
    }

    // 2. Anything still running a Jidr AVD (e.g. after a crashed daemon).
    for d in jidr_backend::discovery::scan() {
        let Some(info) = jidr_backend::adopt::instance_from(&d, &paths.avd_home()) else {
            continue;
        };
        if !process_alive(info.pid).await {
            continue;
        }
        // Its QEMU child too: Windows has no SIGTERM, so `Soft` ends only
        // the launcher there.
        let pid = info.pid;
        let tree = tokio::task::spawn_blocking(move || process::tree(pid))
            .await
            .unwrap_or_else(|_| vec![pid]);
        kill(pid, Kill::Soft).await;
        for _ in 0..50 {
            if !process_alive(pid).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for p in tree.into_iter().rev() {
            if process_alive(p).await {
                kill(p, Kill::Hard).await;
            }
        }
        report.killed_emulators.push(pid);
    }

    // The daemon has stopped, so nothing adds to the record any more.
    if purge {
        let file = paths.data.join("simulators.json");
        let sims = jidr_daemon::simulator::delete_recorded_simulators(&file).await;
        report.deleted_simulators = sims.deleted;
        report.left_simulators = sims.left;
    }

    // 3. MCP entries (D31).
    let appdata = cfg!(windows)
        .then(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .flatten();
    report.mcp = clean_mcp_configs(home, appdata.as_deref());

    if cfg!(windows) {
        stop_adb_server(paths).await;
    }
    let local_data = jidr_sdk::sdk::local_data_dir();
    let local_data = local_data.as_deref();
    remove(&paths.cache, home, local_data, &mut report.removed)?;
    remove(&paths.logs, home, local_data, &mut report.removed)?;
    if purge {
        remove(&paths.data, home, local_data, &mut report.removed)?;
    } else if paths.data.exists() {
        report.kept.push(paths.data.clone());
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strips_only_jidr_servers_keeping_order() {
        let mut doc = json!({
            "theme": "dark",
            "mcpServers": {
                "github": { "command": "gh-mcp" },
                "jidr": { "command": "jidr", "args": ["mcp"] },
                "phone": { "command": "/opt/homebrew/bin/jidr", "args": ["mcp", "--allow-destructive"] },
                "other-jidr-ish": { "command": "jidr", "args": ["device", "list"] }
            },
            "projects": {
                "/src/app": { "mcpServers": { "jidr": { "command": "jidr", "args": ["mcp"] } }, "x": 1 }
            }
        });
        let removed = remove_jidr_entries(&mut doc);
        assert_eq!(removed, vec!["jidr", "phone", "/src/app: jidr"]);
        let keys: Vec<&String> = doc["mcpServers"].as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["github", "other-jidr-ish"],
            "others kept, order preserved"
        );
        assert_eq!(doc["projects"]["/src/app"]["x"], 1);
        let top: Vec<&String> = doc.as_object().unwrap().keys().collect();
        assert_eq!(top, ["theme", "mcpServers", "projects"]);
    }

    #[test]
    fn cleans_files_with_backup() {
        let home = tempfile::tempdir().unwrap();
        let cfg = home.path().join(".cursor/mcp.json");
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        let original =
            r#"{"mcpServers":{"jidr":{"command":"jidr","args":["mcp"]},"keep":{"command":"x"}}}"#;
        std::fs::write(&cfg, original).unwrap();
        std::fs::write(home.path().join(".claude.json"), "not json").unwrap();
        let done = clean_mcp_configs(home.path(), None);
        assert_eq!(done.len(), 1);
        assert_eq!(std::fs::read_to_string(&done[0].backup).unwrap(), original);
        let now: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert!(now["mcpServers"].get("jidr").is_none());
        assert!(now["mcpServers"].get("keep").is_some());
        assert_eq!(
            std::fs::read_to_string(home.path().join(".claude.json")).unwrap(),
            "not json"
        );
        assert!(
            clean_mcp_configs(home.path(), None).is_empty(),
            "idempotent"
        );
    }

    /// Regression: the backup of a private config was readable by everyone.
    #[cfg(unix)]
    #[test]
    fn the_backup_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let cfg = home.path().join(".claude.json");
        let backup = home.path().join(".claude.json.jidr-backup");
        let original = r#"{"mcpServers":{"jidr":{"command":"jidr","args":["mcp"]}}}"#;
        let everyone = std::fs::Permissions::from_mode(0o644);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;

        std::fs::write(&cfg, original).unwrap();
        assert_eq!(clean_mcp_configs(home.path(), None).len(), 1);
        assert_eq!(mode(&backup), 0o600);

        // An older backup, readable by everyone and open in another process.
        std::fs::write(&cfg, original).unwrap();
        std::fs::write(&backup, "old").unwrap();
        std::fs::set_permissions(&backup, everyone).unwrap();
        let mut open = std::fs::File::open(&backup).unwrap();
        assert_eq!(clean_mcp_configs(home.path(), None).len(), 1);
        assert_eq!(mode(&backup), 0o600);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        let mut seen = String::new();
        std::io::Read::read_to_string(&mut open, &mut seen).unwrap();
        assert_eq!(seen, "old", "the new backup went into the old file");
    }

    #[test]
    fn never_removes_android_or_home_dirs() {
        if cfg!(windows) {
            let home = Path::new(r"C:\Users\me");
            for bad in [
                r"C:\",
                r"C:\Users",
                r"C:\Users\me",
                r"C:\Users\me\AppData\Local\Android\Sdk",
                r"C:\Users\me\.android\avd",
                r"relative\dir",
            ] {
                assert!(!safe_to_remove(Path::new(bad), home, None), "{bad}");
            }
            assert!(safe_to_remove(
                Path::new(r"C:\Users\me\AppData\Local\Jidr\data"),
                home,
                None
            ));
        } else {
            let home = Path::new("/Users/me");
            for bad in [
                "/",
                "/Users",
                "/Users/me",
                "/Users/me/Library",
                "/Users/me/Library/Android/sdk",
                "/Users/me/.android/avd",
                "relative/dir",
                "/tmp",
            ] {
                assert!(!safe_to_remove(Path::new(bad), home, None), "{bad}");
            }
            assert!(safe_to_remove(
                Path::new("/Users/me/Library/Application Support/Jidr"),
                home,
                None
            ));
            assert!(safe_to_remove(
                Path::new("/tmp/jidr-e2e.x/data"),
                home,
                None
            ));
        }
    }

    #[test]
    fn never_removes_the_windows_android_sdk_folder() {
        let home = std::env::temp_dir().join("me");
        let local = home.join("AppData").join("Local");
        for bad in [
            home.join("AppData"),
            local.clone(),
            local.join("Android"),
            local.join("Android").join("Sdk"),
            home.parent().map(Path::to_path_buf).unwrap_or_default(),
        ] {
            assert!(!safe_to_remove(&bad, &home, None), "{}", bad.display());
        }
        assert!(safe_to_remove(
            &local.join("Jidr").join("data"),
            &home,
            None
        ));
    }

    #[test]
    fn windows_paths_compare_case_insensitively_and_protect_a_moved_local_appdata() {
        let root = std::env::temp_dir();
        let home = root.join("Me");
        // A redirected %LOCALAPPDATA%, outside the profile.
        let moved = root
            .join("Profiles")
            .join("Me")
            .join("AppData")
            .join("Local");
        let upper = |p: &Path| PathBuf::from(p.to_string_lossy().to_uppercase());
        for bad in [
            moved.clone(),
            moved.join("Android"),
            moved.join("Android").join("Sdk"),
            upper(&moved.join("Android").join("Sdk")),
            upper(&home.join("AppData").join("Local").join("Android")),
            upper(&home),
        ] {
            assert!(
                !safe_to_remove_on(&bad, &home, Some(&moved), true),
                "{}",
                bad.display()
            );
        }
        // Case matters on Unix.
        assert!(safe_to_remove_on(
            &upper(&moved.join("Android").join("Sdk")),
            &home,
            Some(&moved),
            false
        ));
        assert!(safe_to_remove_on(
            &moved.join("Jidr").join("data"),
            &home,
            Some(&moved),
            true
        ));
    }

    /// Regression (#188): `uninstall` read the `LOCALAPPDATA` variable while
    /// `jidr-sdk` asks Windows for the folder, so with the variable unset or
    /// changed it could have protected another folder than the SDK's.
    #[test]
    fn the_sdk_that_jidr_finds_is_never_removed() {
        use jidr_sdk::sdk::{local_data_dir, studio_default};
        let home = std::env::temp_dir().join("me");
        let local = local_data_dir();
        assert_eq!(local.is_some(), cfg!(windows));
        let os = jidr_sdk::host::host_os();
        let sdk = studio_default(os, Some(home.clone()), local.clone()).unwrap();
        for bad in [sdk.as_path(), sdk.parent().unwrap()] {
            let safe = safe_to_remove(bad, &home, local.as_deref());
            assert!(!safe, "{}", bad.display());
        }
    }

    #[test]
    fn a_top_level_folder_is_refused() {
        // `/usr` on Unix, `C:\Windows` on Windows: the drive isn't a level.
        let home = std::env::temp_dir().join("me");
        let top = std::env::temp_dir()
            .ancestors()
            .last()
            .map(|r| r.join("Windows"))
            .unwrap_or_default();
        assert!(!safe_to_remove(&top, &home, None), "{}", top.display());
    }

    #[test]
    fn claude_desktop_config_per_os() {
        let home = Path::new("/home/me");
        assert_eq!(
            claude_desktop_config("macosx", home, None),
            Path::new("/home/me/Library/Application Support/Claude/claude_desktop_config.json")
        );
        assert_eq!(
            claude_desktop_config("linux", home, None),
            Path::new("/home/me/.config/Claude/claude_desktop_config.json")
        );
        assert_eq!(
            claude_desktop_config("windows", home, Some(Path::new("/roaming"))),
            Path::new("/roaming/Claude/claude_desktop_config.json"),
            "%APPDATA%\\Claude"
        );
        assert_eq!(
            claude_desktop_config("windows", home, None),
            Path::new("/home/me/AppData/Roaming/Claude/claude_desktop_config.json")
        );
    }

    #[test]
    fn recognises_jidr_exe() {
        let server = |command: &str| json!({ "command": command, "args": ["mcp"] });
        for c in [
            "jidr",
            "/opt/homebrew/bin/jidr",
            r"C:\Users\me\AppData\Local\Programs\Jidr\jidr.exe",
            "jidr.exe",
        ] {
            assert!(is_jidr_server("phone", &server(c)), "{c}");
        }
        for c in ["jidr-gui", r"C:\tools\notjidr.exe", "jidr.exe.bak", "exe"] {
            assert!(!is_jidr_server("phone", &server(c)), "{c}");
        }
        assert_eq!(runs_jidr(r"C:\Jidr\JIDR.EXE"), cfg!(windows));
    }

    #[test]
    fn never_removes_windows_home_or_android_dirs() {
        let home = Path::new(r"C:\Users\me");
        if cfg!(windows) {
            for bad in [
                r"C:\",
                r"C:\Users\me",
                r"C:\Users\me\.android\avd",
                r"C:\Users\me\Android\Sdk",
            ] {
                assert!(!safe_to_remove(Path::new(bad), home, None), "{bad}");
            }
            assert!(safe_to_remove(
                Path::new(r"C:\Users\me\AppData\Local\Jidr\cache"),
                home,
                None
            ));
        }
        assert!(!safe_to_remove(Path::new(r"relative\Jidr"), home, None));
    }
}
