//! `jidr`: the Jidr CLI, daemon and MCP server.

// They panic when nobody reads the output any more (`jidr … | head`): print
// with `output::line` and `output::note`.
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod cli;
mod dial;
mod doctor;
mod forward;
mod output;
mod phone;
mod remote;
mod server;
mod shell;
mod sim;
mod skill;
mod term;
mod uninstall;

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use cli::{
    AudioCmd, BaseCmd, CacheCmd, CertCmd, Cli, ClientsCmd, Cmd, DaemonCmd, DeviceCmd, FingerCmd,
    GamepadCmd, GpsCmd, Hardware, ImageCmd, InputCmd, JobsCmd, ModuleCmd, NetworkCmd, PoolCmd,
    ProfileCmd, ProxyCmd, RemoteCmd, RootCmd, SdkCmd, Selection, ServerCmd, SettingsCmd, SkillCmd,
    SnapshotCmd, SyncCmd,
};
use jidr_client::{Client, SpawnOptions, pick};
use jidr_core::provider::CommandSpec;
use jidr_core::{ErrorCode, JidrError, JidrPaths, JidrResult, Job, JobState, display_path};
use output::Out;
use serde_json::{Map, Value, json};
use uuid::Uuid;

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        // `--json` answers a usage error in JSON too; help and --version
        // (exit 0) stay as clap prints them.
        Err(e) if e.exit_code() != 0 && wants_json(std::env::args_os().skip(1)) => {
            let out = Out {
                json: true,
                quiet: false,
                fields: &[],
            };
            return ExitCode::from(out.err(&usage_error(&e)));
        }
        Err(e) => e.exit(),
    };
    let out = Out::of(&cli);
    // `daemon run` never reaches `run()`, which routes everything else.
    if let Err(e) = remote::local_only(&cli.cmd, cli.host.as_deref()) {
        return ExitCode::from(out.err(&e));
    }
    let code = match &cli.cmd {
        Cmd::Completions { shell } => {
            output::completions(*shell);
            0
        }
        Cmd::Daemon {
            action: None | Some(DaemonCmd::Run),
            server,
        } => run_daemon(out, *server),
        Cmd::Daemon {
            action: Some(DaemonCmd::Dial),
            ..
        } => dial::main(),
        Cmd::Shell { script } => shell::main(&cli, script.as_deref(), out),
        _ => match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => match rt.block_on(run(cli, out)) {
                Ok(()) => 0,
                Err(e) => out.err(&e),
            },
            Err(e) => out.err(&JidrError::unexpected(format!("tokio runtime: {e}"))),
        },
    };
    ExitCode::from(if code == 0 && output::write_failed() {
        1
    } else {
        code
    })
}

/// Whether `--json` (or `--fields`, which turns it on) is among a command line's arguments, for a line clap
/// refused. What follows `--` belongs to the command, not to `jidr`.
pub(crate) fn wants_json<S: AsRef<std::ffi::OsStr>>(args: impl IntoIterator<Item = S>) -> bool {
    args.into_iter()
        .take_while(|a| a.as_ref() != "--")
        .any(|a| {
            let a = a.as_ref().to_string_lossy();
            a == "--json" || a == "--fields" || a.starts_with("--fields=")
        })
}

/// clap's refusal of a command line, as a usage error.
pub(crate) fn usage_error(e: &clap::Error) -> JidrError {
    let msg = e.render().to_string();
    JidrError::usage(msg.trim().trim_start_matches("error: "))
}

fn interactive(out: Out) -> bool {
    !out.json && std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Asks a yes/no question on the terminal.
fn ask(question: &str, default_yes: bool) -> bool {
    output::note_raw(format_args!(
        "{question} {} ",
        if default_yes { "[Y/n]" } else { "[y/N]" }
    ));
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer).is_err() {
        return false;
    }
    match answer.trim().to_ascii_lowercase().as_str() {
        "" => default_yes,
        a => a == "y" || a == "yes",
    }
}

fn confirm(out: Out, yes: bool, what: &str) -> JidrResult<()> {
    if yes {
        return Ok(());
    }
    if interactive(out) {
        return if ask(&format!("{what}?"), false) {
            Ok(())
        } else {
            Err(JidrError::usage("cancelled"))
        };
    }
    Err(JidrError::usage(format!("{what}: pass --yes to confirm")))
}

/// Opens the connection a command runs on: the saved `host` over ssh, or this
/// machine's daemon (started when needed).
async fn connect(
    paths: &JidrPaths,
    host: Option<&str>,
    restart_stale: bool,
    out: Out,
) -> JidrResult<Client> {
    if let Some(host) = host {
        // Never offers or honours a restart: that would stop the local daemon.
        return remote::connect(paths, host).await;
    }
    let mut opts = SpawnOptions {
        program: std::env::current_exe().ok(),
        restart_stale,
        timeout: None,
        ssh_session: false,
    };
    match Client::connect_or_spawn(paths, "cli", &opts).await {
        Err(e)
            if e.code == ErrorCode::DaemonStale
                && !remote::is_remote_stale(&e)
                && interactive(out) =>
        {
            output::note(&e.message);
            if !ask("Restart the daemon? Running devices keep running.", true) {
                return Err(e);
            }
            opts.restart_stale = true;
            Client::connect_or_spawn(paths, "cli", &opts).await
        }
        other => other,
    }
}

/// How long a boot that passed its deadline gets to take the cancel.
const CANCEL_WITHIN: Duration = Duration::from_secs(10);

/// Follows a `{job, pending}` answer to its end, through a dropped remote
/// connection ([`Client::poll_job`]). A boot (`device.start`) can have a
/// deadline, after which it is cancelled; it also ends the wait for a
/// reconnect.
async fn follow(
    client: &Client,
    out: Out,
    v: Value,
    boot_timeout: Option<Duration>,
) -> JidrResult<Value> {
    let Some(job) = jidr_client::pending_job(&v) else {
        return Ok(v);
    };
    let deadline = boot_timeout.map(|t| (tokio::time::Instant::now() + t, t));
    let mut last: Option<(Option<f32>, String)> = None;
    loop {
        let poll = client.poll_job(job);
        let j: Job = match deadline {
            None => poll.await?,
            Some((at, timeout)) => match tokio::time::timeout_at(at, poll).await {
                Ok(j) => j?,
                Err(_) => {
                    out.progress_done();
                    return Err(boot_timed_out(client, job, timeout).await);
                }
            },
        };
        if last.as_ref() != Some(&(j.progress, j.message.clone())) {
            out.progress(&j);
            last = Some((j.progress, j.message.clone()));
        }
        match j.state {
            JobState::Succeeded => {
                out.progress_done();
                return Ok(j.result.unwrap_or(Value::Null));
            }
            JobState::Failed => {
                out.progress_done();
                return Err(j
                    .error
                    .unwrap_or_else(|| JidrError::unexpected(format!("{} failed", j.kind))));
            }
            JobState::Cancelled => {
                out.progress_done();
                return Err(jidr_core::cancel::cancelled());
            }
            JobState::Pending | JobState::Running => {}
        }
    }
}

/// Cancels a boot that passed its deadline; the error says whether that
/// worked (it can't while a remote connection is down).
async fn boot_timed_out(client: &Client, job: Uuid, timeout: Duration) -> JidrError {
    let cancel = tokio::time::timeout(CANCEL_WITHIN, client.cancel_job(job)).await;
    let end = if matches!(cancel, Ok(Ok(_))) {
        let _ = client.wait_job(job, Some(Duration::from_secs(30))).await;
        "the boot was cancelled"
    } else {
        "the boot could not be cancelled and may still be running"
    };
    JidrError::boot_timeout(format!(
        "the device did not boot within {} s; {end}",
        timeout.as_secs()
    ))
    .with_data(json!({ "job": job }))
}

/// `jidr input …`: touch, keys, text and the UI tree of a running device.
async fn input(c: &Client, out: Out, cmd: InputCmd) -> JidrResult<()> {
    match cmd {
        InputCmd::Tap { device, x, y } => {
            let v = exec(
                c,
                out,
                "input.tap",
                json!({ "device": device, "x": x, "y": y }),
            )
            .await?;
            out.ok(&v, |_| String::new());
        }
        InputCmd::Swipe {
            device,
            x1,
            y1,
            x2,
            y2,
            ms,
        } => {
            let mut p = json!({ "device": device, "x1": x1, "y1": y1, "x2": x2, "y2": y2 });
            if let Some(ms) = ms {
                p["duration_ms"] = json!(ms);
            }
            let v = exec(c, out, "input.swipe", p).await?;
            out.ok(&v, |_| String::new());
        }
        InputCmd::Text { device, text } => {
            let v = exec(
                c,
                out,
                "input.text",
                json!({ "device": device, "text": text }),
            )
            .await?;
            out.ok(&v, |_| String::new());
        }
        InputCmd::Key { device, key } => {
            let v = exec(c, out, "key.press", json!({ "device": device, "key": key })).await?;
            out.ok(&v, |_| String::new());
        }
        InputCmd::Screen { device } => {
            let v = exec(c, out, "input.screen", json!({ "device": device })).await?;
            out.ok(&v, output::screen_size);
        }
        InputCmd::Tree { device, full } => {
            let v = exec(c, out, "ui.dump", json!({ "device": device })).await?;
            out.ok(&v, |v| output::ui_tree(v, full));
        }
    }
    Ok(())
}

/// `jidr gps …`: a fixed location, or a route and its controls.
async fn gps(c: &Client, out: Out, cmd: GpsCmd) -> JidrResult<()> {
    let (device, change) = match cmd {
        GpsCmd::Set {
            device,
            lat,
            lon,
            altitude,
        } => {
            let mut p = json!({ "device": device, "latitude": lat, "longitude": lon });
            if let Some(a) = altitude {
                p["altitude"] = json!(a);
            }
            let v = exec(c, out, "gps.set", p).await?;
            out.ok(&v, |_| format!("Location set to {lat}, {lon}."));
            return Ok(());
        }
        GpsCmd::Route {
            device,
            file,
            speed,
            repeat,
            no_wait,
        } => {
            let file = std::path::absolute(&file).unwrap_or(file);
            let p = json!({ "device": device, "path": file, "speed": speed, "loop": repeat });
            return gps_route(c, out, &device, p, no_wait).await;
        }
        GpsCmd::Stop { device } => {
            let v = exec(c, out, "gps.route_stop", json!({ "device": device })).await?;
            out.ok(&v, |v| {
                if v["stopped"] == true {
                    format!("Stopping the route on {device}.")
                } else {
                    format!("No route is playing on {device}.")
                }
            });
            return Ok(());
        }
        GpsCmd::Pause { device } => (device, json!({ "paused": true })),
        GpsCmd::Resume { device } => (device, json!({ "paused": false })),
        GpsCmd::Speed { device, speed } => (device, json!({ "speed": speed })),
    };
    let mut p = change;
    p["device"] = json!(device);
    let v = exec(c, out, "gps.route_control", p).await?;
    out.ok(&v, |v| output::route_control(v, &device));
    Ok(())
}

/// `jidr gps route`: follows the replay until it ends or Ctrl-C stops it, or
/// only starts it (`no_wait`).
async fn gps_route(
    c: &Client,
    out: Out,
    device: &str,
    params: Value,
    no_wait: bool,
) -> JidrResult<()> {
    const METHOD: &str = "gps.route";
    if no_wait {
        let prepared = c.prepare_files(METHOD, params).await?;
        // The job may not have read the file yet: on a remote host the upload
        // stays in the server's transfers folder until it expires.
        let v = match c.call(METHOD, prepared.params().clone()).await {
            Ok(v) => v,
            Err(e) => {
                prepared.discard(c).await;
                return Err(missing_provider(METHOD, e));
            }
        };
        out.ok(&v, |v| {
            format!(
                "Route job {}; stop it with `jidr gps stop {device}`",
                v["job"].as_str().unwrap_or("?")
            )
        });
        return Ok(());
    }
    let run = UntilCtrlC {
        method: METHOD,
        stop: "gps.route_stop",
        what: "route",
        hint: format!("Playing the route on {device}; press Ctrl-C to stop."),
    };
    let v = until_ctrl_c(c, out, run, device, params).await?;
    out.ok(&v, output::route);
    Ok(())
}

/// Calls a method and follows its job if it starts one.
///
/// Goes through [`Client::run_with_files`]: on a remote host the files named
/// in `params` move with the command (D53); on this machine it is a plain call.
async fn exec(client: &Client, out: Out, method: &str, params: Value) -> JidrResult<Value> {
    let shown = std::cell::Cell::new(false);
    let result = client
        .run_with_files(method, params, |j| {
            shown.set(true);
            out.progress(j);
        })
        .await
        .map_err(|e| missing_provider(method, e));
    if shown.get() {
        out.progress_done();
    }
    result
}

/// `install` and `phone install`: `method` with the APK, its splits and
/// `flags`. `splits` is left out when there are none, so a server from before
/// it still installs a plain APK.
async fn install(
    client: &Client,
    out: Out,
    method: &str,
    device: &str,
    apk: PathBuf,
    splits: Vec<PathBuf>,
    flags: Value,
) -> JidrResult<()> {
    let absolute = |p: PathBuf| std::path::absolute(&p).unwrap_or(p);
    let apk = absolute(apk);
    let splits: Vec<PathBuf> = splits.into_iter().map(absolute).collect();
    let mut params = flags;
    params["device"] = json!(device);
    params["apk"] = json!(apk);
    if !splits.is_empty() {
        params["splits"] = json!(splits);
    }
    let v = exec(client, out, method, params).await?;
    out.ok(&v, |_| {
        let with = match splits.len() {
            0 => String::new(),
            1 => " and 1 split".into(),
            n => format!(" and {n} splits"),
        };
        format!("Installed {}{with} on {device}.", apk.display())
    });
    Ok(())
}

/// The error of a followed log that ended (`logcat.end`). Whatever adb's exit
/// code: `logcat -f` runs until Ctrl-C, and adb exits 0 when a phone with
/// Android 6 or older is unplugged.
fn log_ended(device: &str, end: &Value) -> JidrError {
    let mut msg = format!("the log of {device} ended: the device stopped or was disconnected");
    if let Some(e) = end["stderr"].as_str().filter(|e| !e.is_empty()) {
        msg = format!("the log of {device} ended: {e}");
    }
    JidrError::unexpected(msg).with_data(json!({ "exit_code": end["exit_code"] }))
}

/// `logcat.follow` with `params`: prints each line until Ctrl-C, or fails when
/// the log ends by itself. Lines wait in memory while stdout is slow to take
/// them (a pager, a busy pipe). A follow ends with its connection, so when a
/// remote host's comes back this asks for the log again.
async fn follow_logcat(c: &Client, out: Out, params: Value) -> JidrResult<()> {
    // One future from here to the end, polled first: a new one on each pass
    // misses a Ctrl-C that comes while lines are waiting.
    let mut ctrl_c = listen_for_ctrl_c().await;
    let mut rx = c.queued_events("logcat");
    let mut reconnects = c.subscribe_reconnects();
    let device = params["device"].as_str().unwrap_or_default().to_string();
    // From the device's last line on, not the whole buffer once more.
    let mut again = params.clone();
    again["lines"] = json!(1);
    let mut id = tokio::select! {
        biased;
        _ = ctrl_c.as_mut() => return Ok(()),
        r = c.call("logcat.follow", params) => r?["following"].clone(),
    };
    loop {
        tokio::select! {
            biased;
            _ = ctrl_c.as_mut() => break,
            ev = rx.recv() => match ev {
                Some(ev) if ev.topic == "logcat" => {
                    let open = if out.json {
                        output::line(json!({ "jidr_json": output::JSON_VERSION, "ok": true, "event": ev.data }))
                    } else {
                        output::line(ev.data["line"].as_str().unwrap_or_default())
                    };
                    // Nobody reads any more (`| head`).
                    if !open {
                        break;
                    }
                }
                Some(ev) if ev.topic == "logcat.end" && ev.data["device"] == id => {
                    return Err(log_ended(&device, &ev.data));
                }
                Some(_) => {}
                None => {
                    return Err(JidrError::unexpected(format!(
                        "the log of {device} ended: the connection to the daemon was lost"
                    )));
                }
            },
            // After `rx`: what came before the break is printed first.
            Ok(()) = reconnects.changed() => {
                let followed = tokio::select! {
                    biased;
                    _ = ctrl_c.as_mut() => break,
                    r = c.call("logcat.follow", again.clone()) => r,
                };
                match followed {
                    Ok(v) => {
                        // Another device may have the name by now.
                        id = v["following"].clone();
                        output::note(format!(
                            "Reconnected; what {device} logged in the meantime may be missing."
                        ));
                    }
                    // Gone again: the next reconnect asks once more.
                    Err(e) if jidr_client::is_lost(&e) => {}
                    // The same call was fine before, but for `lines`, which
                    // Jidr 0.12 doesn't know.
                    Err(mut e) if e.code == ErrorCode::Usage => {
                        e.message = format!(
                            "the log of {device} ended with the connection, and the server can't go on from the last line (upgrade jidr there): {}",
                            e.message
                        );
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(())
}

/// A `record` command (`media.record`, `physical.record`, `simulator.record`):
/// starts it, stops it on Ctrl-C and returns the finished job's result, with
/// the recording on this machine (fetched first when the host is remote).
async fn record(
    c: &Client,
    out: Out,
    method: &str,
    stop: &str,
    device: &str,
    params: Value,
) -> JidrResult<Value> {
    let run = UntilCtrlC {
        method,
        stop,
        what: "recording",
        hint: format!("Recording {device}; press Ctrl-C to stop and save."),
    };
    until_ctrl_c(c, out, run, device, params).await
}

/// A job that runs until it ends or Ctrl-C stops it.
struct UntilCtrlC<'a> {
    /// The command that starts it.
    method: &'a str,
    /// The command that stops it, given the device.
    stop: &'a str,
    /// What it is, for an error.
    what: &'a str,
    /// Printed once it runs.
    hint: String,
}

/// Starts `run` on `device`, stops it on Ctrl-C and returns the finished
/// job's result. On a remote host its files move with it.
async fn until_ctrl_c(
    c: &Client,
    out: Out,
    run: UntilCtrlC<'_>,
    device: &str,
    params: Value,
) -> JidrResult<Value> {
    let mut ctrl_c = listen_for_ctrl_c().await;
    let prepared = tokio::select! {
        biased;
        r = c.prepare_files(run.method, params) => r?,
        // Nothing runs yet.
        _ = ctrl_c.as_mut() => return Err(jidr_core::cancel::cancelled()),
    };
    let start = c.call(run.method, prepared.params().clone());
    let (started, stop_now) = match start_until_ctrl_c(start, ctrl_c.as_mut()).await {
        Ok(v) => v,
        Err(e) => {
            after_ctrl_c(prepared.discard(c)).await;
            return Err(missing_provider(run.method, e));
        }
    };
    if !stop_now && !out.json && !out.quiet {
        output::note(&run.hint);
    }
    let ended = if stop_now {
        stop_and_follow(c, out, run.stop, device, started).await
    } else {
        tokio::select! {
            r = follow(c, out, started.clone(), None) => r,
            _ = ctrl_c => stop_and_follow(c, out, run.stop, device, started).await,
        }
    };
    match ended {
        Ok(v) => prepared.finish(c, v).await,
        // The link is still down: nothing can be deleted, and the job may
        // still be running.
        Err(e) if !c.is_connected() => Err(left_on_host(e, run.what, &prepared.server_outputs())),
        Err(e) => {
            after_ctrl_c(prepared.discard(c)).await;
            Err(e)
        }
    }
}

/// A Ctrl-C from now on, whenever it is awaited. (`ctrl_c()` alone misses
/// those before its first poll, or lets them kill the process.)
async fn listen_for_ctrl_c() -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
    let mut pressed = Box::pin(async {
        let _ = tokio::signal::ctrl_c().await;
    });
    let _ = tokio::time::timeout(Duration::ZERO, pressed.as_mut()).await;
    pressed
}

/// Waits for `start`, the call that starts a job, and tells whether Ctrl-C
/// came meanwhile: the job may run by then, so its answer is still waited for
/// and the caller has to stop it. A second Ctrl-C gives up.
async fn start_until_ctrl_c(
    start: impl std::future::Future<Output = JidrResult<Value>>,
    ctrl_c: std::pin::Pin<&mut impl std::future::Future<Output = ()>>,
) -> JidrResult<(Value, bool)> {
    let mut start = std::pin::pin!(start);
    tokio::select! {
        biased;
        r = start.as_mut() => Ok((r?, false)),
        () = ctrl_c => match after_ctrl_c(start).await {
            Some(r) => Ok((r?, true)),
            None => Err(jidr_core::cancel::cancelled()),
        },
    }
}

/// Between two stops of a job that isn't stoppable yet.
const STOP_AGAIN_AFTER: Duration = Duration::from_millis(200);

/// Calls `stop` for `device` after a Ctrl-C, then follows the job it ends.
///
/// A terminal's Ctrl-C also ends `ssh` (it is in this process group), so on a
/// remote host `stop` usually meets a lost connection. It is sent again once
/// the connection is back, unless the job has ended by then: another client
/// may be using the device. So is a stop that finds nothing to stop while the
/// job is there: the job has started, but not got as far as to be stoppable.
/// A second Ctrl-C during either wait gives up.
async fn stop_and_follow(
    c: &Client,
    out: Out,
    stop: &str,
    device: &str,
    started: Value,
) -> JidrResult<Value> {
    let mut lost = false;
    loop {
        let answer = c.call(stop, json!({ "device": device })).await;
        let nothing_to_stop = match &answer {
            Ok(v) => v["stopped"] == false || v["disconnected"] == false,
            Err(e) => e.code == ErrorCode::NotFound,
        };
        if nothing_to_stop
            && let Ok(running) = c.call("jobs.list", json!({})).await
            && lists_job(&running, &started["job"])
        {
            tokio::select! {
                () = tokio::time::sleep(STOP_AGAIN_AFTER) => continue,
                _ = tokio::signal::ctrl_c() => return Err(jidr_core::cancel::cancelled()),
            }
        }
        match answer {
            Ok(_) => break,
            Err(e) if jidr_client::is_lost(&e) => {
                if !lost {
                    out.info(
                        "The connection was lost; stopping once it is back. Press Ctrl-C again to give up.",
                    );
                }
                lost = true;
                tokio::select! {
                    r = c.wait_connected() => r?,
                    _ = tokio::signal::ctrl_c() => return Err(e),
                }
                if let Ok(running) = c.call("jobs.list", json!({})).await
                    && !lists_job(&running, &started["job"])
                {
                    break;
                }
            }
            // The stop sent before the connection broke got through.
            Err(e) if lost && e.code == ErrorCode::NotFound => break,
            Err(e) => return Err(e),
        }
    }
    follow(c, out, started, None).await
}

/// Whether `jobs`, a `jobs.list` answer, has the job `id`.
fn lists_job(jobs: &Value, id: &Value) -> bool {
    jobs.as_array()
        .is_some_and(|l| l.iter().any(|j| j["id"] == *id))
}

/// The error of a job (`what`, e.g. a recording) whose host can't be reached
/// any more: says where its output is, when the client chose its path there
/// (`server`).
fn left_on_host(mut e: JidrError, what: &str, server: &[String]) -> JidrError {
    e.message = format!("{}; the {what} may still be running on the host", e.message);
    if !server.is_empty() {
        e.message = format!(
            "{}, which keeps it at {} for 24 hours",
            e.message,
            server.join(", ")
        );
    }
    e
}

/// Commands whose provider isn't registered (the CLI's in-process test
/// daemon has only the core one); say so clearly.
fn missing_provider(method: &str, e: JidrError) -> JidrError {
    if e.code == ErrorCode::Usage && e.message.starts_with("unknown method") {
        let area = method.split('.').next().unwrap_or(method);
        return JidrError::usage(format!(
            "`{area}` commands aren't available in this build of Jidr yet ({method})"
        ));
    }
    e
}

/// Runs `f`; if it fails on unaccepted licenses, shows/accepts them and retries once.
async fn with_licenses<F, Fut>(client: &Client, out: Out, accept: bool, f: F) -> JidrResult<Value>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = JidrResult<Value>>,
{
    let err = match f().await {
        Ok(v) => return Ok(v),
        Err(e) => e,
    };
    let Some(pending) = err
        .data
        .as_ref()
        .and_then(|d| d.get("pending_licenses"))
        .and_then(Value::as_array)
        .cloned()
    else {
        return Err(err);
    };
    for lic in &pending {
        let (id, sha) = (
            lic["id"].as_str().unwrap_or_default(),
            lic["sha256"].as_str().unwrap_or_default(),
        );
        if accept {
            out.info(&format!(
                "Accepting license {id} (sha256 {sha}) for {}",
                lic["packages"]
            ));
        } else if interactive(out) {
            output::note(format_args!(
                "\n----- License {id} -----\n{}\n----- end of {id} (sha256 {sha}) -----",
                lic["text"].as_str().unwrap_or_default()
            ));
            if !ask(&format!("Accept license {id}?"), false) {
                return Err(JidrError::sdk(format!("license {id} was not accepted")));
            }
        } else {
            return Err(JidrError::sdk(format!(
                "{}; read them with `jidr sdk licenses …` and rerun with --accept-licenses",
                err.message
            ))
            .with_data(json!({ "pending_licenses": pending })));
        }
        client
            .call("sdk.accept_license", json!({ "id": id, "sha256": sha }))
            .await?;
    }
    f().await
}

fn hw_params(m: &mut Map<String, Value>, hw: &Hardware) {
    for (k, v) in [
        ("ram_mb", hw.ram_mb),
        ("cpus", hw.cpus),
        ("width", hw.width),
        ("height", hw.height),
        ("density", hw.density),
    ] {
        if let Some(v) = v {
            m.insert(k.into(), json!(v));
        }
    }
}

/// Resolves `names` / `--all` to device names, filtered by `keep` for `--all`.
async fn select(
    client: &Client,
    sel: &Selection,
    mut keep: impl FnMut(&Value) -> bool,
) -> JidrResult<Vec<String>> {
    if sel.all {
        let list = client.call("device.list", json!({})).await?;
        return Ok(list
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|&d| keep(d))
                    .filter_map(|d| d["name"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default());
    }
    if sel.names.is_empty() {
        return Err(JidrError::usage("name at least one device, or pass --all"));
    }
    Ok(sel.names.clone())
}

/// Notes `d` in `left_out` and returns true when `--all` must skip it: a
/// base, and with `leased_too` a leased clone. The daemon refuses these.
fn skip_for_all(d: &Value, leased_too: bool, left_out: &mut Vec<String>) -> bool {
    let why = if d["base"] == true {
        "a base"
    } else if leased_too && !d["pool_base"].is_null() {
        "a leased clone"
    } else {
        return false;
    };
    left_out.push(format!("{} ({why})", d["name"].as_str().unwrap_or("?")));
    true
}

fn state_of(d: &Value) -> &str {
    d["status"]["state"].as_str().unwrap_or("")
}

fn dirs_home() -> JidrResult<std::path::PathBuf> {
    home_from(
        std::env::var_os("HOME"),
        cfg!(windows)
            .then(|| std::env::var_os("USERPROFILE"))
            .flatten(),
    )
    .ok_or_else(|| JidrError::unexpected("HOME is not set"))
}

/// `HOME`, else (on Windows, which doesn't set `HOME`) `USERPROFILE`.
fn home_from(
    home: Option<std::ffi::OsString>,
    profile: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    [home, profile]
        .into_iter()
        .flatten()
        .map(std::path::PathBuf::from)
        .find(|h| h.is_absolute())
}

fn parse_job(s: &str) -> JidrResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| JidrError::usage(format!("{s:?} is not an id")))
}

/// What `jidr finger` says it did. `delivered: false` means Android
/// showed no authentication running, so no app saw the scenario.
fn finger_message(method: &str, v: &Value) -> String {
    match method {
        "fingerprint.remove" => "Finger lifted.".to_string(),
        "fingerprint.touch" => format!("Finger {} is on the sensor.", v["finger"]),
        _ => {
            let scenario = v["scenario"]
                .as_str()
                .unwrap_or("scenario")
                .replace('_', " ");
            let mut msg = format!("Played {scenario}.");
            if v["delivered"] == json!(false) {
                msg.push_str(
                    " Nothing was authenticating, so no app saw it: open the lock screen or the app's fingerprint prompt first.",
                );
            }
            msg
        }
    }
}

/// `jidr proxy set`'s `[host:]port`; the host defaults to the Mac as the
/// emulator sees it.
fn proxy_target(s: &str) -> JidrResult<(String, u16)> {
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) => (h.trim(), p),
        None => (jidr_widgets::network::proxy::HOST_LOOPBACK, s),
    };
    match port.trim().parse::<u16>() {
        Ok(port) if port != 0 && !host.is_empty() => Ok((host.to_string(), port)),
        _ => Err(JidrError::usage(format!(
            "{s:?} isn't [host:]port, e.g. 8080 or 10.0.2.2:8080"
        ))),
    }
}

/// `jidr flash`'s human output: what happened, then the note if any.
fn flash_text(v: &Value, device: &str) -> String {
    if v["action"] == "module_installed" {
        return module_text(v, device);
    }
    let remote = v["remote"].as_str().unwrap_or("/sdcard/Download/");
    with_note(format!("Copied to {remote}."), v)
}

/// The human output of an installed module (`jidr root module install`, and
/// `jidr flash` of a module).
fn module_text(v: &Value, device: &str) -> String {
    let m = &v["module"];
    let mut what = m["id"].as_str().unwrap_or("?").to_string();
    if let Some(version) = m["version"].as_str() {
        what = format!("{what} {version}");
    }
    let text = format!(
        "Installed the Magisk module {what} on {device}; it rebooted and Magisk loaded it."
    );
    with_note(text, v)
}

/// `text`, then the result's `note` if it has one.
fn with_note(text: String, v: &Value) -> String {
    match v["note"].as_str() {
        Some(note) => format!("{text} {note}"),
        None => text,
    }
}

async fn run(mut cli: Cli, out: Out) -> JidrResult<()> {
    let paths = JidrPaths::discover()?;
    let host = remote::route(&mut cli.cmd, cli.host.as_deref(), &paths)?;
    if before_connect(&paths, &cli.cmd, out).await? {
        return Ok(());
    }
    let client = connect(&paths, host.as_deref(), cli.restart_stale, out).await?;
    if let Cmd::Mcp { allow_destructive } = cli.cmd {
        // MCP owns stdout from here on.
        let opts = jidr_mcp::McpOptions { allow_destructive };
        // This machine and every saved host (D58), or only `--host X`.
        let targets = match host {
            Some(x) => jidr_mcp::Targets::only(&x, client, paths),
            None => jidr_mcp::Targets::all(client, paths, Default::default()),
        };
        return jidr_mcp::serve_stdio_with(targets, opts).await;
    }
    // Needs the connection itself (it opens a stream per adb connection).
    if let Cmd::Remote {
        cmd: RemoteCmd::Adb { device, port },
    } = &cli.cmd
        && let Some(host) = &host
    {
        return forward::run(client, &paths, out, host, device, *port).await;
    }
    // Runs until Ctrl-C and then stops the sync. `jidr shell` doesn't take it.
    if client.is_remote()
        && let Cmd::Sync {
            cmd: cmd @ SyncCmd::Start { .. },
        } = cli.cmd
    {
        return sync(&client, out, cmd).await;
    }
    dispatch(&client, cli.cmd, out).await
}

/// How long `jidr daemon stop` waits for the daemon's process to exit.
const DAEMON_EXIT_WITHIN: Duration = Duration::from_secs(10);

/// `jidr daemon stop`: asks the local daemon to exit and returns once its
/// process has exited, not just its endpoint. The daemon closes the
/// endpoint first and winds down after, and the MSI's uninstall (Q19)
/// removes jidr.exe as soon as this returns. A daemon of another release
/// refuses `hello` and so its pid, so for it this waits on the endpoint.
async fn stop_daemon(endpoint: &jidr_core::Endpoint, within: Duration) -> JidrResult<()> {
    let Some(pid) = daemon_pid(endpoint).await else {
        return jidr_client::shutdown_daemon(endpoint).await;
    };
    let _conn = jidr_client::request_shutdown(endpoint).await?;
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let running = tokio::task::spawn_blocking(move || jidr_sdk::host::process::running(pid))
            .await
            .unwrap_or(false);
        if !running {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(JidrError::unexpected(format!(
                "the daemon (pid {pid}) did not exit within {within:?}"
            )));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The local daemon's pid from `daemon.status`; `None` when it doesn't say.
async fn daemon_pid(endpoint: &jidr_core::Endpoint) -> Option<u32> {
    let client = Client::connect(endpoint, "cli").await.ok()?;
    let status = client.call("daemon.status", json!({})).await.ok()?;
    status["pid"].as_u64().and_then(|p| u32::try_from(p).ok())
}

/// Commands that run without a daemon connection (`daemon stop`,
/// `uninstall`); returns whether `cmd` was one of them.
async fn before_connect(paths: &JidrPaths, cmd: &Cmd, out: Out) -> JidrResult<bool> {
    if let Cmd::Daemon {
        action: Some(DaemonCmd::Stop),
        ..
    } = cmd
    {
        let endpoint = paths.endpoint();
        if !endpoint.exists() {
            out.ok(&json!({ "stopped": false }), |_| {
                "The daemon isn't running.".into()
            });
            return Ok(true);
        }
        stop_daemon(&endpoint, DAEMON_EXIT_WITHIN).await?;
        out.ok(&json!({ "stopped": true }), |_| "Daemon stopped.".into());
        return Ok(true);
    }
    if let Cmd::Remote { cmd } = cmd
        && !matches!(cmd, RemoteCmd::Adb { .. })
    {
        remote::run(paths, cmd, out).await?;
        return Ok(true);
    }
    if let Cmd::Server {
        cmd: cmd @ (ServerCmd::Install | ServerCmd::Uninstall),
    } = cmd
    {
        let platform = server::Platform::current()?;
        let home = dirs_home()?;
        let tools = server::Tools::from_env();
        let report = if matches!(cmd, ServerCmd::Install) {
            let exe = server::service_exe(platform)?;
            server::install(platform, &home, &exe, &tools)?
        } else {
            server::uninstall(platform, &home, &tools)?
        };
        let v = serde_json::to_value(&report).unwrap_or(Value::Null);
        out.ok(&v, |_| server::setup_text(&report));
        return Ok(true);
    }
    if let Cmd::Doctor = cmd {
        let report = doctor::run(paths);
        let v = serde_json::to_value(&report).unwrap_or(Value::Null);
        out.ok(&v, |_| doctor::text(&report));
        return Ok(true);
    }
    if let Cmd::Skill { cmd } = cmd {
        skills(cmd.as_ref(), out)?;
        return Ok(true);
    }
    if let Cmd::Uninstall { purge, yes } = cmd {
        let what = if *purge {
            "Remove Jidr's daemon, MCP entries, caches, logs AND all Jidr devices, the iOS simulators it created and its private SDK"
        } else {
            "Remove Jidr's daemon, MCP entries, caches and logs (devices are kept)"
        };
        confirm(out, *yes, what)?;
        let home = dirs_home()?;
        // First, or the service would restart the daemon this stops.
        let server_service = remove_server_service(&home)?;
        let mut report = uninstall::run(paths, &home, *purge).await?;
        report.server_service = server_service;
        report.skills = skill::remove(&skill_folders(&home));
        let v = serde_json::to_value(&report).unwrap_or(Value::Null);
        out.ok(&v, |_| {
            let mut lines = Vec::new();
            if let Some(f) = &report.server_service {
                lines.push(format!("Removed the Jidr server service {}.", f.display()));
            }
            if !report.stopped_devices.is_empty() {
                lines.push(format!("Stopped {}.", report.stopped_devices.join(", ")));
            }
            if !report.deleted_simulators.is_empty() {
                lines.push(format!("Deleted the simulators Jidr created: {}.", report.deleted_simulators.join(", ")));
            }
            if !report.left_simulators.is_empty() {
                lines.push(format!("Couldn't delete these simulators Jidr created, remove them with `xcrun simctl delete`: {}.", report.left_simulators.join(", ")));
            }
            for m in &report.mcp {
                lines.push(format!("Removed MCP entries {:?} from {} (backup: {}).", m.removed, m.file.display(), m.backup.display()));
            }
            for p in report.skills.iter().chain(&report.removed) {
                lines.push(format!("Deleted {}.", p.display()));
            }
            for p in &report.kept {
                lines.push(format!("Kept {} (use --purge to delete devices and the private SDK).", p.display()));
            }
            lines.push(if cfg!(target_os = "macos") {
                "Android Studio's SDK and devices were not touched. Remove the app itself with `brew uninstall --cask jidr` or by moving Jidr.app to the Trash."
            } else {
                "Android Studio's SDK and devices were not touched. Remove the jidr binary itself by deleting the folder you unpacked it into and its link on your PATH."
            }.into());
            lines.join("\n")
        });
        return Ok(true);
    }
    Ok(false)
}

/// Where the agents on this machine read skills.
fn skill_folders(home: &Path) -> Vec<PathBuf> {
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty());
    skill::folders(home, claude.map(PathBuf::from))
}

/// `jidr skill …`: needs no daemon.
fn skills(cmd: Option<&SkillCmd>, out: Out) -> JidrResult<()> {
    match cmd {
        None | Some(SkillCmd::List) => {
            let list = skill::list();
            out.ok(&json!(list), |_| skill::list_text(&list));
        }
        Some(SkillCmd::Get { name, file }) => {
            let text = skill::get(name, file.as_deref())?;
            out.ok(&json!({ "name": name, "file": file, "text": text }), |_| {
                text.to_owned()
            });
        }
        Some(SkillCmd::Install) => {
            let report = skill::install(&skill_folders(&dirs_home()?))?;
            out.ok(&json!(report), |_| skill::install_text(&report));
        }
        Some(SkillCmd::Remove) => {
            let removed = skill::remove(&skill_folders(&dirs_home()?));
            out.ok(&json!({ "removed": removed }), |_| {
                if removed.is_empty() {
                    return "No skills to remove.".into();
                }
                let lines: Vec<String> = removed
                    .iter()
                    .map(|d| format!("Removed {}", d.display()))
                    .collect();
                lines.join("\n")
            });
        }
    }
    Ok(())
}

/// `jidr uninstall`: runs `jidr server uninstall` when this machine has the
/// server's service file, and returns that file. Windows and other platforms
/// have none.
fn remove_server_service(home: &Path) -> JidrResult<Option<PathBuf>> {
    let Ok(platform) = server::Platform::current() else {
        return Ok(None);
    };
    if !server::service_file(platform, home).is_file() {
        return Ok(None);
    }
    let report = server::uninstall(platform, home, &server::Tools::from_env())?;
    Ok((report.action == "removed").then_some(report.file))
}

/// `jidr sync …` (#27).
async fn sync(c: &Client, out: Out, cmd: SyncCmd) -> JidrResult<()> {
    match cmd {
        SyncCmd::Start {
            device,
            local,
            remote,
            ignore,
            no_default_ignore,
            max_files,
            no_wait,
        } if c.is_remote() => {
            if no_wait {
                return Err(JidrError::usage(
                    "`--no-wait` doesn't apply on a remote host: a remote sync runs while this command runs (Ctrl-C stops it)",
                ));
            }
            let opts = jidr_client::sync::SyncOptions {
                remote,
                ignore,
                no_default_ignore,
                max_files,
            };
            remote_sync(c, out, &device, &local, opts).await?;
        }
        SyncCmd::Start {
            device,
            local,
            remote,
            ignore,
            no_default_ignore,
            max_files,
            no_wait,
        } => {
            let local = std::path::absolute(&local).unwrap_or(local);
            let mut p = json!({
                "device": device,
                "local": local,
                "ignore": ignore,
                "no_default_ignore": no_default_ignore,
            });
            if let Some(r) = remote {
                p["remote"] = json!(r);
            }
            if let Some(n) = max_files {
                p["max_files"] = json!(n);
            }
            // Subscribed first, so the first copy's events can't be missed.
            let rx = if no_wait {
                None
            } else {
                Some(c.subscribe(&["file.sync."]).await?)
            };
            let v = c
                .call("file.sync.start", p)
                .await
                .map_err(|e| missing_provider("file.sync.start", e))?;
            let v = match rx {
                Some(rx) => first_copy(c, out, rx, v).await?,
                None => v,
            };
            out.ok(&v, output::sync);
        }
        SyncCmd::Stop { id } => {
            let v = c.call("file.sync.stop", json!({ "id": id })).await?;
            out.ok(&v, output::sync_stopped);
        }
        SyncCmd::List { device } => {
            let v = c
                .call("file.sync.list", json!({ "device": device }))
                .await?;
            out.ok(&v, output::syncs);
        }
    }
    Ok(())
}

/// How long `jidr sync start` on a host waits, after Ctrl-C, for the host to
/// stop the sync.
const SYNC_STOP_WITHIN: Duration = Duration::from_secs(10);

/// `jidr sync start` on a remote host (D53): the folder is mirrored into a
/// staging folder on the host while this command runs (the host can't read
/// it), until Ctrl-C stops the sync and exits 0. Prints the first copy's
/// progress and one line per batch; `--json` prints one object, the sync,
/// once the first copy is on the host (or the stopped sync on a Ctrl-C
/// before that; `null` on one before the sync started). A sync that ends on
/// the host is an error.
///
/// Ctrl-C is caught from the start, also while the sync starts. After it the
/// sync is stopped within [`SYNC_STOP_WITHIN`], and a second Ctrl-C gives up
/// at once. A terminal's Ctrl-C also ends `ssh` (it is in this process
/// group), so a lost connection, the time limit or the second Ctrl-C count as
/// stopped: the host ends a sync whose connection closed (`client_gone`).
async fn remote_sync(
    c: &Client,
    out: Out,
    device: &str,
    local: &Path,
    opts: jidr_client::sync::SyncOptions,
) -> JidrResult<()> {
    let mut ctrl_c = listen_for_ctrl_c().await;
    let mut start = std::pin::pin!(jidr_client::sync::RemoteSync::start(c, device, local, opts));
    let started = tokio::select! {
        r = &mut start => Some(r),
        _ = ctrl_c.as_mut() => None,
    };
    let mut sync = match started {
        Some(r) => r.map_err(|e| missing_provider("file.sync.start", e))?,
        None => {
            // Stop what started, if it starts in time.
            if let Some(Ok(sync)) = after_ctrl_c(&mut start).await {
                stopped_after_ctrl_c(after_ctrl_c(sync.stop()).await)?;
            }
            out.ok(&Value::Null, |_| {
                format!("Stopped syncing {} to {device}.", local.display())
            });
            return Ok(());
        }
    };
    let mut rx = sync.events();
    let mut report = SyncReport {
        out,
        id: sync.id(),
        local: display_path(sync.local()),
        dest: format!("{device}:{}", sync.remote()),
        shown: false,
        progress: false,
    };
    let ended = {
        let mut run = std::pin::pin!(sync.run());
        loop {
            tokio::select! {
                r = &mut run => break Some(r),
                _ = ctrl_c.as_mut() => break None,
                Some(ev) = rx.recv() => report.event(c, ev).await,
            }
        }
    };
    while let Ok(ev) = rx.try_recv() {
        report.event(c, ev).await;
    }
    report.end_progress();
    match ended {
        Some(Ok(stopped)) => Err(sync_ended(&stopped, &report.local)),
        Some(Err(e)) => Err(e),
        None => {
            let v = stopped_after_ctrl_c(after_ctrl_c(sync.stop()).await)?;
            if !(out.json && report.shown) {
                out.ok(&v, |_| {
                    format!("Stopped syncing {} to {}.", report.local, report.dest)
                });
            }
            Ok(())
        }
    }
}

/// `work` after a Ctrl-C: `None` when [`SYNC_STOP_WITHIN`] passes or a second
/// Ctrl-C comes first.
async fn after_ctrl_c<T>(work: impl std::future::Future<Output = T>) -> Option<T> {
    tokio::select! {
        r = work => Some(r),
        () = tokio::time::sleep(SYNC_STOP_WITHIN) => None,
        _ = tokio::signal::ctrl_c() => None,
    }
}

/// What stopping a remote sync after Ctrl-C gave: the stopped sync, or
/// `null` when it had already ended, the connection was lost (the same
/// Ctrl-C ended `ssh`), the time ran out or a second Ctrl-C came. The host
/// ends the sync of a closed connection itself (`client_gone`).
fn stopped_after_ctrl_c(stopped: Option<JidrResult<Option<Value>>>) -> JidrResult<Value> {
    match stopped {
        Some(Ok(v)) => Ok(v.unwrap_or(Value::Null)),
        Some(Err(e)) if !jidr_client::is_lost(&e) => Err(e),
        Some(Err(_)) | None => Ok(Value::Null),
    }
}

/// Prints what a remote sync does (`jidr sync start` on a host).
struct SyncReport {
    out: Out,
    /// The sync's id, new after a reconnect.
    id: Uuid,
    /// The synced folder, for people.
    local: String,
    dest: String,
    /// The result (the sync after its first copy) was printed.
    shown: bool,
    /// A progress line is open on stderr.
    progress: bool,
}

impl SyncReport {
    async fn event(&mut self, c: &Client, ev: jidr_client::sync::SyncEvent) {
        use jidr_client::sync::SyncEvent;
        match ev {
            SyncEvent::Copying { files, .. } => self.progress(&format!("Copying 0/{files} files")),
            SyncEvent::Copied {
                files, total_files, ..
            } => self.progress(&format!("Copying {files}/{total_files} files")),
            SyncEvent::Mirrored { files, bytes, sent } => {
                self.end_progress();
                let text = format!(
                    "{files} files ({}, {} sent)",
                    output::size(bytes),
                    output::size(sent)
                );
                if self.shown {
                    self.out.info(&format!("Copied the folder again: {text}."));
                    return;
                }
                self.shown = true;
                // The sync as the host has it now, as `jidr sync list` shows it.
                let list = c.call("file.sync.list", json!({})).await.ok();
                let v = list
                    .as_ref()
                    .and_then(Value::as_array)
                    .and_then(|a| a.iter().find(|s| s["id"] == json!(self.id)).cloned())
                    .unwrap_or_else(|| json!({ "id": self.id }));
                self.out.ok(&v, |_| {
                    format!(
                        "Syncing {} to {}: {text} copied; watching for changes.",
                        self.local, self.dest
                    )
                });
                self.out.info("Press Ctrl-C to stop syncing.");
            }
            SyncEvent::Batch {
                put,
                deleted,
                bytes,
                sent,
            } => {
                self.end_progress();
                self.out
                    .info(&output::sync_batch(put, deleted, bytes, sent));
            }
            SyncEvent::Failed { path, message } => {
                self.end_progress();
                let path = display_path(path);
                self.out.info(&format!("Couldn't sync {path}: {message}"));
            }
            SyncEvent::Reconnecting => {
                self.end_progress();
                self.out
                    .info("The connection was lost; the sync starts again once it is back.");
            }
            SyncEvent::Restarted { id, .. } => {
                self.id = id;
                self.out.info("Reconnected; checking the folder again.");
            }
            SyncEvent::DeviceError { message } => {
                self.end_progress();
                self.out.info(&format!(
                    "Copying to the device failed: {message}; still watching."
                ));
            }
            SyncEvent::Pushed { .. } | SyncEvent::Stopped(_) => {}
        }
    }

    fn progress(&mut self, text: &str) {
        self.out.progress_text(text);
        self.progress = true;
    }

    fn end_progress(&mut self) {
        if std::mem::take(&mut self.progress) {
            self.out.progress_done();
        }
    }
}

/// The error of a remote sync that ended on the host or here: `not_found`
/// (exit 3) like a local sync that stops before its first copy ends, except
/// a watcher that failed (`unexpected`).
fn sync_ended(stopped: &jidr_client::sync::Stopped, local: &str) -> JidrError {
    let reason = stopped.reason.as_str();
    let e = match reason {
        "device_stopped" => JidrError::not_found("the sync ended: its device stopped"),
        "device_deleted" => JidrError::not_found("the sync ended: its device was deleted"),
        "requested" => JidrError::not_found("the sync was stopped (`jidr sync stop`)"),
        "folder_gone" => JidrError::not_found(format!("the sync ended: {local} is gone")),
        "watch_failed" => JidrError::unexpected(format!("the sync ended: watching {local} failed")),
        _ => JidrError::not_found(format!("the sync ended ({reason})")),
    };
    e.with_data(json!({ "id": stopped.id, "reason": reason }))
}

/// Follows a new sync's events until its first copy ends; returns the sync
/// as it is then. A failed first copy is an error (the sync keeps running).
async fn first_copy(
    c: &Client,
    out: Out,
    mut rx: tokio::sync::broadcast::Receiver<jidr_core::rpc::Event>,
    started: Value,
) -> JidrResult<Value> {
    use tokio::sync::broadcast::error::RecvError;
    let id = started["id"].clone();
    let files = started["files"].as_u64().unwrap_or(0);
    loop {
        let ev = match rx.recv().await {
            Ok(ev) => ev,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return Ok(started),
        };
        if ev.data["id"] != id {
            continue;
        }
        match ev.topic.as_str() {
            "file.sync.progress" => out.progress_text(&format!(
                "Copying {}/{files} files",
                ev.data["done"].as_u64().unwrap_or(0)
            )),
            "file.sync.synced" => break,
            "file.sync.error" => {
                out.progress_done();
                return Err(JidrError::sdk(format!(
                    "the first copy failed: {}; the sync keeps watching (stop it with `jidr sync stop {}`)",
                    ev.data["error"].as_str().unwrap_or("?"),
                    id.as_str().unwrap_or("?")
                ))
                .with_data(json!({ "id": id })));
            }
            "file.sync.stopped" => {
                out.progress_done();
                return Err(JidrError::not_found(format!(
                    "the sync stopped before its first copy ended ({})",
                    ev.data["reason"].as_str().unwrap_or("?")
                )));
            }
            _ => {}
        }
    }
    out.progress_done();
    let list = c.call("file.sync.list", json!({})).await?;
    Ok(list
        .as_array()
        .and_then(|a| a.iter().find(|s| s["id"] == id).cloned())
        .unwrap_or(started))
}

/// Whether `cmd` on `c` is an interactive shell on a remote host. It takes
/// over the terminal and ends the process with the shell's code, so it can't
/// run inside `jidr shell`.
pub(crate) fn is_interactive_remote_shell(c: &Client, cmd: &Cmd) -> bool {
    c.is_remote()
        && match cmd {
            Cmd::Device {
                cmd: DeviceCmd::Shell { command, .. },
            }
            | Cmd::Phone {
                cmd: cli::PhoneCmd::Shell { command, .. },
            } => command.is_empty(),
            _ => false,
        }
}

/// Runs a command that needs the daemon over an open connection (the CLI's
/// one-shot path and every line of `jidr shell`).
async fn dispatch(c: &Client, cmd: Cmd, out: Out) -> JidrResult<()> {
    match cmd {
        Cmd::Remote {
            cmd: RemoteCmd::Adb { .. },
        } => {
            return Err(JidrError::usage(
                "`remote adb` can't run inside `jidr shell`; run it in a terminal",
            ));
        }
        Cmd::Sync {
            cmd: SyncCmd::Start { .. },
        } if c.is_remote() => {
            return Err(JidrError::usage(
                "`sync start` on a remote host can't run inside `jidr shell`; run it in a terminal",
            ));
        }
        Cmd::Completions { .. }
        | Cmd::Remote { .. }
        | Cmd::Doctor
        | Cmd::Skill { .. }
        | Cmd::Uninstall { .. }
        | Cmd::Server {
            cmd: ServerCmd::Install | ServerCmd::Uninstall,
        }
        | Cmd::Daemon {
            action: None | Some(DaemonCmd::Run | DaemonCmd::Stop),
            ..
        } => {}
        Cmd::Mcp { .. } | Cmd::Shell { .. } => {
            return Err(JidrError::usage(
                "`mcp` and `shell` can't run inside `jidr shell`",
            ));
        }
        Cmd::Daemon {
            action: Some(DaemonCmd::Dial),
            ..
        } => {
            return Err(JidrError::usage(
                "`daemon dial` can't run inside `jidr shell`",
            ));
        }
        Cmd::Daemon {
            action: Some(DaemonCmd::Status),
            ..
        } => {
            let v = c.call("daemon.status", json!({})).await?;
            out.ok(&v, |v| {
                format!(
                    "Jidr daemon {} (pid {}), up {} s, {} devices ({} running), socket {}",
                    v["version"].as_str().unwrap_or("?"),
                    v["pid"],
                    v["uptime_s"],
                    v["devices"],
                    v["running"],
                    v["socket"].as_str().unwrap_or("?")
                )
            });
        }
        Cmd::Server {
            cmd: ServerCmd::Status,
        } => {
            let report = server::status(c).await?;
            out.ok(&report, server::text);
        }
        Cmd::Server {
            cmd: ServerCmd::Listen { addr, off },
        } => server::listen(c, out, addr.as_deref(), off).await?,
        Cmd::Server {
            cmd: ServerCmd::Pair { name, ttl, address },
        } => {
            let ttl_s = ttl.as_deref().map(ttl_s).transpose()?;
            server::pair(c, out, name.as_deref(), ttl_s, address.as_deref()).await?;
        }
        Cmd::Server {
            cmd: ServerCmd::Clients { sub: None },
        } => server::clients(c, out).await?,
        Cmd::Server {
            cmd:
                ServerCmd::Clients {
                    sub: Some(ClientsCmd::Rm { name }),
                },
        } => server::remove_client(c, out, &name).await?,
        Cmd::Device { cmd } => device(c, out, cmd).await?,
        Cmd::Install {
            device,
            apk,
            splits,
            no_replace,
            grant,
            downgrade,
        } => {
            let flags = json!({ "replace": !no_replace, "grant_permissions": grant, "downgrade": downgrade });
            install(c, out, "file.install", &device, apk, splits, flags).await?;
        }
        Cmd::Push {
            device,
            local,
            remote,
        } => {
            let local = std::path::absolute(&local).unwrap_or(local);
            let mut p = json!({ "device": device, "local": local });
            if let Some(r) = remote {
                p["remote"] = json!(r);
            }
            let v = exec(c, out, "file.push", p).await?;
            out.ok(&v, |v| {
                format!("Pushed to {}.", v["remote"].as_str().unwrap_or("?"))
            });
        }
        Cmd::Sync { cmd } => sync(c, out, cmd).await?,
        Cmd::Flash { device, zip } => {
            let zip = std::path::absolute(&zip).unwrap_or(zip);
            let v = exec(
                c,
                out,
                "file.flash",
                json!({ "device": device, "path": zip }),
            )
            .await?;
            out.ok(&v, |v| flash_text(v, &device));
        }
        Cmd::Pull {
            device,
            remote,
            local,
        } => {
            let local = std::path::absolute(&local).unwrap_or(local);
            let v = exec(
                c,
                out,
                "file.pull",
                json!({ "device": device, "remote": remote, "local": local }),
            )
            .await?;
            out.ok(&v, |_| format!("Pulled to {}.", local.display()));
        }
        Cmd::Logcat {
            device,
            lines,
            filter,
            follow,
            clear,
        } => {
            if clear {
                let v = exec(c, out, "logcat.clear", json!({ "device": device })).await?;
                out.ok(&v, |_| String::new());
            } else if follow {
                let mut p = json!({ "device": device, "filter": filter });
                if let Some(n) = lines {
                    p["lines"] = json!(n);
                }
                follow_logcat(c, out, p).await?;
            } else {
                let mut p = json!({ "device": device, "filter": filter });
                if let Some(n) = lines {
                    p["lines"] = json!(n);
                }
                let v = exec(c, out, "logcat.dump", p).await?;
                out.ok(&v, |v| v["text"].as_str().unwrap_or_default().to_string());
            }
        }
        Cmd::Image {
            cmd: ImageCmd::List { installed },
        } => {
            let v = exec(c, out, "image.list", json!({ "available": !installed })).await?;
            out.ok(&v, output::images);
        }
        Cmd::Image {
            cmd:
                ImageCmd::Install {
                    image,
                    accept_licenses,
                },
        } => {
            let v = with_licenses(c, out, accept_licenses, || {
                exec(c, out, "image.install", json!({ "image": image }))
            })
            .await?;
            out.ok(&v, |v| {
                v["message"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Installed {image}."))
            });
        }
        Cmd::Profile {
            cmd: ProfileCmd::List,
        } => {
            let v = exec(c, out, "profile.list", json!({})).await?;
            out.ok(&v, output::profiles);
        }
        Cmd::Sdk {
            cmd: SdkCmd::Status,
        } => {
            let v = exec(c, out, "sdk.status", json!({})).await?;
            out.ok(&v, output::pretty);
        }
        Cmd::Sdk {
            cmd: SdkCmd::Licenses { packages },
        } => {
            let v = exec(c, out, "sdk.licenses", json!({ "packages": packages })).await?;
            out.ok(&v, |v| {
                let list = v.as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    return "All licenses for these packages are accepted.".into();
                }
                list.iter()
                    .map(|l| {
                        format!(
                            "----- License {} (sha256 {}) for {} -----\n{}\n",
                            l["id"].as_str().unwrap_or_default(),
                            l["sha256"].as_str().unwrap_or_default(),
                            l["packages"],
                            l["text"].as_str().unwrap_or_default()
                        )
                    })
                    .collect()
            });
        }
        Cmd::Sdk {
            cmd:
                SdkCmd::Install {
                    packages,
                    accept_licenses,
                },
        } => {
            let v = with_licenses(c, out, accept_licenses, || {
                exec(c, out, "sdk.install", json!({ "packages": packages }))
            })
            .await?;
            out.ok(&v, |_| "Installed.".into());
        }
        Cmd::Settings { cmd } => {
            let v = match cmd {
                SettingsCmd::Get => c.call("settings.get", json!({})).await?,
                SettingsCmd::Set {
                    default_root,
                    quick_boot,
                    budget_percent,
                    auto_hibernate_minutes,
                    remote_paths,
                    transfers_max_mb,
                } => {
                    let mut p = Map::new();
                    if let Some(r) = default_root {
                        p.insert("default_root_mode".into(), json!(r.as_str()));
                    }
                    if let Some(q) = quick_boot {
                        p.insert("quick_boot".into(), json!(q));
                    }
                    if let Some(b) = budget_percent {
                        p.insert("budget_percent".into(), json!(b));
                    }
                    if let Some(m) = auto_hibernate_minutes {
                        p.insert("auto_hibernate_minutes".into(), json!(m));
                    }
                    if let Some(r) = remote_paths {
                        p.insert("remote_paths".into(), json!(r.as_str()));
                    }
                    if let Some(m) = transfers_max_mb {
                        p.insert("transfers_max_mb".into(), json!(m));
                    }
                    c.call("settings.set", Value::Object(p)).await?
                }
            };
            out.ok(&v, |v| {
                format!(
                    "Default root mode: {}\nQuick boot on stop: {}\nRAM budget: {}% of host RAM\nAuto-hibernate: {}\nRemote paths: {}\nTransfers folder cap: {} MB",
                    v["default_root_mode"].as_str().unwrap_or("?"),
                    if v["quick_boot"].as_bool().unwrap_or(true) {
                        "on"
                    } else {
                        "off"
                    },
                    v["budget_percent"],
                    match v["auto_hibernate_minutes"].as_u64() {
                        Some(0) | None => "off".to_string(),
                        Some(m) => format!("after {m} idle minutes"),
                    },
                    v["remote_paths"].as_str().unwrap_or("confined"),
                    v["transfers_max_mb"],
                )
            });
        }
        Cmd::Cache {
            cmd: CacheCmd::List,
        } => {
            let v = c.call("cache.list", json!({})).await?;
            out.ok(&v, |v| {
                output::table(
                    &["SHA256", "SIZE", "PATH"],
                    v.as_array()
                        .into_iter()
                        .flatten()
                        .map(|e| {
                            vec![
                                e["sha256"].as_str().unwrap_or_default().to_string(),
                                format!("{:.1} MB", e["size"].as_f64().unwrap_or(0.0) / 1e6),
                                e["path"].as_str().unwrap_or_default().to_string(),
                            ]
                        })
                        .collect(),
                )
            });
        }
        Cmd::Cache {
            cmd: CacheCmd::Import { path, sha256 },
        } => {
            let path = std::path::absolute(&path).unwrap_or(path);
            let v = c
                .run_with_files(
                    "cache.import",
                    json!({ "path": path, "sha256": sha256 }),
                    |_| {},
                )
                .await?;
            out.ok(&v, |v| {
                format!(
                    "Cached {} (sha256 {}).",
                    path.display(),
                    v["sha256"].as_str().unwrap_or("?")
                )
            });
        }
        Cmd::Cache {
            cmd: CacheCmd::Prune { older_than_days },
        } => {
            let v = c
                .call("cache.prune", json!({ "older_than_days": older_than_days }))
                .await?;
            out.ok(&v, |v| {
                format!(
                    "Removed {} files ({:.1} MB).",
                    v["removed"],
                    v["bytes"].as_f64().unwrap_or(0.0) / 1e6
                )
            });
        }
        Cmd::Root { cmd } => {
            let (method, params) = match cmd {
                RootCmd::Module {
                    cmd: ModuleCmd::Install { device, zip },
                } => {
                    let zip = std::path::absolute(&zip).unwrap_or(zip);
                    let p = json!({ "device": device, "path": zip });
                    let v = exec(c, out, "root.module.install", p).await?;
                    out.ok(&v, |v| module_text(v, &device));
                    return Ok(());
                }
                RootCmd::Set {
                    device,
                    mode,
                    magisk,
                } => {
                    let mut p = json!({ "device": device, "mode": mode.as_str() });
                    if let Some(apk) = magisk {
                        let apk = std::path::absolute(&apk).unwrap_or(apk);
                        let entry = c
                            .run_with_files("cache.import", json!({ "path": apk }), |_| {})
                            .await?;
                        p["magisk_sha256"] = entry["sha256"].clone();
                    }
                    ("root.set", p)
                }
                RootCmd::WritableSystem { device, state } => (
                    "root.writable_system",
                    json!({ "device": device, "enabled": state.enabled() }),
                ),
                RootCmd::Verify { device } => ("root.verify", json!({ "device": device })),
                RootCmd::Status { device } => ("root.status", json!({ "device": device })),
                RootCmd::Helper { device } => ("root.helper.status", json!({ "device": device })),
                RootCmd::AutoGrant { device, state } => (
                    "root.auto_grant",
                    json!({ "device": device, "enabled": state.enabled() }),
                ),
            };
            let v = exec(c, out, method, params).await?;
            out.ok(&v, output::pretty);
        }
        Cmd::Snapshot { cmd } => {
            let (method, params) = match cmd {
                SnapshotCmd::List { device } => ("snapshot.list", json!({ "device": device })),
                SnapshotCmd::Save { device, name } => {
                    ("snapshot.save", json!({ "device": device, "name": name }))
                }
                SnapshotCmd::Load { device, name } => {
                    ("snapshot.load", json!({ "device": device, "name": name }))
                }
                SnapshotCmd::Delete { device, name } => {
                    ("snapshot.delete", json!({ "device": device, "name": name }))
                }
            };
            let v = exec(c, out, method, params).await?;
            out.ok(&v, output::pretty);
        }
        Cmd::Cert { cmd } => {
            let (method, params) = match cmd {
                CertCmd::Install { device, file } => {
                    let file = std::path::absolute(&file).unwrap_or(file);
                    (
                        "root.cacert.install",
                        json!({ "device": device, "path": file }),
                    )
                }
                CertCmd::List { device } => ("root.cacert.list", json!({ "device": device })),
                CertCmd::Verify { device } => ("root.cacert.verify", json!({ "device": device })),
                CertCmd::Remove { device, cert, all } => (
                    "root.cacert.remove",
                    json!({ "device": device, "cert": cert, "all": all }),
                ),
            };
            let v = exec(c, out, method, params).await?;
            out.ok(&v, output::certs);
        }
        Cmd::Proxy { cmd } => {
            let (method, params) = match cmd {
                ProxyCmd::Set { device, proxy } => {
                    let (host, port) = proxy_target(&proxy)?;
                    (
                        "network.proxy.set",
                        json!({ "device": device, "host": host, "port": port }),
                    )
                }
                ProxyCmd::Clear { device } => ("network.proxy.clear", json!({ "device": device })),
                ProxyCmd::Show { device } => ("network.proxy.get", json!({ "device": device })),
            };
            let v = c.call(method, params).await?;
            out.ok(&v, |v| match v["proxy"].as_str() {
                Some(p) => format!("HTTP proxy: {p}"),
                None => "No HTTP proxy.".to_string(),
            });
        }
        Cmd::Finger { cmd } => {
            let (method, params) = match cmd {
                FingerCmd::Touch { device, finger } => (
                    "fingerprint.touch",
                    json!({ "device": device, "finger": finger }),
                ),
                FingerCmd::Remove { device } => ("fingerprint.remove", json!({ "device": device })),
                FingerCmd::Scenario {
                    device,
                    scenario,
                    finger,
                } => {
                    let mut p = json!({ "device": device, "scenario": scenario.wire() });
                    if let Some(f) = finger {
                        p["finger"] = json!(f);
                    }
                    ("fingerprint.scenario", p)
                }
            };
            let v = c.call(method, params).await?;
            out.ok(&v, |v| finger_message(method, v));
        }
        Cmd::Network {
            cmd: NetworkCmd::Loss { device, percent },
        } => {
            let v = match percent {
                Some(p) => {
                    c.call(
                        "network.shaping.set",
                        json!({ "device": device, "loss_pct": p }),
                    )
                    .await?
                }
                None => {
                    c.call("network.shaping.get", json!({ "device": device }))
                        .await?
                }
            };
            out.ok(&v, output::shaping);
        }
        Cmd::Network {
            cmd:
                NetworkCmd::Dns {
                    device,
                    mode,
                    delay_ms,
                },
        } => {
            let v = if mode.is_none() && delay_ms.is_none() {
                c.call("network.shaping.get", json!({ "device": device }))
                    .await?
            } else {
                let mut p = json!({ "device": device });
                if let Some(m) = mode {
                    p["dns"] = json!(m.as_str());
                }
                if let Some(ms) = delay_ms {
                    p["dns_delay_ms"] = json!(ms);
                }
                c.call("network.shaping.set", p).await?
            };
            out.ok(&v, output::shaping);
        }
        Cmd::Identity { device, android_id } => {
            let v = match android_id {
                None => c.call("identity.get", json!({ "device": device })).await?,
                Some(id) => {
                    exec(
                        c,
                        out,
                        "identity.set",
                        json!({ "device": device, "android_id": id }),
                    )
                    .await?
                }
            };
            out.ok(&v, output::identity);
        }
        Cmd::Gps { cmd } => gps(c, out, cmd).await?,
        Cmd::Screenshot { device, output } => {
            let mut p = json!({ "device": device });
            if let Some(o) = output {
                p["path"] = json!(std::path::absolute(&o).unwrap_or(o));
            }
            let v = exec(c, out, "media.screenshot", p).await?;
            out.ok(&v, |v| {
                format!("Saved {}.", v["path"].as_str().unwrap_or("?"))
            });
        }
        Cmd::Record {
            device,
            output,
            seconds,
            fps,
            no_audio,
        } => {
            let mut p = json!({ "device": device, "audio": !no_audio });
            if let Some(o) = output {
                p["path"] = json!(std::path::absolute(&o).unwrap_or(o));
            }
            if let Some(s) = seconds {
                p["max_seconds"] = json!(s);
            }
            if let Some(f) = fps {
                p["fps"] = json!(f);
            }
            let v = record(c, out, "media.record", "media.record_stop", &device, p).await?;
            out.ok(&v, output::recording);
        }
        Cmd::Audio {
            cmd:
                AudioCmd::Inject {
                    device,
                    file,
                    repeat,
                    rate,
                    channels,
                    no_wait,
                },
        } => {
            let file = std::path::absolute(&file).unwrap_or(file);
            let mut p = json!({ "device": device, "path": file, "loop": repeat });
            if let Some(r) = rate {
                p["sample_rate"] = json!(r);
            }
            if let Some(ch) = channels {
                p["channels"] = json!(ch);
            }
            let prepared = c.prepare_files("audio.inject", p).await?;
            let v = match c.call("audio.inject", prepared.params().clone()).await {
                Ok(v) => v,
                Err(e) => {
                    prepared.discard(c).await;
                    return Err(missing_provider("audio.inject", e));
                }
            };
            if no_wait {
                // The job is still reading the file: on a remote host the
                // upload stays in the server's transfers folder until it expires.
                out.ok(&v, |v| {
                    format!(
                        "Audio job {}; stop it with `jidr audio stop {device}`",
                        v["job"].as_str().unwrap_or("?")
                    )
                });
            } else {
                let v = match follow(c, out, v, None).await {
                    Ok(v) => prepared.finish(c, v).await?,
                    Err(e) => {
                        prepared.discard(c).await;
                        return Err(e);
                    }
                };
                out.ok(&v, output::audio);
            }
        }
        Cmd::Audio {
            cmd: AudioCmd::Stop { device },
        } => {
            let v = c.call("audio.stop", json!({ "device": device })).await?;
            out.ok(&v, |v| {
                if v["stopped"] == true {
                    format!("Stopping the audio on {device}.")
                } else {
                    format!("No audio is playing on {device}.")
                }
            });
        }
        Cmd::Input { cmd } => input(c, out, cmd).await?,
        Cmd::Gamepad {
            cmd: GamepadCmd::List,
        } => {
            let v = c
                .call("input.gamepad.list", json!({}))
                .await
                .map_err(|e| missing_provider("input.gamepad.list", e))?;
            out.ok(&v, output::gamepads);
        }
        Cmd::Gamepad {
            cmd:
                GamepadCmd::Connect {
                    device,
                    controller,
                    no_wait,
                },
        } => {
            let method = "input.gamepad.connect";
            let start = c.call(
                method,
                json!({ "device": device, "controller": controller }),
            );
            if no_wait {
                let v = start.await.map_err(|e| missing_provider(method, e))?;
                out.ok(&v, |v| {
                    format!(
                        "Controller job {}; stop it with `jidr gamepad disconnect {device}`",
                        v["job"].as_str().unwrap_or("?")
                    )
                });
            } else {
                let mut ctrl_c = listen_for_ctrl_c().await;
                let (v, stop_now) = start_until_ctrl_c(start, ctrl_c.as_mut())
                    .await
                    .map_err(|e| missing_provider(method, e))?;
                let stop = "input.gamepad.disconnect";
                let v = if stop_now {
                    stop_and_follow(c, out, stop, &device, v).await?
                } else {
                    tokio::select! {
                        r = follow(c, out, v.clone(), None) => r?,
                        () = ctrl_c => stop_and_follow(c, out, stop, &device, v).await?,
                    }
                };
                out.ok(&v, output::gamepad);
            }
        }
        Cmd::Gamepad {
            cmd: GamepadCmd::Disconnect { device },
        } => {
            let v = c
                .call("input.gamepad.disconnect", json!({ "device": device }))
                .await?;
            out.ok(&v, |v| {
                if v["disconnected"] == true {
                    format!("Disconnecting the controller from {device}.")
                } else {
                    format!("No controller is forwarded to {device}.")
                }
            });
        }
        Cmd::Jobs {
            cmd: JobsCmd::List { all },
        } => {
            let v = c.call("jobs.list", json!({ "all": all })).await?;
            out.ok(&v, output::jobs);
        }
        Cmd::Jobs {
            cmd: JobsCmd::Wait { job },
        } => {
            let id = parse_job(&job)?;
            let v = follow(c, out, json!({ "job": id, "pending": true }), None).await?;
            out.ok(&v, output::pretty);
        }
        Cmd::Jobs {
            cmd: JobsCmd::Cancel { job },
        } => {
            let j = c.cancel_job(parse_job(&job)?).await?;
            out.ok(&serde_json::to_value(&j).unwrap_or(Value::Null), |_| {
                format!("Cancelling {job}.")
            });
        }
        Cmd::Pool { cmd } => pool(c, out, cmd).await?,
        Cmd::Phone { cmd } => phone::run(c, out, cmd).await?,
        Cmd::Sim { cmd } => sim::run(c, out, cmd).await?,
        Cmd::Base { cmd } => base(c, out, cmd).await?,
        Cmd::Budget => {
            let v = c.call("host.budget", json!({})).await?;
            out.ok(&v, output::budget);
        }
        Cmd::Commands { words } => {
            let specs: Vec<CommandSpec> = c.call_as("commands.list", json!({})).await?;
            let found = pick::search(&specs, &words.join(" "));
            out.ok(&json!(found), |_| pick::list(&found, &specs, "words"));
        }
        Cmd::Call { method, .. } if method == "stream.open" => {
            return Err(JidrError::usage(
                "`stream.open` turns the connection into a byte stream, so `call` can't run it; use `jidr device shell`, `jidr phone shell` or `jidr remote adb`",
            ));
        }
        Cmd::Call { method, params } => {
            let params: Value = match params {
                Some(p) => serde_json::from_str(&p)
                    .map_err(|e| JidrError::usage(format!("params must be JSON: {e}")))?,
                None => json!({}),
            };
            let v = exec(c, out, &method, params).await?;
            out.ok(&v, output::pretty);
        }
    }
    Ok(())
}

async fn device(c: &Client, out: Out, cmd: DeviceCmd) -> JidrResult<()> {
    match cmd {
        DeviceCmd::Create {
            name,
            image,
            profile,
            hw,
            data_mb,
            root,
            agent_owned,
        } => {
            let mut p = Map::new();
            p.insert("name".into(), json!(name));
            p.insert("image".into(), json!(image));
            if let Some(pr) = profile {
                p.insert("profile".into(), json!(pr));
            }
            hw_params(&mut p, &hw);
            if let Some(d) = data_mb {
                p.insert("data_mb".into(), json!(d));
            }
            if let Some(r) = root {
                p.insert("root_mode".into(), json!(r.as_str()));
            }
            if agent_owned {
                p.insert("agent_owned".into(), json!(true));
            }
            let mut v = exec(c, out, "device.create", Value::Object(p)).await?;
            // Full root needs its setup (download, patch, boot, verify), not
            // just the stored mode.
            if v["root"]["mode"] == "magisk"
                && let Some(id) = v["id"].as_str().map(str::to_string)
            {
                out.info(&format!("Setting up Full root on {}…", output::device(&v)));
                exec(
                    c,
                    out,
                    "root.set",
                    json!({ "device": id, "mode": "magisk" }),
                )
                .await?;
                v = c.call("device.details", json!({ "device": id })).await?["device"].take();
            }
            out.ok(&v, |v| format!("Created {}", output::device(v)));
        }
        DeviceCmd::Start {
            sel,
            cold_boot,
            no_wait,
            timeout,
            force,
        } => {
            let mut left_out = Vec::new();
            let names = select(c, &sel, |d| {
                matches!(state_of(d), "stopped" | "crashed" | "hibernated")
                    && !skip_for_all(d, false, &mut left_out)
            })
            .await?;
            if !left_out.is_empty() {
                out.info(&format!("Not starting {}.", left_out.join(", ")));
            }
            let mut results = Vec::new();
            for name in names {
                let v = c
                    .call(
                        "device.start",
                        json!({ "device": name, "cold_boot": cold_boot, "force": force }),
                    )
                    .await?;
                if no_wait {
                    results.push(v);
                    continue;
                }
                out.info(&format!("Starting {name}…"));
                results.push(follow(c, out, v, timeout.map(Duration::from_secs)).await?);
            }
            out.ok(&Value::Array(results.clone()), |_| {
                results
                    .iter()
                    .map(|r| {
                        if r["pending"] == true {
                            format!("Boot job {}", r["job"].as_str().unwrap_or("?"))
                        } else {
                            output::device(r)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        DeviceCmd::Stop { sel } => {
            let names = select(c, &sel, |d| {
                !matches!(state_of(d), "stopped" | "crashed" | "hibernated")
            })
            .await?;
            let mut results = Vec::new();
            for name in names {
                results.push(exec(c, out, "device.stop", json!({ "device": name })).await?);
            }
            out.ok(&Value::Array(results.clone()), |_| {
                results
                    .iter()
                    .map(output::stopped)
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        DeviceCmd::Hibernate { sel } => {
            let names = select(c, &sel, |d| state_of(d) == "running").await?;
            let mut results = Vec::new();
            for name in names {
                out.info(&format!("Hibernating {name}…"));
                results.push(exec(c, out, "device.hibernate", json!({ "device": name })).await?);
            }
            out.ok(&Value::Array(results.clone()), |_| {
                results
                    .iter()
                    .map(output::device)
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        DeviceCmd::List { all_hosts: true } => {
            remote::list_all_hosts(&JidrPaths::discover()?, c, out).await?;
        }
        DeviceCmd::List { all_hosts: false } => {
            let v = c.call("device.list", json!({})).await?;
            out.ok(&v, output::devices);
        }
        DeviceCmd::Details { device } => {
            let v = c
                .call("device.details", json!({ "device": device }))
                .await?;
            out.ok(&v, |v| {
                format!(
                    "{}\nAVD: {}\nDisk: {:.1} GB\n{}",
                    output::device(&v["device"]),
                    v["avd_dir"].as_str().unwrap_or("?"),
                    v["disk_usage"].as_f64().unwrap_or(0.0) / 1e9,
                    output::pretty(&v["config"])
                )
            });
        }
        DeviceCmd::Clone {
            device,
            name,
            keep_snapshot,
        } => {
            let mut p = Map::new();
            p.insert("device".into(), json!(device));
            p.insert("name".into(), json!(name));
            if let Some(k) = keep_snapshot {
                p.insert("keep_snapshot".into(), json!(k));
            }
            let v = exec(c, out, "device.clone", Value::Object(p)).await?;
            out.ok(&v, |v| format!("Created {}", output::device(v)));
        }
        DeviceCmd::Reset { device, yes } => {
            confirm(out, yes, &format!("Wipe all data on {device}"))?;
            let v = exec(c, out, "device.reset", json!({ "device": device })).await?;
            out.ok(&v, |v| {
                let mut text = format!("{device} was reset to factory state.");
                if v["root"]["mode"] == "magisk" {
                    // The wipe took Magisk's app, environment and su grants.
                    text.push_str(&format!(
                        "\nSet Full root up again with `jidr root set {device:?} magisk`."
                    ));
                }
                text
            });
        }
        DeviceCmd::Delete { sel, yes } => {
            let mut left_out = Vec::new();
            let names = select(c, &sel, |d| !skip_for_all(d, true, &mut left_out)).await?;
            if !left_out.is_empty() {
                out.info(&format!(
                    "Not deleting {}; use `jidr base rm` or `jidr pool release`.",
                    left_out.join(", ")
                ));
            }
            if !names.is_empty() {
                confirm(out, yes, &format!("Delete {}", names.join(", ")))?;
            }
            let mut results = Vec::new();
            for name in names {
                results.push(exec(c, out, "device.delete", json!({ "device": name })).await?);
            }
            out.ok(&Value::Array(results.clone()), |_| {
                results
                    .iter()
                    .map(|r| format!("Deleted {}.", r["name"].as_str().unwrap_or("?")))
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        DeviceCmd::Edit {
            device,
            rename,
            hw,
            agent_owned,
            auto_hibernate,
            auto_hibernate_default,
        } => {
            let mut p = Map::new();
            p.insert("device".into(), json!(device));
            if let Some(n) = rename {
                p.insert("name".into(), json!(n));
            }
            hw_params(&mut p, &hw);
            if let Some(a) = agent_owned {
                p.insert("agent_owned".into(), json!(a));
            }
            if let Some(m) = auto_hibernate {
                p.insert("auto_hibernate_minutes".into(), json!(m));
            } else if auto_hibernate_default {
                p.insert("auto_hibernate_minutes".into(), Value::Null);
            }
            let v = exec(c, out, "device.edit", Value::Object(p)).await?;
            out.ok(&v, output::device);
        }
        DeviceCmd::Logs { device, zip } => {
            let zip = zip.map(|z| std::path::absolute(&z).unwrap_or(z));
            let v = exec(
                c,
                out,
                "device.logs",
                json!({ "device": device, "output": zip }),
            )
            .await?;
            out.ok(&v, |v| {
                format!(
                    "Wrote {} ({} files).",
                    v["path"].as_str().unwrap_or("?"),
                    v["files"]
                )
            });
        }
        DeviceCmd::ConnectInfo { device } => {
            let v = c
                .call("device.connect_info", json!({ "device": device }))
                .await?;
            out.ok(&v, output::pretty);
        }
        DeviceCmd::Shell { device, command } => {
            phone::device_shell(c, out, device, command).await?;
        }
    }
    Ok(())
}

fn ttl_s(ttl: &str) -> JidrResult<u64> {
    cli::parse_duration(ttl).map_err(JidrError::usage)
}

async fn pool(c: &Client, out: Out, cmd: PoolCmd) -> JidrResult<()> {
    match cmd {
        PoolCmd::Get { base, ttl, timeout } => {
            let mut p = Map::new();
            p.insert("base".into(), json!(base));
            p.insert("ttl_s".into(), json!(ttl_s(&ttl)?));
            if let Some(t) = timeout {
                p.insert("timeout_s".into(), json!(t));
            }
            out.info(&format!("Leasing a clone of {base}…"));
            let v = exec(c, out, "pool.get", Value::Object(p)).await?;
            out.ok(&v, |v| {
                format!(
                    "{}  serial {}\nLease {} (expires {}); `jidr pool release {}` when done.",
                    v["device"]["name"].as_str().unwrap_or("?"),
                    v["serial"].as_str().unwrap_or("?"),
                    v["lease"]["id"].as_str().unwrap_or("?"),
                    v["lease"]["expires_at"]
                        .as_str()
                        .unwrap_or("with this connection"),
                    v["device"]["name"].as_str().unwrap_or("?"),
                )
            });
        }
        PoolCmd::Release { lease_or_device } => {
            let by_lease = Uuid::parse_str(&lease_or_device)
                .ok()
                .map(|l| json!({ "lease": l }));
            let v = match by_lease {
                Some(p) => match c.call("pool.release", p).await {
                    Err(e) if e.code == jidr_core::ErrorCode::NotFound => {
                        c.call("pool.release", json!({ "device": lease_or_device }))
                            .await?
                    }
                    r => r?,
                },
                None => {
                    c.call("pool.release", json!({ "device": lease_or_device }))
                        .await?
                }
            };
            out.ok(&v, |v| {
                format!("Released {}.", v["name"].as_str().unwrap_or("?"))
            });
        }
        PoolCmd::Renew { lease, ttl } => {
            let v = c
                .call(
                    "pool.renew",
                    json!({ "lease": parse_job(&lease)?, "ttl_s": ttl_s(&ttl)? }),
                )
                .await?;
            out.ok(&v, |v| {
                format!(
                    "Lease {} expires {}.",
                    v["id"].as_str().unwrap_or("?"),
                    v["expires_at"].as_str().unwrap_or("with its connection")
                )
            });
        }
        PoolCmd::Ls => {
            let v = c.call("pool.list", json!({})).await?;
            out.ok(&v, |v| {
                let rows: Vec<Vec<String>> = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| {
                        vec![
                            r["device"].as_str().unwrap_or("?").to_string(),
                            r["base"].as_str().unwrap_or("?").to_string(),
                            r["serial"].as_str().unwrap_or("-").to_string(),
                            r["lease"]["expires_at"]
                                .as_str()
                                .unwrap_or("with its connection")
                                .to_string(),
                            r["lease"]["id"].as_str().unwrap_or("?").to_string(),
                        ]
                    })
                    .collect();
                if rows.is_empty() {
                    "No leases.".into()
                } else {
                    output::table(&["DEVICE", "BASE", "SERIAL", "EXPIRES", "LEASE"], rows)
                }
            });
        }
    }
    Ok(())
}

async fn base(c: &Client, out: Out, cmd: BaseCmd) -> JidrResult<()> {
    match cmd {
        BaseCmd::Create { device, name } => {
            out.info(&format!("Saving {device} as base {name}…"));
            let v = exec(
                c,
                out,
                "base.create",
                json!({ "from_device": device, "name": name }),
            )
            .await?;
            out.ok(&v, |v| format!("Created base {}", output::device(v)));
        }
        BaseCmd::Ls => {
            let v = c.call("base.list", json!({})).await?;
            out.ok(&v, |v| {
                let rows: Vec<Vec<String>> = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|b| {
                        vec![
                            b["name"].as_str().unwrap_or("?").to_string(),
                            output::image_selector(&b["image"]),
                            b["profile"].as_str().unwrap_or("?").to_string(),
                            b["root"].as_str().unwrap_or("?").to_string(),
                            b["leases"].to_string(),
                        ]
                    })
                    .collect();
                if rows.is_empty() {
                    "No bases. Save one with `jidr base create <device> <name>`.".into()
                } else {
                    output::table(&["BASE", "IMAGE", "PROFILE", "ROOT", "LEASED"], rows)
                }
            });
        }
        BaseCmd::Rm { base, yes } => {
            confirm(out, yes, &format!("Delete base {base}"))?;
            let v = c.call("base.delete", json!({ "base": base })).await?;
            out.ok(&v, |v| {
                format!("Deleted base {}.", v["name"].as_str().unwrap_or("?"))
            });
        }
    }
    Ok(())
}

/// `jidr daemon` (run in the foreground; what auto-start spawns).
fn run_daemon(out: Out, server: bool) -> u8 {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("JIDR_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        // It would `eprintln!` that stderr is closed, which panics.
        .log_internal_errors(false)
        .try_init();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return out.err(&JidrError::unexpected(format!("tokio runtime: {e}"))),
    };
    let result: JidrResult<()> = rt.block_on(async {
        let daemon = build_daemon(JidrPaths::discover()?, server)?;
        daemon.serve(shutdown_signal()).await
    });
    match result {
        Ok(()) => 0,
        Err(e) => out.err(&e),
    }
}

/// The daemon `jidr daemon` serves: the AOSP backend plus every provider.
/// Root comes first: boot hooks run in this order, and its hook restores
/// `adb root`, which the widgets' hook (packet loss, bad DNS) needs.
fn build_daemon(paths: JidrPaths, server: bool) -> JidrResult<Arc<jidr_daemon::Daemon>> {
    jidr_daemon::Daemon::builder(
        jidr_daemon::DaemonConfig::new(paths),
        Arc::new(jidr_backend::AospBackend::new()),
    )
    .server(server)
    .provider(jidr_root::provider())
    .provider(jidr_widgets::provider())
    .build()
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: a Ctrl-C before the answer to the call that starts a
    /// recording or a route was lost in `jidr shell`, and the job ran on.
    #[tokio::test]
    async fn a_ctrl_c_before_the_job_has_started_still_stops_it() {
        let after = |ms| tokio::time::sleep(Duration::from_millis(ms));
        let start = async {
            after(300).await;
            Ok(json!({ "job": 1 }))
        };
        let ctrl_c = std::pin::pin!(after(20));
        let (v, stop_now) = start_until_ctrl_c(start, ctrl_c).await.unwrap();
        assert_eq!((v, stop_now), (json!({ "job": 1 }), true));

        let ctrl_c = std::pin::pin!(after(60_000));
        let start = async { Ok(json!({ "job": 2 })) };
        let (v, stop_now) = start_until_ctrl_c(start, ctrl_c).await.unwrap();
        assert_eq!((v, stop_now), (json!({ "job": 2 }), false));
    }

    /// Regression (W9, Q19): `daemon stop` returned once the daemon's
    /// endpoint closed while its process still ran, so the MSI's uninstall
    /// found jidr.exe in use. This daemon runs in the test's own process,
    /// which doesn't exit: the stop must say so rather than succeed.
    #[tokio::test]
    async fn daemon_stop_waits_for_the_daemons_process_to_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let daemon = jidr_daemon::testing::TestDaemon::start(tmp.path())
            .await
            .unwrap();
        let endpoint = daemon.paths.endpoint();
        let e = stop_daemon(&endpoint, Duration::from_millis(300))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unexpected);
        assert!(
            e.message
                .contains(&format!("(pid {}) did not exit", std::process::id())),
            "{e:?}"
        );
        assert!(!endpoint.exists(), "the daemon was asked to exit");
        daemon.stop().await;
    }

    /// Regression (W6): Windows doesn't set `HOME`, so `jidr uninstall`
    /// failed with "HOME is not set" there.
    #[test]
    fn home_falls_back_to_the_profile_folder() {
        let abs = std::env::temp_dir();
        let os = |p: &std::path::Path| Some(p.as_os_str().to_owned());
        assert_eq!(home_from(os(&abs), None), Some(abs.clone()));
        assert_eq!(home_from(None, os(&abs)), Some(abs.clone()), "USERPROFILE");
        assert_eq!(
            home_from(Some("relative".into()), os(&abs)),
            Some(abs.clone()),
            "Git Bash's /c/Users/me isn't absolute on Windows"
        );
        assert_eq!(home_from(None, None), None);
    }

    #[test]
    fn finger_says_when_nothing_was_listening() {
        let sent = json!({ "scenario": "too_fast", "delivered": true });
        assert_eq!(
            finger_message("fingerprint.scenario", &sent),
            "Played too fast."
        );
        let unknown = json!({ "scenario": "dirty", "delivered": null });
        assert_eq!(
            finger_message("fingerprint.scenario", &unknown),
            "Played dirty."
        );
        let missed = json!({ "scenario": "partial", "delivered": false });
        assert!(
            finger_message("fingerprint.scenario", &missed).contains("Nothing was authenticating")
        );
        assert_eq!(
            finger_message("fingerprint.touch", &json!({ "finger": 2 })),
            "Finger 2 is on the sensor."
        );
    }

    #[test]
    fn proxy_targets_default_to_the_mac() {
        assert_eq!(proxy_target("8080").unwrap(), ("10.0.2.2".into(), 8080));
        assert_eq!(
            proxy_target("192.168.1.5:3128").unwrap(),
            ("192.168.1.5".into(), 3128)
        );
        for bad in ["", "x", ":8080", "h:0", "h:70000"] {
            assert!(proxy_target(bad).is_err(), "{bad}");
        }
    }

    // G6/G7: without the widgets and root providers, the CLI and MCP reject
    // every widget and root command.
    #[test]
    fn daemon_serves_widget_and_root_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let daemon = build_daemon(JidrPaths::under(tmp.path()), false).unwrap();
        for method in [
            "device.list",
            "gps.set",
            "battery.set",
            "snapshot.save",
            "root.set",
            "root.writable_system",
        ] {
            assert!(daemon.registry().get(method).is_some(), "{method}");
        }
    }

    /// A command param named like a path must be declared on its
    /// `CommandSpec` (D53), so a remote client knows what to upload or fetch.
    /// A param that has a path-like name but isn't a path goes in
    /// `NOT_A_PATH`.
    #[test]
    fn path_params_are_declared() {
        const PATH_NAMES: &[&str] = &[
            "path", "local", "output", "apk", "app", "file", "files", "zip", "cert",
        ];
        /// `(command, param)`: named like a path, but not one.
        const NOT_A_PATH: &[(&str, &str)] = &[
            // The hash or store file name of an installed certificate.
            ("root.cacert.remove", "cert"),
            // A file inside the transfers folder, read or deleted there.
            ("transfer.read", "path"),
            ("transfer.delete", "path"),
            // A relative path inside the sync's staging folder on the server.
            ("transfer.put", "path"),
        ];
        let tmp = tempfile::tempdir().unwrap();
        let daemon = build_daemon(JidrPaths::under(tmp.path()), false).unwrap();
        let mut missing = Vec::new();
        for spec in daemon.registry().list() {
            let props = spec.params.get("properties").and_then(|p| p.as_object());
            for param in spec.paths.keys() {
                assert!(
                    props.is_some_and(|p| p.contains_key(param)),
                    "{} declares `{param}`, which isn't one of its params",
                    spec.id
                );
            }
            for name in props.into_iter().flat_map(|p| p.keys()) {
                if PATH_NAMES.contains(&name.as_str())
                    && !spec.paths.contains_key(name)
                    && !NOT_A_PATH.contains(&(spec.id.as_str(), name.as_str()))
                {
                    missing.push(format!("{}.{name}", spec.id));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "path-like params without a declaration (CommandSpec::path_in / path_out, or NOT_A_PATH): {missing:?}"
        );
    }

    /// docs/control-protocol.md's command reference must match what
    /// `jidr daemon` serves: core, jobs, widgets and root (gap G16; the old
    /// check in jidr-daemon saw only the core). `JIDR_UPDATE_DOCS=1 cargo
    /// nextest run -p jidr protocol_doc` rewrites it.
    #[test]
    fn protocol_doc_matches_commands_list() {
        use jidr_daemon::protocol_doc::{render, splice};
        let tmp = tempfile::tempdir().unwrap();
        let daemon = build_daemon(JidrPaths::under(tmp.path()), false).unwrap();
        let generated = render(&daemon.registry().list());
        assert!(generated.contains("root.set") && generated.contains("gps.set"));
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/control-protocol.md");
        let doc = std::fs::read_to_string(&path).unwrap();
        let updated =
            splice(&doc, &generated).expect("docs/control-protocol.md lost its commands markers");
        if std::env::var_os("JIDR_UPDATE_DOCS").is_some() {
            std::fs::write(&path, &updated).unwrap();
            return;
        }
        assert!(
            updated == doc,
            "docs/control-protocol.md is out of date with commands.list; run\n  JIDR_UPDATE_DOCS=1 cargo nextest run -p jidr protocol_doc"
        );
    }
}
