//! Screen recording off macOS (#50, D55): the emulator's own recorder,
//! console `screenrecord start [--fps N] [--time-limit S] <file>.webm`.
//! It writes WebM (VP9 video, Vorbis audio) at the device's resolution, and
//! stops on its own after at most 180 s.
//!
//! The console splits its arguments on spaces and answers `OK` even when the
//! recorder can't open its file, so the emulator writes to a space-free
//! temporary file that must show up, and Jidr moves it into place at the end.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use jidr_core::provider::CallCtx;
use jidr_core::{JidrError, JidrResult};
use serde_json::{Value, json};

use crate::device::Target;

/// The emulator's longest recording, in seconds: a larger `--time-limit`
/// starts no recorder at all.
pub const MAX_SECONDS: u64 = 180;
/// How long the emulator gets to create the file after `screenrecord start`.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the emulator gets to finish the file after `screenrecord stop`.
const FINISH_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(200);

/// Recordings off macOS are WebM: `path` must say so.
pub fn check_path(path: &Path) -> JidrResult<()> {
    let webm = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("webm"));
    if webm {
        Ok(())
    } else {
        Err(JidrError::usage(format!(
            "screen recordings on {} are WebM (the emulator's own recorder): give a path ending in .webm, not {}",
            std::env::consts::OS,
            path.display()
        ))
        .with_data(json!({ "format": "webm" })))
    }
}

/// How long the emulator records: `max`, at most [`MAX_SECONDS`].
pub fn time_limit(max: Duration) -> u64 {
    max.as_secs().clamp(1, MAX_SECONDS)
}

/// The console command that starts a recording into `tmp`.
pub fn start_command(tmp: &Path, fps: u32, limit_s: u64) -> JidrResult<String> {
    let tmp = tmp.to_str().unwrap_or_default();
    if tmp.is_empty() || tmp.chars().any(char::is_whitespace) {
        return Err(JidrError::unexpected(format!(
            "the emulator can't record to {tmp:?}: its console splits paths on spaces"
        )));
    }
    Ok(format!(
        "screenrecord start --fps {fps} --time-limit {limit_s} {tmp}"
    ))
}

/// A space-free temporary file for the emulator to write.
fn temp_file() -> PathBuf {
    std::env::temp_dir().join(format!("jidr-record-{}.webm", uuid::Uuid::new_v4()))
}

/// Moves the finished recording into place (a copy when `to` is on another
/// file system).
pub fn move_into_place(from: &Path, to: &Path) -> JidrResult<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)
        .map_err(|e| JidrError::usage(format!("cannot write {}: {e}", to.display())))?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

fn size(p: &Path) -> Option<u64> {
    std::fs::metadata(p).ok().map(|m| m.len())
}

/// Waits until the file stops growing (the recorder has finished it).
async fn settled(p: &Path) {
    let deadline = Instant::now() + FINISH_TIMEOUT;
    let mut last = size(p);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = size(p);
        if now == last && now.is_some_and(|n| n > 0) {
            return;
        }
        last = now;
    }
}

pub async fn record(
    ctx: &CallCtx,
    t: &Target,
    path: &Path,
    fps: u32,
    max: Duration,
    stop: Arc<AtomicBool>,
) -> JidrResult<Value> {
    let limit_s = time_limit(max);
    let tmp = temp_file();
    let cmd = start_command(&tmp, fps, limit_s)?;
    let (width, height) = super::lcd_size(t).await.unwrap_or((0, 0));
    t.console_cmd(&cmd).await?;
    let started = Instant::now();
    // `OK` doesn't mean it started: the file shows up when it did.
    while size(&tmp).is_none() {
        if started.elapsed() > START_TIMEOUT {
            return Err(JidrError::sdk(format!(
                "the emulator didn't start recording {}; see its log",
                t.device.name
            )));
        }
        tokio::time::sleep(POLL).await;
    }
    let limit = Duration::from_secs(limit_s);
    let mut cancelled = false;
    let mut last_report = Instant::now();
    loop {
        if ctx.cancel.is_cancelled() {
            cancelled = true;
            break;
        }
        let elapsed = started.elapsed();
        if stop.load(Ordering::Relaxed) || elapsed >= limit {
            break;
        }
        // The recorder goes away with its device: end here, so the job and
        // the reported length don't run on to the time limit.
        let running = ctx.daemon.connect_info(t.device.id).await;
        if running.is_err_and(|e| e.code == jidr_core::ErrorCode::NotFound) {
            break;
        }
        if last_report.elapsed() >= Duration::from_secs(1) {
            last_report = Instant::now();
            let s = elapsed.as_secs();
            (ctx.progress)(
                Some((elapsed.as_secs_f64() / limit.as_secs_f64()) as f32),
                &format!("Recording {}:{:02}", s / 60, s % 60),
            );
        }
        tokio::time::sleep(POLL).await;
    }
    let duration = started.elapsed().min(limit);
    // At the limit the emulator has stopped already and says so; a device
    // that went away can't be told, and its file is kept as it is.
    if let Err(e) = t.console_cmd("screenrecord stop").await {
        tracing::warn!("recording {}: stopping: {}", t.device.name, e.message);
    }
    settled(&tmp).await;
    if cancelled {
        let _ = std::fs::remove_file(&tmp);
        return Err(jidr_core::cancel::cancelled());
    }
    if size(&tmp).is_none_or(|n| n == 0) {
        let _ = std::fs::remove_file(&tmp);
        return Err(JidrError::sdk("the emulator's recording is empty"));
    }
    move_into_place(&tmp, path)?;
    Ok(json!({
        "path": path,
        "format": "webm",
        "fps": fps,
        "duration_s": (duration.as_secs_f64() * 10.0).round() / 10.0,
        "width": width,
        "height": height,
        // The emulator's WebM always has a Vorbis track (silent with -no-audio).
        "audio": true,
        "max_seconds": limit_s,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recordings_off_macos_must_be_webm() {
        assert!(check_path(Path::new("/home/me/Videos/Jidr/pixel.webm")).is_ok());
        assert!(check_path(Path::new("/home/me/a.WEBM")).is_ok());
        let e = check_path(Path::new("/home/me/a.mp4")).unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::Usage);
        assert!(e.message.contains(".webm"), "{e}");
        assert!(check_path(Path::new("/home/me/noext")).is_err());
    }

    /// The emulator refuses a `--time-limit` over 180 without saying so.
    #[test]
    fn the_time_limit_is_capped_at_the_emulators() {
        assert_eq!(time_limit(Duration::from_secs(3600)), 180);
        assert_eq!(time_limit(Duration::from_secs(181)), 180);
        assert_eq!(time_limit(Duration::from_secs(8)), 8);
        assert_eq!(time_limit(Duration::from_millis(10)), 1);
    }

    #[test]
    fn the_start_command_never_has_a_path_with_spaces() {
        assert_eq!(
            start_command(Path::new("/tmp/jidr-record-1.webm"), 30, 180).unwrap(),
            "screenrecord start --fps 30 --time-limit 180 /tmp/jidr-record-1.webm"
        );
        assert!(start_command(Path::new("/tmp/my files/a.webm"), 30, 5).is_err());
        assert!(!temp_file().to_string_lossy().contains(' ') || cfg!(windows));
    }

    #[test]
    fn a_finished_recording_moves_into_place() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("jidr-record-x.webm");
        let to = dir.path().join("Pixel 8 2026-12-05 at 10.00.00.webm");
        std::fs::write(&from, b"webm").unwrap();
        move_into_place(&from, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"webm");
        assert!(!from.exists());
        assert!(move_into_place(&from, &dir.path().join("b.webm")).is_err());
    }
}
