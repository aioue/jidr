# What stays the same in Jidr 1.x

A script, a CI job or an agent that works with Jidr 1.0 keeps working with every 1.x release. Something it relies on is removed or changed only in 2.0.

This starts with 1.0.0. Until then, any release can change anything, and the [changelog](../CHANGELOG.md) says what.

## What the promise covers

| Part | What stays |
|---|---|
| Commands | The names, arguments, flags and aliases in [cli.md](cli.md), and what they do |
| `--json` output | The envelope (`jidr_json`, `ok`, `result`, `error`), and the name, type and meaning of each documented field |
| Exit codes | Codes 0 to 9 and what each one means. An interactive shell on a remote host exits with that shell's own code |
| Environment | `JIDR_HOME`, `JIDR_LOG`, `JIDR_HOST`, `JIDR_SSH`, `JIDR_SDK_REPO` and `JIDR_RESTART_STALE` |
| Control protocol | The methods, params, results, error codes and events in [control-protocol.md](control-protocol.md) |
| MCP | The tool names, their params and the fields of their results in [mcp.md](mcp.md) |
| Your devices | A newer 1.x opens the devices, snapshots, settings and saved hosts of an older 1.x |

## What a 1.x release can still do

- **Add:** commands, flags, optional params, result fields, events, error codes and exit codes above 9. Ignore fields and events you don't know, and treat an unknown error code or exit code as a failure.
- **Fix:** something that doesn't do what the docs say, even if a script relied on it. This includes refusing input that used to be accepted and did nothing.
- **Close a security hole,** even if that breaks something.
- **Follow Google, Apple and Magisk:** when they change or remove something Jidr needs, a feature can change or stop working on the versions affected.

Every one of these that a script could notice is in the changelog.

## What it doesn't cover

- **Text for people:** output without `--json`, messages, progress and logs. Use `--json` and the exit code in scripts.
- **The desktop app's** layout, texts and shortcuts.
- **Files in Jidr's data folder.** Use the commands to read or change them.
- **The Rust crates** in this repository. They have no stable API.
- **Going back:** an older Jidr may not open what a newer one saved.
- **Anything marked beta** in the docs, and the rows marked 🚧 in [parity.md](parity.md).
- **The environment variables** in cli.md that aren't in the table above. They are for tests and setup.

## When something has to go

It is marked as deprecated in the docs and the changelog, with what to use instead. The CLI says so on stderr, never in the `--json` output. It keeps working for at least three months and until the next major version, whichever is later.

## Version numbers

- **Jidr** follows [semantic versioning](https://semver.org): 1.x.y adds and fixes, and 2.0.0 can break.
- **The protocol** is `1.0` for all of Jidr 1.x. It changes only when the protocol breaks, so a 1.x client and a 1.x server on another machine can talk even when their releases differ. An older server refuses a command or param it doesn't have.
- **`jidr_json`** is `1` and changes only when the envelope breaks.
- **On one machine,** the client and the daemon must still be the same release, also for a program of your own that speaks the protocol. `--restart-stale` replaces an older daemon.
