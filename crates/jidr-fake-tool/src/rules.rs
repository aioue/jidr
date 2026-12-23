//! The rule file: an ordered JSON list of rules, the first match wins.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// One rule. Every field is optional; a rule with no `args` matches any call.
/// Relative paths are relative to the fake's folder.
#[derive(Debug, Default, PartialEq)]
pub struct Rule {
    /// Patterns for the leading arguments, after the `-s` pairs when
    /// `skip_serial` is set. `*` matches any run of characters, so `"*"`
    /// matches any one argument and `"id*"` any argument starting with
    /// `id`. More arguments than patterns still match.
    pub args: Vec<String>,
    /// Drop leading `-s <serial>` pairs before matching `args`.
    pub skip_serial: bool,
    /// Matches only when some argument, anywhere, equals this (an `ssh`
    /// destination, whose position depends on the options before it).
    pub arg_equals: Option<String>,
    /// Matches only while this path exists.
    pub if_exists: Option<PathBuf>,
    /// Matches only while this path doesn't exist.
    pub unless_exists: Option<PathBuf>,
    /// Appends every argument, `-s` pairs included, as one line (`$*`).
    pub log_args_to: Option<PathBuf>,
    /// Waits until this path exists, for at most `wait_ms`.
    pub wait_for: Option<PathBuf>,
    pub wait_ms: u64,
    /// Creates this file (and its folders).
    pub touch: Option<PathBuf>,
    /// Printed as is, except `{env:NAME}`, which becomes `$NAME`.
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    /// Sleeps after printing, before exiting (a tool that keeps running).
    pub sleep_ms: u64,
    pub exit: i32,
    /// `127.0.0.1:<port>`: hands the call to a handler in the test process
    /// (`jidr_testkit::install_fake_fn`), for fakes that keep state.
    pub serve: Option<String>,
    /// A Unix socket path: connects to it and pumps stdin and stdout
    /// through it until either side closes (a fake `ssh` that reaches a
    /// daemon directly). `stdout`/`stderr` are printed first; `exit` is
    /// ignored, the exit is 0 when a side closes.
    pub bridge: Option<PathBuf>,
    /// Written to the socket, plus a newline, before any pumping.
    pub bridge_first_line: Option<String>,
    /// While bridging, polled every 50 ms: when this path exists the fake
    /// removes it (so the next run isn't killed) and exits with `exit` if
    /// that is non-zero, else 255. A path that exists at the start counts.
    pub stop_file: Option<PathBuf>,
    /// When `stop_file` ends the bridge, its connection to the socket stays
    /// open, as a server's side does when the network under it goes: a
    /// process left behind holds it until the other side closes.
    pub half_open: bool,
    /// A program to run with inherited stdio and the caller's environment
    /// plus `exec_env`, with `exec_args` as its arguments (each `{env:X}`
    /// expanded) and without the caller's arguments. The fake exits with its
    /// status.
    pub exec: Option<PathBuf>,
    pub exec_args: Vec<String>,
    pub exec_env: BTreeMap<String, String>,
}

/// The default `wait_ms`.
const WAIT_MS: u64 = 10_000;

impl Rule {
    fn parse(v: &Value, dir: &Path) -> Result<Rule, String> {
        let obj = v.as_object().ok_or("a rule must be an object")?;
        let mut r = Rule {
            wait_ms: WAIT_MS,
            ..Rule::default()
        };
        for (k, val) in obj {
            match k.as_str() {
                "args" => {
                    r.args = val
                        .as_array()
                        .ok_or("`args` must be a list")?
                        .iter()
                        .map(|a| a.as_str().map(str::to_string))
                        .collect::<Option<_>>()
                        .ok_or("`args` must be a list of strings")?;
                }
                "skip_serial" => r.skip_serial = flag(val, k)?,
                "arg_equals" => r.arg_equals = Some(text(val, k)?),
                "if_exists" => r.if_exists = Some(path(val, k, dir)?),
                "unless_exists" => r.unless_exists = Some(path(val, k, dir)?),
                "log_args_to" => r.log_args_to = Some(path(val, k, dir)?),
                "wait_for" => r.wait_for = Some(path(val, k, dir)?),
                "wait_ms" => r.wait_ms = number(val, k)?,
                "touch" => r.touch = Some(path(val, k, dir)?),
                "stdout" => r.stdout = Some(text(val, k)?),
                "stderr" => r.stderr = Some(text(val, k)?),
                "sleep_ms" => r.sleep_ms = number(val, k)?,
                "exit" => {
                    r.exit = val
                        .as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .ok_or("`exit` must be a number")?;
                }
                "serve" => r.serve = Some(text(val, k)?),
                "bridge" => r.bridge = Some(path(val, k, dir)?),
                "bridge_first_line" => r.bridge_first_line = Some(text(val, k)?),
                "stop_file" => r.stop_file = Some(path(val, k, dir)?),
                "half_open" => r.half_open = flag(val, k)?,
                "exec" => r.exec = Some(path(val, k, dir)?),
                "exec_args" => {
                    r.exec_args = val
                        .as_array()
                        .ok_or("`exec_args` must be a list")?
                        .iter()
                        .map(|a| a.as_str().map(str::to_string))
                        .collect::<Option<_>>()
                        .ok_or("`exec_args` must be a list of strings")?;
                }
                "exec_env" => {
                    r.exec_env = val
                        .as_object()
                        .ok_or("`exec_env` must be an object")?
                        .iter()
                        .map(|(n, v)| text(v, n).map(|v| (n.clone(), v)))
                        .collect::<Result<_, _>>()?;
                }
                other => return Err(format!("unknown rule field `{other}`")),
            }
        }
        Ok(r)
    }

    /// Whether the rule takes a call with these arguments.
    pub fn matches(&self, args: &[String]) -> bool {
        if let Some(want) = &self.arg_equals
            && !args.iter().any(|a| a == want)
        {
            return false;
        }
        let args = if self.skip_serial {
            skip_serial(args)
        } else {
            args
        };
        self.args.len() <= args.len()
            && self.args.iter().zip(args).all(|(p, a)| glob(p, a))
            && self.if_exists.as_ref().is_none_or(|p| p.exists())
            && self.unless_exists.as_ref().is_none_or(|p| !p.exists())
    }
}

/// Parses a rule file.
pub fn parse(text: &str, dir: &Path) -> Result<Vec<Rule>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    v.as_array()
        .ok_or("the rule file must be a list of rules")?
        .iter()
        .enumerate()
        .map(|(i, r)| Rule::parse(r, dir).map_err(|e| format!("rule {i}: {e}")))
        .collect()
}

/// `args` without its leading `-s <serial>` pairs.
pub fn skip_serial(mut args: &[String]) -> &[String] {
    while args.len() >= 2 && args[0] == "-s" {
        args = &args[2..];
    }
    args
}

/// `*` matches any run of characters; everything else matches itself.
pub fn glob(pattern: &str, s: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = s.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// Replaces `{env:NAME}` with `$NAME` (empty when unset).
pub fn expand(text: &str, env: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("{env:") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 5..];
        match after.find('}') {
            Some(j) => {
                out.push_str(&env(&after[..j]).unwrap_or_default());
                rest = &after[j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn flag(v: &Value, k: &str) -> Result<bool, String> {
    v.as_bool()
        .ok_or_else(|| format!("`{k}` must be true or false"))
}

fn number(v: &Value, k: &str) -> Result<u64, String> {
    v.as_u64()
        .ok_or_else(|| format!("`{k}` must be a whole number"))
}

fn text(v: &Value, k: &str) -> Result<String, String> {
    v.as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("`{k}` must be a string"))
}

fn path(v: &Value, k: &str, dir: &Path) -> Result<PathBuf, String> {
    Ok(dir.join(text(v, k)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|a| a.to_string()).collect()
    }

    fn rule(v: Value) -> Rule {
        Rule::parse(&v, Path::new("/fake")).unwrap()
    }

    #[test]
    fn globs() {
        assert!(glob("shell", "shell"));
        assert!(!glob("shell", "shells"));
        assert!(glob("*", ""));
        assert!(glob("*", "anything"));
        assert!(glob("id*", "id -u"));
        assert!(!glob("id*", "xid"));
        assert!(glob("*bad-sig*", "/tmp/bad-sig.apk"));
        assert!(glob("a*b*c", "a-b-b-c"));
        assert!(!glob("a*b*c", "a-c-b"));
        assert!(glob("system/*", "system/com.apple.x"));
    }

    #[test]
    fn args_are_a_prefix_after_the_serials() {
        let r = rule(json!({ "args": ["shell", "su -c id"], "skip_serial": true }));
        assert!(r.matches(&args(&["-s", "emulator-5554", "shell", "su -c id"])));
        assert!(r.matches(&args(&["shell", "su -c id", "extra"])));
        assert!(!r.matches(&args(&["shell"])));
        assert!(!r.matches(&args(&["-s", "x", "shell", "id"])));
        let strict = rule(json!({ "args": ["shell"] }));
        assert!(!strict.matches(&args(&["-s", "x", "shell"])), "no skip");
        assert!(rule(json!({})).matches(&[]), "the default rule");
    }

    #[test]
    fn arg_equals_matches_an_argument_anywhere() {
        let r = rule(json!({ "arg_equals": "me@mini.test" }));
        let ssh = |dest: &str| {
            args(&[
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-p",
                "2222",
                dest,
                "jidr daemon dial",
            ])
        };
        assert!(r.matches(&ssh("me@mini.test")));
        assert!(!r.matches(&ssh("me@lab.test")));
        assert!(
            !r.matches(&ssh("me@mini.test.example")),
            "the whole argument"
        );
        assert!(!r.matches(&[]));
        let both = rule(json!({ "args": ["-o"], "arg_equals": "me@lab.test" }));
        assert!(both.matches(&ssh("me@lab.test")));
        assert!(
            !both.matches(&args(&["me@lab.test"])),
            "`args` still applies"
        );
    }

    #[test]
    fn file_conditions() {
        let dir = std::env::temp_dir().join(format!("jidr-fake-tool-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let flag = dir.join("flag");
        let _ = std::fs::remove_file(&flag);
        let when = Rule::parse(&json!({ "if_exists": "flag" }), &dir).unwrap();
        let unless = Rule::parse(&json!({ "unless_exists": "flag" }), &dir).unwrap();
        assert!(!when.matches(&[]) && unless.matches(&[]));
        std::fs::write(&flag, "").unwrap();
        assert!(when.matches(&[]) && !unless.matches(&[]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_every_field_and_rejects_typos() {
        let r = rule(json!({
            "args": ["shell"], "skip_serial": true, "arg_equals": "d", "if_exists": "a",
            "unless_exists": "/abs/b", "log_args_to": "calls.log", "wait_for": "go",
            "wait_ms": 5, "touch": "t", "stdout": "o", "stderr": "e",
            "sleep_ms": 7, "exit": 3, "serve": "127.0.0.1:1",
            "bridge": "sock", "bridge_first_line": "hi", "stop_file": "stop",
            "half_open": true,
            "exec": "/abs/prog", "exec_args": ["daemon", "{env:X}"], "exec_env": { "A": "1" }
        }));
        assert_eq!(r.exec_args, ["daemon", "{env:X}"]);
        assert_eq!(r.arg_equals.as_deref(), Some("d"));
        assert_eq!(r.bridge, Some(PathBuf::from("/fake/sock")));
        assert_eq!(r.stop_file, Some(PathBuf::from("/fake/stop")));
        assert!(r.half_open);
        assert_eq!(r.exec, Some(PathBuf::from("/abs/prog")));
        assert_eq!(r.exec_env.get("A").map(String::as_str), Some("1"));
        assert_eq!(r.if_exists, Some(PathBuf::from("/fake/a")));
        assert_eq!(r.unless_exists, Some(PathBuf::from("/abs/b")));
        assert_eq!((r.wait_ms, r.sleep_ms, r.exit), (5, 7, 3));
        assert_eq!(rule(json!({})).wait_ms, WAIT_MS);
        let e = Rule::parse(&json!({ "stdot": "x" }), Path::new("/")).unwrap_err();
        assert!(e.contains("stdot"), "{e}");
        let e = parse(r#"[{}, {"exit": "x"}]"#, Path::new("/")).unwrap_err();
        assert!(e.starts_with("rule 1:"), "{e}");
    }

    #[test]
    fn expands_env() {
        let env = |k: &str| (k == "WAIT").then(|| "300".to_string());
        assert_eq!(expand("wait={env:WAIT}\n", env), "wait=300\n");
        assert_eq!(expand("{env:NOPE}|", env), "|");
        assert_eq!(expand(r#"{"json": {env:WAIT}}"#, env), r#"{"json": 300}"#);
        assert_eq!(expand("{env:open", env), "{env:open");
    }
}
