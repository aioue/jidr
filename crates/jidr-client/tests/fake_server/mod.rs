//! A server that answers what the test tells it to, malformed or late, for
//! failures a real daemon never produces on demand.
//!
//! It is a `jidr://` host on `127.0.0.1` with a key made for the test, so it
//! runs on every OS. `hello` and `commands.list` are answered; every other
//! request waits, in the order it came, for the test to take it with
//! [`FakeServer::next`] and answer it (or not).

use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_client::ssh::SshOptions;
use jidr_core::rpc::{PROTOCOL_VERSION, Request, Response, RpcError};
use jidr_core::{JidrError, JidrPaths};
use jidr_tls::KeyPair;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

/// The most any one step may take: only a failing test waits this long.
pub const WITHIN: Duration = Duration::from_secs(60);

pub struct FakeServer {
    calls: mpsc::UnboundedReceiver<Call>,
    hang_up: broadcast::Sender<()>,
    accept: JoinHandle<()>,
}

/// A request the test has to answer.
pub struct Call {
    pub method: String,
    pub params: Value,
    id: Value,
    answers: mpsc::UnboundedSender<Response>,
}

impl Call {
    pub fn ok(self, result: Value) {
        let _ = self.answers.send(Response::ok(self.id, result));
    }

    pub fn err(self, e: &JidrError) {
        let _ = self
            .answers
            .send(Response::err(self.id, RpcError::from_jidr(e)));
    }
}

impl FakeServer {
    /// A listening server, and a client of it whose data is in `tmp`.
    pub async fn start(tmp: &Path) -> (Self, Client) {
        let key = KeyPair::generate().unwrap();
        let tls = TlsAcceptor::from(jidr_tls::server_config(&key).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, calls) = mpsc::unbounded_channel();
        let (hang_up, _) = broadcast::channel(1);
        let accept = tokio::spawn({
            let hang_up = hang_up.clone();
            async move {
                while let Ok((tcp, _)) = listener.accept().await {
                    tokio::spawn(serve(tcp, tls.clone(), tx.clone(), hang_up.subscribe()));
                }
            }
        });

        let paths = JidrPaths::under(tmp.join("client"));
        let mut hosts = Hosts::default();
        hosts
            .add_paired("fake", &format!("jidr://{addr}"), &key.pin())
            .unwrap();
        hosts.save(&paths).unwrap();
        let opts = SshOptions {
            program: None,
            reconnect_start: Some(Duration::from_millis(50)),
            reconnect_max: Some(Duration::from_millis(200)),
            reconnect_wait: Some(WITHIN),
        };
        let client = Client::connect_host_with(&paths, "fake", "test", &opts)
            .await
            .unwrap();
        let server = Self {
            calls,
            hang_up,
            accept,
        };
        (server, client)
    }

    /// The next request, which must be a `method`.
    pub async fn next(&mut self, method: &str) -> Call {
        let call = tokio::time::timeout(WITHIN, self.calls.recv())
            .await
            .unwrap_or_else(|_| panic!("no {method} came"))
            .expect("the server is listening");
        assert_eq!(call.method, method, "{}", call.params);
        call
    }

    /// Closes the open connections. The client may connect again.
    pub fn hang_up(&self) {
        let _ = self.hang_up.send(());
    }

    /// Takes a `transfer.put` and its bytes as a server without the content
    /// does, in small chunks, up to 3 at once (#180): the `transfer.put`
    /// params, the bytes, and the `transfer.finish` left to answer.
    pub async fn upload(&mut self) -> (Value, Vec<u8>, Call) {
        const CHUNK: u64 = 4;
        let put = self.next("transfer.put").await;
        let params = put.params.clone();
        let size = params["size"].as_u64().unwrap();
        put.ok(json!({ "id": "u1", "offset": 0, "chunk_size": CHUNK, "placed": false }));
        let mut bytes = Vec::new();
        while (bytes.len() as u64) < size {
            let write = self.next("transfer.write").await;
            assert_eq!(write.params["offset"], bytes.len(), "{}", write.params);
            let data = write.params["data"].as_str().unwrap();
            bytes.extend(
                base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .unwrap(),
            );
            write.ok(json!({ "offset": bytes.len(), "window": 3 }));
        }
        let finish = self.next("transfer.finish").await;
        (params, bytes, finish)
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// One connection, until either side closes it.
async fn serve(
    tcp: TcpStream,
    tls: TlsAcceptor,
    calls: mpsc::UnboundedSender<Call>,
    mut hang_up: broadcast::Receiver<()>,
) {
    let Ok(stream) = tls.accept(tcp).await else {
        return;
    };
    let (r, mut w) = tokio::io::split(stream);
    let mut lines = BufReader::new(r).lines();
    let (answers, mut out) = mpsc::unbounded_channel::<Response>();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Ok(Some(line)) = line else { return };
                let req: Request = serde_json::from_str(&line).unwrap();
                let id = req.id.unwrap();
                let known = match req.method.as_str() {
                    "hello" => json!({
                        "version": jidr_client::VERSION,
                        "protocol": PROTOCOL_VERSION,
                        "pid": 1,
                    }),
                    "commands.list" => json!([{ "id": "transfer.put" }]),
                    _ => {
                        let call = Call {
                            method: req.method,
                            params: req.params,
                            id,
                            answers: answers.clone(),
                        };
                        if calls.send(call).is_err() {
                            return;
                        }
                        continue;
                    }
                };
                let _ = answers.send(Response::ok(id, known));
            }
            Some(answer) = out.recv() => {
                let line = serde_json::to_string(&answer).unwrap() + "\n";
                if w.write_all(line.as_bytes()).await.is_err() || w.flush().await.is_err() {
                    return;
                }
            }
            _ = hang_up.recv() => return,
        }
    }
}
