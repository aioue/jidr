//! Emulator cleanup for tests that boot real emulators. Not used by the
//! product: there, emulators outlive the daemon on purpose (re-adoption).
//!
//! Three layers, so no test leaves an emulator behind whatever happens:
//! 1. [`AvdGuard`]: kills the AVD's emulator when dropped (pass, failure, panic).
//! 2. A reaper process per test process (`jidr-fake-tool reap`, or `sh`
//!    without `$JIDR_FAKE_TOOL`), in its own process group: when the test
//!    process dies (SIGKILL, Ctrl-C, nextest timeout, where `Drop` never
//!    runs) it kills every emulator whose AVD the test registered.
//! 3. [`kill_orphans`]: at startup, kills orphaned emulators (parent gone)
//!    left by earlier runs of test AVDs with a given prefix.
//!
//! Test AVD names carry the test process id ([`unique_avd`]) so a cleanup
//! never touches another run's emulators.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use jidr_core::process::NoConsole;

use jidr_sdk::host::process::{self, Kill};

/// `<base>-<pid>`: an AVD name unique to this test process.
pub fn unique_avd(base: &str) -> String {
    format!("{base}-{}", std::process::id())
}

/// Pids of processes running AVD `avd` (`-avd <avd>` in their command line:
/// the `emulator` launcher or qemu). Test AVD names are unique per process,
/// so an exact match can't hit anyone else's emulator.
pub fn emulator_pids(avd: &str) -> Vec<u32> {
    process::list()
        .into_iter()
        .filter(|p| runs_avd(&p.args, |a| a == avd))
        .map(|p| p.pid)
        .collect()
}

/// `-avd <name>` in `args`, with `name` passing `matches`.
fn runs_avd(args: &[String], matches: impl Fn(&str) -> bool) -> bool {
    args.windows(2).any(|w| w[0] == "-avd" && matches(&w[1]))
}

/// Kills every emulator running `avd`, with its child processes (SIGKILL:
/// tests don't need a snapshot). On Windows qemu's own children
/// (`crashpad_handler`, `netsimd`) carry no `-avd` and would otherwise keep
/// files of the test's temp dir open.
pub fn kill_avd(avd: &str) {
    for pid in emulator_pids(avd) {
        process::terminate_tree(pid, Kill::Hard);
    }
}

/// Kills orphaned emulators whose AVD starts with `prefix`: leftovers of
/// earlier, killed test runs. On Unix an orphan was reparented to
/// launchd/init. Windows doesn't reparent, and qemu's parent there is the
/// `emulator.exe` launcher, which outlives a killed test too: an orphan is
/// one whose test process is gone ([`owner_gone`]), or its parent.
pub fn kill_orphans(prefix: &str) -> usize {
    let all = process::list();
    let live: HashSet<u32> = all.iter().map(|p| p.pid).collect();
    all.iter()
        .filter(|p| {
            let orphan = if cfg!(windows) {
                p.ppid.is_none_or(|pp| !live.contains(&pp))
                    || runs_avd(&p.args, |a| owner_gone(a, &live))
            } else {
                p.ppid == Some(1)
            };
            let emulator = p.args.first().is_some_and(|c| c.contains("qemu-system"));
            orphan && emulator && runs_avd(&p.args, |a| a.starts_with(prefix))
        })
        .filter(|p| process::terminate(p.pid, Kill::Hard))
        .count()
}

/// The test process that made AVD `avd` ([`unique_avd`]) isn't in `live`. A
/// clone's name may hold another number after the process id, so every
/// number in it counts: one that is alive keeps the AVD, and so does a name
/// without any.
fn owner_gone(avd: &str, live: &HashSet<u32>) -> bool {
    let mut ids = avd
        .split('-')
        .filter_map(|p| p.parse::<u32>().ok())
        .peekable();
    ids.peek().is_some() && !ids.any(|id| live.contains(&id))
}

/// What waits for test process `me` to exit, then kills the emulators of
/// the AVDs in `list` by exact `-avd <name>` match: `jidr-fake-tool reap`
/// when `$JIDR_FAKE_TOOL` names it (CI and `cargo xtask ci` set it), else a
/// shell script, which only Unix has.
fn reaper_command(me: u32, list: &Path) -> Option<Command> {
    if let Some(tool) = std::env::var_os("JIDR_FAKE_TOOL")
        .filter(|t| !t.is_empty())
        .map(PathBuf::from)
        .filter(|t| t.is_file())
    {
        let mut cmd = Command::new(tool);
        cmd.arg("reap").arg(list);
        return Some(cmd);
    }
    if !cfg!(unix) {
        return None;
    }
    let script = format!(
        r#"while kill -0 {me} 2>/dev/null; do sleep 2; done
tail -n +2 "{list}" | while IFS= read -r avd; do
  [ -n "$avd" ] || continue
  ps -axo pid=,command= | awk -v a="$avd" '{{ for (i = 2; i < NF; i++) if ($i == "-avd" && $(i+1) == a) print $1 }}' | xargs kill -9 2>/dev/null
done
rm -f "{list}""#,
        list = list.display()
    );
    let mut cmd = Command::new("sh");
    cmd.args(["-c", &script]);
    Some(cmd)
}

struct Reaper {
    list: PathBuf,
}

/// Starts (once per process) the watcher that cleans up after this process.
fn reaper() -> Option<&'static Reaper> {
    static REAPER: OnceLock<Option<Reaper>> = OnceLock::new();
    REAPER
        .get_or_init(|| {
            let me = std::process::id();
            let list = std::env::temp_dir().join(format!("jidr-test-reaper-{me}.avds"));
            // The first line is the pid to watch; `AvdGuard::new` appends
            // the AVDs.
            std::fs::write(&list, format!("{me}\n")).ok()?;
            let mut cmd = reaper_command(me, &list)?;
            cmd.no_console()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                // Its own process group: a Ctrl-C to the test run doesn't kill it.
                cmd.process_group(0);
            }
            cmd.spawn().ok()?;
            Some(Reaper { list })
        })
        .as_ref()
}

/// Ensures `avd`'s emulator dies with the test: on drop, and via the reaper
/// if the test process is killed.
#[derive(Debug)]
pub struct AvdGuard {
    avd: String,
}

impl AvdGuard {
    pub fn new(avd: &str) -> Self {
        if let Some(r) = reaper()
            && let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&r.list)
        {
            let _ = writeln!(f, "{avd}");
        }
        Self {
            avd: avd.to_string(),
        }
    }
}

impl Drop for AvdGuard {
    fn drop(&mut self) {
        kill_avd(&self.avd);
    }
}

/// The last `lines` lines of the file at `path` (lossy UTF-8); empty when it
/// can't be read.
pub fn log_tail(path: &Path, lines: usize) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Prints the last 80 lines of the emulator log named by an error's `data.log`
/// to stderr, so a failed boot's cause shows in the test output: the log lives
/// in the test's temp dir, which is gone when CI ends. Does nothing without a
/// readable `log`.
pub fn print_log_tail(data: Option<&serde_json::Value>) {
    let Some(path) = data.and_then(|d| d.get("log")).and_then(|l| l.as_str()) else {
        return;
    };
    let tail = log_tail(Path::new(path), 80);
    if !tail.is_empty() {
        eprintln!(
            "--- last lines of the emulator log {path} ---\n{tail}\n--- end of the emulator log ---"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in process with `-avd <name>` in its command line dies when
    /// its guard drops.
    #[test]
    fn guard_kills_its_avd_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let emulator = jidr_testkit::install_fake(
            dir.path(),
            "emulator",
            &serde_json::json!([{ "sleep_ms": 300_000 }]),
        )
        .unwrap();
        let avd = unique_avd("jidr_guard_test");
        let mut child = Command::new(&emulator)
            .args(["-avd", &avd])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(emulator_pids(&avd), vec![child.id()]);
        drop(AvdGuard::new(&avd));
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(child.try_wait().unwrap().is_some(), "the guard killed it");
        assert!(emulator_pids(&avd).is_empty());
    }

    #[test]
    fn matches_the_avd_argument_only() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let qemu = args(&[
            "qemu-system-x86_64.exe",
            "-avd",
            "jidr_e2e-42",
            "-no-window",
        ]);
        assert!(runs_avd(&qemu, |a| a == "jidr_e2e-42"));
        assert!(runs_avd(&qemu, |a| a.starts_with("jidr_e2e")));
        assert!(!runs_avd(&qemu, |a| a == "jidr_e2e-4"));
        assert!(!runs_avd(&args(&["emulator", "jidr_e2e-42"]), |_| true));
        assert!(!runs_avd(&args(&["emulator", "-avd"]), |_| true));
    }

    /// Regression (#188): on Windows the launcher outlives a killed test, so
    /// qemu's parent was alive and no orphan was ever found.
    #[test]
    fn an_avd_whose_test_process_is_gone_has_no_owner() {
        let me = std::process::id();
        let live = HashSet::from([me]);
        assert!(!owner_gone(&unique_avd("jidr_e2e"), &live));
        assert!(!owner_gone(&format!("{}-2", unique_avd("jidr_e2e")), &live));
        assert!(owner_gone(
            &format!("jidr_e2e-{}", me.wrapping_add(1)),
            &live
        ));
        assert!(!owner_gone("jidr_e2e", &live), "no process id: left alone");
    }

    #[test]
    fn log_tail_keeps_the_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("emulator.log");
        std::fs::write(&log, "a\nb\nc\nd\n").unwrap();
        assert_eq!(log_tail(&log, 2), "c\nd");
        assert_eq!(log_tail(&log, 10), "a\nb\nc\nd");
        assert_eq!(log_tail(&dir.path().join("missing"), 2), "");
    }

    #[test]
    fn unique_names_carry_the_pid() {
        assert!(unique_avd("x").ends_with(&std::process::id().to_string()));
    }
}
