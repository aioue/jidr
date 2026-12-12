//! `cargo xtask release`: the macOS release artifacts (Phases 12a and 12b),
//! or, on x86_64 Linux, the tarball, the AppImage and the `.deb` (#50, D55,
//! see [`run_linux`]), or, on x86_64 Windows, the CLI zip and the per-user
//! MSI (#50, D54, see [`run_windows`]).
//!
//! Builds `jidr` and `jidr-gui` in release mode and the arm64 on-device
//! helper (`cargo xtask helper`, ADR-0003) and the fingerprint scenario
//! injector (`cargo xtask fingerprint-dex`, D52), assembles `Jidr.app`, packs
//! `Jidr-<version>-arm64.dmg`, mounts it to prove it opens, packs the MCP
//! bundle `jidr-mcp-<version>-darwin-arm64.mcpb` (the signed `jidr` plus
//! `packaging/mcp/manifest.json`) and writes `SHA256SUMS.txt`. With `--scan` it fails if the bundle or the DMG contains
//! anything Jidr must never ship: Google SDK binaries, system images or
//! Magisk (NOTICE, clean-room rules).
//!
//! Only system tools are used (`codesign`, `hdiutil`, `plutil`, `shasum`,
//! `notarytool`), so xtask needs no new dependencies. With
//! `JIDR_SIGNING_IDENTITY` set, the app gets a hardened-runtime Developer ID
//! signature and the DMG is signed, notarized and stapled by
//! `packaging/macos/sign.sh` (which also needs an App Store Connect API key:
//! `NOTARY_KEY_PATH`, `NOTARY_KEY_ID`, `NOTARY_ISSUER_ID`). Without it, or with
//! `--dry-run`, the build is ad-hoc
//! signed and CI gets a warning (D32).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::{cargo, workspace_root};

const USAGE: &str = "\
usage: cargo xtask release [--dry-run] [--scan] [--out <dir>] [--helper <path>] [--dex <path>]
                           [--msi-version <version>]

  --dry-run              build and package locally; never sign, even if secrets exist
  --scan                 fail if the artifacts contain Google SDK binaries, system images or Magisk
  --out DIR              output directory (default: <target>/release-artifacts)
  --helper PATH          the x86_64 on-device helper to ship instead of building it (Windows only)
  --dex PATH             the fingerprint injector to ship instead of building it (Windows only)
  --msi-version VERSION  the MSI's version instead of the workspace's, e.g. a lower one to
                         test upgrades (Windows only)";

/// Env var with the Developer ID identity, e.g.
/// `Developer ID Application: Name (TEAMID)` (Phase 12b).
const SIGNING_IDENTITY_ENV: &str = "JIDR_SIGNING_IDENTITY";

#[derive(Debug, Default, PartialEq)]
struct Options {
    dry_run: bool,
    scan: bool,
    out: Option<PathBuf>,
    helper: Option<PathBuf>,
    dex: Option<PathBuf>,
    msi_version: Option<String>,
    help: bool,
}

fn parse_args(args: &[String]) -> Result<Options> {
    let mut opts = Options::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--dry-run" => opts.dry_run = true,
            "--scan" => opts.scan = true,
            "--out" => {
                let dir = it.next().context("--out needs a directory")?;
                opts.out = Some(PathBuf::from(dir));
            }
            "--helper" => {
                let path = it.next().context("--helper needs a path")?;
                opts.helper = Some(PathBuf::from(path));
            }
            "--dex" => {
                let path = it.next().context("--dex needs a path")?;
                opts.dex = Some(PathBuf::from(path));
            }
            "--msi-version" => {
                let version = it.next().context("--msi-version needs a version")?;
                opts.msi_version = Some(version.clone());
            }
            "-h" | "--help" => opts.help = true,
            other => bail!("unknown argument `{other}`\n{USAGE}"),
        }
    }
    Ok(opts)
}

/// `--helper`, `--dex` and `--msi-version` only feed the Windows zip and
/// MSI; elsewhere they would be ignored without a word, so they are an error.
fn windows_only_options(opts: &Options, windows: bool) -> Result<()> {
    if !windows {
        for (option, set) in [
            ("--helper", opts.helper.is_some()),
            ("--dex", opts.dex.is_some()),
            ("--msi-version", opts.msi_version.is_some()),
        ] {
            if set {
                bail!("{option} is for the Windows zip and MSI only (Windows only)");
            }
        }
    }
    Ok(())
}

/// The release clears `out` before assembling, so a prebuilt file inside it
/// would be gone by then.
fn refuse_inside_out(out: &Path, prebuilt: Option<&Path>, option: &str) -> Result<()> {
    match prebuilt {
        Some(path) if path.starts_with(out) => bail!(
            "{option}: {} is inside --out {}, which is cleared first; put it elsewhere",
            path.display(),
            out.display()
        ),
        _ => Ok(()),
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let opts = parse_args(args)?;
    if opts.help {
        println!("{USAGE}");
        return Ok(());
    }
    let windows = cfg!(windows) && cfg!(target_arch = "x86_64");
    windows_only_options(&opts, windows)?;
    if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
        return run_linux(&opts);
    }
    if windows {
        return run_windows(&opts);
    }
    if !cfg!(target_os = "macos") {
        bail!(
            "release builds the macOS app and DMG on macOS, the Linux packages on x86_64 Linux, or the zip on x86_64 Windows (D15, D54, D55)"
        );
    }
    let root = workspace_root();
    let version = workspace_version()?;
    let target = target_dir(&root);
    let out = opts
        .out
        .clone()
        .map(|o| if o.is_absolute() { o } else { root.join(o) })
        .unwrap_or_else(|| target.join("release-artifacts"));
    println!("xtask: release {version} → {}", out.display());

    crate::run(
        &cargo(),
        &[
            "build",
            "--release",
            "--locked",
            "-p",
            "jidr",
            "-p",
            "jidr-gui",
        ],
    )?;
    let bin = target.join("release");
    // Apple Silicon Macs run arm64 guests only (D15), so only that helper ships.
    let helper = crate::helper::build(&[SHIPPED_HELPER])?
        .into_iter()
        .next()
        .map(|(_, path)| path)
        .context("the helper build returned nothing")?;
    let dex = crate::fingerprint_dex::build()?;

    if out.exists() {
        std::fs::remove_dir_all(&out).with_context(|| format!("clearing {}", out.display()))?;
    }
    let staging = out.join("staging");
    let app = staging.join("Jidr.app");
    assemble_app(&root, &bin, &helper, &dex, &app, &version)?;
    let identity = std::env::var(SIGNING_IDENTITY_ENV).ok();
    let signing = signing_mode(identity.as_deref(), opts.dry_run);
    let sign_script = root.join("packaging/macos/sign.sh");
    sign(&app, &signing, &sign_script)?;
    // The bundle reuses the signed CLI; the DMG's notarization covers it.
    let mcpb_name = format!("jidr-mcp-{version}-darwin-arm64.mcpb");
    let mcpb_dir = out.join("mcpb");
    pack_mcpb(
        &root,
        &app.join("Contents/Helpers/jidr"),
        &helper,
        &dex,
        &mcpb_dir,
        &out.join(&mcpb_name),
        &version,
    )?;
    symlink("/Applications", &staging.join("Applications"))
        .context("linking /Applications into the DMG")?;

    let dmg_name = format!("Jidr-{version}-arm64.dmg");
    let dmg = out.join(&dmg_name);
    let (volname, srcfolder, dmg_path) = (
        format!("Jidr {version}"),
        path_str(&staging)?,
        path_str(&dmg)?,
    );
    // `hdiutil create` sometimes fails with "Resource busy" on GitHub's macOS
    // runners (v0.3.0's release did), while something briefly holds the new
    // image. It succeeds when run again.
    retry(3, std::time::Duration::from_secs(10), || {
        tool(
            "hdiutil",
            &[
                "create",
                "-volname",
                &volname,
                "-srcfolder",
                &srcfolder,
                "-fs",
                "APFS",
                "-format",
                "UDZO",
                "-ov",
                &dmg_path,
            ],
        )
    })?;
    if signing == Signing::DeveloperId {
        // Sign, notarize and staple before the checksum is taken.
        tool("bash", &[&path_str(&sign_script)?, "dmg", &path_str(&dmg)?])?;
    }

    let mut findings = Vec::new();
    if opts.scan {
        findings.extend(scan_tree(&app)?);
        findings.extend(scan_tree(&mcpb_dir)?);
    }
    findings.extend(check_dmg(&dmg, &out.join("mnt"), opts.scan)?);
    std::fs::remove_dir_all(&staging).ok();
    std::fs::remove_dir_all(&mcpb_dir).ok();

    let sums = tool_output("shasum", &["-a", "256", &dmg_name, &mcpb_name], &out)?;
    std::fs::write(out.join("SHA256SUMS.txt"), &sums)?;
    std::fs::write(out.join("VERSION"), format!("{version}\n"))?;
    print!("{sums}");

    if !findings.is_empty() {
        for f in &findings {
            println!("xtask: scan: {}: {}", f.path.display(), f.reason);
        }
        bail!(
            "{} forbidden file(s) in the release artifacts (Google SDK, system images or Magisk)",
            findings.len()
        );
    }
    if opts.scan {
        println!("xtask: scan ok: no Google SDK binaries, system images or Magisk");
    }
    println!("xtask: release ok: {}", dmg.display());
    Ok(())
}

/// The Rust target the Linux tarball is built for and named after.
const LINUX_TRIPLE: &str = "x86_64-unknown-linux-gnu";

/// The on-device helper the Linux packages ship: x86_64 hosts run x86_64
/// guests (ADR-0003).
const LINUX_HELPER: &str = "x86_64";

/// The app's ID: the `.desktop` file's and the icons' name, and the
/// window's Wayland app ID and X11 class (like `CFBundleIdentifier`).
const LINUX_APP_ID: &str = "ly.jidr.Jidr";

/// Icon sizes in `apps/jidr-gui/assets/linux/<size>.png`.
const LINUX_ICON_SIZES: [u32; 7] = [16, 32, 48, 64, 128, 256, 512];

/// Where the `.deb` and the AppImage keep Jidr's binaries: `jidr-gui` finds
/// `jidr` next to it and the daemon finds `helper/` next to itself.
const LINUX_LIB: &str = "usr/lib/jidr";

/// The Linux release (#50, D49, D55): `jidr` (CLI, daemon and MCP),
/// `jidr-gui` (the desktop app), the x86_64 on-device helper, the
/// fingerprint scenario injector, a `.desktop` file, icons and the licences,
/// packed three ways:
///
/// - `jidr-<version>-x86_64-unknown-linux-gnu.tar.gz`;
/// - `jidr_<version>_amd64.deb` (`dpkg-deb`; binaries in `/usr/lib/jidr`,
///   linked from `/usr/bin`);
/// - `Jidr-<version>-x86_64.AppImage`, when `APPIMAGETOOL` (and
///   `APPIMAGE_RUNTIME`) name the pinned tools from
///   `packaging/linux/appimage-tools.sh`; skipped with a note otherwise.
///
/// Each gets a `.sha256`, and `SHA256SUMS.txt` lists them all. No MCP bundle.
/// `--dry-run` changes nothing here: nothing is signed on Linux.
fn run_linux(opts: &Options) -> Result<()> {
    let root = workspace_root();
    let version = workspace_version()?;
    let target = target_dir(&root);
    let out = opts
        .out
        .clone()
        .map(|o| if o.is_absolute() { o } else { root.join(o) })
        .unwrap_or_else(|| target.join("release-artifacts"));
    println!("xtask: release {version} (Linux) → {}", out.display());

    crate::run(
        &cargo(),
        &[
            "build",
            "--release",
            "--locked",
            "-p",
            "jidr",
            "-p",
            "jidr-gui",
        ],
    )?;
    let bin = target.join("release");
    let helper = crate::helper::build(&[LINUX_HELPER])?
        .into_iter()
        .next()
        .map(|(_, path)| path)
        .context("the helper build returned nothing")?;
    let dex = crate::fingerprint_dex::build()?;

    if out.exists() {
        std::fs::remove_dir_all(&out).with_context(|| format!("clearing {}", out.display()))?;
    }
    let staging = out.join("staging");
    let mut findings = Vec::new();
    let mut artifacts = Vec::new();

    // Tarball.
    let name = format!("jidr-{version}-{LINUX_TRIPLE}");
    let dir = staging.join(&name);
    assemble_linux(&root, &bin, &helper, &dex, &dir)?;
    if opts.scan {
        findings.extend(scan_linux(&dir, &["jidr", "jidr-gui"])?);
    }
    let tarball = format!("{name}.tar.gz");
    tool_output(
        "tar",
        &[
            "--owner=0",
            "--group=0",
            "--numeric-owner",
            "-czf",
            &tarball,
            "-C",
            &path_str(&staging)?,
            &name,
        ],
        &out,
    )?;
    artifacts.push(tarball);

    // .deb.
    let deb_root = staging.join("deb");
    assemble_deb(&root, &bin, &helper, &dex, &deb_root, &version)?;
    if opts.scan {
        findings.extend(scan_linux(&deb_root, &LINUX_OWN_ELVES)?);
    }
    let deb = format!("jidr_{version}_amd64.deb");
    tool_output(
        "dpkg-deb",
        &[
            "--root-owner-group",
            "-Zxz",
            "--build",
            &path_str(&deb_root)?,
            &deb,
        ],
        &out,
    )?;
    artifacts.push(deb);

    // AppImage.
    match std::env::var_os("APPIMAGETOOL") {
        Some(appimagetool) => {
            let appdir = staging.join("Jidr.AppDir");
            assemble_appdir(&root, &bin, &helper, &dex, &appdir, &version)?;
            if opts.scan {
                findings.extend(scan_linux(&appdir, &LINUX_OWN_ELVES)?);
            }
            let image = format!("Jidr-{version}-x86_64.AppImage");
            let mut cmd = Command::new(&appimagetool);
            // appimagetool is an AppImage itself; runners have no FUSE.
            cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1")
                .env("ARCH", "x86_64")
                .current_dir(&out);
            if let Some(runtime) = std::env::var_os("APPIMAGE_RUNTIME") {
                cmd.arg("--runtime-file").arg(runtime);
            }
            let status = cmd
                .arg("--no-appstream")
                .arg(&appdir)
                .arg(&image)
                .status()
                .context("running appimagetool")?;
            if !status.success() {
                bail!("appimagetool failed ({status})");
            }
            artifacts.push(image);
        }
        None => println!(
            "xtask: no APPIMAGETOOL: skipping the AppImage (packaging/linux/appimage-tools.sh fetches it)"
        ),
    }
    std::fs::remove_dir_all(&staging).ok();

    let mut sums = String::new();
    for a in &artifacts {
        let sum = tool_output("sha256sum", &[a], &out)?;
        std::fs::write(out.join(format!("{a}.sha256")), &sum)?;
        sums.push_str(&sum);
    }
    std::fs::write(out.join("SHA256SUMS.txt"), &sums)?;
    std::fs::write(out.join("VERSION"), format!("{version}\n"))?;
    print!("{sums}");

    if !findings.is_empty() {
        for f in &findings {
            println!("xtask: scan: {}: {}", f.path.display(), f.reason);
        }
        bail!(
            "{} forbidden file(s) in the Linux packages (Google SDK, system images or Magisk)",
            findings.len()
        );
    }
    if opts.scan {
        println!("xtask: scan ok: no Google SDK binaries, system images or Magisk");
    }
    println!("xtask: release ok: {}", artifacts.join(", "));
    Ok(())
}

/// Jidr's own ELFs in the `.deb` and the AppDir.
const LINUX_OWN_ELVES: [&str; 2] = ["usr/lib/jidr/jidr", "usr/lib/jidr/jidr-gui"];

/// The `.desktop` file and hicolor icons under `share` (`share/applications`,
/// `share/icons/hicolor/<n>x<n>/apps`).
fn linux_desktop_files(root: &Path, share: &Path) -> Result<()> {
    copy(
        &root.join(format!("packaging/linux/{LINUX_APP_ID}.desktop")),
        &share.join(format!("applications/{LINUX_APP_ID}.desktop")),
    )?;
    for n in LINUX_ICON_SIZES {
        copy(
            &root.join(format!("apps/jidr-gui/assets/linux/{n}.png")),
            &share.join(format!("icons/hicolor/{n}x{n}/apps/{LINUX_APP_ID}.png")),
        )?;
    }
    Ok(())
}

/// `jidr`, `jidr-gui`, and `helper/x86_64/jidr-helper` and
/// `helper/jidr-fingerprint.dex` next to them (where the daemon looks,
/// `jidr_helper::host::search_dirs`) in `dir`.
fn linux_binaries(bin: &Path, helper: &Path, dex: &Path, dir: &Path) -> Result<()> {
    copy(&bin.join("jidr"), &dir.join("jidr"))?;
    copy(&bin.join("jidr-gui"), &dir.join("jidr-gui"))?;
    copy(helper, &dir.join(helper_path(LINUX_HELPER)))?;
    copy(dex, &dir.join(dex_path()))
}

fn linux_licences(root: &Path, dir: &Path) -> Result<()> {
    for (from, name) in [
        ("LICENSE-APACHE", "LICENSE-APACHE"),
        ("apps/jidr-gui/LICENSE-GPL", "LICENSE-GPL"),
        ("NOTICE", "NOTICE"),
    ] {
        copy(&root.join(from), &dir.join(name))?;
    }
    Ok(())
}

/// The tarball's folder: the binaries and the licences at the top, the
/// `.desktop` file and icons in `share/` (ready for `~/.local/share`).
fn assemble_linux(root: &Path, bin: &Path, helper: &Path, dex: &Path, dir: &Path) -> Result<()> {
    linux_binaries(bin, helper, dex, dir)?;
    linux_licences(root, dir)?;
    linux_desktop_files(root, &dir.join("share"))
}

/// The Rust target the Windows zip is built for and named after.
const WINDOWS_TRIPLE: &str = "x86_64-pc-windows-msvc";

/// The PEs the Windows zip and the MSI may hold, relative to their folder.
/// The zip has only the CLI; the MSI has the app too.
const WINDOWS_OWN_PES: [&str; 2] = ["jidr.exe", "jidr-gui.exe"];

/// The WiX v3 source of the MSI (D54), relative to the workspace.
const MSI_SOURCE: &str = "packaging/windows/main.wxs";

/// What the MSI installs, relative to its install folder
/// (`%LOCALAPPDATA%\Programs\Jidr`): the app, the CLI, the helper folder the
/// daemon looks for next to `jidr.exe` (`jidr_helper::host::search_dirs`)
/// and the licences (the app is GPL-3.0-only, D18). [`MSI_SOURCE`] names
/// each.
const MSI_FILES: [&str; 7] = [
    "jidr.exe",
    "jidr-gui.exe",
    "helper/x86_64/jidr-helper",
    "helper/jidr-fingerprint.dex",
    "LICENSE-APACHE",
    "LICENSE-GPL",
    "NOTICE",
];

/// The Windows release (#50, D54), unsigned, from one release build of
/// `jidr` and `jidr-gui`:
///
/// - `jidr-<version>-x86_64-pc-windows-msvc.zip`, the portable CLI:
///   `jidr.exe` (CLI, daemon and MCP), the x86_64 on-device helper, the
///   fingerprint scenario injector, the licences and a `README.txt`;
/// - `jidr-<msi version>-x86_64.msi`, the per-user installer with the app
///   too ([`MSI_SOURCE`], [`MSI_FILES`]), built with WiX v3.14's `candle`
///   and `light` and checked through an administrative extract.
///
/// Each gets a `.sha256`, and `SHA256SUMS.txt` lists both.
///
/// The helper and the injector are Linux and Android builds: CI passes the
/// Linux job's files with `--helper` and `--dex`; without them they are
/// built here, which a Windows host may not manage. `--msi-version` builds
/// the MSI with another version (CI's upgrade test installs a lower one
/// first); the zip and the binaries keep the workspace's.
fn run_windows(opts: &Options) -> Result<()> {
    let root = workspace_root();
    let helper = prebuilt(&root, opts.helper.as_deref(), "--helper")?;
    let dex = prebuilt(&root, opts.dex.as_deref(), "--dex")?;
    let version = workspace_version()?;
    let msi_version = msi_version(opts.msi_version.as_deref().unwrap_or(&version))?;
    let (wix, path) = (std::env::var_os("WIX"), std::env::var_os("PATH"));
    let candle = wix_tool("candle.exe", wix.as_deref(), path.as_deref())?;
    let light = wix_tool("light.exe", wix.as_deref(), path.as_deref())?;
    let target = target_dir(&root);
    let out = opts
        .out
        .clone()
        .map(|o| if o.is_absolute() { o } else { root.join(o) })
        .unwrap_or_else(|| target.join("release-artifacts"));
    refuse_inside_out(&out, helper.as_deref(), "--helper")?;
    refuse_inside_out(&out, dex.as_deref(), "--dex")?;
    println!("xtask: release {version} (Windows) → {}", out.display());

    crate::run(
        &cargo(),
        &[
            "build",
            "--release",
            "--locked",
            "-p",
            "jidr",
            "-p",
            "jidr-gui",
        ],
    )?;
    let bin = target.join("release");
    let helper = match helper {
        Some(path) => path,
        None => crate::helper::build(&[LINUX_HELPER])?
            .into_iter()
            .next()
            .map(|(_, path)| path)
            .context("the helper build returned nothing")?,
    };
    let dex = match dex {
        Some(path) => path,
        None => crate::fingerprint_dex::build()?,
    };

    if out.exists() {
        std::fs::remove_dir_all(&out).with_context(|| format!("clearing {}", out.display()))?;
    }
    let staging = out.join("staging");
    let mut findings = Vec::new();

    // Zip.
    let name = format!("jidr-{version}-{WINDOWS_TRIPLE}");
    let dir = staging.join(&name);
    assemble_windows(&root, &bin, &helper, &dex, &dir, &version)?;
    if opts.scan {
        findings.extend(scan_windows(&dir)?);
    }
    let zip = format!("{name}.zip");
    zip_tree(&dir, &name, &out.join(&zip))?;

    // MSI.
    let msi = msi_name(&msi_version);
    let wixobj = staging.join("main.wixobj");
    let inputs = WixInputs {
        version: &msi_version,
        bin: &bin,
        helper: &helper,
        dex: &dex,
        root: &root,
    };
    run_args(
        &candle,
        &candle_args(&inputs, &root.join(MSI_SOURCE), &wixobj)?,
    )?;
    run_args(&light, &light_args(&wixobj, &out.join(&msi))?)?;
    let extract = staging.join("msi");
    msi_admin_extract(&out.join(&msi), &extract, &staging.join("msi-admin.log"))?;
    let folder = msi_install_folder(&extract)?;
    let missing = missing_msi_files(&folder);
    if !missing.is_empty() {
        bail!(
            "{msi} lacks {} (extracted to {})",
            missing.join(", "),
            folder.display()
        );
    }
    if opts.scan {
        findings.extend(scan_msi_extract(&extract, &folder)?);
    }
    std::fs::remove_dir_all(&staging).ok();

    let mut sums = String::new();
    for artifact in [&zip, &msi] {
        let sum = sha256_line(&out.join(artifact), artifact)?;
        std::fs::write(out.join(format!("{artifact}.sha256")), &sum)?;
        sums.push_str(&sum);
    }
    std::fs::write(out.join("SHA256SUMS.txt"), &sums)?;
    std::fs::write(out.join("VERSION"), format!("{version}\n"))?;
    print!("{sums}");

    if !findings.is_empty() {
        for f in &findings {
            println!("xtask: scan: {}: {}", f.path.display(), f.reason);
        }
        bail!(
            "{} forbidden file(s) in the Windows zip or MSI (Google SDK, system images or Magisk)",
            findings.len()
        );
    }
    if opts.scan {
        println!("xtask: scan ok: no Google SDK binaries, system images or Magisk");
    }
    println!("xtask: release ok: {zip}, {msi}");
    Ok(())
}

/// A file given with `option` (`--helper`, `--dex`), relative to the
/// workspace when not absolute; an error naming the option when it's missing.
fn prebuilt(root: &Path, path: Option<&Path>, option: &str) -> Result<Option<PathBuf>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    if !path.is_file() {
        bail!("{option}: {} is not a file", path.display());
    }
    Ok(Some(path))
}

/// The zip's folder: `jidr.exe`, `helper/x86_64/jidr-helper` and
/// `helper/jidr-fingerprint.dex` next to it (where the daemon looks,
/// `jidr_helper::host::search_dirs`), the licences and `README.txt`. There
/// is no GUI (it comes with the MSI), so no `LICENSE-GPL`.
fn assemble_windows(
    root: &Path,
    bin: &Path,
    helper: &Path,
    dex: &Path,
    dir: &Path,
    version: &str,
) -> Result<()> {
    copy(&bin.join("jidr.exe"), &dir.join("jidr.exe"))?;
    copy(helper, &dir.join(helper_path(LINUX_HELPER)))?;
    copy(dex, &dir.join(dex_path()))?;
    for name in ["LICENSE-APACHE", "NOTICE"] {
        copy(&root.join(name), &dir.join(name))?;
    }
    std::fs::write(dir.join("README.txt"), windows_readme(version))?;
    Ok(())
}

fn windows_readme(version: &str) -> String {
    let msi = msi_name(version);
    format!(
        "Jidr {version} for Windows: the command line\r\n\
         \r\n\
         jidr.exe is the command line, the daemon and the MCP server. For the\r\n\
         desktop app, install {msi} from the same release instead:\r\n\
         it has the app and jidr.exe and puts jidr on your PATH, without admin\r\n\
         rights. Both are unsigned, so Windows SmartScreen may warn the first\r\n\
         time; check them against SHA256SUMS.txt.\r\n\
         \r\n\
         Install: unzip this folder anywhere and put it on your PATH, then run\r\n\
         `jidr doctor`.\r\n\
         \r\n\
         Requirements: Windows 11 on x64 with Windows Hypervisor Platform turned on\r\n\
         (Windows Features) and virtualization turned on in the BIOS/UEFI. Phones\r\n\
         over USB also need the maker's USB driver.\r\n\
         \r\n\
         Jidr downloads the Android emulator and system images from Google on first\r\n\
         use, after you accept Google's licence. https://jidr.ly\r\n"
    )
}

/// [`scan_linux`] for the Windows zip's folder: `jidr.exe` and
/// `jidr-gui.exe` are the only PEs let through, and only at its top.
fn scan_windows(dir: &Path) -> Result<Vec<Finding>> {
    scan_linux(dir, &WINDOWS_OWN_PES)
}

/// [`scan_tree`] over the MSI's administrative extract: `jidr.exe` and
/// `jidr-gui.exe` are let through only in `folder`, the install folder
/// ([`msi_install_folder`]). The extract also holds a copy of the MSI.
fn scan_msi_extract(extract: &Path, folder: &Path) -> Result<Vec<Finding>> {
    let own: Vec<PathBuf> = WINDOWS_OWN_PES.iter().map(|p| folder.join(p)).collect();
    Ok(scan_tree(extract)?
        .into_iter()
        .filter(|f| !own.contains(&f.path))
        .collect())
}

/// The install folder inside the MSI's administrative extract: the one
/// folder holding `jidr.exe` (where it sits depends on how `msiexec /a` lays
/// out `LocalAppDataFolder`). Two `jidr.exe` are an error.
fn msi_install_folder(extract: &Path) -> Result<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![extract.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
            let e = e?;
            let kind = e.file_type()?;
            if kind.is_dir() {
                stack.push(e.path());
            } else if kind.is_file() && e.file_name().eq_ignore_ascii_case("jidr.exe") {
                found.push(dir.clone());
            }
        }
    }
    match found.as_slice() {
        [folder] => Ok(folder.clone()),
        [] => bail!("the MSI's extract {} has no jidr.exe", extract.display()),
        _ => bail!(
            "the MSI's extract {} has jidr.exe in {} folders",
            extract.display(),
            found.len()
        ),
    }
}

/// The entries of [`MSI_FILES`] that `folder` lacks.
fn missing_msi_files(folder: &Path) -> Vec<&'static str> {
    MSI_FILES
        .iter()
        .copied()
        .filter(|f| !folder.join(f).is_file())
        .collect()
}

/// The MSI's file name.
fn msi_name(version: &str) -> String {
    format!("jidr-{version}-x86_64.msi")
}

/// `version` as Windows Installer's `ProductVersion` wants it: three numbers,
/// `major.minor.build`, at most 255.255.65535. A pre-release or build suffix
/// (`0.12.0-rc.1`) is refused: Windows Installer has no such versions, and
/// dropping it would make an upgrade to the final release a no-op.
fn msi_version(version: &str) -> Result<String> {
    let parts: Vec<&str> = version.split('.').collect();
    let plain = parts.len() == 3
        && parts.iter().zip([255u32, 255, 65535]).all(|(p, max)| {
            p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u32>().is_ok_and(|n| n <= max)
        });
    if !plain {
        bail!(
            "the MSI needs a version of three numbers, major.minor.build (at most 255.255.65535), not `{version}`: Windows Installer has no pre-release versions"
        );
    }
    Ok(version.to_owned())
}

/// WiX's `candle.exe` or `light.exe` (`tool`): in `<WIX>bin`, where the WiX
/// v3 installer puts them and sets `WIX` (as on GitHub's `windows-latest`),
/// else on `PATH`.
fn wix_tool(tool: &str, wix: Option<&OsStr>, path: Option<&OsStr>) -> Result<PathBuf> {
    let in_wix = wix.map(|w| PathBuf::from(w).join("bin").join(tool));
    let on_path: Vec<PathBuf> = path
        .map(|p| std::env::split_paths(p).map(|d| d.join(tool)).collect())
        .unwrap_or_default();
    in_wix
        .into_iter()
        .chain(on_path)
        .find(|p| p.is_file())
        .with_context(|| {
            format!(
                "{tool} not found: the MSI needs the WiX Toolset v3.14 (its installer sets %WIX%), or its bin folder on PATH"
            )
        })
}

/// What [`MSI_SOURCE`] is built from. Every build-machine path reaches it
/// as a candle `-d` variable, so the source names none.
struct WixInputs<'a> {
    /// The MSI version ([`msi_version`]).
    version: &'a str,
    /// The release build's folder, with `jidr.exe` and `jidr-gui.exe`.
    bin: &'a Path,
    helper: &'a Path,
    dex: &'a Path,
    /// The workspace: the licences and the icon.
    root: &'a Path,
}

/// The `-d` variables [`MSI_SOURCE`] uses, in order.
fn wix_defines(i: &WixInputs) -> Result<Vec<(&'static str, String)>> {
    Ok(vec![
        ("Version", i.version.to_owned()),
        ("JidrExe", path_str(&i.bin.join("jidr.exe"))?),
        ("JidrGuiExe", path_str(&i.bin.join("jidr-gui.exe"))?),
        ("Helper", path_str(i.helper)?),
        ("Dex", path_str(i.dex)?),
        ("LicenseApache", path_str(&i.root.join("LICENSE-APACHE"))?),
        (
            "LicenseGpl",
            path_str(&i.root.join("apps/jidr-gui/LICENSE-GPL"))?,
        ),
        ("Notice", path_str(&i.root.join("NOTICE"))?),
        (
            "Icon",
            path_str(&i.root.join("apps/jidr-gui/assets/windows/jidr.ico"))?,
        ),
    ])
}

/// `candle.exe`'s arguments: compile `wxs` to `obj` for x64, with
/// [`wix_defines`] and WixUtilExtension (the quiet `daemon stop`, Q19).
fn candle_args(i: &WixInputs, wxs: &Path, obj: &Path) -> Result<Vec<String>> {
    let mut args: Vec<String> = ["-nologo", "-arch", "x64", "-ext", "WixUtilExtension"]
        .map(String::from)
        .into();
    for (name, value) in wix_defines(i)? {
        args.push(format!("-d{name}={value}"));
    }
    args.extend(["-out".into(), path_str(obj)?, path_str(wxs)?]);
    Ok(args)
}

/// `light.exe`'s arguments: link `obj` into `msi`, with the ICE validation
/// on, no `.wixpdb`, and ICE61 off: [`MSI_SOURCE`]'s `MajorUpgrade` lets an
/// MSI replace an installed one of the same version on purpose (a rebuild
/// installed over the last one leaves one entry in Settings › Apps), which
/// ICE61 always warns about.
fn light_args(obj: &Path, msi: &Path) -> Result<Vec<String>> {
    let mut args: Vec<String> = [
        "-nologo",
        "-ext",
        "WixUtilExtension",
        "-spdb",
        "-sice:ICE61",
    ]
    .map(String::from)
    .into();
    args.extend(["-out".into(), path_str(msi)?, path_str(obj)?]);
    Ok(args)
}

/// Runs `program` with `args`, failing on a non-zero exit.
fn run_args(program: &Path, args: &[String]) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    crate::run(&path_str(program)?, &args)
}

/// `msiexec`'s arguments for an administrative extract of `msi` into
/// `target`, logged to `log`, already quoted: `msiexec` reads
/// `PROPERTY="value"` itself, which the standard argument quoting would
/// break when a path has a space.
fn msiexec_admin_args(msi: &Path, target: &Path, log: &Path) -> Result<Vec<String>> {
    let quoted = |p: &Path| -> Result<String> {
        let s = path_str(p)?;
        if s.contains('"') {
            bail!("a path for msiexec can't hold a double quote: {s}");
        }
        Ok(format!("\"{s}\""))
    };
    Ok(vec![
        "/a".into(),
        quoted(msi)?,
        "/qn".into(),
        format!("TARGETDIR={}", quoted(target)?),
        "/l*v".into(),
        quoted(log)?,
    ])
}

/// Extracts `msi` into `target` (`msiexec /a`): files only, nothing is
/// installed and nothing runs.
fn msi_admin_extract(msi: &Path, target: &Path, log: &Path) -> Result<()> {
    let args = msiexec_admin_args(msi, target, log)?;
    println!("xtask: $ msiexec {}", args.join(" "));
    let status = msiexec(&args)?;
    if !status.success() {
        bail!(
            "`msiexec /a` failed with {status}; its log is {}",
            log.display()
        );
    }
    Ok(())
}

/// Runs `msiexec` with arguments that are already quoted
/// ([`msiexec_admin_args`]). `Command::status` waits for it even though it
/// is a GUI program.
#[cfg(windows)]
fn msiexec(args: &[String]) -> Result<std::process::ExitStatus> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("msiexec");
    for a in args {
        cmd.raw_arg(a);
    }
    cmd.status().context("running msiexec")
}

#[cfg(not(windows))]
fn msiexec(_args: &[String]) -> Result<std::process::ExitStatus> {
    bail!("the MSI is built and checked on Windows only")
}

/// Writes the regular files under `dir` to a zip as `<top>/<relative path>`,
/// with forward slashes, in path order.
fn zip_tree(dir: &Path, top: &str, zip: &Path) -> Result<()> {
    let mut files = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        for e in std::fs::read_dir(dir.join(&rel))? {
            let e = e?;
            let rel = rel.join(e.file_name());
            if e.file_type()?.is_dir() {
                stack.push(rel);
            } else if e.file_type()?.is_file() {
                files.push(rel);
            }
        }
    }
    files.sort();
    let file = std::fs::File::create(zip).with_context(|| format!("creating {}", zip.display()))?;
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    for rel in files {
        let parts: Vec<_> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        writer.start_file(format!("{top}/{}", parts.join("/")), options)?;
        let mut src = std::fs::File::open(dir.join(&rel))
            .with_context(|| format!("reading {}", dir.join(&rel).display()))?;
        std::io::copy(&mut src, &mut writer)?;
    }
    writer.finish()?;
    Ok(())
}

/// `<sha-256>  <name>\n`, the line `sha256sum` writes.
fn sha256_line(path: &Path, name: &str) -> Result<String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(format!("{}  {name}\n", hex::encode(Sha256::digest(bytes))))
}

/// The `.deb`'s tree: the binaries in `/usr/lib/jidr`, linked from
/// `/usr/bin`, the desktop files in `/usr/share`, the licences in
/// `/usr/share/doc/jidr` and `DEBIAN/control`.
fn assemble_deb(
    root: &Path,
    bin: &Path,
    helper: &Path,
    dex: &Path,
    dir: &Path,
    version: &str,
) -> Result<()> {
    let lib = dir.join(LINUX_LIB);
    linux_binaries(bin, helper, dex, &lib)?;
    std::fs::create_dir_all(dir.join("usr/bin"))?;
    for name in ["jidr", "jidr-gui"] {
        symlink(
            &format!("../lib/jidr/{name}"),
            &dir.join("usr/bin").join(name),
        )
        .with_context(|| format!("linking /usr/bin/{name}"))?;
    }
    let share = dir.join("usr/share");
    linux_desktop_files(root, &share)?;
    let doc = share.join("doc/jidr");
    linux_licences(root, &doc)?;
    std::fs::write(
        doc.join("copyright"),
        "Jidr: Apache-2.0 (the CLI, daemon and MCP server, /usr/lib/jidr/jidr) and \
         GPL-3.0-only (the desktop app, /usr/lib/jidr/jidr-gui). The licence texts \
         and third-party notices are LICENSE-APACHE, LICENSE-GPL and NOTICE in this folder.\n",
    )?;
    let depends = deb_depends(&[&lib.join("jidr"), &lib.join("jidr-gui")]);
    let size_kb = tree_size(dir)? / 1024 + 1;
    std::fs::create_dir_all(dir.join("DEBIAN"))?;
    std::fs::write(
        dir.join("DEBIAN/control"),
        deb_control(version, &depends, size_kb)?,
    )?;
    Ok(())
}

/// `DEBIAN/control` for the `.deb`.
fn deb_control(version: &str, depends: &str, size_kb: u64) -> Result<String> {
    let version = render_version("@VERSION@", version, "control")?;
    Ok(format!(
        "Package: jidr\n\
         Version: {version}\n\
         Architecture: amd64\n\
         Maintainer: Jidr contributors <https://github.com/jidr-dev/jidr>\n\
         Installed-Size: {size_kb}\n\
         Depends: {depends}\n\
         Recommends: xdg-desktop-portal, xdg-utils\n\
         Section: devel\n\
         Priority: optional\n\
         Homepage: https://jidr.ly\n\
         Description: Android emulators with one-click root\n \
         Jidr runs Google's Android Emulator with rooted devices, a desktop app,\n \
         a CLI and an MCP server for agents. It downloads the emulator and system\n \
         images from Google on first use, after you accept Google's licence.\n"
    ))
}

/// The libraries the binaries need, from `dpkg-shlibdeps` when it's there
/// (Debian and Ubuntu), else the ones Jidr is known to link.
fn deb_depends(binaries: &[&Path]) -> String {
    const KNOWN: &str =
        "libc6 (>= 2.35), libgcc-s1, libfontconfig1, libfreetype6, libudev1, libxkbcommon0";
    let Ok(tmp) = tempdir_in_target() else {
        return KNOWN.into();
    };
    let _ = std::fs::create_dir_all(tmp.join("debian"));
    let _ = std::fs::write(
        tmp.join("debian/control"),
        "Source: jidr\n\nPackage: jidr\n",
    );
    let mut cmd = Command::new("dpkg-shlibdeps");
    cmd.arg("-O").current_dir(&tmp);
    for b in binaries {
        cmd.arg(format!("-e{}", b.display()));
    }
    let found = cmd
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .find_map(|l| l.strip_prefix("shlibs:Depends=").map(str::to_owned))
        });
    let _ = std::fs::remove_dir_all(&tmp);
    found.unwrap_or_else(|| KNOWN.into())
}

fn tempdir_in_target() -> Result<PathBuf> {
    let dir = target_dir(&workspace_root()).join(format!("deb-depends-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Symlinks `link` to `target`. Only the macOS DMG and Linux packages need
/// it, and they are only built on Unix.
#[cfg(unix)]
fn symlink(target: &str, link: &Path) -> Result<()> {
    Ok(std::os::unix::fs::symlink(target, link)?)
}

#[cfg(not(unix))]
fn symlink(_target: &str, _link: &Path) -> Result<()> {
    anyhow::bail!("this packaging step needs macOS or Linux")
}

/// Marks `path` executable (0755). Unix only, like [`symlink`].
#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    Ok(std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(0o755),
    )?)
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    anyhow::bail!("this packaging step needs macOS or Linux")
}

/// Bytes in the regular files under `dir` (symlinks not followed).
fn tree_size(dir: &Path) -> Result<u64> {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            let meta = std::fs::symlink_metadata(e.path())?;
            if meta.is_dir() {
                stack.push(e.path());
            } else if meta.is_file() {
                total += meta.len();
            }
        }
    }
    Ok(total)
}

/// The AppImage's folder: `AppRun`, the `.desktop` file and icon at the top
/// (as appimagetool wants), the rest laid out like the `.deb`.
fn assemble_appdir(
    root: &Path,
    bin: &Path,
    helper: &Path,
    dex: &Path,
    dir: &Path,
    version: &str,
) -> Result<()> {
    linux_binaries(bin, helper, dex, &dir.join(LINUX_LIB))?;
    let share = dir.join("usr/share");
    linux_desktop_files(root, &share)?;
    linux_licences(root, &share.join("doc/jidr"))?;
    let template = std::fs::read_to_string(root.join("packaging/linux/AppRun"))
        .context("reading packaging/linux/AppRun")?;
    let apprun = dir.join("AppRun");
    std::fs::write(&apprun, render_version(&template, version, "AppRun")?)?;
    make_executable(&apprun)?;
    copy(
        &root.join(format!("packaging/linux/{LINUX_APP_ID}.desktop")),
        &dir.join(format!("{LINUX_APP_ID}.desktop")),
    )?;
    copy(
        &root.join("apps/jidr-gui/assets/linux/256.png"),
        &dir.join(format!("{LINUX_APP_ID}.png")),
    )
}

/// [`scan_tree`] for the Linux packages, where Jidr's own binaries are
/// ELFs: only those exact files (`own`, relative to `dir`) are let through.
fn scan_linux(dir: &Path, own: &[&str]) -> Result<Vec<Finding>> {
    let own: Vec<PathBuf> = own.iter().map(|p| dir.join(p)).collect();
    Ok(scan_tree(dir)?
        .into_iter()
        .filter(|f| !own.contains(&f.path))
        .collect())
}

fn path_str(p: &Path) -> Result<String> {
    p.to_str()
        .map(str::to_owned)
        .with_context(|| format!("non-UTF-8 path {}", p.display()))
}

pub(crate) fn target_dir(root: &Path) -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => dir,
        Some(dir) => root.join(dir),
        None => root.join("target"),
    }
}

/// The version of the `jidr` package (the workspace version).
fn workspace_version() -> Result<String> {
    let out = Command::new(cargo())
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(workspace_root())
        .output()
        .context("running cargo metadata")?;
    if !out.status.success() {
        bail!("cargo metadata failed");
    }
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    meta["packages"]
        .as_array()
        .and_then(|pkgs| pkgs.iter().find(|p| p["name"] == "jidr"))
        .and_then(|p| p["version"].as_str())
        .map(str::to_owned)
        .context("package `jidr` not found in cargo metadata")
}

fn tool(program: &str, args: &[&str]) -> Result<()> {
    crate::run(program, args)
}

/// Runs `f` up to `attempts` times, waiting `delay` between tries, and
/// returns the first success or the last error.
fn retry<T>(
    attempts: u32,
    delay: std::time::Duration,
    mut f: impl FnMut() -> Result<T>,
) -> Result<T> {
    let mut tried = 1;
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if tried >= attempts => return Err(e),
            Err(e) => {
                eprintln!("xtask: attempt {tried} of {attempts} failed ({e:#}); retrying");
                std::thread::sleep(delay);
                tried += 1;
            }
        }
    }
}

fn tool_output(program: &str, args: &[&str], dir: &Path) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .with_context(|| format!("running {program}"))?;
    if !out.status.success() {
        bail!(
            "`{program} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::copy(from, to)
        .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
    Ok(())
}

/// Copies a folder of plain files (the simulator input runner's source).
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    if !from.is_dir() {
        bail!("{} is missing", from.display());
    }
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        if name.to_string_lossy().starts_with('.') || name == "xcuserdata" || name == "build" {
            continue;
        }
        let dest = to.join(&name);
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &dest)?;
        } else {
            copy(&e.path(), &dest)?;
        }
    }
    Ok(())
}

/// The XCTest runner for iOS simulator input (D50), shipped as source and
/// built on the user's Mac on first use, so there's no simulator binary to
/// sign or notarize.
const SIM_RUNNER_SOURCE: &str = "helpers/jidr-sim-runner";

/// The on-device helper build the release ships (ADR-0003).
const SHIPPED_HELPER: &str = "aarch64";

/// Where a bundle keeps the on-device helper, relative to the folder that
/// holds `jidr`'s folder (`Contents` in the app); the daemon looks for it
/// there (`jidr_helper::host::search_dirs`).
fn helper_path(arch: &str) -> PathBuf {
    Path::new("helper").join(arch).join("jidr-helper")
}

/// Where a bundle keeps the fingerprint scenario injector (D52): next to the
/// helper builds, in the same folder the daemon searches. One dex serves
/// every guest CPU.
fn dex_path() -> PathBuf {
    Path::new("helper").join(crate::fingerprint_dex::FILE)
}

/// `Jidr.app` layout. The CLI lives in `Helpers/`: `MacOS/jidr` would collide
/// with `MacOS/Jidr` on case-insensitive APFS. The on-device helper is a
/// resource: an ELF for the Android guest, never run on the Mac, and so is
/// the fingerprint scenario injector (a dex, D52). The simulator input
/// runner is source in `Resources/sim-runner` (D50).
fn assemble_app(
    root: &Path,
    bin: &Path,
    helper: &Path,
    dex: &Path,
    app: &Path,
    version: &str,
) -> Result<()> {
    let contents = app.join("Contents");
    copy(&bin.join("jidr-gui"), &contents.join("MacOS/Jidr"))?;
    copy(&bin.join("jidr"), &contents.join("Helpers/jidr"))?;
    copy(
        helper,
        &contents.join("Resources").join(helper_path(SHIPPED_HELPER)),
    )?;
    copy(dex, &contents.join("Resources").join(dex_path()))?;
    copy(
        &root.join("apps/jidr-gui/assets/macos/Jidr.icns"),
        &contents.join("Resources/Jidr.icns"),
    )?;
    copy_dir(
        &root.join(SIM_RUNNER_SOURCE),
        &contents.join("Resources/sim-runner"),
    )?;
    for (from, name) in [
        ("LICENSE-APACHE", "LICENSE-APACHE"),
        ("apps/jidr-gui/LICENSE-GPL", "LICENSE-GPL"),
        ("NOTICE", "NOTICE"),
    ] {
        copy(
            &root.join(from),
            &contents.join("Resources/licenses").join(name),
        )?;
    }
    let template = std::fs::read_to_string(root.join("packaging/macos/Info.plist.in"))
        .context("reading packaging/macos/Info.plist.in")?;
    let plist = contents.join("Info.plist");
    std::fs::write(&plist, render_version(&template, version, "Info.plist.in")?)?;
    std::fs::write(contents.join("PkgInfo"), "APPL????")?;
    tool("plutil", &["-lint", &path_str(&plist)?])
}

/// An MCPB bundle (a zip: `manifest.json`, `server/jidr`, the on-device
/// helper and the fingerprint injector in `server/helper/`, icon, licences)
/// for Claude Desktop and the
/// MCP registries.
fn pack_mcpb(
    root: &Path,
    jidr: &Path,
    helper: &Path,
    dex: &Path,
    dir: &Path,
    mcpb: &Path,
    version: &str,
) -> Result<()> {
    copy(jidr, &dir.join("server/jidr"))?;
    copy(
        helper,
        &dir.join("server").join(helper_path(SHIPPED_HELPER)),
    )?;
    copy(dex, &dir.join("server").join(dex_path()))?;
    copy_dir(
        &root.join(SIM_RUNNER_SOURCE),
        &dir.join("server/sim-runner"),
    )?;
    for (from, name) in [
        ("assets/brand/app-icon-512.png", "icon.png"),
        ("LICENSE-APACHE", "LICENSE-APACHE"),
        ("NOTICE", "NOTICE"),
    ] {
        copy(&root.join(from), &dir.join(name))?;
    }
    let template = std::fs::read_to_string(root.join("packaging/mcp/manifest.json"))
        .context("reading packaging/mcp/manifest.json")?;
    let manifest = render_version(&template, version, "manifest.json")?;
    serde_json::from_str::<serde_json::Value>(&manifest).context("manifest.json is not JSON")?;
    std::fs::write(dir.join("manifest.json"), manifest)?;
    tool_output("zip", &["-X", "-r", "-q", &path_str(mcpb)?, "."], dir)?;
    Ok(())
}

/// Fills `@VERSION@` in a packaging template.
fn render_version(template: &str, version: &str, file: &str) -> Result<String> {
    if !template.contains("@VERSION@") {
        bail!("{file} has no @VERSION@ placeholder");
    }
    if version.is_empty()
        || !version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        bail!("invalid version `{version}`");
    }
    Ok(template.replace("@VERSION@", version))
}

/// How the release is signed.
#[derive(Debug, PartialEq)]
enum Signing {
    /// Hardened runtime with the Developer ID identity, then notarization.
    DeveloperId,
    /// Ad-hoc only, with the reason shown as a warning.
    AdHoc(&'static str),
}

fn signing_mode(identity: Option<&str>, dry_run: bool) -> Signing {
    match (identity.filter(|s| !s.is_empty()), dry_run) {
        (_, true) => Signing::AdHoc("dry run: the app is ad-hoc signed only"),
        (Some(_), false) => Signing::DeveloperId,
        (None, false) => Signing::AdHoc(
            "Apple Developer ID secrets are missing; this release is unsigned (ad-hoc). Users open it from System Settings › Privacy & Security › Open Anyway (D32)",
        ),
    }
}

/// Signs the app inside-out: with the Developer ID through `sign.sh`, or
/// ad-hoc.
fn sign(app: &Path, signing: &Signing, sign_script: &Path) -> Result<()> {
    let message = match signing {
        Signing::DeveloperId => {
            return tool("bash", &[&path_str(sign_script)?, "app", &path_str(app)?]);
        }
        Signing::AdHoc(message) => message,
    };
    if std::env::var_os("GITHUB_ACTIONS").is_some() && !message.starts_with("dry run") {
        println!("::warning::{message}");
    } else {
        println!("xtask: warning: {message}");
    }
    for path in [app.join("Contents/Helpers/jidr"), app.to_path_buf()] {
        tool(
            "codesign",
            &[
                "--force",
                "--sign",
                "-",
                "--timestamp=none",
                &path_str(&path)?,
            ],
        )?;
    }
    tool("codesign", &["--verify", "--strict", &path_str(app)?])
}

/// Mounts the DMG read-only, checks the app is there, scans it if asked, and
/// always detaches.
fn check_dmg(dmg: &Path, mountpoint: &Path, scan: bool) -> Result<Vec<Finding>> {
    std::fs::create_dir_all(mountpoint)?;
    tool(
        "hdiutil",
        &[
            "attach",
            "-readonly",
            "-nobrowse",
            "-noautoopen",
            "-mountpoint",
            &path_str(mountpoint)?,
            &path_str(dmg)?,
        ],
    )?;
    let result = (|| {
        if !mountpoint.join("Jidr.app/Contents/MacOS/Jidr").is_file() {
            bail!("the mounted DMG has no Jidr.app");
        }
        if scan {
            scan_tree(mountpoint)
        } else {
            Ok(Vec::new())
        }
    })();
    let detached = tool("hdiutil", &["detach", &path_str(mountpoint)?]);
    let findings = result?;
    detached?;
    std::fs::remove_dir(mountpoint).ok();
    Ok(findings)
}

#[derive(Debug, PartialEq)]
struct Finding {
    path: PathBuf,
    reason: &'static str,
}

/// Walks `root` without following symlinks and classifies every file.
fn scan_tree(root: &Path) -> Result<Vec<Finding>> {
    let mut findings = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)?;
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if meta.is_dir() {
                if let Some(reason) = classify_name(&name) {
                    findings.push(Finding {
                        path: path.clone(),
                        reason,
                    });
                }
                stack.push(path);
            } else if meta.is_file() {
                let reason = classify_name(&name).or_else(|| {
                    read_head(&path)
                        .ok()
                        .and_then(|head| classify_content(&head))
                        .filter(|_| !is_own_helper(&path))
                });
                if let Some(reason) = reason {
                    findings.push(Finding { path, reason });
                }
            }
        }
    }
    findings.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(findings)
}

/// Jidr's own on-device code: the helper (ADR-0003), the one ELF a bundle
/// may hold, only at `helper/<arch>/jidr-helper`, and the fingerprint
/// scenario injector (D52), the one dex, only at `helper/jidr-fingerprint.dex`.
fn is_own_helper(path: &Path) -> bool {
    path.ends_with(dex_path())
        || crate::helper::TARGETS
            .iter()
            .any(|(arch, _)| path.ends_with(helper_path(arch)))
}

/// Enough of a file to see its magic numbers and an APK's first entries.
fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(path)?
        .take(64 * 1024)
        .read_to_end(&mut head)?;
    Ok(head)
}

/// Forbidden by file name (lowercased).
fn classify_name(name: &str) -> Option<&'static str> {
    const SDK_TOOLS: &[&str] = &[
        "emulator",
        "emulator-check",
        "adb",
        "fastboot",
        "sdkmanager",
        "avdmanager",
        "aapt",
        "aapt2",
        "mksdcard",
    ];
    const IMAGE_WORDS: &[&str] = &[
        "system",
        "vendor",
        "ramdisk",
        "userdata",
        "boot",
        "cache",
        "encryptionkey",
        "product",
    ];
    if name.contains("magisk") {
        return Some("Magisk (GPL-3.0, downloaded at runtime, never bundled)");
    }
    // Windows spellings: `adb.exe`, `sdkmanager.bat`, `AdbWinApi.dll`,
    // `qemu-system-x86_64.exe`.
    let tool = [".exe", ".bat", ".cmd"]
        .iter()
        .find_map(|ext| name.strip_suffix(ext))
        .unwrap_or(name);
    if SDK_TOOLS.contains(&tool)
        || name.starts_with("qemu-system")
        || name.starts_with("libqemu")
        || (name.starts_with("adbwin") && name.ends_with(".dll"))
    {
        return Some(
            "Android SDK / emulator binary (downloaded on the user's machine, never bundled)",
        );
    }
    if name.starts_with("kernel-ranchu") || name == "kernel-qemu" {
        return Some("emulator kernel (system image component)");
    }
    if name.ends_with(".img") && IMAGE_WORDS.iter().any(|w| name.contains(w)) {
        return Some("Android system image");
    }
    if name == "source.properties" || name == "package.xml" {
        return Some("Android SDK package metadata");
    }
    None
}

/// Forbidden by content: formats that only Android payloads use. Jidr's own
/// binaries are Mach-O, so any ELF in a macOS bundle is foreign; on Windows
/// they are PEs, and the scan lets only the named ones through.
fn classify_content(head: &[u8]) -> Option<&'static str> {
    let starts = |magic: &[u8]| head.starts_with(magic);
    if starts(b"\x7fELF") {
        return Some("ELF binary (Android/Linux code, outside helper/<arch>/jidr-helper)");
    }
    if starts(b"MZ") {
        return Some("Windows executable or DLL (PE)");
    }
    if starts(b"ANDROID!") || starts(b"VNDRBOOT") {
        return Some("Android boot image");
    }
    if starts(&[0x3a, 0xff, 0x26, 0xed]) {
        return Some("Android sparse image");
    }
    if head.get(1080..1082) == Some(&[0x53, 0xef]) {
        return Some("ext4 filesystem image");
    }
    if starts(&[0x02, 0x21, 0x4c, 0x18]) || starts(b"070701") || starts(b"070702") {
        return Some("ramdisk (lz4-legacy or cpio)");
    }
    if starts(b"dex\n") {
        return Some("Android dex bytecode");
    }
    if starts(b"PK\x03\x04") && contains(head, b"AndroidManifest.xml") {
        return Some("Android APK");
    }
    None
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    #[test]
    fn signing_follows_the_identity_and_dry_run() {
        use super::{Signing, signing_mode};
        assert_eq!(
            signing_mode(Some("Developer ID Application: A (T)"), false),
            Signing::DeveloperId
        );
        assert!(
            matches!(signing_mode(Some("Developer ID Application: A (T)"), true), Signing::AdHoc(m) if m.starts_with("dry run"))
        );
        assert!(matches!(signing_mode(None, false), Signing::AdHoc(m) if m.contains("missing")));
        assert!(matches!(signing_mode(Some(""), false), Signing::AdHoc(_)));
    }

    use super::*;

    #[test]
    fn retry_returns_the_first_success_or_the_last_error() {
        let no_wait = std::time::Duration::ZERO;
        let mut calls = 0;
        let ok = retry(3, no_wait, || {
            calls += 1;
            if calls < 3 {
                bail!("Resource busy")
            } else {
                Ok(calls)
            }
        });
        assert_eq!(ok.unwrap(), 3);

        let mut calls = 0;
        let err = retry(3, no_wait, || -> Result<()> {
            calls += 1;
            bail!("busy {calls}")
        });
        assert_eq!(calls, 3);
        assert_eq!(err.unwrap_err().to_string(), "busy 3");
    }

    #[test]
    fn parses_flags() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let o = parse_args(&args(&["--dry-run", "--scan", "--out", "dist"])).unwrap();
        assert_eq!(
            o,
            Options {
                dry_run: true,
                scan: true,
                out: Some(PathBuf::from("dist")),
                helper: None,
                dex: None,
                msi_version: None,
                help: false
            }
        );
        let o = parse_args(&args(&["--helper", "h/jidr-helper", "--dex", "d.dex"])).unwrap();
        assert_eq!(o.helper, Some(PathBuf::from("h/jidr-helper")));
        assert_eq!(o.dex, Some(PathBuf::from("d.dex")));
        let o = parse_args(&args(&["--msi-version", "0.0.1"])).unwrap();
        assert_eq!(o.msi_version.as_deref(), Some("0.0.1"));
        assert!(parse_args(&args(&["--msi-version"])).is_err());
        assert!(parse_args(&args(&["--helper"])).is_err());
        assert!(parse_args(&args(&["--dex"])).is_err());
        assert!(parse_args(&args(&["--out"])).is_err());
        assert!(parse_args(&args(&["--sign"])).is_err());
        assert!(parse_args(&args(&["-h"])).unwrap().help);
    }

    #[test]
    fn helper_and_dex_are_errors_off_windows() {
        let opts = |helper: Option<&str>, dex: Option<&str>| Options {
            helper: helper.map(PathBuf::from),
            dex: dex.map(PathBuf::from),
            ..Options::default()
        };
        let err = windows_only_options(&opts(Some("h"), None), false).unwrap_err();
        assert!(err.to_string().contains("--helper"), "{err}");
        let err = windows_only_options(&opts(None, Some("d")), false).unwrap_err();
        assert!(err.to_string().contains("--dex"), "{err}");
        assert!(windows_only_options(&opts(None, None), false).is_ok());
        assert!(windows_only_options(&opts(Some("h"), Some("d")), true).is_ok());
        let msi = Options {
            msi_version: Some("0.0.1".into()),
            ..Options::default()
        };
        let err = windows_only_options(&msi, false).unwrap_err();
        assert!(err.to_string().contains("--msi-version"), "{err}");
        assert!(windows_only_options(&msi, true).is_ok());
    }

    #[test]
    fn a_prebuilt_file_inside_out_is_refused() {
        let out = Path::new("/w/windows-helper");
        let err = refuse_inside_out(
            out,
            Some(Path::new("/w/windows-helper/x86_64/jidr-helper")),
            "--helper",
        )
        .unwrap_err();
        assert!(err.to_string().contains("--helper"), "{err}");
        assert!(
            refuse_inside_out(out, Some(Path::new("/w/dist-helper/jidr-helper")), "--dex").is_ok()
        );
        assert!(refuse_inside_out(out, None, "--dex").is_ok());
    }

    #[test]
    fn forbidden_names() {
        for name in [
            "magisk.apk",
            "magiskinit",
            "libmagisk64.so",
            "emulator",
            "adb",
            "adb.exe",
            "emulator.exe",
            "sdkmanager.bat",
            "avdmanager.bat",
            "sdkmanager.cmd",
            "adbwinapi.dll",
            "adbwinusbapi.dll",
            "qemu-system-x86_64.exe",
            "qemu-system-aarch64-headless",
            "kernel-ranchu",
            "system.img",
            "ramdisk.img",
            "userdata-qemu.img",
            "source.properties",
        ] {
            assert!(classify_name(name).is_some(), "{name}");
        }
        for name in [
            "jidr",
            "jidr.icns",
            "info.plist",
            "license-gpl",
            "jidr.exe",
            "readme.txt",
            "notice",
            "disk.img",
        ] {
            assert_eq!(classify_name(name), None, "{name}");
        }
    }

    #[test]
    fn forbidden_content() {
        assert!(classify_content(b"\x7fELF\x02\x01\x01").is_some());
        assert!(classify_content(b"MZ\x90\0\x03").is_some());
        assert!(classify_content(b"ANDROID!....").is_some());
        assert!(classify_content(&[0x3a, 0xff, 0x26, 0xed, 0, 0]).is_some());
        assert!(classify_content(&[0x02, 0x21, 0x4c, 0x18, 1, 2, 3, 4]).is_some());
        assert!(classify_content(b"070701000493e0").is_some());
        assert!(classify_content(b"dex\n035\0").is_some());
        let mut ext4 = vec![0u8; 2048];
        ext4[1080] = 0x53;
        ext4[1081] = 0xef;
        assert!(classify_content(&ext4).is_some());
        let mut apk = b"PK\x03\x04".to_vec();
        apk.extend_from_slice(b"....AndroidManifest.xml....");
        assert!(classify_content(&apk).is_some());
        // Ours: Mach-O (arm64), a plain zip, plists, text.
        assert_eq!(
            classify_content(&[0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1]),
            None
        );
        assert_eq!(classify_content(b"PK\x03\x04plain.txt"), None);
        assert_eq!(classify_content(b"<?xml version"), None);
        assert_eq!(classify_content(b""), None);
    }

    #[test]
    fn scan_finds_planted_payloads_and_ignores_symlinks() {
        let tmp = std::env::temp_dir().join(format!("jidr-scan-{}", std::process::id()));
        let app = tmp.join("Jidr.app/Contents");
        std::fs::create_dir_all(app.join("MacOS")).unwrap();
        std::fs::write(app.join("MacOS/Jidr"), [0xcf, 0xfa, 0xed, 0xfe]).unwrap();
        std::fs::write(app.join("Info.plist"), "<?xml").unwrap();
        assert!(scan_tree(&tmp).unwrap().is_empty());

        std::fs::create_dir_all(app.join("Resources/sdk/platform-tools")).unwrap();
        std::fs::write(app.join("Resources/sdk/platform-tools/adb"), b"x").unwrap();
        std::fs::write(app.join("Resources/payload.bin"), b"\x7fELF\x02").unwrap();
        // Our own helper is the one ELF allowed, and only at its own path.
        std::fs::create_dir_all(app.join("Resources/helper/aarch64")).unwrap();
        std::fs::write(
            app.join("Resources/helper/aarch64/jidr-helper"),
            b"\x7fELF\x02",
        )
        .unwrap();
        std::fs::write(app.join("Resources/helper/jidr-helper"), b"\x7fELF\x02").unwrap();
        // So is our own dex (D52), and only at its own path.
        std::fs::write(
            app.join("Resources/helper/jidr-fingerprint.dex"),
            b"dex\n035",
        )
        .unwrap();
        std::fs::write(app.join("Resources/classes.dex"), b"dex\n035").unwrap();
        // Unix only: creating a symlink on Windows needs Developer Mode.
        #[cfg(unix)]
        std::os::unix::fs::symlink("/Applications", tmp.join("Applications")).unwrap();
        let found = scan_tree(&tmp).unwrap();
        std::fs::remove_dir_all(&tmp).unwrap();
        let names: Vec<_> = found
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        // Sorted by path; the /Applications symlink is not followed or flagged.
        assert_eq!(names, ["classes.dex", "jidr-helper", "payload.bin", "adb"]);
    }

    /// The Linux packages (#50, D55): `jidr` and `jidr-gui` are the only
    /// extra ELFs let through, and only where the package puts them.
    #[test]
    fn linux_scan_allows_only_our_binaries() {
        let tmp = std::env::temp_dir().join(format!("jidr-scan-linux-{}", std::process::id()));
        let dir = tmp.join("jidr-0.1.0-x86_64-unknown-linux-gnu");
        std::fs::create_dir_all(dir.join("helper/x86_64")).unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("jidr"), b"\x7fELF\x02").unwrap();
        std::fs::write(dir.join("jidr-gui"), b"\x7fELF\x02").unwrap();
        std::fs::write(dir.join("helper/x86_64/jidr-helper"), b"\x7fELF\x02").unwrap();
        std::fs::write(dir.join("helper/jidr-fingerprint.dex"), b"dex\n035").unwrap();
        std::fs::write(dir.join("NOTICE"), b"notice").unwrap();
        assert!(scan_linux(&dir, &["jidr", "jidr-gui"]).unwrap().is_empty());

        std::fs::write(dir.join("bin/jidr"), b"\x7fELF\x02").unwrap();
        std::fs::write(dir.join("emulator"), b"x").unwrap();
        let found = scan_linux(&dir, &["jidr", "jidr-gui"]).unwrap();
        let deb = scan_linux(&dir, &LINUX_OWN_ELVES).unwrap();
        std::fs::remove_dir_all(&tmp).unwrap();
        let paths: Vec<_> = found
            .iter()
            .map(|f| f.path.strip_prefix(&dir).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            paths,
            [PathBuf::from("bin/jidr"), PathBuf::from("emulator")]
        );
        assert_eq!(deb.len(), 4, "the .deb's own binaries live in usr/lib/jidr");
    }

    /// A temp tree shaped like the Windows zip's folder.
    fn windows_tree(tag: &str) -> (PathBuf, PathBuf) {
        let tmp =
            std::env::temp_dir().join(format!("jidr-scan-windows-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&tmp).ok();
        let dir = tmp.join("jidr-0.1.0-x86_64-pc-windows-msvc");
        std::fs::create_dir_all(dir.join("helper/x86_64")).unwrap();
        std::fs::write(dir.join("jidr.exe"), b"MZ\x90\0").unwrap();
        std::fs::write(dir.join("helper/x86_64/jidr-helper"), b"\x7fELF\x02").unwrap();
        std::fs::write(dir.join("helper/jidr-fingerprint.dex"), b"dex\n035").unwrap();
        std::fs::write(dir.join("NOTICE"), b"notice").unwrap();
        std::fs::write(dir.join("README.txt"), b"readme").unwrap();
        (tmp, dir)
    }

    /// The Windows zip (#50, D54): the allowed tree passes.
    #[test]
    fn scan_windows_allows_the_shipped_tree() {
        let (tmp, dir) = windows_tree("ok");
        let found = scan_windows(&dir).unwrap();
        std::fs::remove_dir_all(&tmp).unwrap();
        assert!(found.is_empty(), "{found:?}");
    }

    /// The Windows zip (#50, D54): SDK tools and a second PE or ELF each
    /// produce a finding; `jidr.exe` and the helper only count at their paths.
    #[test]
    fn scan_windows_flags_foreign_payloads() {
        let (tmp, dir) = windows_tree("bad");
        std::fs::write(dir.join("adb.exe"), b"MZ\x90\0").unwrap();
        std::fs::write(dir.join("AdbWinApi.dll"), b"MZ\x90\0").unwrap();
        std::fs::write(dir.join("extra.dll"), b"MZ\x90\0").unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin/jidr.exe"), b"MZ\x90\0").unwrap();
        std::fs::write(dir.join("payload.bin"), b"\x7fELF\x02").unwrap();
        std::fs::write(dir.join("helper/jidr-helper"), b"\x7fELF\x02").unwrap();
        let found = scan_windows(&dir).unwrap();
        std::fs::remove_dir_all(&tmp).unwrap();
        let paths: Vec<_> = found
            .iter()
            .map(|f| f.path.strip_prefix(&dir).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            paths,
            [
                PathBuf::from("AdbWinApi.dll"),
                PathBuf::from("adb.exe"),
                PathBuf::from("bin/jidr.exe"),
                PathBuf::from("extra.dll"),
                PathBuf::from("helper/jidr-helper"),
                PathBuf::from("payload.bin"),
            ]
        );
    }

    /// The zip's entries sit under one folder, with forward slashes, and the
    /// assembled tree is what the daemon looks for.
    #[test]
    fn windows_zip_has_one_folder_with_forward_slashes() {
        let root = workspace_root();
        let tmp = std::env::temp_dir().join(format!("jidr-zip-windows-{}", std::process::id()));
        std::fs::remove_dir_all(&tmp).ok();
        let bin = tmp.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("jidr.exe"), b"MZ\x90\0").unwrap();
        std::fs::write(tmp.join("helper"), b"\x7fELF\x02").unwrap();
        std::fs::write(tmp.join("fp.dex"), b"dex\n035").unwrap();
        let name = "jidr-0.1.0-x86_64-pc-windows-msvc";
        let dir = tmp.join(name);
        assemble_windows(
            &root,
            &bin,
            &tmp.join("helper"),
            &tmp.join("fp.dex"),
            &dir,
            "0.1.0",
        )
        .unwrap();
        assert!(scan_windows(&dir).unwrap().is_empty());
        let zip = tmp.join(format!("{name}.zip"));
        zip_tree(&dir, name, &zip).unwrap();
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&zip).unwrap()).unwrap();
        let names: Vec<_> = archive
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect();
        let mut readme = String::new();
        std::io::Read::read_to_string(
            &mut archive.by_name(&format!("{name}/README.txt")).unwrap(),
            &mut readme,
        )
        .unwrap();
        let line = sha256_line(&zip, "x.zip").unwrap();
        std::fs::remove_dir_all(&tmp).unwrap();
        for expected in [
            "helper/jidr-fingerprint.dex",
            "helper/x86_64/jidr-helper",
            "jidr.exe",
            "LICENSE-APACHE",
            "NOTICE",
            "README.txt",
        ] {
            assert!(
                names.contains(&format!("{name}/{expected}")),
                "{expected}: {names:?}"
            );
        }
        assert_eq!(names.len(), 6, "{names:?}");
        assert!(readme.contains("Jidr 0.1.0 for Windows: the command line"));
        assert!(readme.contains("jidr-0.1.0-x86_64.msi"), "{readme}");
        assert!(!readme.to_lowercase().contains("preview"), "{readme}");
        assert!(
            line.ends_with("  x.zip\n") && line.len() == 64 + 2 + 5 + 1,
            "{line}"
        );
    }

    #[test]
    fn a_missing_helper_names_its_option() {
        let root = workspace_root();
        let err = prebuilt(&root, Some(Path::new("nope/jidr-helper")), "--helper").unwrap_err();
        assert!(err.to_string().starts_with("--helper: "), "{err}");
        assert_eq!(prebuilt(&root, None, "--dex").unwrap(), None);
        assert!(
            prebuilt(&root, Some(Path::new("NOTICE")), "--dex")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn the_deb_control_names_the_version_and_depends() {
        let c = deb_control("0.11.0", "libc6 (>= 2.35), libudev1", 4096).unwrap();
        assert!(
            c.starts_with("Package: jidr\nVersion: 0.11.0\nArchitecture: amd64\n"),
            "{c}"
        );
        assert!(c.contains("\nDepends: libc6 (>= 2.35), libudev1\n"), "{c}");
        assert!(c.contains("\nInstalled-Size: 4096\n"), "{c}");
        // Continuation lines of the description start with a space.
        assert!(
            c.lines()
                .skip_while(|l| !l.starts_with("Description:"))
                .skip(1)
                .all(|l| l.starts_with(' ')),
            "{c}"
        );
        assert!(c.ends_with('\n'));
        assert!(deb_control("0.11.0<x>", "", 1).is_err());
    }

    /// The packaging files the Linux release reads exist and agree.
    #[test]
    fn linux_packaging_files_are_in_place() {
        let root = workspace_root();
        let desktop =
            std::fs::read_to_string(root.join(format!("packaging/linux/{LINUX_APP_ID}.desktop")))
                .unwrap();
        assert!(desktop.contains("\nExec=jidr-gui\n"), "{desktop}");
        assert!(
            desktop.contains(&format!("\nIcon={LINUX_APP_ID}\n")),
            "{desktop}"
        );
        assert!(desktop.contains(&format!("\nStartupWMClass={LINUX_APP_ID}\n")));
        for n in LINUX_ICON_SIZES {
            assert!(
                root.join(format!("apps/jidr-gui/assets/linux/{n}.png"))
                    .is_file(),
                "{n}"
            );
        }
        let apprun = std::fs::read_to_string(root.join("packaging/linux/AppRun")).unwrap();
        assert!(apprun.contains("@VERSION@"));
        assert!(apprun.contains("JIDR_DAEMON_BIN"));
        assert!(apprun.contains(LINUX_LIB));
    }

    #[test]
    fn templates_get_the_version() {
        let p = render_version("<string>@VERSION@</string>", "0.1.0", "t").unwrap();
        assert_eq!(p, "<string>0.1.0</string>");
        assert!(render_version("<string/>", "0.1.0", "t").is_err());
        assert!(render_version("@VERSION@", "0.1.0<x>", "t").is_err());
        let manifest = include_str!("../../packaging/mcp/manifest.json");
        assert!(render_version(manifest, "0.1.0", "manifest.json").is_ok());
    }

    #[test]
    fn msi_versions_are_three_plain_numbers() {
        for v in ["0.11.0", "1.2.3", "0.0.1", "255.255.65535"] {
            assert_eq!(msi_version(v).unwrap(), v);
        }
        for v in [
            "0.12.0-rc.1",
            "1.2.3+build",
            "1.2",
            "1.2.3.4",
            "",
            "256.0.0",
            "0.256.0",
            "0.0.65536",
            "+1.2.3",
            "a.b.c",
        ] {
            let err = msi_version(v).unwrap_err();
            assert!(err.to_string().contains("major.minor.build"), "{v}: {err}");
        }
        assert_eq!(msi_name("0.11.0"), "jidr-0.11.0-x86_64.msi");
    }

    /// The MSI (#50, D54): `main.wxs` uses exactly the `-d` variables
    /// `candle_args` defines and names no build-machine path; it is
    /// per-user, on the user PATH, upgrades in place and stops the daemon
    /// before removing files (Q4, Q19); every `MSI_FILES` entry is in it.
    #[test]
    fn the_msi_is_built_from_main_wxs_with_every_variable_defined() {
        let root = workspace_root();
        let wxs = std::fs::read_to_string(root.join(MSI_SOURCE)).unwrap();
        let inputs = WixInputs {
            version: "0.11.0",
            bin: Path::new("/w/target/release"),
            helper: Path::new("/w/h/jidr-helper"),
            dex: Path::new("/w/h/jidr-fingerprint.dex"),
            root: Path::new("/w"),
        };
        let obj = Path::new("/w/dist/staging/main.wixobj");
        let source = Path::new("/w/packaging/windows/main.wxs");
        let args = candle_args(&inputs, source, obj).unwrap();
        assert_eq!(
            args[..5],
            ["-nologo", "-arch", "x64", "-ext", "WixUtilExtension"]
        );
        assert_eq!(
            args[args.len() - 3..],
            [
                "-out",
                "/w/dist/staging/main.wixobj",
                "/w/packaging/windows/main.wxs"
            ]
        );
        assert!(args.contains(&"-dVersion=0.11.0".to_owned()), "{args:?}");
        // Joined the host's way (`\` on Windows).
        let gui = Path::new("/w/target/release").join("jidr-gui.exe");
        let icon = Path::new("/w").join("apps/jidr-gui/assets/windows/jidr.ico");
        for define in [
            format!("-dJidrGuiExe={}", gui.display()),
            format!("-dIcon={}", icon.display()),
        ] {
            assert!(args.contains(&define), "{define}: {args:?}");
        }
        // The files the defines name exist in the workspace.
        for (name, value) in wix_defines(&WixInputs {
            root: &root,
            ..inputs
        })
        .unwrap()
        {
            if ["LicenseApache", "LicenseGpl", "Notice", "Icon"].contains(&name) {
                assert!(Path::new(&value).is_file(), "{name}: {value}");
            }
        }

        let defined: std::collections::BTreeSet<String> = args
            .iter()
            .filter_map(|a| a.strip_prefix("-d"))
            .filter_map(|a| a.split_once('=').map(|(k, _)| k.to_owned()))
            .collect();
        let used: std::collections::BTreeSet<String> = wxs
            .split("$(var.")
            .skip(1)
            .filter_map(|rest| rest.split_once(')').map(|(k, _)| k.to_owned()))
            .collect();
        assert_eq!(defined, used);

        for needle in [
            r#"InstallScope="perUser""#,
            r#"<Directory Id="LocalAppDataFolder">"#,
            r#"Name="Programs""#,
            r#"<Directory Id="INSTALLFOLDER" Name="Jidr">"#,
            r#"Root="HKCU""#,
            r#"System="no""#,
            r#"Part="last""#,
            r#"Permanent="no""#,
            r#"<Shortcut Id="JidrShortcut" Name="Jidr" Target="[INSTALLFOLDER]jidr-gui.exe""#,
            r#"<Property Id="ARPPRODUCTICON" Value="jidr.ico" />"#,
            "<MajorUpgrade",
            "DowngradeErrorMessage=",
            r#"&quot;[INSTALLFOLDER]jidr.exe&quot; daemon stop"#,
            r#"Execute="deferred" Impersonate="yes" Return="ignore""#,
            r#"<Custom Action="StopDaemon" Before="RemoveFiles">REMOVE~="ALL"</Custom>"#,
            // The app is closed first, so it can't restart the daemon.
            r#"<util:CloseApplication Id="CloseJidrApp" Target="jidr-gui.exe" CloseMessage="yes""#,
            r#"RebootPrompt="no" TerminateProcess="1""#,
            r#"<Custom Action="WixCloseApplications" Before="StopDevices">"#,
            // Devices stop on a real uninstall only, before the daemon.
            r#"&quot;[INSTALLFOLDER]jidr.exe&quot; device stop --all"#,
            r#"<Custom Action="StopDevices" Before="StopDaemon">REMOVE~="ALL" AND NOT UPGRADINGPRODUCTCODE</Custom>"#,
        ] {
            assert!(wxs.contains(needle), "main.wxs lacks {needle}");
        }
        // Every folder it creates under the profile has a RemoveFolder (ICE64).
        for dir in [
            "INSTALLFOLDER",
            "LocalProgramsFolder",
            "HelperFolder",
            "HelperArchFolder",
        ] {
            assert!(
                wxs.contains(&format!(r#"Directory="{dir}""#)),
                "no RemoveFolder for {dir}"
            );
        }
        // A fixed, braced UpgradeCode.
        let code = wxs
            .split("UpgradeCode=\"")
            .nth(1)
            .and_then(|r| r.split_once('"'))
            .map(|(c, _)| c)
            .unwrap();
        assert!(
            code.len() == 38 && code.starts_with('{') && code.ends_with('}'),
            "{code}"
        );
        // No build-machine paths.
        for bad in [":\\", "C:/", "/Users/", "/home/", "target\\release"] {
            assert!(!wxs.contains(bad), "main.wxs names a build path ({bad})");
        }
        for file in MSI_FILES {
            let name = file.rsplit('/').next().unwrap();
            assert!(wxs.contains(&format!(r#"Name="{name}""#)), "{file}");
        }

        let light = light_args(obj, Path::new("/w/dist/jidr-0.11.0-x86_64.msi")).unwrap();
        assert_eq!(
            light,
            [
                "-nologo",
                "-ext",
                "WixUtilExtension",
                "-spdb",
                "-sice:ICE61",
                "-out",
                "/w/dist/jidr-0.11.0-x86_64.msi",
                "/w/dist/staging/main.wixobj",
            ]
        );
    }

    #[test]
    fn wix_tools_come_from_wix_then_path() {
        let tmp = std::env::temp_dir().join(format!("jidr-wix-{}", std::process::id()));
        std::fs::remove_dir_all(&tmp).ok();
        let wix = tmp.join("WiX Toolset v3.14");
        let on_path = tmp.join("tools");
        std::fs::create_dir_all(wix.join("bin")).unwrap();
        std::fs::create_dir_all(&on_path).unwrap();
        std::fs::write(wix.join("bin/candle.exe"), b"MZ").unwrap();
        std::fs::write(on_path.join("candle.exe"), b"MZ").unwrap();
        std::fs::write(on_path.join("light.exe"), b"MZ").unwrap();
        let path = std::env::join_paths([tmp.join("nothing"), on_path.clone()]).unwrap();

        let candle = wix_tool("candle.exe", Some(wix.as_os_str()), Some(&path));
        let light = wix_tool("light.exe", Some(wix.as_os_str()), Some(&path));
        let no_wix = wix_tool("candle.exe", None, Some(&path));
        let none = wix_tool("candle.exe", None, None);
        std::fs::remove_dir_all(&tmp).unwrap();
        assert_eq!(candle.unwrap(), wix.join("bin/candle.exe"));
        assert_eq!(light.unwrap(), on_path.join("light.exe"));
        assert_eq!(no_wix.unwrap(), on_path.join("candle.exe"));
        let err = none.unwrap_err().to_string();
        assert!(
            err.contains("candle.exe") && err.contains("WiX Toolset v3.14"),
            "{err}"
        );
    }

    #[test]
    fn msiexec_admin_args_are_quoted() {
        let args = msiexec_admin_args(
            Path::new("/w/my dist/jidr-0.11.0-x86_64.msi"),
            Path::new("/w/my dist/staging/msi"),
            Path::new("/w/my dist/staging/msi-admin.log"),
        )
        .unwrap();
        assert_eq!(
            args,
            [
                "/a",
                "\"/w/my dist/jidr-0.11.0-x86_64.msi\"",
                "/qn",
                "TARGETDIR=\"/w/my dist/staging/msi\"",
                "/l*v",
                "\"/w/my dist/staging/msi-admin.log\"",
            ]
        );
        assert!(msiexec_admin_args(Path::new("a\"b"), Path::new("t"), Path::new("l")).is_err());
    }

    /// The MSI's administrative extract: the install folder is found, its
    /// files are complete, and `jidr.exe` / `jidr-gui.exe` pass only there.
    #[test]
    fn msi_extract_is_checked_and_scanned() {
        let tmp = std::env::temp_dir().join(format!("jidr-msi-extract-{}", std::process::id()));
        std::fs::remove_dir_all(&tmp).ok();
        let folder = tmp.join("LocalAppDataFolder/Programs/Jidr");
        std::fs::create_dir_all(folder.join("helper/x86_64")).unwrap();
        std::fs::write(folder.join("jidr.exe"), b"MZ\x90\0").unwrap();
        std::fs::write(folder.join("jidr-gui.exe"), b"MZ\x90\0").unwrap();
        std::fs::write(folder.join("helper/x86_64/jidr-helper"), b"\x7fELF\x02").unwrap();
        std::fs::write(folder.join("helper/jidr-fingerprint.dex"), b"dex\n035").unwrap();
        for name in ["LICENSE-APACHE", "LICENSE-GPL", "NOTICE"] {
            std::fs::write(folder.join(name), b"text").unwrap();
        }
        // The admin image keeps a copy of the MSI (an OLE compound file).
        std::fs::write(
            tmp.join("jidr-0.11.0-x86_64.msi"),
            [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1],
        )
        .unwrap();

        let found = msi_install_folder(&tmp).unwrap();
        let missing = missing_msi_files(&found);
        let clean = scan_msi_extract(&tmp, &found).unwrap();

        std::fs::create_dir_all(tmp.join("Other")).unwrap();
        std::fs::write(tmp.join("Other/jidr-gui.exe"), b"MZ\x90\0").unwrap();
        std::fs::write(folder.join("extra.dll"), b"MZ\x90\0").unwrap();
        let dirty = scan_msi_extract(&tmp, &found).unwrap();
        std::fs::remove_file(folder.join("NOTICE")).unwrap();
        let missing_notice = missing_msi_files(&found);
        std::fs::write(tmp.join("Other/jidr.exe"), b"MZ\x90\0").unwrap();
        let two = msi_install_folder(&tmp);
        std::fs::remove_dir_all(&tmp).unwrap();

        assert_eq!(found, folder);
        assert!(missing.is_empty(), "{missing:?}");
        assert!(clean.is_empty(), "{clean:?}");
        let paths: Vec<_> = dirty
            .iter()
            .map(|f| f.path.strip_prefix(&tmp).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            paths,
            [
                PathBuf::from("LocalAppDataFolder/Programs/Jidr/extra.dll"),
                PathBuf::from("Other/jidr-gui.exe"),
            ]
        );
        assert_eq!(missing_notice, ["NOTICE"]);
        assert!(two.unwrap_err().to_string().contains("2 folders"));
    }
}
