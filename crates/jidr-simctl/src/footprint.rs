//! What booted simulators really use (D51): the sum of `phys_footprint`
//! (the "Memory" Activity Monitor shows, compressed and swapped pages
//! included) over every process under each simulator's `launchd_sim`, as
//! simslim's `measure` does. One `ps` and one `top` cover every simulator.

use std::collections::HashMap;
use std::process::Stdio;

use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Footprint {
    pub processes: usize,
    pub mb: u64,
}

/// Measures the booted simulators in `udids`; ones without a running
/// `launchd_sim` are left out. Empty off macOS or when `ps` or `top` fail.
pub async fn measure(udids: &[String]) -> HashMap<String, Footprint> {
    if udids.is_empty() || !cfg!(target_os = "macos") {
        return HashMap::new();
    }
    let Some(ps) = output("/bin/ps", &["-axo", "pid,ppid,command"]).await else {
        return HashMap::new();
    };
    let Some(top) = output("/usr/bin/top", &["-l", "1", "-stats", "pid,mem"]).await else {
        return HashMap::new();
    };
    from_output(&ps, &top, udids)
}

async fn output(bin: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The measurement from `ps -axo pid,ppid,command` and `top -l 1 -stats
/// pid,mem` output.
pub fn from_output(ps: &str, top: &str, udids: &[String]) -> HashMap<String, Footprint> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut roots: HashMap<&str, u32> = HashMap::new();
    for line in ps.lines() {
        let mut cols = line.split_whitespace();
        let (Some(Ok(pid)), Some(Ok(ppid))) = (
            cols.next().map(str::parse::<u32>),
            cols.next().map(str::parse::<u32>),
        ) else {
            continue;
        };
        children.entry(ppid).or_default().push(pid);
        let command = cols.collect::<Vec<_>>().join(" ");
        if let Some(udid) = udids.iter().find(|u| is_launchd_sim(&command, u)) {
            roots.entry(udid.as_str()).or_insert(pid);
        }
    }
    let mem: HashMap<u32, u64> = top
        .lines()
        .filter_map(|l| {
            let mut cols = l.split_whitespace();
            let pid = cols.next()?.parse().ok()?;
            Some((pid, jidr_sdk::host::parse_top_mem(cols.next()?)?))
        })
        .collect();
    roots
        .into_iter()
        .map(|(udid, root)| {
            let tree = tree(root, &children);
            let mb = tree.iter().filter_map(|p| mem.get(p)).sum();
            (
                udid.to_string(),
                Footprint {
                    processes: tree.len(),
                    mb,
                },
            )
        })
        .collect()
}

/// `launchd_sim …/Devices/<udid>/data/var/run/launchd_bootstrap.plist`.
fn is_launchd_sim(command: &str, udid: &str) -> bool {
    command.contains(&format!("{udid}/data/var/run/launchd_bootstrap"))
}

/// `root` and every process under it.
fn tree(root: u32, children: &HashMap<u32, Vec<u32>>) -> Vec<u32> {
    let mut seen = vec![root];
    let mut i = 0;
    while let Some(&pid) = seen.get(i) {
        for &c in children.get(&pid).into_iter().flatten() {
            if !seen.contains(&c) {
                seen.push(c);
            }
        }
        i += 1;
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "AB23FDD0-7426-4825-836D-D15A7539267D";
    const B: &str = "7883BE7C-9443-46AF-A2AB-40AB0A0D6FE4";

    #[test]
    fn sums_the_tree_under_each_launchd_sim() {
        let ps = format!(
            "  PID  PPID COMMAND
    1     0 /sbin/launchd
  500     1 launchd_sim /Users/me/Library/Developer/CoreSimulator/Devices/{A}/data/var/run/launchd_bootstrap.plist
  501   500 /Library/Developer/CoreSimulator/Volumes/iOS_23B86/…/SpringBoard
  502   500 /…/backboardd
  503   502 /…/child of backboardd
  600     1 launchd_sim /Users/me/Library/Developer/CoreSimulator/Devices/{B}/data/var/run/launchd_bootstrap.plist
  601   600 /…/SpringBoard
  700     1 /Applications/Other.app/Contents/MacOS/Other
"
        );
        let top = "Processes: 900 total
PID    MEM
503    12M
502    100M+
501    1024K
500    2M
601    3G
600    0B
700    9G
";
        let m = from_output(
            &ps,
            top,
            &[A.to_string(), B.to_string(), "GONE".to_string()],
        );
        assert_eq!(
            m[A],
            Footprint {
                processes: 4,
                mb: 115
            }
        );
        assert_eq!(
            m[B],
            Footprint {
                processes: 2,
                mb: 3072
            }
        );
        assert!(!m.contains_key("GONE"), "not booted");
    }
}
