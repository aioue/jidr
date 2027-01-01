//! Test helpers shared by the daemon, client, CLI and MCP tests: an
//! in-process daemon on a temp socket with the fake backend and a fake
//! Android Studio SDK. Behind the `testing` feature; not used by the
//! product.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jidr_backend::fake::FakeBackend;
use jidr_core::provider::CommandProvider;
use jidr_core::{ImageRef, JidrPaths, JidrResult};
use jidr_sdk::host::HostMemory;
use jidr_testkit::install_fake;
use jidr_tls::Pin;
use serde_json::json;

use crate::tls_listener::{ClientsFile, PairedClient, TlsLimits};
use crate::{Daemon, DaemonConfig};

/// The image the fake SDK provides (API 35 `google_apis`, host ABI), plus its
/// Play Store twin.
pub fn fake_image() -> ImageRef {
    ImageRef::new(35, "google_apis", jidr_sdk::host::host_abi())
}

/// A Studio-like SDK: an `emulator` stub, an `adb` that answers like a
/// device, and two complete images.
pub fn fake_studio(root: &Path) -> std::io::Result<PathBuf> {
    install_fake(&root.join("emulator"), "emulator", &json!([{ "exit": 0 }]))?;
    install_fake(
        &root.join("platform-tools"),
        "adb",
        &json!([
            { "args": ["install"], "skip_serial": true, "stdout": "Success\n" },
            { "args": ["install-multiple"], "skip_serial": true, "stdout": "Success\n" },
            { "args": ["uninstall"], "skip_serial": true, "stdout": "Success\n" },
            { "args": ["logcat"], "skip_serial": true, "stdout": "I/fake: hello\n" },
            { "args": ["shell"], "skip_serial": true, "stdout": "fake shell\n" },
            { "stdout": "ok\n" }
        ]),
    )?;
    for img in [
        fake_image(),
        ImageRef {
            tag: "google_apis_playstore".into(),
            ..fake_image()
        },
    ] {
        let dir = root.join(img.sysdir());
        std::fs::create_dir_all(&dir)?;
        for f in ["source.properties", "system.img", "ramdisk.img"] {
            std::fs::write(dir.join(f), b"x")?;
        }
    }
    Ok(root.to_path_buf())
}

/// A daemon serving on `<root>/j/data/daemon.sock`.
#[derive(Debug)]
pub struct TestDaemon {
    root: PathBuf,
    pub paths: JidrPaths,
    pub studio: PathBuf,
    pub backend: Arc<FakeBackend>,
    pub daemon: Arc<Daemon>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<JidrResult<()>>>,
}

impl TestDaemon {
    /// Starts serving and waits for the socket. The host pretends to have
    /// 1 TB of RAM, so the budget (D42) never gets in the way.
    pub async fn start(root: &Path) -> JidrResult<Self> {
        Self::start_with_memory(
            root,
            HostMemory {
                total_mb: 1 << 20,
                available_mb: 1 << 19,
            },
        )
        .await
    }

    /// Like [`start`](Self::start), on a host with this much RAM.
    pub async fn start_with_memory(root: &Path, memory: HostMemory) -> JidrResult<Self> {
        Self::start_inner(
            root,
            memory,
            Vec::new(),
            false,
            TlsLimits::default(),
            Arc::default(),
        )
        .await
    }

    /// Like [`start`](Self::start), built with the server flag
    /// (`jidr daemon --server`, D53). Its TLS listener (D57) binds the
    /// address in `<data>/tls/listen.json`, if any.
    pub async fn start_in_server_mode(root: &Path) -> JidrResult<Self> {
        Self::start_in_server_mode_with(root, TlsLimits::default()).await
    }

    /// Like [`start_in_server_mode`](Self::start_in_server_mode), with the
    /// TLS listener's limits overridden (short timeouts, D57).
    pub async fn start_in_server_mode_with(root: &Path, tls: TlsLimits) -> JidrResult<Self> {
        Self::start_inner(
            root,
            HostMemory {
                total_mb: 1 << 20,
                available_mb: 1 << 19,
            },
            Vec::new(),
            true,
            tls,
            Arc::default(),
        )
        .await
    }

    /// Pairs the TLS client key `pin` as `name` (D57), for a daemon about to
    /// start on `root`: the paired clients are read when the daemon starts.
    pub fn trust(root: &Path, pin: &Pin, name: &str) -> JidrResult<()> {
        let paths = JidrPaths::under(root.join("j"));
        let file = paths.paired_clients_file();
        let mut clients = ClientsFile::read(&file)?;
        clients.clients.push(PairedClient {
            name: name.into(),
            pin: pin.to_string(),
            paired_at: chrono::Utc::now(),
            last_seen: None,
        });
        let text = serde_json::to_string_pretty(&clients)
            .map_err(|e| jidr_core::JidrError::unexpected(e.to_string()))?;
        std::fs::create_dir_all(paths.tls_dir())
            .and_then(|()| std::fs::write(&file, text))
            .map_err(|e| jidr_core::JidrError::unexpected(format!("{}: {e}", file.display())))
    }

    /// Like [`start`](Self::start), with extra command providers (e.g. the
    /// widgets provider, to test it against the fake backend).
    pub async fn start_with_providers(
        root: &Path,
        providers: Vec<Arc<dyn CommandProvider>>,
    ) -> JidrResult<Self> {
        Self::start_inner(
            root,
            HostMemory {
                total_mb: 1 << 20,
                available_mb: 1 << 19,
            },
            providers,
            false,
            TlsLimits::default(),
            Arc::default(),
        )
        .await
    }

    /// A new daemon on the same files and fake emulators, as after an upgrade
    /// or a crash: running devices are adopted. On the default host, with no
    /// extra providers.
    pub async fn restart(self) -> JidrResult<Self> {
        let (root, backend) = (self.root.clone(), self.backend.clone());
        self.stop().await;
        Self::start_inner(
            &root,
            HostMemory {
                total_mb: 1 << 20,
                available_mb: 1 << 19,
            },
            Vec::new(),
            false,
            TlsLimits::default(),
            backend,
        )
        .await
    }

    async fn start_inner(
        root: &Path,
        memory: HostMemory,
        providers: Vec<Arc<dyn CommandProvider>>,
        server: bool,
        tls: TlsLimits,
        backend: Arc<FakeBackend>,
    ) -> JidrResult<Self> {
        let paths = JidrPaths::under(root.join("j"));
        let studio = fake_studio(&root.join("studio"))
            .map_err(|e| jidr_core::JidrError::unexpected(format!("fake SDK: {e}")))?;
        // An empty local SDK repository: no test ever reaches the network.
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo)
            .and_then(|()| {
                std::fs::write(
                    repo.join("repository2-3.xml"),
                    "<sdk:sdk-repository xmlns:sdk=\"x\"/>",
                )
            })
            .map_err(|e| jidr_core::JidrError::unexpected(format!("fake repo: {e}")))?;
        let mut builder = Daemon::builder(
            DaemonConfig {
                paths: paths.clone(),
                studio_sdk: Some(studio.clone()),
                idle_timeout: None,
                sdk_repo: Some(format!("file://{}/", repo.display())),
            },
            backend.clone(),
        )
        .host_memory(memory)
        .server(server)
        .tls_limits(tls);
        for p in providers {
            builder = builder.provider(p);
        }
        let daemon = builder.build()?;
        // The budget lists simulators; on a Mac that must not reach the real
        // `simctl`. A test that sets `$JIDR_SIMCTL` keeps its own.
        if cfg!(target_os = "macos") && std::env::var_os(jidr_simctl::SIMCTL_ENV).is_none() {
            let fake = install_fake(
                &root.join("no-simulators"),
                "simctl",
                &json!([{ "stdout": "{\"devices\":{}}" }]),
            )
            .map_err(|e| jidr_core::JidrError::unexpected(format!("fake simctl: {e}")))?;
            daemon
                .state()
                .sims
                .preset_simctl(jidr_simctl::Simctl::new(fake))
                .await;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let d = daemon.clone();
        let task = tokio::spawn(async move {
            d.serve(async {
                let _ = rx.await;
            })
            .await
        });
        for _ in 0..500 {
            if task.is_finished() || paths.endpoint().exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if task.is_finished() {
            return Err(match task.await {
                Ok(Err(e)) => e,
                _ => jidr_core::JidrError::unexpected("the test daemon stopped at once"),
            });
        }
        Ok(Self {
            root: root.to_path_buf(),
            paths,
            studio,
            backend,
            daemon,
            shutdown: Some(tx),
            task: Some(task),
        })
    }

    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
        // Its connections close once their requests have answered. On Windows
        // each one is an instance of the pipe, and while one is left the next
        // daemon on this root can't create the pipe. A real daemon's end with
        // its process.
        for _ in 0..500 {
            if !self.paths.endpoint().exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
