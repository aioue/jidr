//! Where Jidr keeps its files. Everything Jidr writes lives under these
//! directories; the Android Studio SDK and `~/.android/avd` are never written (D3).

use std::path::{Path, PathBuf};

use crate::error::{JidrError, JidrResult};

/// Set to put every Jidr directory under one root (tests, portable installs).
pub const JIDR_HOME_ENV: &str = "JIDR_HOME";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JidrPaths {
    /// `~/Library/Application Support/Jidr`; `%LOCALAPPDATA%\Jidr\data` on Windows.
    pub data: PathBuf,
    /// `~/Library/Caches/Jidr`; `%LOCALAPPDATA%\Jidr\cache` on Windows.
    pub cache: PathBuf,
    /// `~/Library/Logs/Jidr`; `%LOCALAPPDATA%\Jidr\logs` on Windows.
    pub logs: PathBuf,
}

/// Where the daemon listens (D54): a Unix socket, or a named pipe on Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    Unix(PathBuf),
    Pipe(String),
}

/// `ERROR_PIPE_BUSY`: every instance of the pipe is taken, so a server is there.
pub const ERROR_PIPE_BUSY: i32 = 231;

impl Endpoint {
    /// Whether a daemon may be at this endpoint: the socket file exists
    /// (even a stale one), or the pipe answers. The cheap readiness check.
    pub fn exists(&self) -> bool {
        match self {
            Self::Unix(p) => p.exists(),
            Self::Pipe(_) => self.is_listening(),
        }
    }

    /// Whether a daemon accepts connections here. Opens a connection and
    /// closes it at once; a busy pipe counts as listening.
    pub fn is_listening(&self) -> bool {
        match self {
            #[cfg(unix)]
            Self::Unix(p) => std::os::unix::net::UnixStream::connect(p).is_ok(),
            #[cfg(windows)]
            Self::Pipe(name) => {
                match std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(name)
                {
                    Ok(_) => true,
                    Err(e) => e.raw_os_error() == Some(ERROR_PIPE_BUSY),
                }
            }
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unix(p) => write!(f, "{}", p.display()),
            Self::Pipe(name) => f.write_str(name),
        }
    }
}

impl JidrPaths {
    /// Platform defaults, or everything under `$JIDR_HOME` when set.
    pub fn discover() -> JidrResult<Self> {
        if let Some(home) = std::env::var_os(JIDR_HOME_ENV).filter(|h| !h.is_empty()) {
            return Ok(Self::under(PathBuf::from(home)));
        }
        if cfg!(windows) {
            // `data_dir()` is the roaming profile (tens of GB of SDK would
            // roam), and `data_local_dir()` and `cache_dir()` are the same
            // folder there, so keep three folders under one local root.
            let local = dirs::data_local_dir()
                .ok_or_else(|| JidrError::unexpected("no local data directory for this user"))?;
            return Ok(Self::under(local.join("Jidr")));
        }
        let data = dirs::data_dir()
            .ok_or_else(|| JidrError::unexpected("no data directory for this user"))?
            .join("Jidr");
        let cache = dirs::cache_dir()
            .ok_or_else(|| JidrError::unexpected("no cache directory for this user"))?
            .join("Jidr");
        let logs = if cfg!(target_os = "macos") {
            dirs::home_dir()
                .ok_or_else(|| JidrError::unexpected("no home directory"))?
                .join("Library/Logs/Jidr")
        } else {
            data.join("logs")
        };
        Ok(Self { data, cache, logs })
    }

    /// All directories under one root.
    pub fn under(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            data: root.join("data"),
            cache: root.join("cache"),
            logs: root.join("logs"),
        }
    }

    /// Jidr's private Android SDK.
    pub fn sdk(&self) -> PathBuf {
        self.data.join("sdk")
    }

    /// Jidr's AVD home (`ANDROID_AVD_HOME` for every emulator we launch).
    pub fn avd_home(&self) -> PathBuf {
        self.data.join("avd")
    }

    /// The device registry.
    pub fn devices_file(&self) -> PathBuf {
        self.data.join("devices.json")
    }

    /// Files uploaded by remote clients (D53).
    pub fn transfers_dir(&self) -> PathBuf {
        self.data.join("transfers")
    }

    /// Daemon-wide settings (gap B4).
    pub fn settings_file(&self) -> PathBuf {
        self.data.join("settings.json")
    }

    /// The daemon's host identity (`hello.host.id`, D53).
    pub fn host_file(&self) -> PathBuf {
        self.data.join("host.json")
    }

    /// The remote hosts a client knows, `hosts.json` (D53).
    pub fn hosts_file(&self) -> PathBuf {
        self.data.join("hosts.json")
    }

    /// Remote hosts over TLS (D57): keys, paired clients and the listen
    /// address.
    pub fn tls_dir(&self) -> PathBuf {
        self.data.join("tls")
    }

    /// A server daemon's TLS key (D57), mode 0600.
    pub fn server_key_file(&self) -> PathBuf {
        self.tls_dir().join("server.key")
    }

    /// The clients paired with a server daemon (D57).
    pub fn paired_clients_file(&self) -> PathBuf {
        self.tls_dir().join("clients.json")
    }

    /// The address a server daemon's TLS listener binds (D57).
    pub fn listen_file(&self) -> PathBuf {
        self.tls_dir().join("listen.json")
    }

    /// This install's TLS client key (D57), mode 0600.
    pub fn client_key_file(&self) -> PathBuf {
        self.tls_dir().join("client.key")
    }

    /// The audit log of remote connections (D53).
    pub fn audit_log(&self) -> PathBuf {
        self.logs.join("audit.log")
    }

    /// License consent records (D8).
    pub fn consent_file(&self) -> PathBuf {
        self.data.join("consent.json")
    }

    /// Where the daemon listens: `<data>/daemon.sock`, or on Windows the
    /// named pipe [`pipe_name`] derives from the data directory, so
    /// `JIDR_HOME` keeps daemons apart there too.
    pub fn endpoint(&self) -> Endpoint {
        if cfg!(windows) {
            Endpoint::Pipe(pipe_name(&self.data))
        } else {
            Endpoint::Unix(self.data.join("daemon.sock"))
        }
    }

    /// Download cache (SDK archives, Magisk APKs by SHA-256).
    pub fn downloads(&self) -> PathBuf {
        self.cache.join("downloads")
    }

    /// Per-device log directory.
    pub fn device_logs(&self, device: &str) -> PathBuf {
        self.logs.join("devices").join(device)
    }
}

/// `<dir>/<name> 2026-10-13 at 14.02.07.<ext>`, made unique: where
/// screenshots and recordings go by default. `name` loses the characters
/// Windows forbids in file names, `/ : \\ " < > | ? *`, and control
/// characters (file names reach the GUI's pasteboard script).
pub fn capture_path(dir: &Path, name: &str, ext: &str) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y-%m-%d at %H.%M.%S");
    let safe = safe_file_name(name);
    let mut p = dir.join(format!("{safe} {stamp}.{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{safe} {stamp} {n}.{ext}"));
        n += 1;
    }
    p
}

fn safe_file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if matches!(c, '/' | ':' | '\\' | '"' | '<' | '>' | '|' | '?' | '*') || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect()
}

/// The daemon's named pipe for a data directory:
/// `\\.\pipe\jidr-<first 16 hex digits of the SHA-256 of its lowercased path>`.
/// Lowercased because Windows paths are case-insensitive.
pub fn pipe_name(data: &Path) -> String {
    use sha2::{Digest, Sha256};
    let key = data.to_string_lossy().to_lowercase();
    let digest = Sha256::digest(key.as_bytes());
    format!(r"\\.\pipe\jidr-{}", &hex::encode(digest)[..16])
}

/// `~/<sub>/Jidr`, e.g. `~/Pictures/Jidr` for screenshots.
pub fn capture_dir(sub: &str) -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(sub)
        .join("Jidr")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn under_root_layout() {
        let p = JidrPaths::under("/tmp/j");
        assert_eq!(p.sdk(), PathBuf::from("/tmp/j/data/sdk"));
        assert_eq!(p.avd_home(), PathBuf::from("/tmp/j/data/avd"));
        #[cfg(unix)]
        assert_eq!(
            p.endpoint(),
            Endpoint::Unix(PathBuf::from("/tmp/j/data/daemon.sock"))
        );
    }

    /// Regression (D54): on Windows `data_local_dir()` and `cache_dir()` are
    /// one folder, so cleaning caches would have deleted the SDK.
    #[test]
    fn data_cache_and_logs_are_distinct() {
        let p = JidrPaths::discover().unwrap();
        assert_ne!(p.data, p.cache);
        assert_ne!(p.data, p.logs);
        assert_ne!(p.cache, p.logs);
        assert!(!p.data.starts_with(&p.cache) && !p.cache.starts_with(&p.data));
    }

    #[test]
    fn pipe_names_follow_the_data_dir() {
        let a = pipe_name(Path::new(r"C:\Users\Me\AppData\Local\Jidr\data"));
        assert!(a.starts_with(r"\\.\pipe\jidr-"), "{a}");
        assert_eq!(a.len(), r"\\.\pipe\jidr-".len() + 16);
        assert_eq!(
            a,
            pipe_name(Path::new(r"c:\users\me\appdata\local\jidr\data")),
            "case doesn't matter on Windows"
        );
        assert_ne!(a, pipe_name(Path::new(r"C:\Temp\jidr-test\data")));
    }

    #[test]
    fn capture_names_are_safe_on_windows() {
        assert_eq!(
            safe_file_name(r#"a/b:c\d"e<f>g|h?i*j"#),
            "a-b-c-d-e-f-g-h-i-j"
        );
        assert_eq!(safe_file_name("Pixel 9 (API 35)"), "Pixel 9 (API 35)");
    }
}
