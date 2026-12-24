//! TCP keepalive for the TLS transport. A peer that sleeps, changes network
//! or loses its VPN closes nothing, and an idle connection sends nothing
//! that would find out.

use std::io;
use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};

/// How long a connection is idle before the first probe, and the time between
/// probes. With [`PROBES`] a dead peer is noticed after about a minute, as
/// over `ssh` (`ServerAliveInterval=15`, `ServerAliveCountMax=3`).
const INTERVAL: Duration = Duration::from_secs(15);
/// Unanswered probes before the connection fails.
const PROBES: u32 = 3;

/// Turns keepalive on for `socket`, a connected TCP socket.
pub fn keep_alive<S>(socket: &S) -> io::Result<()>
where
    for<'a> SockRef<'a>: From<&'a S>,
{
    SockRef::from(socket).set_tcp_keepalive(
        &TcpKeepalive::new()
            .with_time(INTERVAL)
            .with_interval(INTERVAL)
            .with_retries(PROBES),
    )
}
