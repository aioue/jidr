//! This terminal as one end of a remote shell stream (D53, #136): raw mode,
//! the window size, and the copy loop between stdin/stdout and a `stream.open`
//! shell. Never in `cli.rs`: `xtask` compiles that file too.
//!
//! macOS and Linux clients only (`rustix` termios). On any other client an
//! interactive remote shell is a usage error; `run_command` (a shell command, no
//! PTY) works on every client.

use jidr_client::Client;
use jidr_client::stream::StreamOpenParams;
use jidr_core::{JidrError, JidrResult};

use crate::output::Out;

/// Runs the shell `params` names on this terminal, then exits the process
/// with the shell's exit code: a blocked stdin read must not hold it open.
/// `params` is a `shell` or `physical.shell` pipe; `tty`, `rows` and `cols`
/// are filled in here. Without a `command` it is an interactive shell: on a
/// terminal that is a PTY in raw mode that follows the window size; with
/// stdin not a terminal there is no PTY and no raw mode, and the end of stdin
/// ends the shell (it is sent `exit`). A refused `stream.open` returns its
/// error; after that the process exits itself, errors included.
#[cfg(unix)]
pub async fn interactive(
    c: &Client,
    out: Out,
    params: StreamOpenParams,
) -> JidrResult<std::convert::Infallible> {
    unix::interactive(c, out, params).await
}

/// An interactive remote shell needs a terminal's raw mode, which only macOS
/// and Linux clients have for now (GAPS ST-Q2).
#[cfg(not(unix))]
pub async fn interactive(
    _c: &Client,
    _out: Out,
    _params: StreamOpenParams,
) -> JidrResult<std::convert::Infallible> {
    Err(JidrError::usage(
        "interactive remote shells need a macOS or Linux client for now; give a command",
    ))
}

/// Runs a shell `command` (no PTY, no raw mode, stdin isn't sent) and returns
/// like `phone shell <serial> <command…>` does: output to stdout as it arrives
/// (with `--json`, collected and printed once as `{stdout, stderr, exit_code}`;
/// the stream merges stderr into stdout), and a non-zero exit code is an
/// `unexpected` error (exit 1) with `details.exit_code`. Works on every
/// client, Windows included, and returns to its caller (the `jidr shell` REPL
/// stays alive). A refused `stream.open` returns its error.
pub async fn run_command(c: &Client, out: Out, params: StreamOpenParams) -> JidrResult<()> {
    use jidr_client::stream::StreamEvent;
    use tokio::io::AsyncWriteExt;

    let stream = c.open_stream(params).await?;
    // The writer stays alive: dropping it could end the stream.
    let (mut reader, _writer) = stream.split();
    let mut stdout = tokio::io::stdout();
    let mut collected = Vec::new();
    let code = loop {
        match reader.next().await? {
            StreamEvent::Data(bytes) if out.json => collected.extend_from_slice(&bytes),
            StreamEvent::Data(bytes) => {
                let written = stdout.write_all(&bytes).await;
                match written.and(stdout.flush().await) {
                    Ok(()) => {}
                    // Nobody reads any more (`| head`), and the command may
                    // never end: stop here, without its exit code.
                    Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return Ok(()),
                    Err(_) => return Err(JidrError::unexpected("can't write to stdout")),
                }
            }
            StreamEvent::Close(close) => {
                // Ended by the daemon on an error, with no command status.
                if let (None, Some(error)) = (close.exit_code, &close.error) {
                    return Err(JidrError::unexpected(error.clone()));
                }
                break exit_code(&close);
            }
        }
    };
    if out.json {
        let v = serde_json::json!({
            "stdout": String::from_utf8_lossy(&collected),
            "stderr": "",
            "exit_code": code,
        });
        return shell_json(out, v, code);
    }
    shell_exit(code)
}

/// A shell command's `--json` answer, one document either way: the result,
/// and on a non-zero `code` the [`shell_exit`] error with the same `result`
/// beside it.
pub fn shell_json(out: Out, result: serde_json::Value, code: i32) -> JidrResult<()> {
    if code == 0 {
        out.ok(&result, |_| String::new());
        return Ok(());
    }
    shell_exit(code).map_err(|mut e| {
        e.data = Some(serde_json::json!({ "exit_code": code, "result": result }));
        e
    })
}

/// `Ok` for exit code 0, else the `unexpected` error `phone shell` gives.
pub fn shell_exit(code: i32) -> JidrResult<()> {
    if code == 0 {
        return Ok(());
    }
    Err(
        JidrError::unexpected(format!("the command exited with {code}"))
            .with_data(serde_json::json!({ "exit_code": code })),
    )
}

/// The exit status for a shell's close: its own code, else 1 when the daemon
/// ended it on an error, else 0.
fn exit_code(close: &jidr_core::stream::ClosePayload) -> i32 {
    match (close.exit_code, &close.error) {
        (Some(code), _) => code,
        (None, Some(_)) => 1,
        (None, None) => 0,
    }
}

#[cfg(unix)]
mod unix {
    use std::io::IsTerminal;

    use jidr_client::stream::{StreamEvent, StreamReader, StreamWriter};
    use jidr_core::stream::ClosePayload;
    use rustix::termios::{OptionalActions, Termios, tcgetattr, tcgetwinsize, tcsetattr};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::sync::mpsc;

    use super::*;

    /// What a no-PTY shell is sent when stdin ends: a stream has no
    /// half-close, so this is how `echo ls | jidr phone shell P` finishes.
    const EOF_EXIT: &[u8] = b"exit\n";

    /// How long the stream gets to say why it ended after a write to it failed.
    const WRITE_FAILED_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

    pub(super) async fn interactive(
        c: &Client,
        out: Out,
        mut params: StreamOpenParams,
    ) -> JidrResult<std::convert::Infallible> {
        let terminal = std::io::stdin().is_terminal();
        let interactive = params.command.is_none();
        if terminal {
            let (rows, cols) = window_size().unwrap_or((24, 80));
            params.rows = Some(rows);
            params.cols = Some(cols);
        } else if interactive {
            params.tty = Some(false);
        }
        let stream = c.open_stream(params).await?;
        let (reader, writer) = stream.split();

        // Raw mode lasts until the guard drops, before the process exits.
        let guard = if terminal { RawMode::enter() } else { None };
        let (resizes, watcher) = if terminal {
            resize_events()
        } else {
            // A sender that is gone: no resizes.
            (mpsc::channel(1).1, None)
        };
        let on_eof = (interactive && !terminal).then_some(EOF_EXIT);
        let done = pump(
            Down(reader),
            Up(writer),
            tokio::io::stdin(),
            tokio::io::stdout(),
            resizes,
            on_eof,
        )
        .await;
        if let Some(w) = watcher {
            w.abort();
        }
        drop(guard);
        let code = match done {
            Ok(close) => {
                if let Some(error) = &close.error {
                    crate::output::note(error);
                }
                exit_code(&close)
            }
            Err(e) => i32::from(out.err(&e)),
        };
        std::process::exit(code)
    }

    /// The terminal's rows and columns, from stdout.
    fn window_size() -> Option<(u16, u16)> {
        let size = tcgetwinsize(std::io::stdout()).ok()?;
        (size.ws_row > 0 && size.ws_col > 0).then_some((size.ws_row, size.ws_col))
    }

    /// The new size on every SIGWINCH.
    fn resize_events() -> (
        mpsc::Receiver<(u16, u16)>,
        Option<tokio::task::JoinHandle<()>>,
    ) {
        let (tx, rx) = mpsc::channel(8);
        let Ok(mut winch) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
        else {
            return (rx, None);
        };
        let task = tokio::spawn(async move {
            while winch.recv().await.is_some() {
                if let Some(size) = window_size()
                    && tx.send(size).await.is_err()
                {
                    return;
                }
            }
        });
        (rx, Some(task))
    }

    /// Stdin in raw mode; the terminal's old settings come back on drop.
    struct RawMode {
        saved: Termios,
    }

    impl RawMode {
        /// `None` when the terminal can't be switched; the shell then runs
        /// with the terminal's own line editing.
        fn enter() -> Option<Self> {
            let stdin = std::io::stdin();
            let saved = tcgetattr(&stdin).ok()?;
            let mut raw = saved.clone();
            raw.make_raw();
            tcsetattr(&stdin, OptionalActions::Flush, &raw).ok()?;
            Some(Self { saved })
        }
    }

    impl Drop for RawMode {
        fn drop(&mut self) {
            let _ = tcsetattr(std::io::stdin(), OptionalActions::Flush, &self.saved);
        }
    }

    /// The reading half of a stream, as far as the copy loop needs it.
    pub(super) trait Source {
        async fn next(&mut self) -> JidrResult<StreamEvent>;
    }

    /// The writing half of a stream, as far as the copy loop needs it.
    pub(super) trait Sink {
        async fn data(&mut self, bytes: &[u8]) -> JidrResult<()>;
        async fn resize(&mut self, rows: u16, cols: u16) -> JidrResult<()>;
    }

    struct Down(StreamReader);
    struct Up(StreamWriter);

    impl Source for Down {
        async fn next(&mut self) -> JidrResult<StreamEvent> {
            self.0.next().await
        }
    }

    impl Sink for Up {
        async fn data(&mut self, bytes: &[u8]) -> JidrResult<()> {
            self.0.data(bytes).await
        }

        async fn resize(&mut self, rows: u16, cols: u16) -> JidrResult<()> {
            self.0.resize(rows, cols).await
        }
    }

    /// Copies stdin to the stream's data frames, resizes to `resize` frames
    /// and the stream's data to stdout, until the stream closes (returned) or
    /// a read or write of the stream fails. `on_eof` is sent once when stdin
    /// ends; after that stdin is left alone and the stream decides when to end.
    /// The two directions are separate futures so a half-read frame is never
    /// dropped.
    pub(super) async fn pump<R, W, I, O>(
        mut reader: R,
        mut writer: W,
        mut stdin: I,
        mut stdout: O,
        mut resizes: mpsc::Receiver<(u16, u16)>,
        on_eof: Option<&[u8]>,
    ) -> JidrResult<ClosePayload>
    where
        R: Source,
        W: Sink,
        I: AsyncRead + Unpin,
        O: AsyncWrite + Unpin,
    {
        let mut down = std::pin::pin!(async {
            loop {
                match reader.next().await? {
                    StreamEvent::Data(bytes) => {
                        let written = stdout.write_all(&bytes).await;
                        match written.and(stdout.flush().await) {
                            Ok(()) => {}
                            // Nobody reads any more (`| head`): end quietly.
                            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                                return Ok(ClosePayload::default());
                            }
                            Err(e) => {
                                return Err(JidrError::unexpected(format!("writing stdout: {e}")));
                            }
                        }
                    }
                    StreamEvent::Close(close) => return Ok(close),
                }
            }
        });
        let up = upload(&mut writer, &mut stdin, &mut resizes, on_eof);
        tokio::select! {
            closed = &mut down => closed,
            failed = up => match failed {
                // A shell that just ended may have closed the connection under
                // our last write: its close frame is already on the way.
                Err(e) => match tokio::time::timeout(WRITE_FAILED_GRACE, down).await {
                    Ok(Ok(close)) => Ok(close),
                    _ => Err(e),
                },
                closed => closed,
            },
        }
    }

    /// Stdin and window resizes to the stream; it only returns on an error.
    async fn upload<W, I>(
        writer: &mut W,
        stdin: &mut I,
        resizes: &mut mpsc::Receiver<(u16, u16)>,
        on_eof: Option<&[u8]>,
    ) -> JidrResult<ClosePayload>
    where
        W: Sink,
        I: AsyncRead + Unpin,
    {
        let mut buf = vec![0u8; 8192];
        let mut stdin_open = true;
        let mut resizes_open = true;
        loop {
            tokio::select! {
                n = stdin.read(&mut buf), if stdin_open => match n {
                    Ok(n) if n > 0 => writer.data(&buf[..n]).await?,
                    _ => {
                        stdin_open = false;
                        if let Some(bytes) = on_eof {
                            writer.data(bytes).await?;
                        }
                    }
                },
                size = resizes.recv(), if resizes_open => match size {
                    Some((rows, cols)) => writer.resize(rows, cols).await?,
                    None => resizes_open = false,
                },
                else => std::future::pending::<()>().await,
            }
        }
    }

    #[cfg(test)]
    mod tests {
        #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

        use std::sync::{Arc, Mutex};

        use tokio::io::AsyncWriteExt;

        use super::*;

        /// Events the "stream" hands to the loop, in order.
        struct Script(std::collections::VecDeque<StreamEvent>);

        impl Source for Script {
            async fn next(&mut self) -> JidrResult<StreamEvent> {
                match self.0.pop_front() {
                    Some(ev) => Ok(ev),
                    None => std::future::pending().await,
                }
            }
        }

        /// What the loop sent to the stream.
        #[derive(Debug, Clone, PartialEq, Eq)]
        enum Sent {
            Data(Vec<u8>),
            Resize(u16, u16),
        }

        #[derive(Clone, Default)]
        struct Log(Arc<Mutex<Vec<Sent>>>);

        impl Sink for Log {
            async fn data(&mut self, bytes: &[u8]) -> JidrResult<()> {
                self.0.lock().unwrap().push(Sent::Data(bytes.to_vec()));
                Ok(())
            }

            async fn resize(&mut self, rows: u16, cols: u16) -> JidrResult<()> {
                self.0.lock().unwrap().push(Sent::Resize(rows, cols));
                Ok(())
            }
        }

        fn close(code: i32) -> StreamEvent {
            StreamEvent::Close(ClosePayload {
                exit_code: Some(code),
                error: None,
            })
        }

        /// Runs the loop until the stream closes; `stdin_bytes` are typed
        /// first, and the stream's script waits until they were all sent.
        async fn run(
            script: Vec<StreamEvent>,
            stdin_bytes: &[u8],
            resizes: &[(u16, u16)],
            on_eof: Option<&[u8]>,
        ) -> (ClosePayload, Vec<Sent>, Vec<u8>) {
            let log = Log::default();
            let (mut typed, stdin) = tokio::io::duplex(1024);
            let (stdout, mut shown) = tokio::io::duplex(1024);
            let (tx, rx) = mpsc::channel(8);
            for r in resizes {
                tx.send(*r).await.unwrap();
            }
            typed.write_all(stdin_bytes).await.unwrap();
            drop(typed);
            // The close comes after everything above was sent: give the
            // loop's `up` side time to run first.
            let gate = Script(script.into());
            let reader = Delayed(gate);
            let closed = pump(reader, log.clone(), stdin, stdout, rx, on_eof)
                .await
                .unwrap();
            drop(tx);
            let mut out = Vec::new();
            shown.read_to_end(&mut out).await.unwrap();
            let sent = log.0.lock().unwrap().clone();
            (closed, sent, out)
        }

        /// Yields to the runtime a few times before every event, so the
        /// loop's other side gets to send what is already waiting.
        struct Delayed(Script);

        impl Source for Delayed {
            async fn next(&mut self) -> JidrResult<StreamEvent> {
                for _ in 0..50 {
                    tokio::task::yield_now().await;
                }
                self.0.next().await
            }
        }

        #[tokio::test]
        async fn stdin_becomes_data_a_resize_a_resize_frame_and_close_ends_the_loop() {
            let (closed, sent, shown) = run(
                vec![StreamEvent::Data(b"$ ".to_vec()), close(3)],
                b"ls\n",
                &[(40, 100)],
                None,
            )
            .await;
            assert_eq!(closed.exit_code, Some(3));
            assert_eq!(exit_code(&closed), 3);
            assert!(sent.contains(&Sent::Data(b"ls\n".to_vec())), "{sent:?}");
            assert!(sent.contains(&Sent::Resize(40, 100)), "{sent:?}");
            // The data of the stream reached stdout before the close.
            assert_eq!(shown, b"$ ");
        }

        #[tokio::test]
        async fn the_end_of_stdin_sends_the_eof_bytes_once_and_waits_for_the_close() {
            let (closed, sent, _) = run(vec![close(0)], b"id\n", &[], Some(EOF_EXIT)).await;
            assert_eq!(closed.exit_code, Some(0));
            assert_eq!(
                sent,
                vec![Sent::Data(b"id\n".to_vec()), Sent::Data(EOF_EXIT.to_vec())]
            );
        }

        #[tokio::test]
        async fn without_eof_bytes_the_end_of_stdin_sends_nothing() {
            let (_, sent, _) = run(vec![close(0)], b"", &[], None).await;
            assert_eq!(sent, Vec::new());
        }
    }
}

#[cfg(test)]
mod tests {
    use jidr_core::stream::ClosePayload;

    use super::*;

    #[test]
    fn the_exit_status_is_the_shells_code_or_one_on_an_error() {
        let ended = |exit_code, error: Option<&str>| ClosePayload {
            exit_code,
            error: error.map(str::to_owned),
        };
        assert_eq!(exit_code(&ended(Some(130), None)), 130);
        assert_eq!(exit_code(&ended(None, Some("gone"))), 1);
        assert_eq!(exit_code(&ended(None, None)), 0);
    }

    #[test]
    fn a_failed_command_is_an_unexpected_error_with_its_exit_code() {
        assert!(shell_exit(0).is_ok());
        let e = shell_exit(3).unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::Unexpected);
        assert_eq!(e.data, Some(serde_json::json!({ "exit_code": 3 })));
    }
}
