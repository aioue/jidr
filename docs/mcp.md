# Jidr for AI agents (MCP)

`jidr mcp` serves the [Model Context Protocol](https://modelcontextprotocol.io) on stdio. Agents get every Jidr command plus fast tools for driving a device: look, tap, type, read the UI. It starts the Jidr daemon if it isn't running.

## Add Jidr to Claude

Claude Code:

```bash
claude mcp add jidr -- jidr mcp
```

On Linux ([cli.md](cli.md#linux)) the command is the same once `jidr` is on your `PATH`; if Claude Code doesn't see it, give the full path: `claude mcp add jidr -- ~/.local/bin/jidr mcp`. The tools are the same as on the Mac, except screen recording of a device.

On Windows ([cli.md](cli.md#windows)) the same `claude mcp add jidr -- jidr mcp` works once `jidr.exe` is on your `PATH`; if Claude Code doesn't see it, give the full path. With the MSI that is `claude mcp add jidr -- "$env:LOCALAPPDATA\Programs\Jidr\jidr.exe" mcp` (PowerShell); with the zip, `"$HOME\Jidr\bin\jidr.exe"`. The tools are the same as on Linux.

Claude Desktop (macOS): download `jidr-mcp-<version>-darwin-arm64.mcpb` from the [latest release](https://github.com/jidr-dev/jidr/releases/latest) and open it, or add Jidr by hand to `~/Library/Application Support/Claude/claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "jidr": { "command": "/opt/homebrew/bin/jidr", "args": ["mcp"] }
  }
}
```

Claude Desktop (Windows, D54): add the same entry to `%APPDATA%\Claude\claude_desktop_config.json`, with the full path to `jidr.exe` and each backslash doubled. With the MSI ([cli.md](cli.md#windows)), `jidr.exe` is in `%LOCALAPPDATA%\Programs\Jidr` and stays there across upgrades, e.g. `"command": "C:\\Users\\you\\AppData\\Local\\Programs\\Jidr\\jidr.exe"`; with the zip it is in `$HOME\Jidr\bin`. The `.mcpb` bundle is macOS-only.

Cursor (`~/.cursor/mcp.json`) takes the same `mcpServers` entry. `jidr uninstall` removes these entries again (D31).

Each release also publishes Jidr to the [MCP Registry](https://registry.modelcontextprotocol.io) as `io.github.jidr-dev/jidr`, pointing at that `.mcpb`.

## Tools

| Tool | Hints | What it does |
|---|---|---|
| `command_list {query?, prefix?, host?}` | read-only | Finds a command for `command_run`, on this machine or on the saved host `host`: by words in its id or description, or else its params (`query`) or by the start of its id (`prefix`). 10 or fewer matches come with their params, types, defaults and which params are files; more come one line each. The JSON Schema of each is in `jidr --json commands` |
| `command_run {command, params, fields?, host?, timeout_s?}` | may be destructive | Runs any command, on this machine or on a saved host (`host`, or a `host/` prefix on `params.device`); long-running ones (boot, image install) are waited for, up to `timeout_s` (900 s), then returned as a job with its `host`. `fields` keeps only those fields of the result (of each entry of a list), e.g. `["name", "status.state"]`; one that isn't there is `null` |
| `hosts_list {}` | read-only | This machine and every saved host MCP serves (only X under `--host X`), each `{host, local, connected, os?, arch?, version?, budget?: {budget_mb, used_mb, free_mb}, error?}`; `host` is `null` for this machine, and `connected` says whether MCP was connected to the host before this call (this machine always is). Hosts are asked at once, 10 s each including the connect (it connects the ones not connected yet, and a connect still going after 10 s goes on for the next call); a host that fails or is late has `error` (`{code, message, data}`) instead of `budget`, and never fails the tool |
| `pool_get {base, host?, ttl_s?, timeout_s?}` | interacts | A throwaway device of your own: a copy-on-write clone of a base, resumed from its snapshot in seconds, on this machine, on the saved host `host`, or with `host: "any"` on the host that has the base and the most free room ([placement](#placement-host-any)). Returns `{lease, device, serial, host, device_ref}` (plus `placed` with `"any"`): `host` is where it runs (`null` for this machine) and `device_ref` is the name to pass as `device` to the other tools (`mini/<name>` on a saved host). Without `ttl_s` the lease lasts as long as this MCP session, plus 2 minutes |
| `pool_release {lease \| device}` | destructive (your clone only) | Gives the clone back: it is stopped and deleted. A `lease` is released on the host it was taken on; a `device` (its `device_ref`) on the host its prefix names |
| `simulator_lease {device_type?, runtime?, host?, ttl_s?, slim?}` | interacts | A fresh iOS simulator of your own (macOS with Xcode, here, on the saved Mac `host`, or with `host: "any"` on the Mac with the most free room), created and booted, with input ready. Returns `{lease, udid, simulator, input, host, device_ref}` (plus `placed` with `"any"`; `device_ref`: the UDID, `mini/<udid>` on a saved host). Without `ttl_s` it lasts as long as this MCP session, plus 2 minutes. Slim by default (D51): about 170 background services are off, so it uses about 1 GB of RAM instead of 4; needs iOS 18.5 or later. Pass `slim: false` for remote push from APNs, StoreKit, iCloud or Siri |
| `simulator_release {lease \| device}` | destructive (your simulator only) | Gives the simulator back: it is shut down and deleted, on the host of its lease or of its `device_ref` |
| `jobs_list {all?, host?}`, `jobs_cancel {job, host?}` | read-only / idempotent | Long-running operations, each with its `host`: on this machine and every saved host already connected, or only on `host` ([Remote hosts](#remote-hosts)) |
| `jobs_wait {job, host?, timeout_s?}` | idempotent | Waits for a job that `command_run` returned as `pending`, on the host it runs on, up to `timeout_s` (900 s; `0` only checks it), and answers as `command_run` would have: the result once it succeeds (the files the command wrote fetched to your paths, a `pool.get` or `simulator.lease` lease recorded, with its `host` and `device_ref`), its error once it fails, or `{job, pending, host}` again while it runs |
| `screenshot {device}` | read-only | PNG of the screen fitted in 1024×1024, plus the screen size and scale |
| `tap {device, x, y, coords?}` | interacts | Tap; coordinates are in the screenshot image unless `coords: "device"` |
| `swipe {device, x1, y1, x2, y2, duration_ms?, coords?}` | interacts | Swipe or drag (scroll, open the app drawer) |
| `type_text {device, text, enter?}` | interacts | Type printable ASCII into the focused field |
| `press_key {device, key}` | interacts | `GoHome`, `GoBack`, `AppSwitch`, `Enter`, `Power`, volume, arrows… |
| `ui_dump {device, full?}` | read-only | What is on the screen: one line per element that has a text or can be used, with its `#id`, state and center, in the coordinates `tap` takes ([the format](#the-screen-in-a-few-lines)). `full: true` returns everything, in device pixels: uiautomator's XML, or XCTest's tree as JSON |
| `logcat_tail {device, lines?, filter?}` | read-only | Recent log lines (the last N lines that match the filter, 100 unless `lines` says otherwise). `filter` takes specs such as `ActivityManager:I`, not logcat options |
| `ca_cert_install {device, path}` | may restart the device | Trust a CA certificate (PEM or DER, on this machine) as a system cert on a running Full-root device, then verify; `root.cacert.list` / `.verify` / `.remove` go through `command_run` |
| `command_run root.writable_system {device, enabled}` | restarts a running device | A writable `/system` on an `adb`-root device, or back to read-only (docs/root.md); refused with `usage` on other root modes, Play Store images and images older than API 31 |
| `proxy_set {device, host?, port}`, `proxy_clear {device}` | idempotent | The device's global HTTP proxy, for Burp or mitmproxy (`host` defaults to `10.0.2.2`, the machine the device runs on, as the emulator sees it) |

The device tools go through the daemon's commands, like every other tool (D53): on an emulator `screenshot` is `media.screenshot {inline: true, max_size: 1024}`, `tap`, `swipe` and `type_text` are `input.tap`, `input.swipe` and `input.text`, `press_key` is `key.press` and `ui_dump` is `ui.dump`. MCP opens no connection to the emulator's gRPC or adb of its own. Their `device` takes `host/device` for a device on a saved host ([Remote hosts](#remote-hosts)).

**USB phones (#92):** `screenshot`, `tap`, `swipe`, `type_text`, `press_key`, `ui_dump` and `logcat_tail` also take the adb serial of a phone plugged into this Mac with USB debugging on (`command_run physical.list` lists them). A name or id that a Jidr device has always means that device: while it is stopped the call fails with its `not_found` "device is not running", and no phone or simulator is used instead. They go through the daemon's `physical.*` commands, which use adb: the screenshot is `screencap` fitted in 1024×1024 (`physical.screenshot {inline: true, max_size: 1024}`), keys are `input keyevent`, and the UI dump (`physical.ui_dump`) stays in `/data/local/tmp`. The other `physical.*` commands (install, push, pull, record, reboot) go through `command_run`; `physical.shell` is destructive and a phone is never agent-owned, so it needs `jidr mcp --allow-destructive`. There's no leasing or locking for phones: an agent should use a phone only when the user names it.

**Files:** `file.push`, `file.pull` and `file.install` go through `command_run`, as do synced folders (#27): `command_run {command: "file.sync.start", params: {device, local, remote?}}` keeps a folder on this Mac copied to the device (one way: a first copy, then each change, deletions included; `.git`, `node_modules` and `.DS_Store` are skipped, and a folder with more than 10000 files is refused unless `max_files` raises it). It returns the sync with its `id` and file count while the first copy runs; `file.sync.list` shows its state, `pushed` count and `last_error`, and `file.sync.stop {id}` ends it. A sync ends by itself when the device stops. Sync only folders the user named: deleting a file there deletes it on the device. This is for a local `jidr mcp`; through `jidr mcp --host` the server can't read a folder here (see [Remote hosts](#remote-hosts)). A file that fails to copy is sent again until it arrives; while `last_error` is set, the device may hold an old or missing file.

Everything else goes through `command_run`. To test an app's fingerprint login, enroll a finger once (see the CLI doc's Fingerprint section), open the app's prompt, then `command_run {command: "fingerprint.scenario", params: {device, scenario}}` with `recognized`, `unrecognized`, `dirty`, `partial`, `insufficient`, `too_fast` or `too_slow` (the last five need API 31 or later); `delivered: false` means nothing was asking for a fingerprint. Another example is playing a WAV on this Mac as the device's microphone for a voice flow: `command_run {command: "audio.inject", params: {device, path, loop?}, timeout_s: 5}` returns the job while it plays, and `command_run {command: "audio.stop", params: {device}}` ends it. A game controller on this computer can drive a device the same way: `command_run {command: "input.gamepad.connect", params: {device}, timeout_s: 5}` returns the job, and `command_run {command: "input.gamepad.disconnect", params: {device}}` ends it. To record the screen with the device's audio: `command_run {command: "media.record", params: {device, max_seconds, audio?}}` (`audio` defaults to `true`; pass `false` for a silent video). The result's `audio` says whether the MP4 has an audio track; it's `false` when the device has no audio or its stream failed, and the recording still succeeds. On Linux and Windows the result's `format` is `webm`: the emulator records it, `path` must end in `.webm`, and it stops at 180 s (`max_seconds` in the result).

### The screen in a few lines

`ui_dump` and the CLI's `input tree`, `phone tree` and `sim tree` print the same outline:

```text
com.example.app: 5 of 48 elements. *=tappable, x,y=center
ScrollView #list 360,640 scrollable
 TextView "Welcome back" 360,120
 *EditText hint="Email" #user 360,300 focused
 *Switch "Remember me" 360,420 off
 *Button "Sign in" #submit 360,540 disabled
```

Indentation shows what is inside what. Layout containers that say nothing and can't be used are left out, and a text over 200 characters is cut with its length. When nothing is listed (a game, a map, a video), take a screenshot. MCP gives the centers in screenshot pixels and the CLI in screen pixels: what each one's `tap` takes.

### Answers

Answers are kept short, since a model pays for them on every later turn:

- A tool with an output schema (`hosts_list`, `pool_get`, `pool_release`, `simulator_lease`, `simulator_release`, `tap`, `swipe`, `type_text`, `press_key`) answers with `structuredContent` and the same JSON as text, as the MCP specification asks. Their answers are small. A client must accept fields the schema doesn't name.
- Every other tool answers once, as text: compact JSON, or plain text for `command_list`, `ui_dump` and `logcat_tail`. `structuredContent` would send long results twice to clients that show the model both, and clients that prefer it drop the text beside it, such as the note of `screenshot` that says what its coordinates mean.
- Jidr errors come back as tool results with `isError: true` and structured `{code, message, data}` (codes as in docs/control-protocol.md), so an agent can recover, e.g. start a stopped device after `not_found`. The text has all three too, for clients that show only the text of an error. An unknown command names similar ones, and wrong params come back with the ones the command takes.

Every tool carries `readOnlyHint`, `destructiveHint`, `idempotentHint` and `openWorldHint` annotations.

**iOS simulators (D50):** `screenshot`, `tap`, `swipe`, `type_text`, `press_key`, `ui_dump` and `logcat_tail` also take a booted simulator's UDID. Coordinates work as on Android (the screenshot image unless `coords: "device"`, which means full-size screenshot pixels). `type_text` types any text; `press_key` knows `GoHome`, `Enter`, `Backspace`, `Tab` and the volume keys (there's no Back key on iOS: tap the app's back button). `ui_dump` lists the elements of the app in front in the same form as on Android; `full: true` returns the XCTest element tree as JSON, with frames in full-size screenshot pixels. The first input on a simulator builds and starts Jidr's XCTest runner (a minute or two the first time; `simulator_lease` does it for you). Everything else (install a build, launch, open a deep link, location, appearance, permissions, push notifications) goes through `command_run simulator.*`.

## Devices for agents (D42)

Use a device of your own, never the user's (for example not `emulator-5554`):

- **iOS:** `simulator_lease` gives each session its own simulator; use its `udid` for everything (`command_run simulator.install {device, app}`, `simulator.launch {device, bundle}`, then screenshot → tap → ui_dump) and call `simulator_release` when done. Never drive simulators you didn't lease; the user's are theirs.
- **Throwaway:** `pool_get {base}` (bases: `command_run base.list`, which shows each base's `expected_mb`, what a clone is expected to cost against `host.budget`; a person makes one with `jidr base create <device> <name>`). Use the returned `serial` with adb, Flutter or Gradle, and call `pool_release` when done. If the session ends without it, the daemon deletes the clone 2 minutes later. For long tasks pass `ttl_s` and extend it with `command_run pool.renew`. Leases survive a reconnect: if your MCP session lost its connection, call `command_run pool.renew {lease}` (or `simulator.renew {lease}`) **without `ttl_s`** within the 2 minutes; the lease moves to your new connection. It's `busy` while the old connection is still open.
- **On whichever host has room:** with [saved hosts](#remote-hosts), `pool_get {base, host: "any"}` (or `simulator_lease {host: "any"}`) leases on the host with the most free room that can take it, and its result says where and why ([placement](#placement-host-any)). Pass the returned `device_ref` as `device` to the other tools and release by `lease`.
- **Persistent:** `command_run device.create {name, image, profile: "agent-lean"}` (2 GB of RAM, 3 GB from Android 17 on, and no audio or cameras) and `device.start`; hibernate it with `device.hibernate` when idle.
- **Full machine:** `pool_get` waits up to `timeout_s` (120 s) for room in the host RAM budget, then fails with `resource_exhausted`. `device.start` fails with it at once; its `data.devices` says what uses the RAM and `data.hibernate_candidates` which running devices are idle longest. Hibernate or release your own devices, or wait; don't hibernate the user's. Booted iOS simulators count against the same budget, at the larger of 1 GB slim or 4 GB stock and what they really use (D51), so a lease past it fails with `resource_exhausted` too; that's one reason `simulator_lease` slims by default.

## Remote hosts

Remote hosts are in **beta**. `jidr mcp` serves this machine **and every [saved host](cli.md#remote-hosts)** (D58): an agent it runs for can reach the devices of every host in `hosts.json`, over `ssh` (or TLS, for a `jidr://` host, D57). A device tool's `device` routes by its host prefix, like the CLI's names: `mini/Pixel` (or `mini/<serial>`, `mini/<udid>`) runs on `mini` as `Pixel`; a name whose prefix isn't a saved host (`Pixel`, `emulator-5554`, `other/x`) stays on this machine; `mini:Pixel` is `usage` (write `mini/Pixel`). This covers `screenshot`, `tap`, `swipe`, `type_text`, `press_key`, `ui_dump`, `logcat_tail`, `proxy_set`, `proxy_clear` and `ca_cert_install`.

`command_run`, `command_list`, `jobs_list`, `jobs_wait`, `jobs_cancel`, `pool_get` and `simulator_lease` take a `host`: a saved host's name, or `"local"` for this machine (the default). `pool_get` and `simulator_lease` also take `"any"` ([placement](#placement-host-any)); the other tools refuse it with `usage`. `hosts_list` shows which hosts MCP serves, whether each is connected, and its free RAM budget.

- `pool_get {base, host: "mini"}` leases a clone on `mini` (from `mini`'s bases); `simulator_lease {host: "mini"}` a simulator on the Mac `mini`. The result says `host: "mini"` and `device_ref: "mini/<name>"` (`"mini/<udid>"` for a simulator): pass `device_ref` as `device` to `screenshot`, `tap` and the other device tools, and to `command_run`'s `params.device`. On this machine `host` is `null` and `device_ref` is the plain name (or UDID).
- MCP remembers which host each lease came from, so `pool_release {lease}` and `simulator_release {lease}` release it there, and so does `command_run` with `pool.renew`, `pool.release`, `simulator.renew` or `simulator.release`, a `params.lease` and no `host`; a lease this session didn't take goes to this machine. A lease with a `ttl_s` is forgotten 5 minutes after the end its server gave it (the margin covers a clock here behind the server's), unless `command_run` with `pool.renew` or `simulator.renew` moved that end. When a saved host is re-pointed or removed, MCP forgets the jobs and leases it had there. `pool_release {device}` and `simulator_release {device}` route by the device's prefix, as the device tools do, and forget the lease they end.

- `command_run` also routes by a `host/` prefix on `params.device`, which is taken off: `{command: "device.details", params: {device: "mini/Pixel"}}` runs on `mini` with `device: "Pixel"`. Giving `host` and a prefix that names another host (`{host: "lab", params: {device: "mini/Pixel"}}`, or `host: "local"` with `mini/Pixel`) is `usage`, as `jidr --host lab device details mini/Pixel` is.
- A job still running at `timeout_s` comes back as `{job, pending, host}` (`host` is `null` for this machine). MCP remembers which host each such job runs on, so `jobs_wait {job}` and `jobs_cancel {job}` go there; without `host` and for a job MCP didn't start, they go to this machine. MCP follows each such job and notes when it ends; it forgets an ended job a day later, or sooner once more than 200 have ended (a daemon keeps only its last 200 finished jobs), and forgets at once a job its server no longer knows.
- `jobs_list` without `host` lists this machine's jobs and those of every saved host MCP is **already connected** to (it never connects one just to list jobs), asked at once with 10 s each. Each job carries its `host`; a host that fails or doesn't answer in time is listed under `unreachable` as `{host, error}`, like `jidr device list --all-hosts`. With `host`, it lists that host's jobs only, and a failure is the tool's error.

- Each host is connected the first time a call names it, and stays connected (reconnecting by itself when its link drops). A host that can't be reached fails that call only; the next call tries again.
- `hosts.json` is read again for every `host/` name and every call to a saved host, so a host saved with `jidr remote add` while MCP runs works without a restart, and one removed with `jidr remote rm`, or saved again with another URL, is cut off at once: MCP closes its connection once no call is using it, `mini/…` is a plain name on this machine again, and `host: "mini"` is `not_found` (with a new URL, the next call connects there, and checks again whether that server has the input commands, so one on an older release answers `daemon_stale` with the upgrade hint). The same check is made again after any host's link comes back, since its server may have been upgraded or downgraded meanwhile. X under `--host X` keeps its connection until MCP restarts. A `hosts.json` that can't be read fails the calls that name a host, not the server; a name with a `:` and no `/` (an adb-over-Wi-Fi serial such as `10.0.0.5:5555`) never fails because of it.
- Windows clients are untested with saved hosts, as for the CLI ([remote hosts](remote.md)).
- An error from a remote host carries `data.host`, the host it came from.
- The safety policy is applied on the host the call goes to, with that host's agent-owned flag, and `--allow-destructive` covers every host MCP serves.
- `proxy_set`'s `host` is the proxy's host as the device sees it; its default `10.0.2.2` is the machine the device runs on. When it equals a saved host's name the proxy is still set, and the result has a `warning`.

`jidr mcp --host mini` (or `JIDR_HOST=mini`) narrows MCP to that one host: every tool runs on its devices, a plain name means a device on `mini` (as does `mini/name`), and a prefix naming another saved host is `usage`, as is a `host` param other than `mini` (`"local"` included). Add it to Claude with the flag in the arguments:

```bash
claude mcp add jidr-mini -- jidr mcp --host mini
```

```json
{
  "mcpServers": {
    "jidr-mini": { "command": "/opt/homebrew/bin/jidr", "args": ["mcp", "--host", "mini"] }
  }
}
```

On a remote host, in either form:

- A `jidr://` host paired with a server's TLS listener (`jidr remote add <name> jidr://… --pair <token>`, D57) works like an `ssh://` one: everything below applies, with the TLS connection in place of the `ssh` link. `server.*` commands need `--allow-destructive` (see the [safety policy](#safety-policy-d5)).
- Screenshots and UI dumps come back inline, as locally.
- `command_run` and `ca_cert_install` move files for the agent: a local path for a file the command reads (`file.install`'s `apk` and `splits`, `file.push`, a certificate) is uploaded to the server first and deleted after the command; a file the command writes is downloaded to the local path the agent gave (or to this machine's capture folder). A command that is still running when `timeout_s` ends returns the job, and its files stay on the server while it runs: when it ends, MCP deletes the uploaded copies, and `jobs_wait {job}` fetches the files it wrote (left there until then, and removed by the server's 24-hour clean-up if nobody fetches them; a job that failed has its files deleted).
- Leases on a remote host survive a dropped connection, per host: on every saved host MCP is connected to, and on X under `--host X`. `jidr mcp` remembers the connection leases that `pool_get`, `simulator_lease` and `command_run` (`pool.get`, `simulator.lease`) return, each under the host it was taken on, and forgets them when `pool_release`, `simulator_release` or `command_run` (`pool.release`, `simulator.release`) ends them there. Each host's connection is watched on its own: when one host's `ssh` link comes back, MCP calls `pool.renew` / `simulator.renew` for that host's leases only (the other hosts' are left alone), without `ttl_s`, which moves the lease to the new connection before its 2 minutes of grace run out. Only connection leases recorded when the call returns are renewed: a lease with a `ttl_s` is not tied to the connection and is left alone, A lease whose job was still running when `command_run` gave up at `timeout_s` is recorded when the job ends, since MCP follows every job it returned as pending. A job that finishes after the link came back (followed again by `command_run`, or by MCP after `timeout_s`) is recorded then, and since the reconnect's renewals ran before it was recorded, MCP renews its lease on the new connection as soon as the job ends. A renew the server refuses as `busy` (it hasn't noticed the old connection is gone) is retried with growing pauses for up to the 2 minutes of grace, then logged. A lease the server no longer has (it was released or reaped in the meantime) is dropped; a call made while the link is down waits for it (up to 2 minutes) or fails with `data.lost: true`.
- `command_run` follows a job through a dropped link: it waits for the reconnect and asks for the same job again, within `timeout_s`, and files it uploaded stay on the server meanwhile. A command still running at `timeout_s` returns `pending` with the job; its `out` files are not downloaded then and stay on the server (`output_on_server` lists the paths you named; one the server picks is only known when the job ends). `jobs_wait {job}` waits for the job and downloads them, to your paths or this machine's capture folder, as `command_run` would have; nobody else removes them before the server's 24 hour expiry.
- Synced folders aren't available through `jidr mcp --host`: the server can't read a folder on this machine, and a `file.sync.start` without `local` would start a remote sync of an empty staging folder that nothing feeds. Run `jidr --host mini sync start <device> <folder>` in a terminal instead; it keeps running and mirrors the folder until Ctrl-C ([cli.md](cli.md#remote-hosts)).
- The server may run an older release. `tap`, `swipe`, `type_text` and `ui_dump` check that it has `input.*` and `ui.dump`, and fail with `daemon_stale` (`data.remote: true`, `data.needs_version`) when it doesn't.
- The server confines a remote connection to its transfers folder, so use a key limited to `command="/opt/homebrew/bin/jidr daemon dial",restrict` (`/usr/local/bin/jidr` on Linux) in the server's `authorized_keys`: a bare `jidr` doesn't resolve on a Mac's non-interactive `ssh` `PATH` (see [remote hosts](remote.md)); a full login could run `jidr` there without that confinement.

### Placement (`host: "any"`)

`pool_get {base, host: "any"}` and `simulator_lease {host: "any"}` let MCP pick the host (D58; `"any"` ignores case). The candidates are this machine (not under `--host X`) and every host MCP serves; each is asked at once, 10 s each including the connect (a connect still going after 10 s goes on, so the next call finds the host connected): `host.budget`, then `base.list` for a pool (the base by name or id, and its `expected_mb`) or, for a simulator, that the host is a Mac with `simulator.lease` (1 GB slim, 4 GB stock). A host that can't be reached in time is `skipped: "unreachable"`, one without the base `no_base`, one that isn't a Mac `not_macos`, an older one without simulator leases `no_simulator_lease`, and a failed call its error code.

The hosts whose need fits their free room (`budget_mb - used_mb`) come first, most free room first; then hosts that can't say what a clone costs (a server older than host placement), then hosts where it doesn't fit; ties go to this machine. MCP calls the first. When another host also fits and the first answers `resource_exhausted` (it filled up since it was asked), or its connection fails before the lease command was sent, the next host that fits gets the call, once. A link lost after that fails the tool, since the first host may already hold the lease. For a pool, that first `pool.get` then waits only 5 s for room (less if your `timeout_s` is shorter), so it answers quickly, and the next host gets your `timeout_s`. When only one fits, or none does, the first gets your `timeout_s` and `pool.get` waits there for room as usual.

The result is the lease's, with `host` and `device_ref`, plus `placed: {host, free_mb, need_mb, candidates: [{host, free_mb?, need_mb?, skipped?}]}`: where it went, the room it had, what the device is expected to cost, and what every host said. The lease is recorded under the chosen host, so release it by `lease` or by `device_ref`. When no host can take it, the tool fails with `not_found` ("no host has base X") for a pool or `sdk` ("no host can lease an iOS simulator") for a simulator, with the same `candidates` in `data`.

## Safety policy (D5)

By default an agent can read, interact, start and stop. Commands flagged destructive (`device.delete`, `device.reset`, …) are refused unless:

- the device is **agent-owned**: devices an agent creates through `command_run device.create` are agent-owned automatically, and the user can mark one with `jidr device edit <name> --agent-owned true` (an agent can't: `device.edit` with `agent_owned` is refused without `--allow-destructive`). The command then runs on the device that was checked, even if another one takes its name meanwhile; or
- the server runs as `jidr mcp --allow-destructive`.

`server.*` commands (the TLS listener and pairing of a server, D57) are refused without `--allow-destructive`, agent-owned device or not, so an agent can't open the listener or mint pairing tokens. So is `physical.shell`: a phone is never agent-owned, even when an agent's device has the same name as the phone's model.

Refusals carry `data.policy = "D5"`. Connection-level protocol methods (`hello`, `events.subscribe`, `logcat.follow`, `daemon.shutdown`) aren't callable through MCP.

## Measured latency (not gated)

From the five scripted agent tasks (`cargo nextest run -p jidr-mcp --features emulator`, M1 Pro, API 31 arm64): screenshot ~0.4–1.1 s, tap ~0.2–0.4 s, type_text ~0.7–1.2 s, press_key ~0.01–0.1 s, swipe 1–4 s, logcat_tail ~0.2–0.5 s, ui_dump 4–6 s median (uiautomator itself is slow), cold boot via `command_run device.start` 25–32 s.
