//! A pseudo-terminal for a shell stream (D53): the daemon owns the master,
//! the child (adb) gets the slave as stdin, stdout and stderr. Unix only.
//! `rustix` does the ioctls; the one `unsafe` is tokio's `AsyncFd::register`.

use std::io;
use std::os::fd::OwnedFd;
use std::process::Stdio;

use rustix::fs::{Mode, OFlags};
use rustix::io::{Errno, FdFlags, fcntl_setfd};
use rustix::process::{Pid, Signal};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};
use tokio::io::unix::AsyncFd;
use tokio::process::{Child, Command};

/// The master side of a PTY, non-blocking inside tokio.
#[derive(Debug)]
pub(crate) struct Pty {
    master: AsyncFd<OwnedFd>,
}

fn winsize(rows: u16, cols: u16) -> Winsize {
    Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

impl Pty {
    /// Opens a PTY of `rows` x `cols`. Returns the master and the slave; the
    /// caller hands every copy of the slave to the child and drops its own,
    /// or the master never sees the end of the child's output.
    pub(crate) fn open(rows: u16, cols: u16) -> io::Result<(Self, OwnedFd)> {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        // macOS's `posix_openpt` has no close-on-exec flag: without this every
        // process the daemon spawns while the shell is open would keep the PTY.
        fcntl_setfd(&master, FdFlags::CLOEXEC)?;
        grantpt(&master)?;
        unlockpt(&master)?;
        let name = ptsname(&master, Vec::new())?;
        let slave = rustix::fs::open(
            name.as_c_str(),
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        tcsetwinsize(&master, winsize(rows, cols))?;
        rustix::io::ioctl_fionbio(&master, true)?;
        // SAFETY: `master` is an `OwnedFd`: open, always the same descriptor,
        // and closed only when dropped. The `AsyncFd` owns it, and `Pty` only
        // lends it out by shared reference.
        #[allow(unsafe_code)]
        let master = unsafe { AsyncFd::register(master) }?;
        Ok((Self { master }, slave))
    }

    /// Starts `cmd` with the slave as its stdin, stdout and stderr, and no
    /// copy of it left in this process.
    pub(crate) fn spawn(mut cmd: Command, rows: u16, cols: u16) -> io::Result<(Child, Self)> {
        let (pty, slave) = Self::open(rows, cols)?;
        cmd.stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave))
            .kill_on_drop(true);
        let child = cmd.spawn()?;
        // The command holds the slave's copies until it is dropped.
        drop(cmd);
        Ok((child, pty))
    }

    /// Reads what the child wrote. `Ok(0)` is the end: the slave is closed
    /// (Linux reports that as `EIO`).
    pub(crate) async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut guard = self.master.readable().await?;
            match guard.try_io(|fd| match rustix::io::read(fd.get_ref(), &mut *buf) {
                Err(Errno::IO) => Ok(0),
                other => other.map_err(io::Error::from),
            }) {
                Ok(result) => return result,
                Err(_would_block) => {}
            }
        }
    }

    /// Writes all of `bytes` to the child's terminal input.
    pub(crate) async fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let mut guard = self.master.writable().await?;
            match guard.try_io(|fd| rustix::io::write(fd.get_ref(), bytes).map_err(io::Error::from))
            {
                Ok(Ok(0)) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(Ok(n)) => bytes = &bytes[n..],
                Ok(Err(e)) => return Err(e),
                Err(_would_block) => {}
            }
        }
        Ok(())
    }

    /// Sets the terminal's size and tells `pid` (adb has no controlling
    /// terminal to learn it from) with `SIGWINCH`.
    pub(crate) fn resize(&self, rows: u16, cols: u16, pid: Option<u32>) -> io::Result<()> {
        tcsetwinsize(self.master.get_ref(), winsize(rows, cols))?;
        if let Some(pid) = pid
            .and_then(|p| i32::try_from(p).ok())
            .and_then(Pid::from_raw)
        {
            rustix::process::kill_process(pid, Signal::WINCH)?;
        }
        Ok(())
    }

    /// The terminal's size as `(rows, cols)`.
    #[cfg(test)]
    fn size(&self) -> io::Result<(u16, u16)> {
        let w = rustix::termios::tcgetwinsize(self.master.get_ref())?;
        Ok((w.ws_row, w.ws_col))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rustix::io::fcntl_getfd;

    use super::*;

    async fn read_to_end(pty: &Pty) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(10), pty.read(&mut buf))
                .await
                .expect("the child's output or its end")
                .unwrap();
            if n == 0 {
                return out;
            }
            out.extend_from_slice(&buf[..n]);
        }
    }

    #[tokio::test]
    async fn the_size_is_set_and_changes_on_resize() {
        let (pty, _slave) = Pty::open(30, 100).unwrap();
        assert_eq!(pty.size().unwrap(), (30, 100));
        pty.resize(50, 120, None).unwrap();
        assert_eq!(pty.size().unwrap(), (50, 120));
    }

    #[tokio::test]
    async fn the_master_is_not_inherited_by_other_processes() {
        let (pty, slave) = Pty::open(24, 80).unwrap();
        let master = fcntl_getfd(pty.master.get_ref()).unwrap();
        assert!(master.contains(FdFlags::CLOEXEC));
        // The slave copies given to the child are dup'd onto its stdio, which
        // clears the flag on the copy only.
        assert!(fcntl_getfd(&slave).unwrap().contains(FdFlags::CLOEXEC));
    }

    #[tokio::test]
    async fn a_child_that_exits_gives_eof_after_its_output() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf hello"]);
        let (mut child, pty) = Pty::spawn(cmd, 24, 80).unwrap();
        let out = read_to_end(&pty).await;
        assert_eq!(out, b"hello");
        assert!(child.wait().await.unwrap().success());
    }

    #[tokio::test]
    async fn the_child_sees_a_terminal_of_that_size_and_our_input() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "stty size; read line; echo got:$line"]);
        let (mut child, pty) = Pty::spawn(cmd, 30, 100).unwrap();
        pty.write_all(b"abc\n").await.unwrap();
        let out = String::from_utf8(read_to_end(&pty).await).unwrap();
        assert!(out.contains("30 100"), "{out:?}");
        assert!(out.contains("got:abc"), "{out:?}");
        assert!(child.wait().await.unwrap().success());
    }
}
