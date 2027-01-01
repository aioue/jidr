//! Other processes: is a pid alive, its children, ending it, the memory it
//! uses. The one place Jidr asks the OS about the emulator, its QEMU child
//! and leftovers of earlier runs. Unix uses `kill`, `pgrep`, `ps`, `top`
//! and `/proc`; Windows uses `sysinfo` (D54).

#[cfg(not(windows))]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

/// How to end a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kill {
    /// SIGTERM: the process may clean up first. Windows has no such
    /// request for another process, so there it's the same as `Hard`.
    Soft,
    /// SIGKILL, or `TerminateProcess` on Windows.
    Hard,
}

/// A running process and its command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    /// The parent, when the OS still names one.
    pub ppid: Option<u32>,
    /// The command line: split on whitespace on Unix (`ps`), the real
    /// arguments on Windows.
    pub args: Vec<String>,
}

/// Ends `pid`'s children, then `pid`: killing only the launcher would
/// orphan its QEMU.
pub fn terminate_tree(pid: u32, how: Kill) {
    for p in tree(pid).into_iter().rev() {
        terminate(p, how);
    }
}

#[cfg(not(windows))]
mod unix {
    use std::process::{Command, Stdio};

    use super::{Kill, ProcessInfo};

    /// True while `pid` runs (`kill -0`).
    pub fn alive(pid: u32) -> bool {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// True while `pid` runs and hasn't exited (`ps`). Unlike [`alive`], a
    /// zombie counts as gone: it has exited and holds no files, but its
    /// parent hasn't reaped it yet (a daemon the desktop app started).
    pub fn running(pid: u32) -> bool {
        Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| {
                let stat = String::from_utf8_lossy(&o.stdout);
                let stat = stat.trim();
                o.status.success() && !stat.is_empty() && !stat.starts_with('Z')
            })
    }

    /// `pid` and its direct children (the emulator launcher and its QEMU).
    pub fn tree(pid: u32) -> Vec<u32> {
        let mut pids = vec![pid];
        if let Ok(out) = Command::new("pgrep")
            .args(["-P", &pid.to_string()])
            .output()
        {
            pids.extend(
                String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .filter_map(|p| p.parse::<u32>().ok()),
            );
        }
        pids
    }

    /// Sends `pid` SIGTERM or SIGKILL; true if the signal was delivered.
    pub fn terminate(pid: u32, how: Kill) -> bool {
        let signal = match how {
            Kill::Soft => "-TERM",
            Kill::Hard => "-9",
        };
        Command::new("kill")
            .args([signal, &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Every process with its parent and command line (`ps`).
    pub fn list() -> Vec<ProcessInfo> {
        let Ok(out) = Command::new("ps")
            .args(["-axo", "pid=,ppid=,command="])
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                let pid = parts.next()?.parse().ok()?;
                let ppid = parts.next()?.parse().ok();
                Some(ProcessInfo {
                    pid,
                    ppid,
                    args: parts.map(str::to_string).collect(),
                })
            })
            .collect()
    }

    /// Host memory a process and its direct children use now, in MB: the
    /// emulator launcher runs QEMU as a child. macOS asks `footprint`, and
    /// `top` when that fails; Linux reads `VmRSS` (KVM guest RAM is in QEMU's
    /// RSS). `None` when it can't be measured.
    pub fn footprint_mb(pid: u32) -> Option<u64> {
        footprint_of(&tree(pid))
    }

    /// macOS counts guest RAM for QEMU, which allocated it, and again for its
    /// virtual machine, so `top` and Activity Monitor show about 2 GB more than
    /// stopping the emulator gives back. `footprint` alone leaves out the pages
    /// only the guest touched. With `--vmObjectDirty` it asks the kernel for the
    /// memory itself, each page once, which is what comes back. `top` stays as
    /// the fallback: too high is safer for the RAM budget (D42) than nothing.
    #[cfg(target_os = "macos")]
    fn footprint_of(pids: &[u32]) -> Option<u64> {
        // By full path, like the system tool it is. It needs no privileges for
        // the user's own processes.
        let out = Command::new("/usr/bin/footprint")
            .args(["--vmObjectDirty", "--noCategories", "-f", "bytes"])
            .args(pids.iter().flat_map(|p| ["-p".into(), p.to_string()]))
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success());
        out.and_then(|o| crate::host::parse_footprint(&String::from_utf8_lossy(&o.stdout)))
            .or_else(|| top_of(pids))
    }

    #[cfg(target_os = "macos")]
    fn top_of(pids: &[u32]) -> Option<u64> {
        let mut args = vec![
            "-l".to_string(),
            "1".into(),
            "-stats".into(),
            "pid,mem".into(),
        ];
        for p in pids {
            args.extend(["-pid".into(), p.to_string()]);
        }
        let out = Command::new("top").args(&args).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let sum: u64 = text
            .lines()
            .filter_map(|l| {
                let mut cols = l.split_whitespace();
                let pid: u32 = cols.next()?.parse().ok()?;
                pids.contains(&pid)
                    .then(|| crate::host::parse_top_mem(cols.next()?))?
            })
            .sum();
        (sum > 0).then_some(sum)
    }

    #[cfg(target_os = "linux")]
    fn footprint_of(pids: &[u32]) -> Option<u64> {
        let sum: u64 = pids
            .iter()
            .filter_map(|p| {
                let status = std::fs::read_to_string(format!("/proc/{p}/status")).ok()?;
                let kb: u64 = status
                    .lines()
                    .find_map(|l| l.strip_prefix("VmRSS:"))?
                    .trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse()
                    .ok()?;
                Some(kb / 1024)
            })
            .sum();
        (sum > 0).then_some(sum)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn footprint_of(_pids: &[u32]) -> Option<u64> {
        None
    }
}

#[cfg(windows)]
mod windows {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    use super::{Kill, ProcessInfo};

    const MB: u64 = 1024 * 1024;

    /// Every process, with what `kind` asks for. `None` when Windows won't
    /// list them.
    fn snapshot(kind: ProcessRefreshKind) -> Option<System> {
        let mut sys = System::new().ok()?;
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        Some(sys)
    }

    /// `pid` and all its descendants, parents before children: QEMU has
    /// children of its own (`crashpad_handler.exe`, `netsimd.exe`, W0
    /// spike 4) that nothing ends when it dies. A process keeps its
    /// parent's pid after the parent exits and Windows may reuse it, so a
    /// "child" that started before its parent belongs to someone else.
    fn tree_in(sys: &System, pid: u32) -> Vec<u32> {
        let mut pids = vec![pid];
        if sys.process(Pid::from_u32(pid)).is_none() {
            return pids;
        }
        let mut i = 0;
        while let Some(&parent) = pids.get(i) {
            i += 1;
            let Some(p) = sys.process(Pid::from_u32(parent)) else {
                continue;
            };
            let started = p.start_time();
            pids.extend(
                sys.processes()
                    .values()
                    .filter(|c| c.parent() == Some(p.pid()) && c.start_time() >= started)
                    .map(|c| c.pid().as_u32())
                    .filter(|c| !pids.contains(c))
                    .collect::<Vec<_>>(),
            );
        }
        pids
    }

    /// True while `pid` runs. A listing holds only live processes, unlike
    /// opening `pid`, which works while anyone holds a handle to it.
    pub fn alive(pid: u32) -> bool {
        snapshot(ProcessRefreshKind::nothing())
            .is_some_and(|sys| sys.process(Pid::from_u32(pid)).is_some())
    }

    /// True while `pid` runs and hasn't exited: Windows has no zombies, so
    /// the same as [`alive`].
    pub fn running(pid: u32) -> bool {
        alive(pid)
    }

    /// `pid` and all its descendants (the launcher, its QEMU and QEMU's own
    /// children).
    pub fn tree(pid: u32) -> Vec<u32> {
        match snapshot(ProcessRefreshKind::nothing()) {
            Some(sys) => tree_in(&sys, pid),
            None => vec![pid],
        }
    }

    /// `TerminateProcess`, whatever `how` says; true if it was ended.
    pub fn terminate(pid: u32, _how: Kill) -> bool {
        snapshot(ProcessRefreshKind::nothing())
            .and_then(|sys| sys.process(Pid::from_u32(pid)).map(|p| p.kill()))
            .unwrap_or(false)
    }

    /// Every process with its parent and command line.
    pub fn list() -> Vec<ProcessInfo> {
        let Some(sys) = snapshot(ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always)) else {
            return Vec::new();
        };
        sys.processes()
            .values()
            .map(|p| ProcessInfo {
                pid: p.pid().as_u32(),
                ppid: p.parent().map(Pid::as_u32),
                args: p
                    .cmd()
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            })
            .collect()
    }

    /// Host memory a process and its descendants use now, in MB: their
    /// working sets. Guest RAM that WHPX maps doesn't all count in the
    /// working set: W0 spike 4 measured QEMU at 2.9 GB working set against
    /// 3.6 GB private bytes, so this can be low for an emulator. `None` when
    /// it can't be measured.
    pub fn footprint_mb(pid: u32) -> Option<u64> {
        let sys = snapshot(ProcessRefreshKind::nothing().with_memory())?;
        let bytes: u64 = tree_in(&sys, pid)
            .into_iter()
            .filter_map(|p| sys.process(Pid::from_u32(p)))
            .map(|p| p.memory())
            .sum();
        (bytes > 0).then_some(bytes / MB)
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    const SLEEPER_ENV: &str = "JIDR_PROCESS_TEST_SLEEPER";

    /// Not a test: the body of [`sleeper`], a child that sleeps until it's
    /// killed. Running this test binary again works on every OS, where a
    /// `sleep` command doesn't.
    #[test]
    #[ignore = "run by sleeper()"]
    fn sleeper_child() {
        if std::env::var_os(SLEEPER_ENV).is_some() {
            std::thread::sleep(std::time::Duration::from_secs(300));
        }
    }

    fn sleeper() -> std::process::Child {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "host::process::tests::sleeper_child",
            ])
            .env(SLEEPER_ENV, "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn alive_tree_and_terminate() {
        let me = std::process::id();
        assert!(alive(me));
        let mut child = sleeper();
        let pid = child.id();
        assert!(alive(pid));
        assert_eq!(tree(pid).first(), Some(&pid), "the root comes first");
        assert!(tree(me).contains(&pid), "a child of this process");
        assert!(
            list().iter().any(|p| p.pid == pid
                && p.ppid == Some(me)
                && p.args.iter().any(|a| a.ends_with("sleeper_child"))),
            "listed with its parent and arguments"
        );
        assert!(terminate(pid, Kill::Hard));
        child.wait().unwrap();
        assert!(!alive(pid));
        assert!(!terminate(pid, Kill::Hard), "nothing left to end");
    }

    /// `jidr daemon stop` waits on this (W9): a daemon the desktop app
    /// started and that has exited, not yet reaped, must not count.
    #[test]
    fn an_exited_child_not_yet_waited_for_is_not_running() {
        let mut child = sleeper();
        let pid = child.id();
        assert!(running(pid));
        assert!(terminate(pid, Kill::Hard));
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while running(pid) {
            assert!(std::time::Instant::now() < end, "still running");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        child.wait().unwrap();
        assert!(!running(pid));
    }

    #[test]
    fn soft_terminate_ends_a_sleeper() {
        let mut child = sleeper();
        terminate_tree(child.id(), Kill::Soft);
        assert!(child.wait().is_ok());
    }
}
