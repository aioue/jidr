//! A raw-socket client on top of `jidr_daemon::testing::TestDaemon`.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use jidr_backend::fake::FakeBackend;
use jidr_client::transport::{Reader, Writer};
use jidr_core::provider::CommandProvider;
use jidr_core::{Endpoint, JidrPaths};
use jidr_daemon::Daemon;
use jidr_daemon::testing::TestDaemon;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[cfg(feature = "emulator")]
pub mod emulator;

pub struct Harness {
    pub tmp: tempfile::TempDir,
    pub paths: JidrPaths,
    pub backend: Arc<FakeBackend>,
    pub daemon: Arc<Daemon>,
    inner: TestDaemon,
}

impl Harness {
    pub async fn start() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let inner = TestDaemon::start(tmp.path()).await.unwrap();
        Self::wrap(tmp, inner)
    }

    /// A daemon with extra command providers.
    pub async fn start_with_providers(providers: Vec<Arc<dyn CommandProvider>>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let inner = TestDaemon::start_with_providers(tmp.path(), providers)
            .await
            .unwrap();
        Self::wrap(tmp, inner)
    }

    /// A daemon on a host with `total_mb` of RAM (D42 budget tests).
    pub async fn start_with_memory(total_mb: u64) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let mem = jidr_sdk::host::HostMemory {
            total_mb,
            available_mb: total_mb / 2,
        };
        let inner = TestDaemon::start_with_memory(tmp.path(), mem)
            .await
            .unwrap();
        Self::wrap(tmp, inner)
    }

    fn wrap(tmp: tempfile::TempDir, inner: TestDaemon) -> Self {
        Self {
            paths: inner.paths.clone(),
            backend: inner.backend.clone(),
            daemon: inner.daemon.clone(),
            tmp,
            inner,
        }
    }

    pub async fn conn(&self) -> Conn {
        Conn::open(&self.paths.endpoint()).await
    }

    /// A connection that already said hello.
    pub async fn client(&self) -> Conn {
        let mut c = self.conn().await;
        let r = c
            .call(
                "hello",
                json!({ "version": jidr_daemon::VERSION, "client": "test" }),
            )
            .await;
        assert!(r.get("result").is_some(), "{r}");
        c
    }

    /// Restarts the daemon; the fake emulators keep running.
    pub async fn restart(self) -> Self {
        let inner = self.inner.restart().await.unwrap();
        Self::wrap(self.tmp, inner)
    }

    pub async fn stop(self) {
        self.inner.stop().await;
    }

    /// Stops the daemon and keeps its files, to read what it left.
    pub async fn stop_keeping_files(self) -> tempfile::TempDir {
        self.inner.stop().await;
        self.tmp
    }
}

pub struct Conn {
    reader: BufReader<Reader>,
    writer: Writer,
    next: u64,
    /// How long one read may wait (real emulators stop and boot slowly).
    pub read_timeout: Duration,
}

impl Conn {
    pub async fn open(endpoint: &Endpoint) -> Self {
        let (r, w) = jidr_client::transport::connect(endpoint).await.unwrap();
        Self::from_parts(r, w)
    }

    /// A connection over another transport (a TLS stream, D57).
    pub fn from_parts(r: Reader, w: Writer) -> Self {
        Self {
            reader: BufReader::new(r),
            writer: w,
            next: 1,
            read_timeout: Duration::from_secs(10),
        }
    }

    pub async fn send_raw(&mut self, line: &str) {
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        // A TLS stream may hold the bytes until flushed.
        self.writer.flush().await.unwrap();
    }

    pub async fn read(&mut self) -> Value {
        let mut l = String::new();
        tokio::time::timeout(self.read_timeout, self.reader.read_line(&mut l))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&l).unwrap()
    }

    /// The next line, or `None` once the daemon has closed the connection.
    /// Panics if neither happens within the read timeout.
    pub async fn try_read(&mut self) -> Option<Value> {
        let mut l = String::new();
        let n = tokio::time::timeout(self.read_timeout, self.reader.read_line(&mut l))
            .await
            .expect("the connection stayed open")
            .unwrap_or(0);
        (n > 0).then(|| serde_json::from_str(&l).unwrap())
    }

    /// Sends a request and returns the full response object.
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.send_raw(&req.to_string()).await;
        loop {
            let v = self.read().await;
            if v.get("id") == Some(&json!(id)) {
                return v;
            }
        }
    }

    pub async fn ok(&mut self, method: &str, params: Value) -> Value {
        let r = self.call(method, params).await;
        r.get("result")
            .cloned()
            .unwrap_or_else(|| panic!("{method} failed: {r}"))
    }

    /// Like `ok`, but follows a `{job, pending}` answer to the job's result.
    pub async fn run(&mut self, method: &str, params: Value) -> Value {
        let r = self.ok(method, params).await;
        if r.get("pending") != Some(&json!(true)) {
            return r;
        }
        let job = self.ok("jobs.wait", json!({ "job": r["job"] })).await;
        if job["state"] != "succeeded" {
            jidr_backend::testing::print_log_tail(job["error"].get("data"));
        }
        assert_eq!(job["state"], "succeeded", "{method} job: {job}");
        job["result"].clone()
    }

    /// Waits for a job of any length (one `jobs.wait` stays under the read
    /// timeout) and returns it when it ends.
    pub async fn wait_job(&mut self, job: &Value) -> Value {
        loop {
            let j = self
                .ok("jobs.wait", json!({ "job": job, "timeout_s": 5 }))
                .await;
            if matches!(
                j["state"].as_str(),
                Some("succeeded" | "failed" | "cancelled")
            ) {
                return j;
            }
        }
    }

    /// Like `run`, for jobs that take minutes (emulator boots).
    pub async fn run_long(&mut self, method: &str, params: Value) -> Value {
        let r = self.ok(method, params).await;
        if r.get("pending") != Some(&json!(true)) {
            return r;
        }
        let job = self.wait_job(&r["job"]).await;
        if job["state"] != "succeeded" {
            jidr_backend::testing::print_log_tail(job["error"].get("data"));
        }
        assert_eq!(job["state"], "succeeded", "{method} job: {job}");
        job["result"].clone()
    }

    pub async fn err(&mut self, method: &str, params: Value) -> Value {
        let r = self.call(method, params).await;
        r.get("error")
            .cloned()
            .unwrap_or_else(|| panic!("{method} unexpectedly succeeded: {r}"))
    }
}

/// Reads notifications until one with `topic` arrives.
pub async fn next_event(c: &mut Conn, topic: &str) -> Value {
    loop {
        let v = c.read().await;
        if v["method"] == "event" && v["params"]["topic"] == topic {
            return v["params"]["data"].clone();
        }
    }
}
