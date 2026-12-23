//! A saved `jidr://` host over TLS (D57), on every OS: the server is a small
//! responder on `jidr_tls::server_config`, since the daemon's own listener
//! runs on Unix only (`tls.rs` tests against that one).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_core::rpc::PROTOCOL_VERSION;
use jidr_core::{ErrorCode, JidrPaths};
use jidr_tls::{KeyPair, Pin};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

/// What answers `jidr://127.0.0.1:<port>`: `hello` like a daemon of this
/// release, and any other method with its own name.
struct Responder {
    url: String,
    key: KeyPair,
    /// The pin of each client that finished a handshake.
    clients: Arc<Mutex<Vec<Pin>>>,
}

impl Responder {
    async fn start() -> Self {
        let key = KeyPair::generate().unwrap();
        let acceptor = TlsAcceptor::from(jidr_tls::server_config(&key).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("jidr://{}", listener.local_addr().unwrap());
        let clients = Arc::new(Mutex::new(Vec::new()));
        let seen = clients.clone();
        // Ends with the test's runtime.
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let (acceptor, seen) = (acceptor.clone(), seen.clone());
                tokio::spawn(async move {
                    // A client that expects another key ends the handshake.
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let pin = jidr_tls::peer_pin(tls.get_ref().1).unwrap();
                    seen.lock().unwrap().push(pin);
                    let (r, mut w) = tokio::io::split(tls);
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: Value = serde_json::from_str(&line).unwrap();
                        let mut reply = answer(&request).to_string();
                        reply.push('\n');
                        if w.write_all(reply.as_bytes()).await.is_err() || w.flush().await.is_err()
                        {
                            return;
                        }
                    }
                });
            }
        });
        Self { url, key, clients }
    }

    /// Saves this server in `paths`' `hosts.json` as `lab`, with the key `pin`.
    fn save(&self, paths: &JidrPaths, pin: &Pin) {
        let mut hosts = Hosts::default();
        hosts.add_paired("lab", &self.url, pin).unwrap();
        hosts.save(paths).unwrap();
    }
}

fn answer(request: &Value) -> Value {
    let result = match request["method"].as_str() {
        Some("hello") => json!({
            "version": request["params"]["version"],
            "protocol": PROTOCOL_VERSION,
            "pid": 1,
        }),
        method => json!({ "method": method }),
    };
    json!({ "jsonrpc": "2.0", "id": request["id"], "result": result })
}

#[tokio::test]
async fn a_jidr_host_answers_over_tls_and_the_client_key_is_made_once() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = JidrPaths::under(tmp.path().join("client"));
    let server = Responder::start().await;
    server.save(&paths, &server.key.pin());
    let key_file = paths.client_key_file();
    assert!(!key_file.exists());

    for _ in 0..2 {
        let c = Client::connect_host(&paths, "lab", "test").await.unwrap();
        assert!(c.is_remote());
        let r = c.call("device.list", json!({})).await.unwrap();
        assert_eq!(r["method"], "device.list", "{r}");
    }

    // One key for both, saved whole under its name, with nothing left over.
    let pin = KeyPair::load_or_create(&key_file)
        .unwrap()
        .pin()
        .to_string();
    let seen: Vec<String> = server
        .clients
        .lock()
        .unwrap()
        .iter()
        .map(Pin::to_string)
        .collect();
    assert_eq!(seen, [pin.clone(), pin]);
    let files: Vec<_> = std::fs::read_dir(key_file.parent().unwrap())
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    assert_eq!(files, [key_file]);
}

#[tokio::test]
async fn a_jidr_host_with_another_key_is_pin_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = JidrPaths::under(tmp.path().join("client"));
    let server = Responder::start().await;
    server.save(&paths, &KeyPair::generate().unwrap().pin());

    let e = Client::connect_host(&paths, "lab", "test")
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Unexpected, "{e:?}");
    let data = e.data.clone().unwrap_or_default();
    assert_eq!(
        (&data["tls"], &data["host"]),
        (&json!("pin_mismatch"), &json!("lab")),
        "{e:?}"
    );
}
