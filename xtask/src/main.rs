//! `cargo xtask <task>`: build automation for the Jidr workspace.

#[cfg(test)]
mod ci_matrix;
mod fingerprint_dex;
mod helper;
mod i18n;
mod license_check;
mod pe;
mod release;
mod sim_runner;
mod skills;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};

const USAGE: &str = "\
usage: cargo xtask <task>

tasks:
  ci [lint|test]  lint: fmt --check, clippy -D warnings; test: nextest, license-check, skills-check,
                  i18n --check (default: both)
  license-check   fail if an Apache-2.0 crate links Slint or the GPL GUI crates (D18)
  skills-check    check skills/*/SKILL.md frontmatter and their `jidr` commands (D43)
  i18n            extract the app's strings and update its translation catalogs (--check: verify only)
  helper          build the rooted on-device helper for the guest (ADR-0003)
  fingerprint-dex build the fingerprint scenario injector for the guest (D52)
  sim-runner      build the XCTest input runner for iOS Simulators and print its .xctestrun
  e2e-mac         full arm64 end-to-end gate on Apple Silicon (release gate, D28)
  release         build the release artifacts: the macOS DMG, the Linux x86_64 tarball or the Windows x86_64 zip (#50)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("ci") => ci(&args[1..]),
        Some("license-check") => license_check::run(),
        Some("skills-check") => skills::run(),
        Some("i18n") => i18n::run(&args[1..]),
        Some("helper") => helper::run(&args[1..]),
        Some("fingerprint-dex") => fingerprint_dex::run(&args[1..]),
        Some("sim-runner") => sim_runner::run(&args[1..]),
        Some("e2e-mac") => e2e_mac(),
        Some("release") => release::run(&args[1..]),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => {
            println!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("xtask: error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// The cargo binary that invoked us (respects rustup overrides).
pub(crate) fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".into())
}

pub(crate) fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Runs a command in the workspace root and fails if it exits non-zero.
pub(crate) fn run(program: &str, args: &[&str]) -> Result<()> {
    run_with_env(program, args, &[])
}

/// [`run`] with extra environment variables.
fn run_with_env(program: &str, args: &[&str], env: &[(&str, &Path)]) -> Result<()> {
    println!("xtask: $ {program} {}", args.join(" "));
    let status = Command::new(program)
        .args(args)
        .envs(env.iter().copied())
        .current_dir(workspace_root())
        .status()
        .with_context(|| format!("spawning {program}"))?;
    if !status.success() {
        bail!("`{program} {}` failed with {status}", args.join(" "));
    }
    Ok(())
}

/// Tells `jidr-testkit` where the prebuilt fake tool is.
const FAKE_TOOL_ENV: &str = "JIDR_FAKE_TOOL";

/// Builds `jidr-fake-tool` (the tests' fake `adb`, `emulator`, `simctl`)
/// once for the test run, so `jidr-testkit` doesn't build it in every test
/// process, and returns its path.
fn fake_tool() -> Result<PathBuf> {
    run(&cargo(), &["build", "-p", "jidr-fake-tool", "--locked"])?;
    let root = workspace_root();
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(|t| root.join(t))
        .unwrap_or_else(|| root.join("target"));
    Ok(target
        .join("debug")
        .join(format!("jidr-fake-tool{}", std::env::consts::EXE_SUFFIX)))
}

/// The full gate. CI runs its two halves as two jobs: they share almost no
/// compiled code, so one after the other only makes everyone wait.
fn ci(args: &[String]) -> Result<()> {
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {
            ci_lint()?;
            ci_test()?;
        }
        ["lint"] => ci_lint()?,
        ["test"] => ci_test()?,
        _ => bail!("usage: cargo xtask ci [lint|test]"),
    }
    println!("xtask: ci ok");
    Ok(())
}

fn ci_lint() -> Result<()> {
    let cargo = cargo();
    run(&cargo, &["fmt", "--all", "--check"])?;
    run(
        &cargo,
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
    )
}

fn ci_test() -> Result<()> {
    let cargo = cargo();
    let fake_tool = fake_tool()?;
    run_with_env(
        &cargo,
        &[
            "nextest",
            "run",
            "--workspace",
            "--locked",
            "--no-tests=pass",
        ],
        &[(FAKE_TOOL_ENV, &fake_tool)],
    )?;
    license_check::run()?;
    skills::run()?;
    i18n::run(&["--check".into()])
}

/// Release gate on an Apple Silicon Mac: every emulator test on arm64 images, then the
/// end-to-end scripts. Missing scripts fail the gate.
fn e2e_mac() -> Result<()> {
    if !(cfg!(target_os = "macos") && cfg!(target_arch = "aarch64")) {
        bail!("e2e-mac runs only on Apple Silicon macOS");
    }
    // The helper's emulator tests push this build (ADR-0003).
    helper::build(&["aarch64"])?;
    // The fingerprint scenario tests push this dex (D52).
    fingerprint_dex::build()?;
    let cargo = cargo();
    let fake_tool = fake_tool()?;
    run_with_env(
        &cargo,
        &[
            "nextest",
            "run",
            "--workspace",
            "--features",
            "emulator",
            "--no-tests=pass",
        ],
        &[
            (FAKE_TOOL_ENV, &fake_tool),
            ("JIDR_TEST_LONG_RECORDING", Path::new("1")),
        ],
    )?;
    for script in [
        "scripts/e2e-cli.sh",
        "scripts/e2e-root.sh",
        "scripts/e2e-studio-untouched.sh",
    ] {
        if !workspace_root().join(script).exists() {
            bail!("{script} is missing");
        }
        run("bash", &[script])?;
    }
    println!("xtask: e2e-mac ok");
    Ok(())
}
