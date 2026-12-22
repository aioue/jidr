//! The `bridge` and `exec` rules: a fake `ssh` that reaches a daemon.

use std::collections::BTreeMap;
use std::path::Path;

use crate::rules::Rule;

/// `bridge`: connects to the Unix socket, writes the first line, then pumps
/// stdin to the socket and the socket to stdout. Exits 0 when the socket
/// closes (after stdin closes it half-closes the socket and waits for that),
/// or non-zero when the `stop_file` appears (with `half_open`, leaving the
/// connection to the socket open).
#[cfg(unix)]
pub fn bridge(rule: &Rule, socket: &Path) -> Result<i32, String> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    use std::time::Duration;

    /// The exit of a fake killed through its `stop_file` when the rule has no
    /// `exit` (OpenSSH's own "connection failed" status).
    const STOPPED: i32 = 255;

    let sock_err = |e: std::io::Error| format!("{}: {e}", socket.display());
    let mut stream = UnixStream::connect(socket).map_err(sock_err)?;
    if let Some(line) = &rule.bridge_first_line {
        let line = crate::rules::expand(line, |k| std::env::var(k).ok());
        stream
            .write_all(format!("{line}\n").as_bytes())
            .map_err(sock_err)?;
    }
    let (tx, rx) = mpsc::channel::<i32>();
    let kept = rule
        .half_open
        .then(|| stream.try_clone())
        .transpose()
        .map_err(sock_err)?;

    let mut to_socket = stream.try_clone().map_err(sock_err)?;
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 8192];
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 || to_socket.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = to_socket.shutdown(std::net::Shutdown::Write);
    });

    let done = tx.clone();
    std::thread::spawn(move || {
        let mut out = std::io::stdout().lock();
        let mut buf = [0u8; 8192];
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 || out.write_all(&buf[..n]).and_then(|()| out.flush()).is_err() {
                break;
            }
        }
        let _ = done.send(0);
    });

    if let Some(stop) = rule.stop_file.clone() {
        let code = if rule.exit != 0 { rule.exit } else { STOPPED };
        std::thread::spawn(move || {
            loop {
                if stop.exists() {
                    if let Some(Err(e)) = kept.map(hold) {
                        eprintln!("holding the connection open: {e}");
                    }
                    let _ = std::fs::remove_file(&stop);
                    let _ = tx.send(code);
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    }
    rx.recv().map_err(|e| e.to_string())
}

/// Leaves `stream` open after this process: a `cat` that outlives it has the
/// connection as its stdin, and ends when the other side closes. It gets none
/// of our own stdio, so our caller still sees that close.
#[cfg(unix)]
fn hold(stream: std::os::unix::net::UnixStream) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    Command::new("/bin/cat")
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(stream)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

/// Unix sockets are the only transport a fake `ssh` bridges to.
#[cfg(not(unix))]
pub fn bridge(_rule: &Rule, _socket: &Path) -> Result<i32, String> {
    Err("the `bridge` rule needs Unix sockets, which this OS build doesn't have".to_string())
}

/// `exec`: runs `program` with inherited stdio, the caller's environment
/// plus `env`, and `args` (the caller's own arguments are dropped); returns
/// its exit status.
pub fn exec(
    program: &Path,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<i32, String> {
    let expand = |v: &String| crate::rules::expand(v, |name| std::env::var(name).ok());
    let vars = env.iter().map(|(k, v)| (k, expand(v)));
    let status = std::process::Command::new(program)
        .args(args.iter().map(expand))
        .envs(vars)
        .status()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    Ok(status.code().unwrap_or(1))
}
