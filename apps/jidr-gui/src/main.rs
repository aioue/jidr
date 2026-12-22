//! Jidr.app: the desktop GUI (GPL-3.0-only, D18).

// A release build on Windows is a GUI-subsystem program: no console window opens behind the app.
// That also means `eprintln!` goes nowhere, so a start-up failure or a panic is written to a log
// file too, and `message_box` shows the start-up ones (#185).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::cell::Cell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use jidr_core::JidrPaths;
use jidr_ui::{i18n, startup};

#[cfg(windows)]
mod message_box;
/// Elsewhere the terminal, the system's crash report or the log says it.
#[cfg(not(windows))]
mod message_box {
    pub fn show(_title: &str, _text: &str, _rtl: bool) {}
}

/// The file in Jidr's logs folder that start-up failures and panics are appended to.
const STARTUP_LOG: &str = "gui-startup.log";

/// A start-up error or a panic, and the log it was written to (`None`: it couldn't be).
struct Failure {
    text: String,
    log: Option<PathBuf>,
}

impl Failure {
    /// Logs `text`, best effort: without a writable logs folder there is no file to name.
    fn record(logs: Option<&Path>, text: String) -> Self {
        let log = logs.and_then(|l| log_failure(l, &format!("jidr: {text}")).ok());
        Self { text, log }
    }

    /// Shows the failure in a message box (Windows), unless the app had already started.
    fn show(&self) {
        if startup::started() {
            return;
        }
        message_box::show(
            &startup::failure_title(),
            &startup::failure_text(&self.text, self.log.as_deref()),
            i18n::current().rtl(),
        );
    }
}

thread_local! {
    /// This thread's last panic. `main` reads its own thread's, so a background thread's panic is
    /// logged but never shown.
    static LAST_PANIC: Cell<Option<Failure>> = const { Cell::new(None) };
}

/// Appends one line (`<unix seconds> <message>`) to `<logs>/gui-startup.log`, creating the folder.
fn log_failure(logs: &Path, message: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(logs)?;
    let path = logs.join(STARTUP_LOG);
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    // One write, so lines from two threads don't mix.
    file.write_all(format!("{secs} {}\n", message.replace('\n', " ")).as_bytes())?;
    Ok(path)
}

/// Logs every panic, with its message and location, then calls the previous hook. It opens no box:
/// a panic can come from inside a window callback, so `main` shows it after unwinding.
fn install_panic_hook(logs: Option<PathBuf>) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let failure = Failure::record(logs.as_deref(), info.to_string());
        let _ = LAST_PANIC.try_with(|p| p.set(Some(failure)));
        previous(info);
    }));
}

fn main() -> ExitCode {
    let logs = JidrPaths::discover().ok().map(|p| p.logs);
    install_panic_hook(logs.clone());
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();
    match std::panic::catch_unwind(jidr_ui::run) {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(e)) => {
            eprintln!("jidr: {e}");
            Failure::record(logs.as_deref(), e.to_string()).show();
            ExitCode::FAILURE
        }
        Err(panic) => {
            if let Some(failure) = LAST_PANIC.take() {
                failure.show();
            }
            std::panic::resume_unwind(panic)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn startup_failure_is_appended_to_the_logs_folder() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        let path = log_failure(&logs, "jidr: no display\nsecond line").unwrap();
        log_failure(&logs, "jidr: again").unwrap();
        assert_eq!(path, logs.join("gui-startup.log"));
        let text = std::fs::read_to_string(path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(" jidr: no display second line"));
        assert!(lines[1].ends_with(" jidr: again"));
    }

    #[test]
    fn a_failure_without_a_writable_log_names_none() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        // A folder can't be created under a file.
        let failure = Failure::record(Some(&file.join("logs")), "no display".into());
        assert_eq!(failure.text, "no display");
        assert_eq!(failure.log, None);
        assert_eq!(Failure::record(None, "no display".into()).log, None);
    }

    /// #185: a panic only reached stderr, which the Windows release app doesn't have.
    #[test]
    fn panics_are_logged_and_only_the_threads_own_is_kept_to_show() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        let original = std::panic::take_hook();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        std::panic::set_hook(Box::new(move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        install_panic_hook(Some(logs.clone()));

        let background = std::thread::spawn(|| panic!("in the background")).join();
        let kept_after_background = LAST_PANIC.take();
        let what = "renderer";
        let own = std::panic::catch_unwind(|| panic!("no {what}"));
        let kept_after_own = LAST_PANIC.take();
        std::panic::set_hook(original);

        assert!(background.is_err() && own.is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 2, "the previous hook runs");
        assert!(kept_after_background.is_none());
        let kept = kept_after_own.unwrap();
        let path = logs.join("gui-startup.log");
        assert_eq!(kept.log.as_deref(), Some(path.as_path()));
        assert!(kept.text.contains("no renderer"), "{}", kept.text);

        let text = std::fs::read_to_string(path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        for (line, message) in lines.iter().zip(["in the background", "no renderer"]) {
            assert!(line.contains("main.rs:"), "{line}");
            assert!(line.ends_with(message), "{line}");
        }
    }
}
