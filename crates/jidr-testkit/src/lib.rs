//! Fake tools for tests, on every OS (#50: Windows has no `sh`).
//!
//! [`install_fake`] copies `jidr-fake-tool` as `<dir>/<name>[.exe]` and
//! writes its rules next to it, as `<name>.fake.json`: an ordered list of
//! rules, the first match wins (the fields are documented in
//! `crates/jidr-fake-tool/src/rules.rs` and `CONTRIBUTING.md`). A fake that
//! keeps state is a Rust closure instead: [`install_fake_fn`].
//!
//! The fake tool is `$JIDR_FAKE_TOOL` (CI and `cargo xtask ci` build it once
//! and set it), else it is built with `escargot` behind a file lock and
//! renamed into place, so parallel test processes never see it half-written
//! (#173).

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Names the prebuilt `jidr-fake-tool` executable.
pub const FAKE_TOOL_ENV: &str = "JIDR_FAKE_TOOL";

/// A temporary folder for a test that connects through `ssh`: under `/tmp`,
/// so `ssh`'s control folder fits in the data folder and goes with it. Under
/// macOS's long `$TMPDIR` it would be a `/tmp/jidr-<hash>` nobody removes.
pub fn short_tempdir() -> io::Result<tempfile::TempDir> {
    if cfg!(unix) {
        tempfile::tempdir_in("/tmp")
    } else {
        tempfile::tempdir()
    }
}

/// The `jidr-fake-tool` executable: `$JIDR_FAKE_TOOL`, else built into
/// `<target>/jidr-testkit` (its own folder, so it never waits on the build
/// lock of the `cargo test` that runs us) and copied next to it under a file
/// lock, once per process.
pub fn fake_tool() -> io::Result<PathBuf> {
    static TOOL: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    TOOL.get_or_init(locate).clone().map_err(io::Error::other)
}

fn locate() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os(FAKE_TOOL_ENV).filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        return if p.is_file() {
            Ok(p)
        } else {
            Err(format!(
                "${FAKE_TOOL_ENV} is {}, which isn't a file",
                p.display()
            ))
        };
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(|t| root.join(t))
        .unwrap_or_else(|| root.join("target"))
        .join("jidr-testkit");
    let build = || {
        escargot::CargoBuild::new()
            .manifest_path(root.join("Cargo.toml"))
            .package("jidr-fake-tool")
            .bin("jidr-fake-tool")
            .target_dir(&target)
            .run()
            .map(|r| r.path().to_path_buf())
            .map_err(io::Error::other)
    };
    publish(&target, build)
        .map_err(|e| format!("building jidr-fake-tool (set ${FAKE_TOOL_ENV} to skip it): {e}"))
}

/// Runs `build` and copies what it made to `<dir>/<its file name>`, one test
/// process at a time (`<dir>/build.lock`), and returns that copy.
///
/// Cargo rewrites its output even when nothing changed, so another process
/// reading it straight from `target/…/debug` could find it missing or
/// half-written (#173). The copy is only replaced when it differs, and then
/// by a rename, so readers outside the lock see the old file or the new one.
fn publish(dir: &Path, build: impl FnOnce() -> io::Result<PathBuf>) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("build.lock"))?;
    lock.lock()?;
    let built = build()?;
    let name = built
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the build made no file"))?;
    let out = dir.join(name);
    if !same_contents(&built, &out)? {
        let tmp = sibling(&out);
        std::fs::copy(&built, &tmp)?;
        std::fs::rename(&tmp, &out)?;
    }
    drop(lock);
    Ok(out)
}

/// Whether `a` and `b` hold the same bytes (false when `b` is missing).
fn same_contents(a: &Path, b: &Path) -> io::Result<bool> {
    let Ok(mb) = std::fs::metadata(b) else {
        return Ok(false);
    };
    if std::fs::metadata(a)?.len() != mb.len() {
        return Ok(false);
    }
    let (mut a, mut b) = (
        BufReader::new(File::open(a)?),
        BufReader::new(File::open(b)?),
    );
    let (mut x, mut y) = ([0u8; 8192], [0u8; 8192]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

/// Installs a fake `name` in `dir` acting out `rules` (a JSON list) and
/// returns its path, `name` plus the platform's executable suffix.
pub fn install_fake(dir: &Path, name: &str, rules: &Value) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let exe = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    copy_tool(&fake_tool()?, &exe)?;
    set_rules(&exe, rules)?;
    Ok(exe)
}

/// What a fake `ssh` does (see [`install_fake_ssh`]).
#[derive(Debug, Clone, Copy)]
pub enum FakeSsh<'a> {
    /// Connects to the Unix socket `socket`, writes `first_line` (and a
    /// newline) when given, then pumps stdin and stdout through it until
    /// either side closes (exit 0). When `stop_file` appears the fake removes
    /// it and exits 255, so a test "kills the ssh" by creating the file; a
    /// stop file that exists when the fake starts kills that run too, and
    /// since the fake removes it, the next run is not affected. Unix only:
    /// elsewhere the fake exits 127.
    Bridge {
        socket: &'a Path,
        first_line: Option<&'a str>,
        stop_file: Option<&'a Path>,
    },
    /// A [`Bridge`](Self::Bridge) that a network failure ends: when
    /// `stop_file` appears the fake dies the same way, but its connection to
    /// `socket` stays open, so the daemon doesn't notice, until the daemon
    /// closes it. Unix only.
    HalfOpenBridge {
        socket: &'a Path,
        first_line: Option<&'a str>,
        stop_file: &'a Path,
    },
    /// Runs `program` with `args` (each `{env:X}` expanded), inherited stdio
    /// and the extra `env`, dropping the arguments `ssh` was called with, and
    /// exits with its status.
    Exec {
        program: &'a Path,
        args: &'a [&'a str],
        env: &'a [(&'a str, &'a str)],
    },
    /// Writes `stderr` and exits 255, as OpenSSH does when it can't connect
    /// or log in (a broken host).
    Fail { stderr: &'a str },
}

/// What the fake of [`install_fake_ssh_hosts`] says for a destination it
/// wasn't given (exit 255, like a host name that doesn't resolve).
pub const UNKNOWN_HOST: &str =
    "ssh: Could not resolve hostname: nodename nor servname provided, or not known\n";

/// Installs a fake `ssh` in `dir` doing what `shape` says. [`set_rules`]
/// switches an installed fake between shapes.
pub fn install_fake_ssh(dir: &Path, shape: FakeSsh<'_>) -> io::Result<PathBuf> {
    install_fake(dir, "ssh", &json!([ssh_rule(shape)]))
}

/// Installs one fake `ssh` in `dir` that acts per host: each
/// `(destination, shape)` pair is a rule for the calls whose destination
/// argument (`[user@]host`, from the host's URL in `hosts.json`) equals
/// `destination`, so each host reaches its own daemon, or fails. Any other
/// destination fails with [`UNKNOWN_HOST`]. Call it again with a changed
/// list to change one host: the rules are swapped whole, and an `ssh`
/// already running keeps its shape. Compiles on every OS; `Bridge` works
/// on Unix only.
pub fn install_fake_ssh_hosts(dir: &Path, hosts: &[(&str, FakeSsh<'_>)]) -> io::Result<PathBuf> {
    let mut rules: Vec<Value> = hosts
        .iter()
        .map(|(destination, shape)| {
            let mut rule = ssh_rule(*shape);
            rule["arg_equals"] = json!(destination);
            rule
        })
        .collect();
    rules.push(ssh_rule(FakeSsh::Fail {
        stderr: UNKNOWN_HOST,
    }));
    install_fake(dir, "ssh", &Value::Array(rules))
}

/// The `jidr-fake-tool` rule acting out one shape.
fn ssh_rule(shape: FakeSsh<'_>) -> Value {
    let text = |p: &Path| p.to_string_lossy().into_owned();
    match shape {
        FakeSsh::Bridge {
            socket,
            first_line,
            stop_file,
        } => {
            let mut rule = json!({ "bridge": text(socket) });
            if let Some(line) = first_line {
                rule["bridge_first_line"] = json!(line);
            }
            if let Some(stop) = stop_file {
                rule["stop_file"] = json!(text(stop));
            }
            rule
        }
        FakeSsh::HalfOpenBridge {
            socket,
            first_line,
            stop_file,
        } => {
            let mut rule = ssh_rule(FakeSsh::Bridge {
                socket,
                first_line,
                stop_file: Some(stop_file),
            });
            rule["half_open"] = json!(true);
            rule
        }
        FakeSsh::Exec { program, args, env } => json!({
            "exec": text(program),
            "exec_args": args,
            "exec_env": env.iter().copied().collect::<BTreeMap<_, _>>(),
        }),
        FakeSsh::Fail { stderr } => json!({ "stderr": stderr, "exit": 255 }),
    }
}

/// Replaces the rules of the fake at `fake`. The file is swapped whole, so a
/// call already running reads either the old rules or the new ones.
pub fn set_rules(fake: &Path, rules: &Value) -> io::Result<()> {
    if !rules.is_array() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the rules must be a JSON list",
        ));
    }
    let path = rules_path(fake)?;
    let tmp = sibling(&path);
    std::fs::write(&tmp, serde_json::to_vec_pretty(rules)?)?;
    std::fs::rename(&tmp, &path)
}

/// `<dir>/<name>.fake.json` for the fake `<dir>/<name>[.exe]`.
fn rules_path(fake: &Path) -> io::Result<PathBuf> {
    let file = fake
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a fake needs a file name"))?;
    let suffix = std::env::consts::EXE_SUFFIX;
    let name = match file.strip_suffix(suffix) {
        Some(stem) if !suffix.is_empty() => stem,
        _ => &file,
    };
    Ok(fake.with_file_name(format!("{name}.fake.json")))
}

/// Copies the tool unless an equal-sized copy is already there; a fresh copy
/// is renamed into place, so a running fake is never written to.
fn copy_tool(tool: &Path, exe: &Path) -> io::Result<()> {
    let len = std::fs::metadata(tool)?.len();
    if std::fs::metadata(exe).is_ok_and(|m| m.len() == len) {
        return Ok(());
    }
    let tmp = sibling(exe);
    std::fs::copy(tool, &tmp)?;
    std::fs::rename(&tmp, exe)
}

fn sibling(path: &Path) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let file = path
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(
        ".{file}.{}-{}.tmp",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

/// A call to a fake installed with [`install_fake_fn`].
#[derive(Debug, Clone, Default)]
pub struct Call {
    /// Every argument, `-s` pairs included.
    pub args: Vec<String>,
    /// The fake's environment.
    pub env: BTreeMap<String, String>,
}

impl Call {
    fn from_json(v: &Value) -> Call {
        let strings = |v: &Value| v.as_str().unwrap_or_default().to_string();
        Call {
            args: v["args"]
                .as_array()
                .map(|a| a.iter().map(strings).collect())
                .unwrap_or_default(),
            env: v["env"]
                .as_object()
                .map(|m| m.iter().map(|(k, v)| (k.clone(), strings(v))).collect())
                .unwrap_or_default(),
        }
    }

    /// The serial of the last leading `-s <serial>` pair.
    pub fn serial(&self) -> Option<&str> {
        let n = self.args.len() - self.rest().len();
        (n >= 2).then(|| self.args[n - 1].as_str())
    }

    /// The arguments after the leading `-s <serial>` pairs.
    pub fn rest(&self) -> &[String] {
        let mut rest = &self.args[..];
        while rest.len() >= 2 && rest[0] == "-s" {
            rest = &rest[2..];
        }
        rest
    }

    /// `rest()[i]`, or `""` past the end (like `$1`, `$2` … in `sh`).
    pub fn arg(&self, i: usize) -> &str {
        self.rest().get(i).map(String::as_str).unwrap_or_default()
    }

    /// Every argument joined by spaces (`$*` in `sh`).
    pub fn line(&self) -> String {
        self.args.join(" ")
    }
}

/// What a handler answers with. Writes to a fake that has gone are dropped.
#[derive(Debug)]
pub struct Reply {
    stream: TcpStream,
}

impl Reply {
    /// Writes to the fake's stdout.
    pub fn out(&mut self, text: impl AsRef<[u8]>) {
        self.frame(b'o', text.as_ref());
    }

    /// Writes to the fake's stderr.
    pub fn err(&mut self, text: impl AsRef<[u8]>) {
        self.frame(b'e', text.as_ref());
    }

    /// Waits for `d`, as a tool that keeps running. Returns false as soon as
    /// the fake's process is gone (killed by the code under test).
    pub fn wait(&mut self, d: Duration) -> bool {
        let deadline = Instant::now() + d;
        let mut byte = [0u8; 1];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            let step = left.min(Duration::from_millis(50));
            if self.stream.set_read_timeout(Some(step)).is_err() {
                return false;
            }
            match self.stream.peek(&mut byte) {
                Ok(0) => return false,
                Ok(_) => std::thread::sleep(step),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => return false,
            }
        }
    }

    fn frame(&mut self, kind: u8, payload: &[u8]) {
        let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        let mut buf = Vec::with_capacity(5 + payload.len());
        buf.push(kind);
        buf.extend_from_slice(&len.to_be_bytes());
        buf.extend_from_slice(payload);
        let _ = self.stream.write_all(&buf);
        let _ = self.stream.flush();
    }
}

/// A handler: answers one call through the [`Reply`] and returns the exit
/// code. Calls run on their own threads, so it may block.
pub type Handler = dyn Fn(&Call, &mut Reply) -> i32 + Send + Sync;

/// Installs a fake `name` in `dir` whose every call runs `handler` in this
/// process (over a loopback socket), for fakes that keep state. The
/// listener lives as long as the process.
pub fn install_fake_fn<F>(dir: &Path, name: &str, handler: F) -> io::Result<PathBuf>
where
    F: Fn(&Call, &mut Reply) -> i32 + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let handler: Arc<Handler> = Arc::new(handler);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handler = handler.clone();
            std::thread::spawn(move || serve(stream, &*handler));
        }
    });
    install_fake(dir, name, &json!([{ "serve": addr.to_string() }]))
}

fn serve(stream: TcpStream, handler: &Handler) {
    let Ok(read) = stream.try_clone() else { return };
    let mut line = String::new();
    if BufReader::new(read.take(16 << 20))
        .read_line(&mut line)
        .is_err()
    {
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(&line) else {
        return;
    };
    let call = Call::from_json(&v);
    let mut reply = Reply { stream };
    let code = handler(&call, &mut reply);
    reply.frame(b'x', &code.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(args: &[&str]) -> Call {
        Call {
            args: args.iter().map(|a| a.to_string()).collect(),
            ..Call::default()
        }
    }

    #[test]
    fn a_call_skips_its_serials() {
        let c = call(&["-s", "emulator-5554", "shell", "id"]);
        assert_eq!(c.serial(), Some("emulator-5554"));
        assert_eq!(c.rest(), ["shell", "id"]);
        assert_eq!((c.arg(0), c.arg(1), c.arg(2)), ("shell", "id", ""));
        assert_eq!(c.line(), "-s emulator-5554 shell id");
        assert_eq!(call(&["devices"]).serial(), None);
        assert_eq!(call(&["-s"]).rest(), ["-s"], "a lone -s is an argument");
    }

    /// Several test processes at once (threads here: each opens its own lock
    /// file handle, which excludes the others like another process would).
    /// The build rewrites its output slowly, as cargo re-links it, yet every
    /// caller gets a whole copy and no two builds overlap (#173).
    #[test]
    fn parallel_builds_publish_one_whole_tool() {
        use std::sync::atomic::AtomicUsize;

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let built = out.join("debug").join("tool");
        std::fs::create_dir_all(built.parent().unwrap()).unwrap();
        let tool: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
        let (building, builds) = (AtomicUsize::new(0), AtomicUsize::new(0));

        std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        let p = publish(&out, || {
                            assert_eq!(building.fetch_add(1, Ordering::SeqCst), 0, "overlap");
                            builds.fetch_add(1, Ordering::SeqCst);
                            let _ = std::fs::remove_file(&built);
                            let mut f = File::create(&built)?;
                            f.write_all(&tool[..tool.len() / 2])?;
                            std::thread::sleep(Duration::from_millis(20));
                            f.write_all(&tool[tool.len() / 2..])?;
                            building.fetch_sub(1, Ordering::SeqCst);
                            Ok(built.clone())
                        })
                        .unwrap();
                        assert_eq!(p, out.join("tool"));
                        // What `install_fake` does with it, outside the lock.
                        assert_eq!(std::fs::read(&p).unwrap(), tool);
                    })
                })
                .collect();
            for w in workers {
                w.join().unwrap();
            }
        });
        assert_eq!(builds.load(Ordering::SeqCst), 8);
        let left: Vec<_> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "temporary copies left: {left:?}");
    }

    #[test]
    fn rules_sit_next_to_the_fake() {
        let exe = format!("adb{}", std::env::consts::EXE_SUFFIX);
        assert_eq!(
            rules_path(&Path::new("/sdk/platform-tools").join(exe)).unwrap(),
            Path::new("/sdk/platform-tools/adb.fake.json")
        );
        let dir = std::env::temp_dir().join(format!("jidr-testkit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("tool");
        set_rules(&fake, &json!([{ "exit": 3 }])).unwrap();
        let text = std::fs::read_to_string(dir.join("tool.fake.json")).unwrap();
        assert!(text.contains("\"exit\": 3"), "{text}");
        assert!(
            set_rules(&fake, &json!({ "exit": 3 })).is_err(),
            "not a list"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
