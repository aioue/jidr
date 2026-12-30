//! `jidr remote adb <host>/<device>` (D53): a local port that reaches an
//! emulator's adb port on another computer, so the adb on this one can
//! `adb connect` to it. Each accepted connection is its own `adb` pipe
//! (`stream.open`); the port listens on `127.0.0.1` only (GAPS ST-1).

use std::env::consts::EXE_SUFFIX;
use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jidr_client::Client;
use jidr_client::stream::StreamOpenParams;
use jidr_core::process::NoConsole;
use jidr_core::{JidrError, JidrPaths, JidrResult};
use jidr_sdk::Sdk;
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::output::Out;

/// The ports a local adb scans for emulators: a forward inside them would be
/// listed as `emulator-N`.
const EMULATOR_PORTS: std::ops::RangeInclusive<u16> = 5555..=5585;

/// How many times a free port outside [`EMULATOR_PORTS`] is tried for.
const FREE_PORT_TRIES: usize = 50;

pub async fn run(
    client: Client,
    paths: &JidrPaths,
    out: Out,
    host: &str,
    device: &str,
    port: Option<u16>,
) -> JidrResult<()> {
    reject_phone(&client, host, device).await?;
    // One probe stream, closed at once: an unknown or stopped device
    // (`not_found`) and a server too old for streams (`daemon_stale`) fail
    // here, before listening and before the "is at" line. It returns no token.
    let mut probe = client.open_stream(adb_params(device)).await?.split().1;
    let _ = probe.close().await;
    let listener = listen(port).await?;
    let port = listener
        .local_addr()
        .map_err(|e| JidrError::unexpected(format!("the forwarded port: {e}")))?
        .port();
    let addr = format!("127.0.0.1:{port}");
    let adb = find_adb(paths).await;

    // adb connects while we accept, so the accept loop runs alongside.
    let serving = serve(Arc::new(client), listener, device.to_owned());
    let session = async {
        // Polled once now, so a Ctrl-C from here on is caught, not fatal.
        let mut ctrl_c = std::pin::pin!(tokio::signal::ctrl_c());
        let _ = tokio::time::timeout(Duration::ZERO, ctrl_c.as_mut()).await;
        let connected = match &adb {
            Some(adb) => connect(adb, &addr, out).await,
            None => false,
        };
        let v = json!({
            "host": host,
            "device": device,
            "port": port,
            "adb_connected": connected,
            "adb": adb.as_ref().map(|a| a.to_string_lossy()),
        });
        out.ok(&v, |_| match (&adb, connected) {
            (Some(adb), true) => format!(
                "{host}/{device} is at {addr} (adb -s {addr} …), connected with {}",
                adb.display()
            ),
            (Some(adb), false) => format!(
                "{host}/{device} is forwarded to {addr}, but `adb connect` failed with {}; run `adb connect {addr}` yourself.",
                adb.display()
            ),
            (None, _) => format!(
                "{host}/{device} is forwarded to {addr}. adb wasn't found; run `adb connect {addr}`."
            ),
        });
        if !out.json && !out.quiet {
            crate::output::note("Press Ctrl-C to stop forwarding.");
        }
        let _ = ctrl_c.await;
        if let (Some(adb), true) = (&adb, connected) {
            let _ = run_adb(adb, &["disconnect", &addr]).await;
        }
    };
    tokio::select! {
        r = serving => r,
        () = session => Ok(()),
    }
}

/// A phone serial isn't an emulator: there's nothing to forward.
async fn reject_phone(client: &Client, host: &str, device: &str) -> JidrResult<()> {
    // A host without adb can't list phones; the device check names the rest.
    let Ok(phones) = client.call("physical.list", json!({})).await else {
        return Ok(());
    };
    let is_phone = phones
        .as_array()
        .is_some_and(|l| l.iter().any(|p| p["serial"] == device));
    if is_phone {
        return Err(JidrError::usage(format!(
            "{device} is a USB phone on {host}, not an emulator; `jidr remote adb` forwards emulators (try `jidr phone shell {host}/{device}`)"
        )));
    }
    Ok(())
}

/// Binds `127.0.0.1:<port>`; without a port, a free one outside the range a
/// local adb scans for emulators.
async fn listen(port: Option<u16>) -> JidrResult<TcpListener> {
    let bind = |port: u16| TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
    if let Some(port) = port {
        return bind(port)
            .await
            .map_err(|e| JidrError::busy(format!("can't listen on 127.0.0.1:{port}: {e}")));
    }
    for _ in 0..FREE_PORT_TRIES {
        let listener = bind(0)
            .await
            .map_err(|e| JidrError::unexpected(format!("can't listen on 127.0.0.1: {e}")))?;
        let free = listener
            .local_addr()
            .is_ok_and(|a| !EMULATOR_PORTS.contains(&a.port()));
        if free {
            return Ok(listener);
        }
    }
    Err(JidrError::unexpected(
        "no free port outside 5555-5585 on 127.0.0.1; give one with --port",
    ))
}

/// Gives every accepted connection its own `adb` pipe to `device`. Never
/// returns on its own.
async fn serve(client: Arc<Client>, listener: TcpListener, device: String) -> JidrResult<()> {
    // Dropping the set (Ctrl-C) ends every pipe.
    let mut pipes = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((tcp, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                pipes.spawn(pipe(client.clone(), tcp, device.clone()));
            }
            // Reap finished pipes so the set stays small.
            Some(_) = pipes.join_next(), if !pipes.is_empty() => {}
        }
    }
}

/// The `adb` pipe to `device`.
fn adb_params(device: &str) -> StreamOpenParams {
    StreamOpenParams {
        kind: "pipe".into(),
        target: "adb".into(),
        device: device.to_owned(),
        ..Default::default()
    }
}

/// One connection: open the stream, copy bytes both ways until a side ends.
/// A failure closes the connection (adb sees it drop and says so).
async fn pipe(client: Arc<Client>, tcp: TcpStream, device: String) {
    let Ok(stream) = client.open_stream(adb_params(&device)).await else {
        return;
    };
    let _ = stream.pump(tcp).await;
}

/// `adb connect <addr>`; adb exits 0 even when it can't connect, so its
/// words count too.
async fn connect(adb: &Path, addr: &str, out: Out) -> bool {
    match run_adb(adb, &["connect", addr]).await {
        Some(o) => {
            let said = String::from_utf8_lossy(&o.stdout).to_string()
                + &String::from_utf8_lossy(&o.stderr);
            let ok = o.status.success() && connected_says(&said);
            if !ok && !out.json && !out.quiet {
                crate::output::note(format_args!("adb connect {addr}: {}", said.trim()));
            }
            ok
        }
        None => false,
    }
}

/// How long one adb command gets before it is given up on.
const ADB_TIMEOUT: Duration = Duration::from_secs(15);

/// Runs adb on this computer with no console window, no stdin and a time
/// limit; `None` when it can't run or doesn't finish in time.
async fn run_adb(adb: &Path, args: &[&str]) -> Option<std::process::Output> {
    let mut cmd = tokio::process::Command::new(adb);
    cmd.no_console()
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    tokio::time::timeout(ADB_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()
}

/// Whether the words of `adb connect` mean it connected.
fn connected_says(said: &str) -> bool {
    let said = said.to_lowercase();
    !said.contains("failed") && !said.contains("cannot") && !said.contains("unable")
}

/// The adb to run on this computer: the one on the `PATH`, Jidr's own SDK's,
/// then Android Studio's. The `PATH` comes first because that is the adb the
/// user types next: another version restarts the adb server, which drops the
/// `adb connect` made here (#187).
async fn find_adb(paths: &JidrPaths) -> Option<PathBuf> {
    if let Some(adb) = adb_on_path(std::env::var_os("PATH")).await {
        return Some(adb);
    }
    [Some(Sdk::private(paths)), Sdk::studio()]
        .into_iter()
        .flatten()
        .find(|sdk| sdk.has_adb())
        .map(|sdk| sdk.adb())
}

/// The first adb on `path` that runs, as an absolute path. `adb version`
/// doesn't touch the adb server.
async fn adb_on_path(path: Option<OsString>) -> Option<PathBuf> {
    let name = format!("adb{EXE_SUFFIX}");
    for dir in std::env::split_paths(&path?) {
        let Ok(adb) = std::path::absolute(dir.join(&name)) else {
            continue;
        };
        if adb.is_file()
            && run_adb(&adb, &["version"])
                .await
                .is_some_and(|o| o.status.success())
        {
            return Some(adb);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use jidr_testkit::install_fake;

    use super::*;

    #[test]
    fn adb_connect_words() {
        assert!(connected_says("connected to 127.0.0.1:6000\n"));
        assert!(connected_says("already connected to 127.0.0.1:6000\n"));
        assert!(!connected_says("failed to connect to '127.0.0.1:6000'\n"));
        assert!(!connected_says(
            "cannot connect to 127.0.0.1:6000: refused\n"
        ));
    }

    #[tokio::test]
    async fn the_first_adb_on_the_path_that_runs_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let [empty, not_a_program, broken, works] =
            ["empty", "not-a-program", "broken", "works"].map(|d| dir.path().join(d));
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&not_a_program).unwrap();
        std::fs::write(not_a_program.join(format!("adb{EXE_SUFFIX}")), b"").unwrap();
        install_fake(&broken, "adb", &json!([{ "exit": 1 }])).unwrap();
        let adb = install_fake(&works, "adb", &json!([{ "args": ["version"] }])).unwrap();

        let path = std::env::join_paths([&empty, &not_a_program, &broken]).unwrap();
        assert_eq!(adb_on_path(Some(path)).await, None);
        let path = std::env::join_paths([&empty, &not_a_program, &broken, &works]).unwrap();
        assert_eq!(adb_on_path(Some(path)).await, Some(adb));
        assert_eq!(adb_on_path(None).await, None);
    }

    #[tokio::test]
    async fn a_free_port_avoids_the_emulator_range_and_a_given_one_is_exact() {
        let free = listen(None).await.unwrap();
        let port = free.local_addr().unwrap().port();
        assert!(!EMULATOR_PORTS.contains(&port), "{port}");
        assert!(free.local_addr().unwrap().ip().is_loopback());
        // The same port again is refused.
        assert!(listen(Some(port)).await.is_err());
        drop(free);
        let again = listen(Some(port)).await.unwrap();
        assert_eq!(again.local_addr().unwrap().port(), port);
    }
}
