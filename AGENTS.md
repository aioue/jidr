# Jidr (جذر): rules for AI coding agents

Jidr is an open-source Genymotion Desktop alternative in Rust with one-click rooted Android devices. These are the rules an agent (and any contributor) follows when changing it. [CONTRIBUTING.md](CONTRIBUTING.md) has the human-facing version with setup steps. Product and architecture decisions are in [docs/decisions/log.md](docs/decisions/log.md) (cited as `D<n>`) and the ADRs next to it. Don't change a decision as a side effect of other work: propose it in an issue first.

## Architecture in one paragraph

`jidr daemon` owns all device state and drives the AOSP emulator (gRPC `EmulatorController`, the telnet console, `adb`). The GUI (`apps/jidr-gui`), the CLI (`apps/jidr`) and the MCP server (`jidr mcp`) are thin clients over JSON-RPC 2.0 / NDJSON on a Unix socket. Every user action is a protocol command; UI-only view state (window size, zoom, panel layout) stays in the GUI. Providers (`jidr-daemon` core, `jidr-widgets`, `jidr-root`) register commands through the `CommandProvider` trait in `jidr-core`. USB phones (`physical.*`, D46) and iOS simulators (`simulator.*` over `simctl`, D50) are separate command families, not Jidr devices.

## Repository map

| Path | Contents | Licence |
|---|---|---|
| `crates/jidr-core` | model, error codes, protocol types, the `CommandProvider` trait | Apache-2.0 |
| `crates/jidr-proto` | gRPC code from the emulator's `emulator_controller.proto` / `snapshot_service.proto` | Apache-2.0 |
| `crates/jidr-adb` | wraps the `adb` binary | Apache-2.0 |
| `crates/jidr-simctl` | wraps Xcode's `simctl` for iOS simulators (D50) | Apache-2.0 |
| `crates/jidr-sdk` | SDK discovery and install, license consent, AVDs, hardware profiles, download cache | Apache-2.0 |
| `crates/jidr-backend` | `Backend` trait and the AOSP emulator backend (launch, ports, boot wait, console, gRPC) | Apache-2.0 |
| `crates/jidr-daemon` | command registry, JSON-RPC server, jobs, events, locks | Apache-2.0 |
| `crates/jidr-client` | protocol client used by the CLI, the GUI and MCP | Apache-2.0 |
| `crates/jidr-mcp` | MCP server | Apache-2.0 |
| `crates/jidr-widgets` | provider for sensors, phone, network, GPS, dev tools, media, snapshots | Apache-2.0 |
| `crates/jidr-cpio` | ramdisk cpio and gz/lz4/xz codecs | Apache-2.0 |
| `crates/jidr-root` | provider for root modes (adb, Magisk, verify, revert, build props) | Apache-2.0 |
| `crates/jidr-tls` | keys, pins, pairing tokens and rustls configs for remote hosts over TLS (D57) | Apache-2.0 |
| `crates/jidr-fake-tool` | tests only: a fake `adb`, `emulator` or `simctl` driven by a JSON rule file, so fakes need no `sh` | Apache-2.0 |
| `crates/jidr-testkit` | tests only: installs `jidr-fake-tool` as a fake with its rules or a Rust handler | Apache-2.0 |
| `crates/jidr-ui` | Slint GUI library | **GPL-3.0-only** |
| `apps/jidr` | the `jidr` binary: CLI, `daemon` and `mcp` subcommands | Apache-2.0 |
| `apps/jidr-gui` | the GUI binary | **GPL-3.0-only** |
| `xtask` | `ci`, `license-check`, `e2e-mac`, `release`, `sim-runner` | Apache-2.0 |
| `helpers/jidr-sim-runner` | XCTest runner for iOS simulator input (Swift), shipped as source and built on the user's Mac (D50) | Apache-2.0 |
| `helpers/jidr-fingerprint` | the fingerprint scenario injector (Java, run with `app_process` as the shell user), built into a dex by `cargo xtask fingerprint-dex` and shipped next to the on-device helper (D52) | Apache-2.0 |
| `skills/` | agent skills (`skills/<name>/SKILL.md`, D43), checked by `cargo xtask skills-check` | Apache-2.0 |
| `site/` | the jidr.ly site (Astro, not in the Cargo workspace) | Apache-2.0 |
| `docs/design/` | design tokens (`tokens.json`, the single source for app and site), CSS and component specs | — |

Dependency versions live in the root `[workspace.dependencies]`; crates use `foo.workspace = true`.

## Licensing (D18)

- Apache-2.0 everywhere except `crates/jidr-ui` and `apps/jidr-gui`, which are GPL-3.0-only because they link Slint.
- The CLI, the daemon, MCP and every other Apache crate must never depend on Slint or the GUI crates. `cargo xtask license-check` (part of `cargo xtask ci`) enforces this.

## Clean-room rules (non-negotiable)

See [docs/clean-room.md](docs/clean-room.md). In short: use only Genymotion's public docs and the public AOSP emulator protos and docs, plus behaviour you observe by running the SDK tools. Never decompile, string-dump or inspect Genymotion binaries. Never copy GPL code (Magisk, rootAVD); you may read their scripts to learn the documented ramdisk layout. Never bundle Google SDK binaries, system images or Magisk. No Google, Android or Genymotion logos. Log any non-obvious source in the clean-room file.

## Code rules

- Rust edition 2024, toolchain pinned in `rust-toolchain.toml`.
- Never crash: `unwrap`, `expect`, `panic!`, `todo!`, `unimplemented!` and `dbg!` are denied outside tests (workspace lints and `clippy.toml`). Return typed errors (`jidr_core::JidrError`). Integration-test files (`tests/*.rs`) start with `#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`, because clippy's test allowance only covers `#[test]` fns and `#[cfg(test)]` modules.
- `unsafe` is denied by default. A crate that truly needs it allows it locally with a comment explaining why.
- Every bug fix gets a regression test.
- Every string the app shows is translatable (issue #29): `@tr("…")` in `.slint`, `tr!` / `trn!` from `crate::i18n` in the GUI's Rust code, never a bare literal. Run `cargo xtask i18n` after changing strings, then add the translations (`crates/jidr-ui/i18n/README.md` has the rules and glossary). Arabic placeholders sit inside U+2068 … U+2069. The CLI, the daemon and MCP stay English.
- Emulators launch with `-gpu host` on macOS (ADR-0001: `auto` falls back to software rendering under `-no-window`); Linux desktops use `host` and retry once with `swiftshader` when the GPU fails; headless hosts and CI on Linux KVM use `swiftshader` (`swiftshader_indirect` is deprecated, D55).
- Android Studio's SDK and AVDs are read-only (D3). Jidr's own SDK lives in `~/Library/Application Support/Jidr/sdk`. Tests create AVDs in temp dirs, never in `~/.android/avd`.
- Never accept a Google SDK license on a user's behalf outside a test context.

## Tests

- `cargo nextest run -p <crate>` runs unit and integration tests offline. `jidr_daemon::testing::TestDaemon` (feature `testing`) gives a daemon with a fake backend and a fake SDK.
- Fake tools are `jidr-fake-tool` copies installed with `jidr_testkit::install_fake` (rules) or `install_fake_fn` (a Rust handler), never `#!/bin/sh` scripts: they must run on Windows. `CONTRIBUTING.md` shows how.
- Tests that need a running emulator sit behind each crate's `emulator` feature (`cargo nextest run -p <crate> --features emulator`). They read:
  - `JIDR_TEST_SDK`: the SDK root (default `~/Library/Android/sdk`, used read-only);
  - `JIDR_TEST_IMAGE`: the sdkmanager package of the image (default on Apple Silicon `system-images;android-31;google_apis;arm64-v8a`);
  - `JIDR_TEST_API`: its API level.
- `JIDR_TEST_PHONE_SERIAL` names a USB phone (debugging on, authorized) for `cargo nextest run -p jidr-daemon --test physical_device`; without it the test skips. It only reads and copies one file under `/sdcard/Download/jidr-test/`.
- On a pull request, CI also builds, lints and tests the workspace on `windows-latest` (job `build, clippy, tests (Windows)`, non-required, D54). When the release code changes, the job `Windows x86_64 zip` builds the unsigned `jidr-<version>-x86_64-pc-windows-msvc.zip` and per-user MSI, smoke-tests the MSI's install, upgrade and uninstall (`packaging/windows/smoke.ps1`) and uploads the MSI as the artifact `windows-msi`. The job `emulator tests (Windows WHPX, API 35, <shard>)` runs a subset of the emulator tests on `windows-2025` (API 35 x86_64, WHPX, `-gpu swiftshader`, six shards, non-required; the left-out binaries are in `docs/parity.md`). Code behind `cfg(windows)` can't be compiled on a Mac: keep it thin and let `build, clippy, tests (Windows)` compile it. CI runs the emulator tests on Linux KVM with x86_64 images (API 30, 33, 35 and 37.0). `cargo xtask e2e-mac` is the arm64 release gate on an Apple Silicon Mac (D28).

## Keep builds cheap

Several agents often work on one Mac at the same time, each in its own git worktree, and builds are where the CPU, RAM and disk go.

- Name the test target while you iterate: `cargo nextest run -p <crate> --test <file> <test name>` (or `--lib`). With only `-p <crate>` and a test name, cargo still builds and links every test binary of that crate (26 in `jidr-daemon`, 18 in `jidr-root`).
- `jidr-ui` and `jidr-gui` compile Slint and are the slowest crates by far. Check the crates you changed (`cargo clippy -p <crate> --all-targets`), and leave `--workspace`, `-p jidr-ui` and `cargo xtask ci` for when the UI changed or for the one run before the pull request.
- One heavy job at a time on the machine: don't start a second `cargo` build, or a build next to an emulator test, in the background. A booted emulator takes 2–4 GB of RAM, and an overloaded machine shows up as boot timeouts and flaky UI tests, not as a slow build.
- Use the worktree's own `target/`; don't make more with `CARGO_TARGET_DIR`. A full one is 8–16 GB and costs a cold build of several minutes. Delete `target/` when the work in a worktree is done.

## Protocol

The control protocol is frozen at the tag `protocol-v0.1` ([docs/control-protocol.md](docs/control-protocol.md)). Any change to the wire format, an existing command's params or result, error codes or event topics needs a row in that file's changelog. New commands from providers are additive. The generated command reference is kept in sync by `cargo nextest run -p jidr protocol_doc` (`JIDR_UPDATE_DOCS=1` rewrites it).

## Before you open a pull request

1. `cargo xtask ci` passes: fmt, clippy, tests, the licence check, the skills check and the translation check.
2. If you touched a crate with emulator tests, run them for that crate if you have an image.
3. Docs that describe the change are updated (`docs/cli.md`, `docs/mcp.md`, `docs/root.md`, the protocol changelog, and `skills/` when a command an agent uses changes).
4. One conventional commit per logical change (`feat(daemon): …`, `fix(widgets): …`, `docs: …`). Release notes are generated from them.
5. Never push to `main`; open a pull request. Don't push or publish anything without the maintainer asking.

## Useful commands

```bash
cargo xtask ci                                   # fmt, clippy, tests, license-check, skills-check, i18n --check
cargo xtask license-check                        # D18 split-licensing guard
cargo xtask skills-check                         # skills' frontmatter and jidr commands (D43)
cargo xtask sim-runner                           # build the iOS simulator input runner (needs Xcode)
cargo xtask fingerprint-dex                       # build the fingerprint scenario injector (needs a JDK)
cargo xtask i18n                                 # extract the app's strings into crates/jidr-ui/i18n (--check: verify)
cargo nextest run -p <crate>                     # unit + integration tests
cargo nextest run -p <crate> --features emulator # needs an emulator image
cargo xtask e2e-mac                              # release gate on Apple Silicon (D28)
scripts/seed-target.sh                           # in a new git worktree, before the first cargo command: clone a sibling's target/ (copy-on-write) instead of a full first build
cd site && npm ci && npm run build               # the site
```
