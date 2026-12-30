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
/// How long sent data may stay unacknowledged ([`PendingLimit`]): the same
/// minute, for a peer that is lost while something is on its way to it.
pub const PENDING: Duration = Duration::from_secs(60);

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

/// Ends a connection whose sent data stays unacknowledged for too long.
///
/// Keepalive only probes an idle connection. With data on its way Linux
/// retransmits for about 15 minutes. macOS and Windows end the connection
/// within about a minute by themselves (measured), so nothing is set there.
///
/// Linux also counts the time a peer that is there reads nothing while more
/// waits for it. That suits a connection whose peer always reads, not one
/// whose output a person may pause (`| less`): [`lift`](Self::lift) it there.
#[derive(Debug)]
pub struct PendingLimit {
    /// The same socket, to lift the limit once the connection is in use.
    /// It keeps the socket open, so don't keep it longer than the connection.
    #[cfg(target_os = "linux")]
    socket: socket2::Socket,
}

impl PendingLimit {
    /// Sets `limit` ([`PENDING`], shorter in tests) on `socket`, a connected
    /// TCP socket. Dropping the result leaves it set.
    pub fn set<S>(socket: &S, limit: Duration) -> io::Result<Self>
    where
        for<'a> SockRef<'a>: From<&'a S>,
    {
        #[cfg(target_os = "linux")]
        {
            let socket = SockRef::from(socket).try_clone()?;
            socket.set_tcp_user_timeout(Some(limit))?;
            Ok(Self { socket })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (socket, limit);
            Ok(Self {})
        }
    }

    /// Takes the limit off again.
    pub fn lift(self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        self.socket.set_tcp_user_timeout(None)?;
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_limit_is_set_until_it_is_lifted() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp = std::net::TcpStream::connect(server.local_addr().unwrap()).unwrap();
        let set = || SockRef::from(&tcp).tcp_user_timeout().unwrap();
        drop(PendingLimit::set(&tcp, PENDING).unwrap());
        assert_eq!(set(), Some(PENDING));
        PendingLimit::set(&tcp, PENDING).unwrap().lift().unwrap();
        assert_eq!(set(), None);
    }
}
