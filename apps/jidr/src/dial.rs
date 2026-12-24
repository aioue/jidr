//! `jidr daemon dial`: what `ssh host jidr daemon dial` runs on a server (D53).
//! It writes one `dial` line, then copies bytes between stdin/stdout and the
//! local daemon's endpoint, starting the daemon when none answers. Nothing is
//! parsed after the first line, and nothing but the daemon's bytes goes to
//! stdout: errors go to stderr, even with `--json`.
//!
//! Run from an `ssh` session (`SSH_CONNECTION` or `SSH_CLIENT` is set), the
//! environment may hold the client's own variables: an sshd with `AcceptEnv
//! JIDR_*` lets them through. So there `dial` honours no program override
//! (`JIDR_DAEMON_BIN`, `JIDR_LAUNCHCTL`): the daemon it starts is this very
//! `jidr`, and that daemon gets no `JIDR_*` variable but `JIDR_HOME`
//! (GAPS RF29). The variables can't say where they came from, so an
//! override a server's own forced command sets is ignored there too; tests
//! need none, since their daemon is already running when `dial` connects.

use std::io::{Read, Write};
use std::time::Duration;

use jidr_client::{SpawnOptions, connect_raw, spawn_daemon};
use jidr_core::rpc::DIAL_METHOD;
use jidr_core::{JidrError, JidrPaths, JidrResult};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

/// How long to wait for the daemon to close after stdin closed or a write to it failed.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
#[cfg(target_os = "macos")]
use crate::server::{LAUNCHCTL_ENV, LAUNCHD_LABEL, home_uid};

pub fn main() -> u8 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail(&JidrError::unexpected(format!("tokio runtime: {e}"))),
    };
    match rt.block_on(run()) {
        Ok(()) => 0,
        Err(e) => fail(&e),
    }
}

fn fail(e: &JidrError) -> u8 {
    crate::output::note(format_args!("error: {}", e.message));
    e.code.exit_code()
}

async fn run() -> JidrResult<()> {
    let paths = JidrPaths::discover()?;
    let mut refused = None;
    let connected = connect_raw(&paths, || start_daemon(&paths, &mut refused), None).await;
    let (daemon_rx, mut daemon_tx) = connected.map_err(|e| with_cause(e, refused))?;
    daemon_tx
        .write_all(dial_line().as_bytes())
        .await
        .map_err(|e| JidrError::unexpected(format!("writing to the daemon: {e}")))?;

    bridge(daemon_rx, daemon_tx, spawn_stdin(), std::io::stdout()).await
}

/// Copies stdin's chunks to the daemon and the daemon's bytes to `stdout`
/// until the daemon ends the connection. Once stdin ends, or a write to the
/// daemon fails, stdin is no longer copied, but what the daemon already sent
/// still is, for at most [`CLOSE_WAIT`]. A write fails when the daemon has
/// already closed the connection: a shell that exited while the client's last
/// bytes were on their way, say. Its close frame, which carries the exit
/// code, is still unread, and the client waits for it.
async fn bridge<R, W, O>(
    mut daemon_rx: R,
    mut daemon_tx: W,
    mut stdin: mpsc::Receiver<Vec<u8>>,
    mut stdout: O,
) -> JidrResult<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    O: Write,
{
    let mut stdin_open = true;
    let mut deadline: Option<tokio::time::Instant> = None;
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        tokio::select! {
            read = daemon_rx.read(&mut buf) => match read {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    // The SSH side is gone: nobody is left to answer.
                    if stdout.write_all(&buf[..n]).and_then(|()| stdout.flush()).is_err() {
                        return Ok(());
                    }
                }
                Err(e) => return Err(JidrError::unexpected(format!("reading from the daemon: {e}"))),
            },
            chunk = stdin.recv(), if stdin_open => {
                let ended = match chunk {
                    // A failed write leaves the daemon's last bytes to read.
                    Some(chunk) => daemon_tx.write_all(&chunk).await.is_err(),
                    None => {
                        let _ = daemon_tx.shutdown().await;
                        true
                    }
                };
                if ended {
                    stdin_open = false;
                    deadline = Some(tokio::time::Instant::now() + CLOSE_WAIT);
                }
            },
            () = wait_until(deadline), if deadline.is_some() => return Ok(()),
        }
    }
}

async fn wait_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d).await,
        None => std::future::pending().await,
    }
}

/// The `dial` notification with the SSH environment that is set.
fn dial_line() -> String {
    let mut params = Map::new();
    for (key, var) in [
        ("ssh_client", "SSH_CLIENT"),
        ("ssh_connection", "SSH_CONNECTION"),
    ] {
        if let Ok(v) = std::env::var(var) {
            params.insert(key.into(), Value::String(v));
        }
    }
    let mut line = json!({ "jsonrpc": "2.0", "method": DIAL_METHOD, "params": params }).to_string();
    line.push('\n');
    line
}

/// Reads stdin on a thread (the workspace's tokio has no `io-std`) and sends
/// its chunks; the channel closes at end of input.
fn spawn_stdin() -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel(8);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

/// Whether `dial` runs from an `ssh` session, whose environment a client
/// may have set.
fn in_ssh_session() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_CLIENT").is_some()
}

/// Starts the daemon: through launchd when this Mac has the server's service
/// installed, else detached, as the client does. When launchd refuses (nobody
/// is logged in, say), the daemon is started detached too, so the server can
/// still be reached: a warning goes to stderr and why goes to `refused`
/// (#186). In an `ssh` session the detached daemon is this `jidr`, with no
/// `JIDR_*` overrides (RF29).
fn start_daemon(paths: &JidrPaths, refused: &mut Option<JidrError>) -> JidrResult<()> {
    let ssh = in_ssh_session();
    match start_service(ssh) {
        Some(Ok(())) => return Ok(()),
        Some(Err(e)) => {
            // Not `eprintln!`: it panics when stderr is closed.
            let _ = writeln!(
                std::io::stderr(),
                "warning: {}; starting a daemon outside the GUI session instead, where iOS simulators may not work",
                e.message
            );
            *refused = Some(e);
        }
        None => {}
    }
    let opts = if ssh {
        let program = std::env::current_exe()
            .map_err(|e| JidrError::unexpected(format!("finding this jidr's path: {e}")))?;
        SpawnOptions {
            program: Some(program),
            ssh_session: true,
            ..SpawnOptions::default()
        }
    } else {
        SpawnOptions::default()
    };
    spawn_daemon(paths, &opts)
}

/// `e`, also naming why launchd had `refused` to start the daemon before.
fn with_cause(mut e: JidrError, refused: Option<JidrError>) -> JidrError {
    if let Some(cause) = refused {
        e.message = format!("{}; before that, {}", e.message, cause.message);
    }
    e
}

/// Asks launchd for the daemon; `None` when this Mac has no LaunchAgent.
#[cfg(target_os = "macos")]
fn start_service(ssh: bool) -> Option<JidrResult<()>> {
    launch_agent().map(|home| kickstart(&home, ssh))
}

/// Only a Mac's service has to start the daemon itself.
#[cfg(not(target_os = "macos"))]
fn start_service(_ssh: bool) -> Option<JidrResult<()>> {
    None
}

/// The home directory, when it holds the server's LaunchAgent plist.
#[cfg(target_os = "macos")]
fn launch_agent() -> Option<std::path::PathBuf> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    let plist = home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist"));
    plist.is_file().then_some(home)
}

/// `launchctl kickstart gui/<uid>/ly.jidr.daemon`, the uid being the home
/// directory's owner. `JIDR_LAUNCHCTL` names the program, except in an `ssh`
/// session (RF29).
#[cfg(target_os = "macos")]
fn kickstart(home: &std::path::Path, ssh: bool) -> JidrResult<()> {
    let uid = home_uid(home)?;
    let program = std::env::var_os(LAUNCHCTL_ENV)
        .filter(|_| !ssh)
        .unwrap_or_else(|| "launchctl".into());
    let target = format!("gui/{uid}/{LAUNCHD_LABEL}");
    let out = std::process::Command::new(&program)
        .args(["kickstart", &target])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            JidrError::unexpected(format!(
                "cannot run {} kickstart {target}: {e}",
                program.to_string_lossy()
            ))
        })?;
    if out.status.success() {
        Ok(())
    } else {
        Err(JidrError::unexpected(format!(
            "launchctl kickstart {target} failed: {} (log in to the Mac, or turn on automatic login, so the LaunchAgent is loaded)",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::sync::oneshot;

    use super::*;

    /// The writing half of a connection the daemon has already closed: every
    /// write fails, and the first failure is reported once.
    struct Closed(Option<oneshot::Sender<()>>);

    impl AsyncWrite for Closed {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<io::Result<usize>> {
            if let Some(failed) = self.0.take() {
                let _ = failed.send(());
            }
            Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// Regression: a remote shell that exited while the client's last bytes
    /// (`exit\n` at the end of a piped stdin) were on their way had its
    /// connection closed by the daemon before `dial` wrote them. The write
    /// failed and `dial` exited, dropping the close frame (and the exit code)
    /// the daemon had sent, so the client said "stream to <host> broke" and
    /// exited 1. Here the daemon's bytes become readable only after the write
    /// failed, so that order is forced every run.
    #[tokio::test]
    async fn after_a_failed_write_what_the_daemon_sent_still_reaches_stdout() {
        let (daemon_rx, mut daemon) = tokio::io::duplex(1024);
        let (failed, write_failed) = oneshot::channel();
        let daemon_task = tokio::spawn(async move {
            write_failed.await.unwrap();
            daemon.write_all(b"the close frame").await.unwrap();
            // Dropped: the daemon ends the connection.
        });
        // Stdin stays open: only the failed write ends its copy.
        let (stdin_tx, stdin) = mpsc::channel(1);
        stdin_tx.send(b"exit\n".to_vec()).await.unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(10),
            bridge(daemon_rx, Closed(Some(failed)), stdin, &mut out),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "the close frame");
        daemon_task.await.unwrap();
        drop(stdin_tx);
    }
}
