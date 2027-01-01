# Contributing to Jidr

Thanks for helping. Bug reports, fixes, features and docs are all welcome. This page covers setting up, the rules the code follows, and how a change gets merged.

## Before you start

- **Bugs:** open an issue with your macOS version, Mac model, the Android image (for example `35:google_apis`), the command or steps, and what you saw. `jidr --json …` output and the daemon log help.
- **Features:** check the issues labelled [`upcoming feature`](https://github.com/jidr-dev/jidr/labels/upcoming%20feature) first, then open an issue to agree on the approach before writing a large change.
- **Security issues:** don't open a public issue; follow [SECURITY.md](SECURITY.md).

## Setup

You need an Apple Silicon Mac with macOS 14 or later for the arm64 emulator tests. Everything, the app included, also builds on x86_64 Linux (D55) with `libfontconfig1-dev`, `libxkbcommon-dev` and `libudev-dev` installed (Debian and Ubuntu names); the Linux emulator tests need KVM. On x86_64 Windows 11 (D54) the workspace builds with the Visual Studio Build Tools (the "Desktop development with C++" workload) and the pinned Rust toolchain; the C dependencies need neither NASM nor CMake (ADR-0005, spike 6). Windows has no `sh`, so use `jidr-fake-tool` for fakes (see below). The `cargo xtask release` there builds the CLI zip and the per-user MSI, and needs the WiX Toolset v3.14 (its installer sets `%WIX%`, where xtask finds `candle.exe` and `light.exe`). Working on iOS simulators (`jidr-simctl`, `helpers/jidr-sim-runner`) needs full Xcode with an iOS simulator runtime. The fingerprint scenario emulator tests and `cargo xtask release` need a JDK 11 or later for `cargo xtask fingerprint-dex` (D52).

```bash
brew install protobuf                     # protoc, for the gRPC bindings
curl https://sh.rustup.rs -sSf | sh       # rustup installs the pinned toolchain on first build
cargo install cargo-nextest --locked      # the test runner
git clone https://github.com/jidr-dev/jidr && cd jidr
cargo xtask ci                            # fmt, clippy, tests, licence check, skills check, translation check
```

For the emulator tests you need an Android SDK with the emulator and one system image. Android Studio's SDK works and is only read, never modified. The tests use `system-images;android-31;google_apis;arm64-v8a` by default; override it with `JIDR_TEST_SDK`, `JIDR_TEST_IMAGE` and `JIDR_TEST_API`.

```bash
cargo nextest run -p jidr-widgets --features emulator
```

For the site: `cd site && npm ci && npm run dev`.

## How the code is organised

[AGENTS.md](AGENTS.md) has the architecture, a map of every crate, the licensing split and the protocol rules. Product and architecture decisions are in [docs/decisions/](docs/decisions/). If your change contradicts one, raise it in an issue first.

## Rules the code follows

- **Never crash.** `unwrap`, `expect`, `panic!`, `todo!`, `unimplemented!` and `dbg!` are denied outside tests. Return `jidr_core::JidrError`.
- **No `unsafe`** unless a crate truly needs it, allowed locally with a comment explaining why.
- **Every bug fix comes with a regression test.**
- **Split licensing.** The GUI crates are GPL-3.0-only because they link Slint; everything else is Apache-2.0 and must never depend on Slint or the GUI. `cargo xtask license-check` enforces it.
- **Clean room.** Use only Genymotion's public docs, the public AOSP emulator protos and docs, and behaviour you observe by running the SDK tools. Never decompile or inspect Genymotion binaries, never copy GPL code (Magisk, rootAVD), never bundle Google's SDK, system images or Magisk. Details in [docs/clean-room.md](docs/clean-room.md).
- **Protocol changes** that touch the wire format, an existing command, error codes or events need a row in the changelog of [docs/control-protocol.md](docs/control-protocol.md). Regenerate the command reference with `JIDR_UPDATE_DOCS=1 cargo nextest run -p jidr protocol_doc`.
- **Android Studio's SDK and AVDs stay read-only.** Tests create AVDs in temporary directories.
- **Every app string is translatable.** `.slint` text goes through `@tr("…")`, and strings the GUI's Rust code shows go through `tr!` / `trn!` (`crates/jidr-ui/src/i18n.rs`). After adding or changing one, run `cargo xtask i18n` to update the catalogs. A new string shows in English until it's translated. `cargo xtask ci` lists what's missing and fails until every language has it. Rules and glossary: [crates/jidr-ui/i18n/README.md](crates/jidr-ui/i18n/README.md).

## Writing a fake tool

Tests stand in for `adb`, `emulator`, `simctl` and the other tools with `jidr-fake-tool`, never with a `#!/bin/sh` script: Windows has no `sh`. `jidr_testkit::install_fake(dir, name, rules)` copies it as `<dir>/<name>` (plus `.exe` on Windows) and writes the rules next to it, as `<name>.fake.json`. Rules are tried in order, and the first that matches acts.

```rust
let adb = jidr_testkit::install_fake(dir.path(), "adb", &json!([
    { "args": ["shell", "id*"], "skip_serial": true, "stdout": "uid=0(root)\n" },
    { "args": ["reconnect"], "skip_serial": true, "touch": "reconnected" },
    { "args": ["shell"], "skip_serial": true, "if_exists": "reconnected", "stdout": "ok\n" },
    { "args": ["shell"], "skip_serial": true, "stderr": "error: device offline\n", "exit": 1 },
    { "stdout": "ok\n" }
]))?;
```

| Field | What it does |
|---|---|
| `args` | Patterns for the leading arguments. `*` matches any run of characters (`"*"` is any argument, `"id*"` any argument starting with `id`). Extra arguments still match. No `args`: any call. |
| `skip_serial` | Drops leading `-s <serial>` pairs before matching `args`. |
| `arg_equals` | Matches only when some argument, anywhere, equals it (a fake `ssh`'s destination). |
| `if_exists`, `unless_exists` | Matches only while a file exists, or doesn't. Use a file for state that changes between calls. |
| `log_args_to` | Appends every argument, `-s` pairs included, as one line. |
| `wait_for`, `wait_ms` | Waits until a file exists, for at most `wait_ms` (10 s by default). |
| `touch` | Creates a file. |
| `stdout`, `stderr` | Printed as is. `{env:NAME}` becomes the fake's `$NAME`. |
| `sleep_ms` | Keeps running this long after printing (a boot, a stream). |
| `exit` | The exit code, 0 by default. |
| `bridge`, `bridge_first_line`, `stop_file` | A fake `ssh` (Unix): connects to the socket, writes the first line, pumps stdin and stdout through it until a side closes (exit 0). When `stop_file` appears it is removed and the fake exits with `exit`, else 255. |
| `half_open` | With `stop_file`: the fake exits, but its connection to the socket stays open until the daemon closes it, as after a network failure (`FakeSsh::HalfOpenBridge`). |
| `exec`, `exec_args`, `exec_env` | A fake `ssh` that runs a program with `exec_args` as its arguments (each `{env:X}` expanded) and the extra env, without the caller's own arguments, and exits with its status. |

Relative paths are relative to the fake's folder. `jidr_testkit::set_rules` swaps the rules of an installed fake. `jidr_testkit::install_fake_ssh_hosts` installs one fake `ssh` that reaches a different daemon (or fails) per destination.

A fake that keeps real state (the root tests' adbd and Magisk, the helper's forwards, a simulator's launchd overrides) is a Rust closure instead: `install_fake_fn(dir, name, |call, reply| { … })`. Each call runs it on its own thread in the test process. `call.arg(i)` skips the `-s` pairs, `reply.out` and `reply.err` print, and the return value is the exit code. `reply.wait(d)` sleeps like a running tool and returns false once the code under test kills the fake.

`jidr-testkit` builds `jidr-fake-tool` once per test process. `cargo xtask ci` and CI build it once for the whole run and set `JIDR_FAKE_TOOL` to it; set it yourself to skip the per-process build. `jidr_daemon::testing` (`TestDaemon`, `fake_studio`) and `jidr_helper::testing` (`FakeGuest`) are behind each crate's `testing` feature: turn it on in the `[dev-dependencies]` entry.

## Pull requests

1. Fork, branch from `main`, and keep the change focused.
2. Write [conventional commits](https://www.conventionalcommits.org/): `feat(widgets): …`, `fix(root): …`, `docs: …`, `test: …`, `ci: …`. The type decides the next version and the release notes.
3. Run `cargo xtask ci` and, if you touched a crate with emulator tests and have an image, its emulator tests.
4. Update the docs your change affects.
5. Open the pull request against `main`. CI runs fmt, clippy, tests and the licence check on Linux, clippy on macOS, and the emulator tests on Linux KVM (API 30 and 37.0; `main` and release pull requests also run 33 and 35, and so does a pull request with the label `all-android`). A change only in `apps/`, `jidr-ui` or `jidr-mcp` runs only their emulator tests. A non-required job also runs part of the emulator tests on a Windows runner (`windows-2025`, API 35 under WHPX, six shards); `docs/parity.md` lists what it leaves out. PRs that only touch docs, the site or Markdown skip the emulator jobs.
6. A maintainer review is required before merging.

Emulator tests on shared CI runners can be slow. If one fails in code you didn't touch, say so in the PR; a maintainer can re-run it.

## Releases

Releases are cut from `main` by a release pull request that collects the changes since the last version. Merging it tags the version and builds the signed, notarized DMG. Contributors don't need to do anything for this beyond writing conventional commits.

## Using an AI coding agent

You're welcome to. Point it at [AGENTS.md](AGENTS.md); `CLAUDE.md` does that for Claude Code. You remain responsible for the change: review it, run the checks, and make sure it follows the clean-room rules.

## Licence of contributions

By contributing you agree that your contribution is licensed under the licence of the files you change: Apache-2.0, or GPL-3.0-only for `crates/jidr-ui` and `apps/jidr-gui`.
