//! Facts about the host machine: ABI, hypervisor, free disk space, memory.

use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use jidr_core::process::NoConsole;
use jidr_core::{ErrorCode, JidrError, JidrResult, ResultExt};

pub mod process;

/// The system-image ABI that runs natively on this host.
pub fn host_abi() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64-v8a"
    } else {
        "x86_64"
    }
}

/// `host-os` as used in the SDK repository XML.
pub fn host_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "macosx"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

/// `host-arch` as used in the SDK repository XML.
pub fn host_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x64"
    }
}

/// True if hardware virtualization is usable: HVF on macOS, KVM on Linux,
/// and on Windows what `emulator -accel-check` says (the emulator at
/// `emulator`; without one it can't be told, so `false`).
pub fn hypervisor_available(emulator: Option<&Path>) -> bool {
    if cfg!(target_os = "macos") {
        Command::new("sysctl")
            .no_console()
            .args(["-n", "kern.hv_support"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "1")
            .unwrap_or(false)
    } else if cfg!(target_os = "linux") {
        open_kvm().is_ok()
    } else if cfg!(windows) {
        emulator
            .and_then(accel_check)
            .is_some_and(|c| c.accelerator.is_some())
    } else {
        false
    }
}

/// Why the emulator can't use hardware virtualization here and how to fix
/// it: [`kvm_problem`] on Linux, [`whpx_problem`] on Windows, `None` when it
/// works and on macOS.
pub fn hypervisor_problem(emulator: Option<&Path>) -> Option<String> {
    if cfg!(windows) {
        whpx_problem(emulator)
    } else {
        kvm_problem()
    }
}

fn open_kvm() -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
}

/// On Linux, why the emulator can't use KVM and how to fix it; `None` when
/// `/dev/kvm` opens, and always `None` on other hosts.
pub fn kvm_problem() -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    open_kvm().err().map(|e| kvm_advice(e.kind()))
}

/// What to tell the user when `/dev/kvm` fails to open with `kind`.
pub fn kvm_advice(kind: std::io::ErrorKind) -> String {
    match kind {
        std::io::ErrorKind::NotFound => "/dev/kvm doesn't exist: turn on virtualization (Intel VT-x or AMD-V) in the BIOS/UEFI settings, then load the kvm_intel or kvm_amd module (`sudo modprobe kvm_intel`). In a VM or cloud instance, enable nested virtualization".into(),
        std::io::ErrorKind::PermissionDenied => "this user can't open /dev/kvm: add it to the kvm group (`sudo usermod -aG kvm $USER`), then log out and back in".into(),
        other => format!("/dev/kvm can't be opened ({other}): check that KVM works with `emulator -accel-check`"),
    }
}

/// What `emulator -accel-check` said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccelCheck {
    /// The accelerator the emulator can use (`WHPX`, `AEHD`, `KVM`, `HVF`),
    /// `None` when there's none.
    pub accelerator: Option<String>,
    /// The emulator's own words, on one line.
    pub message: String,
}

/// Parses `emulator -accel-check`, which prints the status between
/// `accel:` and `accel` lines, as in Google's emulator docs:
///
/// ```text
/// accel:
/// 0
/// WHPX(10.0.22631) is installed and usable.
/// accel
/// ```
pub fn parse_accel_check(output: &str) -> AccelCheck {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !matches!(*l, "accel:" | "accel") && l.parse::<i64>().is_err())
        .collect();
    let accelerator = lines
        .iter()
        .find(|l| l.contains("is installed and usable"))
        .and_then(|l| l.split(|c: char| c == '(' || c.is_whitespace()).next())
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    AccelCheck {
        accelerator,
        message: lines.join(" "),
    }
}

/// Runs `emulator -accel-check` once per process (it takes about a second)
/// and keeps the answer; `None` when the emulator can't be run. Never call
/// it per device or per listing.
pub fn accel_check(emulator: &Path) -> Option<AccelCheck> {
    static CHECKED: OnceLock<AccelCheck> = OnceLock::new();
    if let Some(c) = CHECKED.get() {
        return Some(c.clone());
    }
    let out = Command::new(emulator)
        .no_console()
        .arg("-accel-check")
        .output()
        .ok()?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Some(CHECKED.get_or_init(|| parse_accel_check(&text)).clone())
}

/// How to turn on the Windows Hypervisor Platform (Jidr never changes
/// Windows settings itself, D54).
pub fn whpx_advice() -> String {
    "turn on \"Windows Hypervisor Platform\" in Windows Features (run `optionalfeatures`), turn on virtualization (Intel VT-x or AMD-V/SVM) in the BIOS/UEFI settings, then restart Windows".into()
}

/// What to tell the user about `check` on Windows; `None` when the emulator
/// can use WHPX.
pub fn whpx_advice_for(check: &AccelCheck) -> Option<String> {
    match check.accelerator.as_deref() {
        Some("AEHD") => Some(format!(
            "the emulator uses AEHD, which Google stops supporting after 2026-12-31: {}",
            whpx_advice()
        )),
        Some(_) => None,
        None => Some(format!(
            "the emulator can't use the Windows Hypervisor Platform ({}): {}",
            check.message,
            whpx_advice()
        )),
    }
}

/// On Windows, why the emulator at `emulator` can't use WHPX and how to fix
/// it; `None` when it can, and always `None` on other hosts.
pub fn whpx_problem(emulator: Option<&Path>) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    match emulator.and_then(accel_check) {
        Some(check) => whpx_advice_for(&check),
        None => Some(format!(
            "Jidr checks the Windows Hypervisor Platform with the emulator, which isn't installed or didn't run (`jidr sdk install`). Meanwhile: {}",
            whpx_advice()
        )),
    }
}

/// A Windows tip, not a check: Defender's exclusions can't be read without
/// administrator rights (D54). `dirs` are Jidr's folders.
pub fn defender_tip(dirs: &[&Path]) -> String {
    let dirs: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    format!(
        "if devices start or install slowly, Microsoft Defender may be scanning every file the emulator writes: add an exclusion for {} in Windows Security > Virus & threat protection > Manage settings > Exclusions",
        dirs.join(" and ")
    )
}

/// The Windows build number (`22631`); `None` on other hosts or when
/// Windows won't say.
pub fn windows_build() -> Option<u32> {
    #[cfg(windows)]
    {
        sysinfo::System::kernel_version().ok()?.trim().parse().ok()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Windows 11 starts at build 22000.
const WINDOWS_11_BUILD: u32 = 22000;

/// A note when `build` is older than Windows 11, which is what Jidr is
/// tested on (D54).
pub fn windows_version_note(build: u32) -> Option<String> {
    (build < WINDOWS_11_BUILD).then(|| {
        format!(
            "this is Windows 10 (build {build}): Jidr is tested on Windows 11; on Windows 10 22H2 it should work but isn't tested"
        )
    })
}

/// Bytes available to this user on the volume holding `path` (or its nearest
/// existing ancestor).
pub fn free_space(path: &Path) -> JidrResult<u64> {
    let existing = path.ancestors().find(|p| p.exists()).ok_or_else(|| {
        JidrError::unexpected(format!("no existing ancestor of {}", path.display()))
    })?;
    fs4::available_space(existing).ctx(
        ErrorCode::Sdk,
        format!("free space of {}", existing.display()),
    )
}

/// Fails with `sdk` if fewer than `needed` bytes are free at `path`.
pub fn ensure_free_space(path: &Path, needed: u64) -> JidrResult<()> {
    let free = free_space(path)?;
    if free < needed {
        return Err(JidrError::sdk(format!(
            "not enough disk space at {}: need {:.1} GB, {:.1} GB free",
            path.display(),
            needed as f64 / 1e9,
            free as f64 / 1e9
        ))
        .with_data(serde_json::json!({"needed": needed, "free": free})));
    }
    Ok(())
}

/// Host RAM in MB (D42 budget).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct HostMemory {
    pub total_mb: u64,
    /// What the OS could hand out now without swapping (free + reclaimable).
    pub available_mb: u64,
}

const MB: u64 = 1024 * 1024;

/// How long a reading is reused where taking one is expensive (Windows starts
/// PowerShell): the app reloads and `pool get` polls far more often.
#[cfg(any(windows, test))]
const MEMORY_KEPT: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(any(windows, test))]
type LastReading = std::sync::Mutex<Option<(std::time::Instant, HostMemory)>>;

/// The last reading while it is younger than [`MEMORY_KEPT`], else a new one
/// from `read`. The lock is held while reading, so callers that come at once
/// share one reading. A failure isn't kept.
#[cfg(any(windows, test))]
fn recent(
    last: &LastReading,
    now: std::time::Instant,
    read: impl FnOnce() -> JidrResult<HostMemory>,
) -> JidrResult<HostMemory> {
    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, memory)) = *last
        && now.saturating_duration_since(at) < MEMORY_KEPT
    {
        return Ok(memory);
    }
    let memory = read()?;
    *last = Some((now, memory));
    Ok(memory)
}

/// Total and available RAM: `sysctl hw.memsize` + `vm_stat` on macOS,
/// `/proc/meminfo` on Linux, `Win32_OperatingSystem` on Windows (the same
/// numbers as `GlobalMemoryStatusEx`, without `unsafe`).
pub fn memory() -> JidrResult<HostMemory> {
    #[cfg(target_os = "macos")]
    {
        let total = command_out("sysctl", &["-n", "hw.memsize"])?;
        let vm = command_out("vm_stat", &[])?;
        parse_macos(&total, &vm)
    }
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo")
            .ctx(ErrorCode::Unexpected, "reading /proc/meminfo")?;
        parse_meminfo(&text)
    }
    #[cfg(windows)]
    {
        static LAST: LastReading = std::sync::Mutex::new(None);
        recent(&LAST, std::time::Instant::now(), || {
            let out = command_out(
                "powershell",
                &[
                    "-NoProfile",
                    "-Command",
                    "$o = Get-CimInstance Win32_OperatingSystem; \"$($o.TotalVisibleMemorySize) $($o.FreePhysicalMemory)\"",
                ],
            )?;
            parse_windows(&out)
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        Err(JidrError::unexpected("host memory is unknown on this OS"))
    }
}

#[cfg(any(target_os = "macos", windows))]
fn command_out(program: &str, args: &[&str]) -> JidrResult<String> {
    let out = Command::new(program)
        .no_console()
        .args(args)
        .output()
        .ctx(ErrorCode::Unexpected, format!("running {program}"))?;
    if !out.status.success() {
        return Err(JidrError::unexpected(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn bad(what: &str) -> JidrError {
    JidrError::unexpected(format!("unreadable {what}"))
}

/// `sysctl -n hw.memsize` (bytes) and `vm_stat` (pages). Available is free +
/// inactive + speculative + purgeable pages, as Activity Monitor counts it.
pub fn parse_macos(memsize: &str, vm_stat: &str) -> JidrResult<HostMemory> {
    let total: u64 = memsize.trim().parse().map_err(|_| bad("hw.memsize"))?;
    let page: u64 = vm_stat
        .lines()
        .next()
        .and_then(|l| l.split("page size of ").nth(1))
        .and_then(|r| r.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| bad("vm_stat page size"))?;
    let pages = |key: &str| -> u64 {
        vm_stat
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|r| r.trim().trim_end_matches('.').parse().ok())
            .unwrap_or(0)
    };
    let free = [
        "Pages free:",
        "Pages inactive:",
        "Pages speculative:",
        "Pages purgeable:",
    ]
    .iter()
    .map(|k| pages(k))
    .sum::<u64>();
    Ok(HostMemory {
        total_mb: total / MB,
        available_mb: (free * page / MB).min(total / MB),
    })
}

/// `/proc/meminfo` (kB).
pub fn parse_meminfo(text: &str) -> JidrResult<HostMemory> {
    let kb = |key: &str| -> Option<u64> {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|r| r.trim().trim_end_matches("kB").trim().parse().ok())
    };
    let total = kb("MemTotal:").ok_or_else(|| bad("MemTotal"))?;
    let available = kb("MemAvailable:")
        .or_else(|| Some(kb("MemFree:")? + kb("Cached:").unwrap_or(0)))
        .ok_or_else(|| bad("MemAvailable"))?;
    Ok(HostMemory {
        total_mb: total / 1024,
        available_mb: available / 1024,
    })
}

/// `"<TotalVisibleMemorySize> <FreePhysicalMemory>"` (kB).
pub fn parse_windows(text: &str) -> JidrResult<HostMemory> {
    let mut n = text
        .split_whitespace()
        .map(|v| v.parse::<u64>().map_err(|_| bad("Win32_OperatingSystem")));
    let total = n.next().ok_or_else(|| bad("Win32_OperatingSystem"))??;
    let free = n.next().ok_or_else(|| bad("Win32_OperatingSystem"))??;
    Ok(HostMemory {
        total_mb: total / 1024,
        available_mb: free / 1024,
    })
}

/// The total of `footprint --vmObjectDirty --noCategories -f bytes` in MB: its summary line for
/// several processes, else the one process's own line.
pub fn parse_footprint(text: &str) -> Option<u64> {
    let bytes = |l: &str| -> Option<u64> {
        let (_, v) = l.split_once("Footprint: ")?;
        v.split_whitespace().next()?.parse().ok()
    };
    let total = text
        .lines()
        .find(|l| l.starts_with("Summary Footprint:"))
        .or_else(|| text.lines().find(|l| l.contains(" Footprint: ")))?;
    let mb = (bytes(total)? as f64 / (1024.0 * 1024.0)).round() as u64;
    (mb > 0).then_some(mb)
}

/// `top`'s MEM column (`4643M`, `812K+`, `2G-`) in MB.
pub fn parse_top_mem(v: &str) -> Option<u64> {
    let v = v.trim_end_matches(['+', '-']);
    let (num, unit) = v.split_at(v.find(|c: char| !c.is_ascii_digit() && c != '.')?);
    let n: f64 = num.parse().ok()?;
    let mb = match unit {
        "B" => n / (1024.0 * 1024.0),
        "K" => n / 1024.0,
        "M" => n,
        "G" => n * 1024.0,
        "T" => n * 1024.0 * 1024.0,
        _ => return None,
    };
    Some(mb.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VM_STAT: &str = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                                     4495.
Pages active:                                 167909.
Pages inactive:                               152642.
Pages speculative:                             13916.
Pages throttled:                                   0.
Pages wired down:                             233989.
Pages purgeable:                                   8.
\"Translation faults\":                     2844410524.
";

    #[test]
    fn a_memory_reading_is_reused_for_a_few_seconds() {
        let last = LastReading::default();
        let start = std::time::Instant::now();
        let at = |s| start + std::time::Duration::from_secs(s);
        let read = |total_mb| {
            move || {
                Ok(HostMemory {
                    total_mb,
                    available_mb: 1,
                })
            }
        };
        let fail = || Err(JidrError::unexpected("no"));
        assert!(recent(&last, at(0), fail).is_err(), "not kept");
        assert_eq!(recent(&last, at(0), read(1)).unwrap().total_mb, 1);
        assert_eq!(recent(&last, at(4), read(2)).unwrap().total_mb, 1);
        assert_eq!(recent(&last, at(5), read(3)).unwrap().total_mb, 3);
    }

    #[test]
    fn host_memory_parsers() {
        let m = parse_macos("17179869184\n", VM_STAT).unwrap();
        assert_eq!(m.total_mb, 16384);
        // (4495 + 152642 + 13916 + 8) pages × 16 KiB.
        assert_eq!(m.available_mb, 2672);
        assert!(parse_macos("x", VM_STAT).is_err());
        assert!(parse_macos("1", "no header").is_err());

        let l = parse_meminfo(
            "MemTotal:       16314020 kB\nMemFree:          812344 kB\nMemAvailable:    9876544 kB\n",
        )
        .unwrap();
        assert_eq!((l.total_mb, l.available_mb), (15931, 9645));
        let old = parse_meminfo("MemTotal: 2048000 kB\nMemFree: 1024000 kB\nCached: 512000 kB\n")
            .unwrap();
        assert_eq!(old.available_mb, 1500, "kernels without MemAvailable");
        assert!(parse_meminfo("").is_err());

        let w = parse_windows("16658228 8123456\r\n").unwrap();
        assert_eq!((w.total_mb, w.available_mb), (16267, 7933));
        assert!(parse_windows("16658228").is_err());
    }

    #[test]
    fn top_mem_units() {
        assert_eq!(parse_top_mem("4643M"), Some(4643));
        assert_eq!(parse_top_mem("812K+"), Some(1));
        assert_eq!(parse_top_mem("2G-"), Some(2048));
        assert_eq!(parse_top_mem("1.5G"), Some(1536));
        assert_eq!(parse_top_mem("-"), None);
        assert_eq!(parse_top_mem("12"), None);
    }

    #[test]
    fn footprint_output() {
        // Two processes, as macOS 27.3 prints them (rules shortened).
        let two = "\
====
emulator [57327]: 64-bit    Footprint: 10485760 B (16384 bytes per page)
====

Auxiliary data:
    phys_footprint: 11010048 B
    phys_footprint_peak: 11421423 B

====
qemu-system-aarch64-headless [57328]: 64-bit    Footprint: 3959422976 B (16384 bytes per page)
====

Auxiliary data:
    phys_footprint: 8246001664 B
    phys_footprint_peak: 8247050240 B

====
Summary Footprint: 3969908736 B
====
";
        assert_eq!(
            parse_footprint(two),
            Some(3786),
            "the total, not phys_footprint's 7.7 GB"
        );
        let one = "qemu [7]: 64-bit    Footprint: 2628780032 B (16384 bytes per page)\n";
        assert_eq!(parse_footprint(one), Some(2507));
        assert_eq!(parse_footprint(""), None, "no such process");
        assert_eq!(parse_footprint("qemu [7]: 64-bit    Footprint: 0 B"), None);
    }

    #[test]
    fn host_memory_probe_works_here() {
        let m = memory().unwrap();
        assert!(m.total_mb >= 1024, "{m:?}");
        assert!(m.available_mb <= m.total_mb, "{m:?}");
        assert!(
            process::footprint_mb(std::process::id()).is_some(),
            "our own footprint"
        );
    }

    #[test]
    fn abi_matches_arch() {
        #[cfg(target_arch = "aarch64")]
        assert_eq!((host_abi(), host_arch()), ("arm64-v8a", "aarch64"));
        #[cfg(target_arch = "x86_64")]
        assert_eq!((host_abi(), host_arch()), ("x86_64", "x64"));
    }

    #[test]
    fn kvm_advice_names_the_fix() {
        use std::io::ErrorKind;
        assert!(kvm_advice(ErrorKind::NotFound).contains("BIOS"));
        assert!(kvm_advice(ErrorKind::PermissionDenied).contains("usermod -aG kvm"));
        assert!(kvm_advice(ErrorKind::Other).contains("-accel-check"));
        if !cfg!(target_os = "linux") {
            assert_eq!(kvm_problem(), None);
        }
    }

    #[test]
    fn accel_check_lines() {
        let whpx =
            parse_accel_check("accel:\n0\nWHPX(10.0.22631) is installed and usable.\naccel\n");
        assert_eq!(whpx.accelerator.as_deref(), Some("WHPX"));
        assert_eq!(whpx.message, "WHPX(10.0.22631) is installed and usable.");
        assert_eq!(whpx_advice_for(&whpx), None);

        let aehd = parse_accel_check(
            "accel:\r\n0\r\nAEHD (version 2.2) is installed and usable.\r\naccel\r\n",
        );
        assert_eq!(aehd.accelerator.as_deref(), Some("AEHD"));
        assert!(whpx_advice_for(&aehd).unwrap().contains("2026-12-31"));

        let kvm =
            parse_accel_check("accel:\n0\nKVM (version 12) is installed and usable.\naccel\n");
        assert_eq!(kvm.accelerator.as_deref(), Some("KVM"));

        // Illustrative: the emulator's failure wording varies; the parser
        // only needs it not to say "is installed and usable".
        let off = parse_accel_check(
            "accel:\n7\nWindows Hypervisor Platform (WHPX) is not installed or not enabled.\naccel\n",
        );
        assert_eq!(off.accelerator, None);
        let advice = whpx_advice_for(&off).unwrap();
        assert!(
            advice.contains("is not installed or not enabled"),
            "{advice}"
        );
        assert!(advice.contains("Windows Hypervisor Platform"), "{advice}");

        assert_eq!(parse_accel_check("").accelerator, None);
    }

    #[test]
    fn whpx_advice_names_the_fix() {
        let a = whpx_advice();
        assert!(a.contains("\"Windows Hypervisor Platform\""), "{a}");
        assert!(a.contains("BIOS/UEFI"), "{a}");
        assert!(a.contains("restart"), "{a}");
        let tip = defender_tip(&[Path::new("C:/Jidr/data"), Path::new("C:/Jidr/cache")]);
        assert!(tip.contains("Exclusions"), "{tip}");
        assert!(tip.contains("C:/Jidr/data and C:/Jidr/cache"), "{tip}");
        assert!(windows_version_note(19045).unwrap().contains("Windows 10"));
        assert_eq!(windows_version_note(22631), None);
        if !cfg!(windows) {
            assert_eq!(windows_build(), None);
        }
        if !cfg!(windows) {
            assert_eq!(whpx_problem(None), None);
            assert_eq!(hypervisor_problem(None), kvm_problem());
        }
    }

    #[test]
    fn free_space_uses_existing_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("a/b/c");
        assert!(free_space(&missing).unwrap() > 0);
        let err = ensure_free_space(&missing, u64::MAX).unwrap_err();
        assert_eq!(err.code, ErrorCode::Sdk);
    }
}
