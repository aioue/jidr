//! `stream.open` (D53): a connection that turns into binary frames after its
//! answer ([`jidr_core::stream`]). The `pipe` kind has the `adb` target
//! (frames in, bytes to the emulator's adb port, and back) and the `shell`
//! and `physical.shell` targets (an `adb shell`, in `shell`). The `screen`
//! kind sends an emulator's, a USB phone's or an iOS simulator's screen as
//! JPEG frames (#140, in `screen`).

use std::io;
use std::pin::pin;
use std::time::Duration;

use jidr_core::provider::{DaemonContext, parse_params};
use jidr_core::stream::{
    ClosePayload, Frame, FrameType, StreamOpenParams, StreamOpenResult, read_frame, write_frame,
};
use jidr_core::{JidrError, JidrResult};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use uuid::Uuid;

use crate::Daemon;
use crate::audit::RemoteConn;
use crate::idle::OpenStream;
use crate::transport::Writer;

mod screen;
#[cfg(unix)]
mod shell;

/// The method name of the connection-scoped request.
pub(crate) const STREAM_OPEN: &str = "stream.open";

/// Bytes read from the target at a time (well under the frame limit).
const CHUNK: usize = 64 * 1024;

/// How long a frame that is half written may take to finish when the stream
/// is ending, before the connection is given up on.
const FRAME_GRACE: Duration = Duration::from_secs(5);

/// A stream that passed `stream.open`'s checks and is ready to run.
#[derive(Debug)]
pub(crate) struct Prepared {
    run: Run,
    /// Keeps the device from auto-hibernating while the stream is open
    /// (`None` for a `watch_only` screen).
    _open: Option<OpenStream>,
}

#[derive(Debug)]
enum Run {
    /// A TCP connection to the emulator's adb port.
    Adb(TcpStream),
    /// A running `adb shell` (Linux and macOS daemons only).
    #[cfg(unix)]
    Shell(Box<shell::Shell>),
    /// A device's screen as JPEG frames.
    Screen(Box<screen::Screen>),
}

/// How a running stream ended.
enum End {
    /// The client sent `close` or hung up.
    Client,
    /// The client sent a frame the daemon refuses (unknown type, too long).
    Invalid(String),
    /// The target closed or failed: the client is told with a `close` frame,
    /// carrying a shell's exit code.
    Target(Option<i32>),
    /// The target failed: the client is told why with a `close` frame.
    Failed(String),
    /// Writing to the client failed: nobody to tell.
    ClientGone,
    /// The daemon is stopping.
    Stopping,
}

impl Daemon {
    /// Checks `stream.open`'s params and connects the target, without
    /// touching the connection. A remote connection's open is audited.
    pub(crate) async fn stream_prepare(
        &self,
        conn: u64,
        remote: Option<&RemoteConn>,
        params: Value,
    ) -> JidrResult<(StreamOpenResult, Prepared)> {
        let p: StreamOpenParams = parse_params(params)?;
        let (run, device, screen) = match p.kind.as_str() {
            "pipe" => {
                let (run, device) = self.pipe_prepare(&p).await?;
                (run, device, None)
            }
            "screen" => {
                let (screen, info) = self.screen_prepare(&p).await?;
                (Run::Screen(Box::new(screen)), info.device, Some(info))
            }
            other => {
                return Err(JidrError::usage(format!(
                    "unknown stream kind \"{other}\"; use \"pipe\" or \"screen\""
                )));
            }
        };
        if let Some(r) = remote {
            self.audit.stream(conn, r, &p.kind, &p.target, &p.device);
        }
        Ok((
            StreamOpenResult {
                stream: Uuid::new_v4().to_string(),
                kind: p.kind,
                target: p.target,
                codec: screen.as_ref().map(|s| s.codec.to_string()),
                width: screen.as_ref().map(|s| s.width),
                height: screen.as_ref().map(|s| s.height),
            },
            Prepared {
                run,
                _open: device.map(|id| OpenStream::new(self.state.clone(), id)),
            },
        ))
    }

    /// Checks a pipe's params and connects its target.
    async fn pipe_prepare(&self, p: &StreamOpenParams) -> JidrResult<(Run, Option<Uuid>)> {
        if p.codecs.is_some()
            || p.max_width.is_some()
            || p.max_height.is_some()
            || p.fps.is_some()
            || p.watch_only.is_some()
        {
            return Err(JidrError::usage(
                "codecs, max_width, max_height, fps and watch_only are for screen streams, not pipes",
            ));
        }
        Ok(match p.target.as_str() {
            "adb" => {
                if p.command.is_some() || p.tty.is_some() || p.rows.is_some() || p.cols.is_some() {
                    return Err(JidrError::usage(
                        "command, tty, rows and cols are for shell targets, not \"adb\"",
                    ));
                }
                let (tcp, id) = self.adb_pipe(&p.device).await?;
                (Run::Adb(tcp), Some(id))
            }
            #[cfg(unix)]
            "shell" | "physical.shell" => {
                let (shell, id) = self.shell_prepare(p).await?;
                (Run::Shell(Box::new(shell)), id)
            }
            #[cfg(not(unix))]
            "shell" | "physical.shell" => {
                return Err(JidrError::usage("shell streams need a Linux or macOS host"));
            }
            other => {
                return Err(JidrError::usage(format!(
                    "unknown stream target \"{other}\"; use \"adb\", \"shell\" or \"physical.shell\""
                )));
            }
        })
    }

    /// Connects to the adb port of a running emulator: the one its instance
    /// reports, never `console + 1` by assumption.
    async fn adb_pipe(&self, selector: &str) -> JidrResult<(TcpStream, Uuid)> {
        let device = self.state.device(selector).await?;
        let info = self
            .state
            .instance(device.id)
            .ok_or_else(|| JidrError::not_found("device is not running; start it first"))?;
        self.state.touch(device.id);
        let tcp = TcpStream::connect(("127.0.0.1", info.adb_port))
            .await
            .map_err(|e| {
                JidrError::unexpected(format!(
                    "couldn't reach {}'s adb port {}: {e}",
                    device.name, info.adb_port
                ))
            })?;
        Ok((tcp, device.id))
    }
}

/// Runs a prepared stream until either side ends it, the connection fails
/// or the daemon stops; the caller then closes the connection.
pub(crate) async fn serve<R: AsyncRead + Unpin>(
    prepared: Prepared,
    reader: &mut R,
    writer: &mut Writer,
    closing: &mut watch::Receiver<bool>,
) {
    // The guard in `prepared` lives until the stream has ended.
    match prepared.run {
        Run::Adb(tcp) => adb_pipe(tcp, reader, writer, closing).await,
        #[cfg(unix)]
        Run::Shell(shell) => shell::serve(*shell, reader, writer, closing).await,
        Run::Screen(screen) => screen::serve(*screen, reader, writer, closing).await,
    }
}

async fn adb_pipe<R: AsyncRead + Unpin>(
    tcp: TcpStream,
    reader: &mut R,
    writer: &mut Writer,
    closing: &mut watch::Receiver<bool>,
) {
    let (mut from_target, mut to_target) = tcp.into_split();
    // Client to target: data frames become bytes.
    let up = async {
        loop {
            match read_frame(reader).await {
                Ok(Some(Frame {
                    ty: FrameType::Data,
                    payload,
                })) => {
                    if to_target.write_all(&payload).await.is_err() {
                        return End::Target(None);
                    }
                }
                Ok(Some(Frame {
                    ty: FrameType::Close,
                    ..
                }))
                | Ok(None) => return End::Client,
                // A pipe has no use for input or resize frames.
                Ok(Some(_)) => {}
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    return End::Invalid(e.to_string());
                }
                Err(_) => return End::Client,
            }
        }
    };
    // Target to client: bytes become data frames. A frame in progress is
    // finished before the stream stops (see `race`).
    let (stop, mut stopped) = watch::channel(false);
    let down = async {
        let mut buf = vec![0u8; CHUNK];
        loop {
            let read = tokio::select! {
                biased;
                _ = stopped.wait_for(|s| *s) => return End::Client,
                r = from_target.read(&mut buf) => r,
            };
            match read {
                Ok(0) | Err(_) => return End::Target(None),
                Ok(n) => {
                    if write_frame(writer, FrameType::Data, &buf[..n])
                        .await
                        .is_err()
                    {
                        return End::ClientGone;
                    }
                }
            }
        }
    };
    let end = race(up, down, stop, closing).await;
    if let Some(end) = end {
        finish(end, writer).await;
    }
}

/// Runs both directions of a stream until one ends, and says how it ended.
///
/// `down` writes frames and must not be dropped in the middle of one: the
/// client would read the `close` frame as part of the cut-off one. So when
/// `up` ends or the daemon stops, `down` is told through `stop` and, between
/// two frames, ends itself; a frame in progress is finished first (for at most
/// [`FRAME_GRACE`]). `None` means the connection is stuck mid-frame and
/// can't take a `close`.
async fn race<U, D>(
    up: U,
    down: D,
    stop: watch::Sender<bool>,
    closing: &mut watch::Receiver<bool>,
) -> Option<End>
where
    U: Future<Output = End>,
    D: Future<Output = End>,
{
    let mut down = pin!(down);
    let first = tokio::select! {
        e = up => e,
        e = &mut down => return Some(e),
        _ = closing.wait_for(|c| *c) => End::Stopping,
    };
    let _ = stop.send(true);
    tokio::time::timeout(FRAME_GRACE, down)
        .await
        .ok()
        .map(|_| first)
}

/// Tells the client how the stream ended, when it is still there to hear it.
async fn finish(end: End, writer: &mut Writer) {
    let payload = match end {
        End::Target(exit_code) => ClosePayload {
            exit_code,
            ..ClosePayload::default()
        },
        End::Invalid(error) | End::Failed(error) => ClosePayload {
            error: Some(error),
            ..ClosePayload::default()
        },
        End::Stopping => ClosePayload {
            error: Some("the daemon is stopping".into()),
            ..ClosePayload::default()
        },
        End::Client | End::ClientGone => return,
    };
    if let Ok(frame) = Frame::json(FrameType::Close, &payload) {
        let _ = write_frame(writer, FrameType::Close, &frame.payload).await;
    }
}
