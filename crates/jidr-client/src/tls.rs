//! The TLS transport (D57): a `jidr://` host's listener, reached with this
//! install's client key (`<data>/tls/client.key`, created on first use) and
//! accepting only the server key the host's `pin` names.
//!
//! Failures are `unexpected` with `details.tls`: `pin_mismatch` (the server's
//! key changed; a retry can't fix it), `unreachable` (no TCP connection) or
//! `handshake` (the TLS handshake failed or took too long). A `usage` answer
//! with `details.reason: "not_paired"` (the key was revoked on the server)
//! can't be fixed by a retry either. Nothing here logs or puts in an error a
//! private key or a pairing secret.

use std::sync::Arc;
use std::time::Duration;

use jidr_core::{ErrorCode, JidrError, JidrPaths, JidrResult};
use jidr_tls::{KeyPair, PENDING, PendingLimit, Pin};
use serde_json::json;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;

use crate::transport::{Reader, Writer};

/// How long the TCP connection and the TLS handshake may take together.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The name sent in SNI when the host isn't one rustls accepts (the server
/// ignores it: keys are pinned, not names).
const FALLBACK_NAME: &str = "jidr";

/// Where a `jidr://` host's listener is, and a client configuration that
/// presents this install's key and trusts only the host's pinned key.
#[derive(Clone)]
pub(crate) struct TlsTarget {
    host: String,
    port: u16,
    config: Arc<ClientConfig>,
}

impl TlsTarget {
    /// Loads the client key (creating it on first use) and pins `pin`.
    pub(crate) fn new(paths: &JidrPaths, host: &str, port: u16, pin: Pin) -> JidrResult<Self> {
        let key = KeyPair::load_or_create(&paths.client_key_file())?;
        Ok(Self {
            host: host.to_owned(),
            port,
            config: jidr_tls::client_config(&key, pin)?,
        })
    }

    /// Opens the TCP connection and does the handshake, within 10 s. `name`
    /// is the host's name on this machine, for the errors; `stream` says that
    /// the connection is for a `stream.open`.
    pub(crate) async fn connect(&self, name: &str, stream: bool) -> JidrResult<(Reader, Writer)> {
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        let tcp = match tokio::time::timeout_at(deadline, dial(&self.host, self.port, stream)).await
        {
            Ok(Ok(tcp)) => tcp,
            Ok(Err(e)) => {
                return Err(failure(
                    "unreachable",
                    name,
                    format!("cannot reach '{name}' ({}): {e}", self.address()),
                ));
            }
            Err(_) => {
                return Err(failure(
                    "unreachable",
                    name,
                    format!(
                        "cannot reach '{name}' ({}): no answer within {} s",
                        self.address(),
                        CONNECT_TIMEOUT.as_secs()
                    ),
                ));
            }
        };
        let server = ServerName::try_from(self.host.clone())
            .or_else(|_| ServerName::try_from(FALLBACK_NAME))
            .map_err(|e| JidrError::unexpected(format!("TLS server name: {e}")))?;
        let connector = TlsConnector::from(self.config.clone());
        let stream = match tokio::time::timeout_at(deadline, connector.connect(server, tcp)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) if jidr_tls::is_pin_mismatch(&e) => {
                return Err(failure(
                    "pin_mismatch",
                    name,
                    format!(
                        "the key of '{name}' ({}) is not the one it was paired with; if the server's key changed on purpose, remove the host and pair it again",
                        self.address()
                    ),
                ));
            }
            Ok(Err(e)) => {
                return Err(failure(
                    "handshake",
                    name,
                    format!("the TLS handshake with '{name}' failed: {e}"),
                ));
            }
            Err(_) => {
                return Err(failure(
                    "handshake",
                    name,
                    format!(
                        "the TLS handshake with '{name}' did not finish within {} s",
                        CONNECT_TIMEOUT.as_secs()
                    ),
                ));
            }
        };
        let (r, w) = tokio::io::split(stream);
        Ok((Box::new(r), Box::new(w)))
    }

    /// `host:port`, with an IPv6 host in brackets.
    fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// The TCP connection, with keepalive: a call waiting for an answer from a
/// server that is gone then fails, and the reconnect starts. A `stream` has
/// no limit on unacknowledged data: what reads it on the device may pause.
async fn dial(host: &str, port: u16, stream: bool) -> std::io::Result<TcpStream> {
    let tcp = TcpStream::connect((host, port)).await?;
    jidr_tls::keep_alive(&tcp)?;
    if !stream {
        PendingLimit::set(&tcp, PENDING)?;
    }
    Ok(tcp)
}

fn failure(kind: &str, name: &str, message: String) -> JidrError {
    JidrError::new(ErrorCode::Unexpected, message).with_data(json!({ "tls": kind, "host": name }))
}

/// The `reason` of an error answer, if any.
pub(crate) fn reason(e: &JidrError) -> Option<&str> {
    e.data.as_ref().and_then(|d| d["reason"].as_str())
}

/// Whether reconnecting can't fix `e`: the server's key changed, this
/// client's key isn't paired any more, or the server is too old or another
/// release (as over `ssh`).
pub(crate) fn is_permanent(e: &JidrError) -> bool {
    e.code == ErrorCode::DaemonStale
        || e.data.as_ref().and_then(|d| d["tls"].as_str()) == Some("pin_mismatch")
        || (e.code == ErrorCode::Usage && reason(e) == Some("not_paired"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_connection_probes_an_idle_peer() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let tcp = dial("127.0.0.1", port, false).await.unwrap();
        let socket = socket2::SockRef::from(&tcp);
        assert!(socket.keepalive().unwrap());
        #[cfg(unix)]
        assert_eq!(
            socket.tcp_keepalive_time().unwrap(),
            Duration::from_secs(15)
        );
    }

    /// Regression (#290): with data on its way to a server that was gone,
    /// Linux took about 15 minutes to notice.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn unacknowledged_data_is_limited_except_on_a_stream() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        for (stream, limit) in [(false, Some(PENDING)), (true, None)] {
            let tcp = dial("127.0.0.1", port, stream).await.unwrap();
            let set = socket2::SockRef::from(&tcp).tcp_user_timeout().unwrap();
            assert_eq!(set, limit, "stream: {stream}");
        }
    }

    #[test]
    fn only_a_changed_key_or_a_revoked_client_is_permanent() {
        assert!(is_permanent(&failure("pin_mismatch", "mini", "x".into())));
        assert!(!is_permanent(&failure("unreachable", "mini", "x".into())));
        assert!(!is_permanent(&failure("handshake", "mini", "x".into())));
        let revoked = JidrError::usage("not paired").with_data(json!({ "reason": "not_paired" }));
        assert!(is_permanent(&revoked));
        let refused = JidrError::usage("refused").with_data(json!({ "reason": "pair_refused" }));
        assert!(!is_permanent(&refused));
        assert!(!is_permanent(&JidrError::unexpected("connection lost")));
    }

    /// CR-3: a server on another protocol isn't redialled forever.
    #[test]
    fn a_stale_server_is_permanent() {
        let stale = JidrError::new(ErrorCode::DaemonStale, "the server speaks protocol 0.2")
            .with_data(json!({ "remote": true }));
        assert!(is_permanent(&stale));
    }
}
