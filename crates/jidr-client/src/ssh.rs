//! The SSH transport (D53): `ssh <target> jidr daemon dial`, whose stdin and
//! stdout carry the protocol, and what `ssh`'s exit status and stderr mean.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use jidr_core::process::NoConsole;
use jidr_core::{ErrorCode, JidrError, JidrPaths, JidrResult};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use crate::hosts::SshTarget;
use crate::transport::{Reader, Writer};

/// Names the program that stands for `ssh` (tests point it at a fake).
pub const SSH_ENV: &str = "JIDR_SSH";
/// What the server runs.
const REMOTE_COMMAND: &str = "jidr daemon dial";
/// How long `ControlPersist` keeps the master connection after the last client.
const CONTROL_PERSIST_S: u32 = 60;
/// The longest control socket path we allow: macOS's `sun_path` is 104 bytes
/// (Linux 108), minus the NUL, minus the 17 bytes (`.` and 16 random
/// characters) `ssh` appends to the name while it binds the socket.
const MAX_CONTROL_PATH: usize = 104 - 1 - 17;
/// `%C` expands to the SHA-1 of the connection, in hex.
const CONTROL_NAME_LEN: usize = 40;
/// How long to wait for `ssh` to exit after the connection broke.
const EXIT_WAIT: Duration = Duration::from_secs(2);
/// The reconnect backoff of a broken connection: 1, 2, 4 ... up to 30 s.
const RECONNECT_START: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// How long a call waits for a broken connection to come back before it gets
/// the last connection error.
const RECONNECT_WAIT: Duration = Duration::from_secs(120);
/// How much of `ssh`'s stderr is kept.
const STDERR_CAP: usize = 8 * 1024;

/// How to run `ssh`.
#[derive(Debug, Clone, Default)]
pub struct SshOptions {
    /// The `ssh` program. Default: `$JIDR_SSH`, then `ssh` on `PATH`.
    pub program: Option<PathBuf>,
    /// The wait before the first reconnect (default 1 s); it doubles after
    /// each failed attempt up to `reconnect_max`.
    pub reconnect_start: Option<Duration>,
    /// The longest wait between reconnect attempts (default 30 s).
    pub reconnect_max: Option<Duration>,
    /// How long a call waits for a broken connection to come back (default
    /// 2 minutes); then it fails with the last connection error.
    pub reconnect_wait: Option<Duration>,
}

impl SshOptions {
    /// How long a call waits for a reconnect.
    pub(crate) fn wait(&self) -> Duration {
        self.reconnect_wait.unwrap_or(RECONNECT_WAIT)
    }

    /// The reconnect backoff: first wait and cap.
    pub(crate) fn backoff(&self) -> (Duration, Duration) {
        (
            self.reconnect_start.unwrap_or(RECONNECT_START),
            self.reconnect_max.unwrap_or(RECONNECT_MAX),
        )
    }

    fn program(&self) -> OsString {
        self.program
            .as_ref()
            .map(|p| p.clone().into_os_string())
            .or_else(|| std::env::var_os(SSH_ENV))
            .unwrap_or_else(|| "ssh".into())
    }
}

/// The folder for `ssh`'s control sockets: `<data>/ssh`, or
/// `/tmp/jidr-<8 hex of the SHA-256 of the data folder>` when
/// `<folder>/<%C>` would pass the socket path limit, or when the data folder's
/// path has whitespace, `"` or `%` (`ssh` splits an `-o` value on whitespace
/// and expands `%`). A pure function; the folder is created by
/// [`ensure_control_dir`].
pub fn control_dir(paths: &JidrPaths) -> PathBuf {
    let dir = paths.data.join("ssh");
    let longest = dir.as_os_str().len() + 1 + CONTROL_NAME_LEN;
    let plain = !dir
        .to_string_lossy()
        .chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '%');
    if plain && longest <= MAX_CONTROL_PATH {
        return dir;
    }
    let digest = Sha256::digest(paths.data.as_os_str().as_encoded_bytes());
    PathBuf::from("/tmp").join(format!("jidr-{}", &hex::encode(digest)[..8]))
}

/// Creates the control folder (mode `0700`) and returns it.
fn ensure_control_dir(paths: &JidrPaths) -> JidrResult<PathBuf> {
    let dir = control_dir(paths);
    let fail = |e: std::io::Error| {
        JidrError::unexpected(format!(
            "cannot create the ssh control folder {}: {e}",
            dir.display()
        ))
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(fail)?;
        // The folder under `/tmp` has a name anyone can predict: it must be a
        // real folder (not a link somewhere else) of the data folder's owner.
        let meta = std::fs::symlink_metadata(&dir).map_err(fail)?;
        let foreign = std::fs::metadata(&paths.data)
            .map(|data| data.uid() != meta.uid())
            .unwrap_or(false);
        if !meta.is_dir() || foreign {
            return Err(JidrError::unexpected(format!(
                "the ssh control folder {} is a link or belongs to another user; remove it and try again",
                dir.display()
            )));
        }
        // A folder that already existed may have looser rights.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(fail)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(&dir).map_err(fail)?;
    Ok(dir)
}

/// The arguments of `ssh` for `target`. `control` is the control socket
/// folder; without it (Windows, D10) no `Control*` option is given.
pub fn ssh_args(target: &SshTarget, control: Option<&Path>) -> Vec<OsString> {
    // The keepalive and connect timeout make a dead link end the `ssh`
    // (and so start the reconnect) instead of hanging for hours.
    let mut args: Vec<OsString> = Vec::new();
    for opt in [
        "BatchMode=yes",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
        "ConnectTimeout=10",
    ] {
        args.push("-o".into());
        args.push(opt.into());
    }
    if let Some(dir) = control {
        let mut path = OsString::from("ControlPath=");
        path.push(dir.join("%C"));
        for opt in [
            OsString::from("ControlMaster=auto"),
            path,
            OsString::from(format!("ControlPersist={CONTROL_PERSIST_S}")),
        ] {
            args.push("-o".into());
            args.push(opt);
        }
    }
    if let Some(port) = target.port {
        args.push("-p".into());
        args.push(port.to_string().into());
    }
    args.push(target.destination().into());
    args.push(REMOTE_COMMAND.into());
    args
}

/// A running `ssh`: its streams go to the handshake, the rest stays here.
pub(crate) struct Ssh {
    child: Child,
    stderr: JoinHandle<String>,
    host: String,
    destination: String,
    port: Option<u16>,
}

impl Ssh {
    /// Starts `ssh` for the host `name`. The child is killed when this drops.
    pub(crate) fn spawn(
        paths: &JidrPaths,
        name: &str,
        target: &SshTarget,
        opts: &SshOptions,
    ) -> JidrResult<(Self, Reader, Writer)> {
        // Windows' OpenSSH isn't known to support ControlMaster (D10).
        let control = if cfg!(windows) {
            None
        } else {
            Some(ensure_control_dir(paths)?)
        };
        let program = opts.program();
        let mut child = Command::new(&program)
            .no_console()
            .args(ssh_args(target, control.as_deref()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                JidrError::unexpected(format!(
                    "cannot run ssh ({}): {e}",
                    Path::new(&program).display()
                ))
            })?;
        let (Some(stdin), Some(stdout), Some(mut stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(JidrError::unexpected("ssh started without its pipes"));
        };
        let stderr = tokio::spawn(async move {
            let mut kept = Vec::new();
            let mut buf = [0u8; 1024];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                // Keep reading after the cap so `ssh` never blocks on a full pipe.
                let room = STDERR_CAP.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
            String::from_utf8_lossy(&kept).into_owned()
        });
        let ssh = Self {
            child,
            stderr,
            host: name.to_owned(),
            destination: target.destination(),
            port: target.port,
        };
        Ok((ssh, Box::new(stdout), Box::new(stdin)))
    }

    /// Turns a failed handshake into what `ssh` said, when `ssh` has ended
    /// with an error; any other error is returned as it is.
    pub(crate) async fn explain(mut self, error: JidrError) -> JidrError {
        let Ok(Ok(status)) = tokio::time::timeout(EXIT_WAIT, self.child.wait()).await else {
            return error;
        };
        if status.success() {
            return error;
        }
        let stderr = tokio::time::timeout(EXIT_WAIT, &mut self.stderr)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let ctx = Failure {
            host: &self.host,
            destination: &self.destination,
            port: self.port,
        };
        classify(&ctx, status.code(), &stderr)
    }
}

/// The error for a server whose `jidr` or daemon predates remote support
/// (D53): `daemon_stale` with `details {remote: true, server_too_old: true}`.
pub(crate) fn server_too_old(host: &str) -> JidrError {
    JidrError::new(
        ErrorCode::DaemonStale,
        format!(
            "jidr on '{host}' is older than remote support; upgrade it (or restart its daemon)"
        ),
    )
    .with_data(json!({ "remote": true, "server_too_old": true, "host": host }))
}

/// Whether `e` is what a daemon older than D53 answers to a `hello` that
/// carries `protocol`: `usage`, "unknown field `protocol`".
pub(crate) fn is_old_hello(e: &JidrError) -> bool {
    e.code == ErrorCode::Usage && e.message.contains("protocol")
}

/// Whether reconnecting can't fix `e`: a refused key, an untrusted host key,
/// no `jidr` on the server, or a server that is too old or another release.
pub(crate) fn is_permanent(e: &JidrError) -> bool {
    e.code == ErrorCode::DaemonStale
        || e.data
            .as_ref()
            .and_then(|d| d["ssh"].as_str())
            .is_some_and(|k| matches!(k, "auth" | "host_key" | "no_jidr"))
}

/// Who `ssh` was talking to, for the messages.
struct Failure<'a> {
    host: &'a str,
    destination: &'a str,
    port: Option<u16>,
}

/// The typed error for an `ssh` that exited with `exit` and said `stderr`:
/// `unexpected` with `details.ssh` of `host_key`, `auth`, `no_jidr` or
/// `unreachable`; anything else is `unexpected` with what `ssh` said.
fn classify(f: &Failure<'_>, exit: Option<i32>, stderr: &str) -> JidrError {
    let said = stderr.trim();
    let has = |needles: &[&str]| needles.iter().any(|n| said.contains(n));
    let ssh_cmd = match f.port {
        Some(p) => format!("ssh -p {p} {}", f.destination),
        None => format!("ssh {}", f.destination),
    };
    // A `jidr` from before `daemon dial` fails in its argument parser.
    if exit == Some(2) && has(&["unrecognized subcommand"]) {
        return server_too_old(f.host);
    }
    let (kind, message) = if has(&[
        "Host key verification failed",
        "REMOTE HOST IDENTIFICATION HAS CHANGED",
    ]) {
        (
            "host_key",
            format!(
                "ssh does not trust the host key of '{}'; run `{ssh_cmd}` once in a terminal to check and accept it",
                f.host
            ),
        )
    } else if has(&["Permission denied", "Too many authentication failures"]) {
        (
            "auth",
            format!(
                "'{}' refused the ssh key for {}; load a key it accepts (ssh-add) or add yours to the server's authorized_keys",
                f.host, f.destination
            ),
        )
    } else if has(&[
        "jidr: command not found",
        "jidr: not found",
        "command not found: jidr",
        "jidr: No such file or directory",
    ]) || exit == Some(127)
    {
        (
            "no_jidr",
            format!(
                "jidr is not installed on '{}', or is not on the PATH of a non-interactive ssh session; install it (https://jidr.ly) and try again",
                f.host
            ),
        )
    } else if has(&[
        "Could not resolve hostname",
        "Connection refused",
        "Connection timed out",
        "Operation timed out",
        "No route to host",
        "Network is unreachable",
        "Connection reset by",
        "Connection closed by",
    ]) {
        (
            "unreachable",
            format!("cannot reach '{}' over ssh: {said}", f.host),
        )
    } else {
        let exit = exit.map_or_else(|| "a signal".to_owned(), |c| format!("status {c}"));
        let detail = if said.is_empty() {
            String::new()
        } else {
            format!(": {said}")
        };
        return JidrError::unexpected(format!("ssh to '{}' ended with {exit}{detail}", f.host));
    };
    JidrError::new(ErrorCode::Unexpected, message).with_data(json!({ "ssh": kind, "host": f.host }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(data: &str) -> JidrPaths {
        JidrPaths {
            data: PathBuf::from(data),
            cache: PathBuf::from("/c"),
            logs: PathBuf::from("/l"),
        }
    }

    #[test]
    fn a_short_data_folder_keeps_the_control_sockets_inside_it() {
        assert_eq!(control_dir(&paths("/d")), PathBuf::from("/d/ssh"));
    }

    #[test]
    fn a_long_data_folder_falls_back_to_tmp_with_a_hash() {
        let long = format!("/Users/{}/Library/Application Support/Jidr", "a".repeat(40));
        let dir = control_dir(&paths(&long));
        let name = dir.file_name().unwrap().to_str().unwrap();
        assert_eq!(dir.parent().unwrap(), Path::new("/tmp"));
        assert!(
            name.starts_with("jidr-") && name.len() == "jidr-".len() + 8,
            "{name}"
        );
        assert!(name[5..].chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(dir, control_dir(&paths(&long)), "stable per data folder");
        assert!(dir.as_os_str().len() + 1 + CONTROL_NAME_LEN <= MAX_CONTROL_PATH);
    }

    #[test]
    fn the_arguments_carry_the_control_options_the_port_and_the_command() {
        let target = SshTarget::parse("ssh://me@mini:2222").unwrap();
        let args: Vec<String> = ssh_args(&target, Some(Path::new("/d/ssh")))
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let control_path = format!(
            "ControlPath={}",
            Path::new("/d/ssh").join("%C").to_string_lossy()
        );
        assert_eq!(
            args,
            [
                "-o",
                "BatchMode=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ControlMaster=auto",
                "-o",
                control_path.as_str(),
                "-o",
                "ControlPersist=60",
                "-p",
                "2222",
                "me@mini",
                "jidr daemon dial"
            ]
        );
        let bare = SshTarget::parse("ssh://mini").unwrap();
        let args = ssh_args(&bare, None);
        assert_eq!(
            args.len(),
            10,
            "four -o options, no Control options and no -p: {args:?}"
        );
    }

    #[test]
    fn a_data_folder_ssh_would_split_or_expand_takes_the_tmp_fallback() {
        for data in [
            "/Volumes/My SSD/j",
            "/home/a\"b/j",
            "/home/100%/j",
            "/h/a\tb",
        ] {
            let dir = control_dir(&paths(data));
            assert_eq!(dir.parent().unwrap(), Path::new("/tmp"), "{data}");
        }
    }

    /// RV2-8 / R4a-2: `is_old_hello` matches what a daemon from before D53
    /// answers to a `hello` that carries `protocol`, made the way it made it:
    /// its `HelloParams` had no `protocol` and denied unknown fields, and
    /// `parse_params` turned serde's refusal into `usage`.
    #[test]
    fn an_old_daemons_refusal_of_protocol_is_an_old_hello() {
        #[derive(Debug, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct OldHelloParams {
            version: String,
            #[serde(default)]
            client: Option<String>,
        }
        let hello = json!({ "version": "0.1.0", "client": "cli", "protocol": "0.1" });
        let e = jidr_core::provider::parse_params::<OldHelloParams>(hello).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{e:?}");
        assert!(e.message.contains("unknown field `protocol`"), "{e:?}");
        assert!(is_old_hello(&e), "{e:?}");
        // Not another refused field, nor a current daemon's protocol
        // mismatch (`daemon_stale`), which keeps its own message.
        assert!(!is_old_hello(&JidrError::usage(
            "invalid params: unknown field `name`"
        )));
        let stale = JidrError::new(
            ErrorCode::DaemonStale,
            "the server speaks protocol 0.2 but this client speaks 0.1; update the older side",
        );
        assert!(!is_old_hello(&stale));
    }

    /// RV2-8 / R4a-2: `classify` matches what a `jidr` from before `daemon
    /// dial` prints for it, made by clap as that `jidr` made it (a `daemon`
    /// command with `run` and `stop` subcommands): exit 2 and "unrecognized
    /// subcommand". Exit 2 alone, or the words with another exit, isn't it.
    #[test]
    fn an_old_jidrs_clap_error_for_dial_is_server_too_old() {
        let old_jidr = clap::Command::new("jidr").subcommand(
            clap::Command::new("daemon")
                .subcommand(clap::Command::new("run"))
                .subcommand(clap::Command::new("stop")),
        );
        let e = old_jidr
            .try_get_matches_from(["jidr", "daemon", "dial"])
            .unwrap_err();
        let stderr = e.render().to_string();
        assert!(stderr.contains("unrecognized subcommand"), "{stderr}");
        let f = Failure {
            host: "mini",
            destination: "me@mini",
            port: None,
        };
        let classified = classify(&f, Some(e.exit_code()), &stderr);
        assert_eq!(classified.code, ErrorCode::DaemonStale, "{classified:?}");
        let data = classified.data.unwrap();
        assert_eq!(data["remote"], true);
        assert_eq!(data["server_too_old"], true);

        let other = classify(&f, Some(2), "error: unexpected argument '--x' found\n");
        assert_ne!(other.code, ErrorCode::DaemonStale, "{other:?}");
        let other_exit = classify(&f, Some(1), &stderr);
        assert_ne!(other_exit.code, ErrorCode::DaemonStale, "{other_exit:?}");
    }

    #[test]
    fn only_errors_a_retry_cannot_fix_are_permanent() {
        let f = Failure {
            host: "mini",
            destination: "me@mini",
            port: None,
        };
        let auth = classify(&f, Some(255), "mini: Permission denied (publickey).\n");
        assert!(is_permanent(&auth));
        let down = classify(
            &f,
            Some(255),
            "ssh: connect to host mini: Connection refused\n",
        );
        assert!(!is_permanent(&down));
        assert!(is_permanent(&server_too_old("mini")));
        assert!(!is_permanent(&JidrError::unexpected("connection lost")));
    }

    #[cfg(unix)]
    struct Removed(PathBuf);

    #[cfg(unix)]
    impl Drop for Removed {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_control_folder_is_made_private_and_a_planted_link_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let tmp = tempfile::tempdir().unwrap();
        // Long enough that the folder falls back to `/tmp/jidr-<hash>`.
        let data = tmp.path().join("d".repeat(90));
        std::fs::create_dir_all(&data).unwrap();
        let p = JidrPaths {
            data,
            cache: tmp.path().join("c"),
            logs: tmp.path().join("l"),
        };
        let dir = control_dir(&p);
        assert!(dir.starts_with("/tmp"), "{}", dir.display());
        let _removed = Removed(dir.clone());

        assert_eq!(ensure_control_dir(&p).unwrap(), dir);
        assert_eq!(mode(&dir), 0o700);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_control_dir(&p).unwrap();
        assert_eq!(mode(&dir), 0o700, "looser rights are taken back");
        std::fs::remove_dir_all(&dir).unwrap();

        // Someone planted a link at the predictable name.
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &dir).unwrap();
        let e = ensure_control_dir(&p).unwrap_err();
        assert!(e.message.contains(&*dir.to_string_lossy()), "{}", e.message);
        assert_ne!(
            mode(&elsewhere),
            0o700,
            "the link's target was not chmod'ed"
        );
    }
}
