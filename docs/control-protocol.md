# Jidr control protocol (v0.1)

The daemon (`jidr daemon`) owns every device. The GUI, the CLI (`jidr`) and the MCP server (`jidr mcp`) are clients of this protocol and nothing else, so anything one client can do, all can. Reference client: `crates/jidr-client`.

Frozen as **v0.1** at the git tag `protocol-v0.1`. A change after the tag needs an entry in the [changelog](#changelog).

## Transport

- **Socket:** a Unix domain socket at `~/Library/Application Support/Jidr/daemon.sock` (`$JIDR_HOME/data/daemon.sock` when `JIDR_HOME` is set), mode `0600`. One daemon per user; a second one refuses to start.
- **Windows (D54):** a named pipe `\\.\pipe\jidr-<h>`, where `<h>` is the first 16 hex digits of the SHA-256 of the lowercased data directory (`%LOCALAPPDATA%\Jidr\data`, or `$JIDR_HOME\data`). Only the user running the daemon can open it, and remote clients are refused. The framing below is the same.
- **Framing:** [JSON-RPC 2.0](https://www.jsonrpc.org/specification), one JSON object per line (newline-delimited JSON, as in MCP's stdio transport). Lines are at most 4 MB. This holds until a successful [`stream.open`](#streams): after its answer the connection carries binary frames, not lines.
- **Concurrency:** requests on one connection run concurrently (until a `stream.open` succeeds, which is the connection's last request); match answers by `id`. Notifications from the daemon have no `id`.
- **Remote (D53):** `jidr daemon dial` bridges a connection from another machine (over `ssh`) to this endpoint. Its first line is the connection-scoped [`dial`](#connection-scoped-methods) notification, which marks the connection remote; after that the bytes are the same framing. Remote connections are matched on `protocol`, not on the release (see [Handshake](#handshake)), and are recorded in the audit log (`<logs>/audit.log`, one JSON object per line: each remote `hello`, each destructive command a remote connection runs and each successful `stream.open` on a remote connection, as a `stream` line; every line about a connection carries `transport`, `"ssh"` for a `dial` connection, while the `revoked` line of `server.revoke`, an action on the server itself, has none; the deletes of a remote sync are grouped, see [Audit lines of a remote sync](#audit-lines-of-a-remote-sync)).
- **TLS listener (D57):** a server daemon (`--server`) also accepts remote connections over TCP at the address in `<data>/tls/listen.json` (`{"addr": "ip:port"}`; no file, `null` or a daemon without `--server` means no listener; not on Windows). TLS 1.3 only, ALPN `jidr`, raw public keys (RFC 7250) instead of certificates: ECDSA P-256 keys, named by their pin, `sha256:<64 hex>` of the SubjectPublicKeyInfo. The server's key is `<data>/tls/server.key` (mode `0600`, created on first start). The server accepts any client key that signs its handshake, then looks its pin up in `<data>/tls/clients.json` (`{"clients": [{name, pin, paired_at, last_seen}]}`, read when the daemon starts). After the handshake the bytes are the same NDJSON framing, and the connection is remote from the start, with exactly a `dial` connection's rules: matched on `protocol`, confined paths, no `daemon.shutdown`, counted in `daemon.status` `remote_connections`; a `dial` line on it closes it. Its audit lines carry `transport: "tls"`, `peer` (the client's `ip:port`), `pin` and `client_name` (its name in `clients.json`). A handshake must finish within 10 s, and at most 8 run at once; past that, new connections wait (each handshake gives its slot back when it ends). A key that isn't in `clients.json` is **unpaired**: it takes one of 8 unpaired slots, and when all 8 are taken it is closed at once, right after its handshake (so unpaired connections never keep a paired client out); it is closed after 10 s, may send lines of at most 4 KiB, and may only call `pair` (see [Connection-scoped methods](#connection-scoped-methods)) with a token's secret from `server.pair`: any other first request, `hello` and `daemon.shutdown` included, is answered with `usage`, `details.reason: "not_paired"`, and the connection then closes. A line that isn't a valid request is answered with its error and closes it too, and its last answer gets 500 ms to be read. A successful `pair` adds the key to `clients.json` (written atomically, mode `0600`, in a `tls` folder created mode `0700`) and makes the connection paired: it gives its unpaired slot back, its lines may be as long as any connection's, and it may say `hello`. A `pair` on a connection whose key is already paired answers `usage` with `details.reason: "already_paired"` and leaves the connection open; a pending token whose secret it sends is spent all the same. Pending tokens live only in the daemon's memory, at most 8. Every request on a paired connection first checks that its key is still paired: one whose key is gone is answered with `usage`, `details.reason: "not_paired"`, and the connection then closes. `server.revoke` unpairs a key and closes its open connections at once, stopping their requests in flight (they get no answer). A paired client's `last_seen` is the time of its latest `hello`, saved in `clients.json` at most once a minute; `server.clients` lists the paired clients. If the address can't be bound or the key can't be read when the daemon starts, the daemon logs it, serves its socket anyway and tries again every 30 s. `server.listen` shows, moves or stops the listener while the daemon runs, and saves the address it is given in `listen.json` (for port 0, the address it bound, so the port survives a restart); stopping it leaves open TLS connections until they close. `daemon.status` `listen` is `{addr, pin}` while it accepts.
- **Lifetime (D4):** clients start the daemon on demand (`jidr daemon`, detached). It exits after 10 minutes with no running device, no connected client, no active job and no pool lease. Emulators that outlive a daemon are re-adopted by the next one. `jidr daemon --server` (a server host, D53) never exits when idle.

## Handshake

The first request on a connection must be `hello`. Anything else before it gets `-32600`.

```json
→ {"jsonrpc":"2.0","id":1,"method":"hello","params":{"version":"0.1.0","client":"cli"}}
← {"jsonrpc":"2.0","id":1,"result":{"version":"0.1.0","protocol":"0.1","pid":4242}}
```

Clients ship with the daemon, so versions must be equal; there's no negotiation. A mismatch means a stale daemon from an older install:

```json
← {"jsonrpc":"2.0","id":1,"error":{"code":-32008,"message":"the running daemon is 0.1.0 but this client is 0.2.0; restart the daemon","data":{"code":"daemon_stale","exit_code":8,"details":{"daemon_version":"0.1.0","client_version":"0.2.0","remote":false}}}}
```

`daemon.shutdown` is the one method allowed before `hello` (besides the connection-scoped methods below): it lets a newer client replace a stale daemon. Running emulators keep running and are re-adopted. It is refused on a remote connection with `usage`. On an unpaired TLS connection (D57) only `pair` is allowed: every other first request, `hello` and `daemon.shutdown` included, gets `usage` with `details.reason: "not_paired"` (see Transport, "TLS listener").

On a **remote** connection (one that began with `dial`, or a TLS connection, D57) the release does not have to match. The client sends `protocol` in `hello`, and the daemon compares it with its own; a mismatch is `daemon_stale` with `details.remote: true` (and `daemon_protocol`, `client_protocol`). A remote `hello` without `protocol` is held to the release rule above. Local connections are unchanged.

A daemon older than D53 answers a `hello` that carries `protocol` with `usage` (it rejects the unknown field and names `protocol`), not `daemon_stale`; a client treats that as "server too old".

`hello`'s result also has an optional `host: {id, name, os, arch, version}`: `id` is a UUID the daemon generates on its first start and keeps in its data directory (`host.json`), `name` is the machine's host name, `os` and `arch` are `macos`/`linux`/`windows` and `aarch64`/`x86_64`.

```json
→ {"jsonrpc":"2.0","id":1,"method":"hello","params":{"version":"0.2.0","protocol":"0.1","client":"cli"}}
← {"jsonrpc":"2.0","id":1,"result":{"version":"0.1.0","protocol":"0.1","pid":4242,"host":{"id":"7c1f0f0e-5d63-4e0c-9f0a-2b0f6c1d9a11","name":"build-mac","os":"macos","arch":"aarch64","version":"0.1.0"}}}
```

## Errors

Protocol errors use the standard JSON-RPC codes. Jidr errors carry one of nine codes, which are also the CLI's exit codes, in `error.data.code`; `error.data.details` holds structured extras.

| `data.code` | JSON-RPC code | CLI exit | Meaning |
|---|---|---|---|
| — | -32700 | 2 | Not valid JSON |
| — | -32600 | 2 | Not a valid request (wrong `jsonrpc`, no `hello` yet) |
| — | -32601 | 2 | Unknown method |
| `usage` | -32602 | 2 | Invalid params; the message names the offending key |
| `unexpected` | -32001 | 1 | A bug, or an error we didn't classify |
| `not_found` | -32003 | 3 | No such device, image, profile, job or snapshot (or the device isn't running), or paired TLS client (`server.revoke`, D57) |
| `busy` | -32004 | 4 | Another operation holds the device: `details: {holder, op, device}`; also a lease (`pool.renew`, `simulator.renew`) held by another open connection, and a ninth pending `server.pair` token (D57), with no `details` |
| `boot_timeout` | -32005 | 5 | The device didn't boot in time |
| `sdk` | -32006 | 6 | SDK, emulator, adb, download or license problem (`details.pending_licenses` lists what to accept) |
| `root_failed` | -32007 | 7 | Rooting, verifying or reverting root failed |
| `daemon_stale` | -32008 | 8 | Client and daemon versions differ; on a remote connection, the protocol versions differ (`details.remote: true`) |
| `resource_exhausted` | -32009 | 9 | Starting would go past the host RAM budget (D42): `details: {needed_mb, used_mb, budget_mb, total_mb, devices: [{id, name, expected_mb, measured_mb?}], suggestions}`. `device.start {force: true}` overrides it |

Params are checked against the command's JSON Schema before anything runs: unknown keys, missing required keys and wrong primitive types are all `-32602`.

## Devices and locks

Commands take a device as `"device": "<name or id>"`; names are unique, case-insensitive. Commands marked *locks the device* take a per-device single-writer lock. A conflicting call fails immediately with `busy`; it doesn't queue. Reads never lock.

## Physical phones

`physical.*` commands work on Android phones that `adb` sees with USB debugging on (#92). A phone isn't a Jidr device: it has no id, no AVD, no root modes, snapshots or sensor widgets, and no lock. It's named by its adb serial (or its model, when only one connected phone has it) in `device`. Emulators that adb also lists are left out. A phone that isn't `ready` answers `not_found` with `details: {serial, state}` and a message that says what to do (unlock it and allow USB debugging, replug it…). The first `physical.*` call starts a watcher on `adb track-devices -l` that publishes the `physical.*` events below.

## iOS simulators

`simulator.*` commands work on the iOS, tvOS, watchOS and visionOS simulators in Xcode's own device set, on macOS with full Xcode (D50); elsewhere, or without Xcode, they fail with `sdk` and say what to install. A simulator isn't a Jidr device: it has no id, no root modes, snapshots or sensor widgets, and no lock. It's named by its UDID (or its name, when only one simulator has it) in `device`. Jidr records the simulators it creates (`<data>/simulators.json`); `simulator.erase` and `simulator.delete` refuse others with `usage` unless `force`. Commands that need a booted simulator answer `not_found` with `details: {udid, state}` otherwise. `simulator.lease` creates and boots a fresh simulator and ties it to the calling connection (2 minutes of grace after it closes) or to `ttl_s`, like `pool.get`; when the lease ends the reaper shuts it down and deletes it. Input commands (`simulator.tap`, `swipe`, `text`, `key`, `rotate`, `ui_tree`) start Jidr's XCTest runner on the simulator, building it on first use (a minute or two, once per Xcode version); coordinates are screenshot pixels. `simulator.slim` (D51) turns off about 170 background services a test simulator doesn't need (Siri, Spotlight, iCloud, widgets…) with one `launchctl disable` per service through `simctl spawn`, reboots the simulator and reads the result back with `launchctl print-disabled`; `simulator.unslim` turns them back on. Only iOS 18.5 or later keeps them off across a reboot: older runtimes and other platforms answer `usage` with `details: {reason: "slim_unsupported", platform, runtime, minimum: "iOS 18.5"}`. A shut-down simulator is booted for it and shut down again. `simulator.create`, `simulator.clone` and `simulator.lease` take `slim`. Every simulator has `slim` (as Jidr last set or read it; `simulator.details` reads a booted one). `host.budget` counts each booted simulator at the larger of its expected cost (1024 MB slim, 4096 MB stock) and its `phys_footprint` (summed over the processes under its `launchd_sim`, measured every 30 s with the devices) in `measured_mb`. The first `simulator.*` call starts a poller of `simctl list devices` that publishes the `simulator.*` events below.

## Synced folders

`file.sync.start` keeps a host folder copied to a running device, one way (#27). It refuses a folder with more than `max_files` files (10000) after skips, with `usage` and `details.max_files`, and answers at once with the sync (`{id, device, name, local, staging?, remote, state: mirroring|syncing|watching, files, bytes, ignore, pushed, removed, started_at, last_synced_at?, last_error?}`) while the first copy runs. Then it watches the folder and sends each batch of changes once the folder has been quiet for 300 ms (at most every 2 s while it keeps changing): files written are pushed, paths deleted or renamed away are deleted on the device. A path that fails to copy is sent again after 1 s, doubling to 60 s, apart from new changes; until then `last_error` stays. Files that are only on the device are left alone. `.git`, `node_modules` and `.DS_Store` are skipped at any depth unless `no_default_ignore`; symlinks aren't followed. One sync per device folder: a second one into the same folder, or a folder inside it, is `usage`. A sync ends with its device: when the device stops, hibernates, crashes or is deleted, `file.sync.stopped` says why, and it doesn't come back at the next start or after a daemon restart; start it again.

On a local connection `local` is required (`usage` without it). A remote connection (one that sent `dial`) can't name a folder on the server, so it leaves `local` out and gives `remote`, the device folder, which is then required (`usage` without it; the client computes the usual default from its own folder's name). The daemon creates a staging folder, `<transfers>/sync/<id>/`, syncs it like any folder, and returns it as `staging` (also in `file.sync.list`; `local` is the same folder). The client mirrors its folder into it with `transfer.put` (see Transfers) and `transfer.delete`. Such a remote sync belongs to its connection: when the connection closes, the sync ends with `file.sync.stopped {reason: "client_gone"}`. Its staging folder is deleted whenever it ends, whatever the reason (except by a `replace`, below), before `file.sync.stopped` is sent. A client that reconnects may find its old connection still open for a while, so `file.sync.start` takes `replace: <sync id>`: when that id names a remote sync, it is stopped first (`file.sync.stopped {reason: "requested"}`) and the new sync keeps its staging folder's contents: the folder is moved to the new sync's `<transfers>/sync/<new id>/` instead of being deleted, so the client can `transfer.delete` there what it removed while it was away (the new sync's first copy pushes the kept files again). When the id names a sync of a local folder, the call is `usage`; an id that names no sync is ignored (the staging folder starts empty). Only the client that started a remote sync may replace it, and only with a sync on the same `device`: otherwise the call is `usage` (its message says nothing of whose sync it is) and that sync runs on. A client is the same on each of its connections: a TLS client by its key's pin, a `dial` client by the address `dial` reports (the first word of `ssh_connection`, else of `ssh_client`; a `dial` with neither is one client). Clients behind one ssh address therefore count as one, and a client that reconnects from another address can't replace its sync. `replace` with `local` is `usage`.

## Streams

`stream.open` turns a connection into a stream of binary frames (D53). A client opens a fresh connection (a remote one is one more `ssh … jidr daemon dial`), says `hello`, then sends `stream.open {kind, target, device, …}` as its **only** request. It must be the first request after `hello`: before `hello` it fails with "call hello first" (`-32600`); after any other request, or a second time (a failed attempt counts), it is `usage`. A failed `stream.open` (`usage`, `not_found`, …) leaves the connection in NDJSON mode, so the client reads the answer before it sends a frame. It isn't in `commands.list`.

On success the answer is an ordinary JSON-RPC result, `{stream, kind, target}` (`stream` is an id; a screen stream's also has `codec`, `width` and `height`), and after its newline the connection carries only frames, both ways, until either side sends `close` or hangs up. The daemon counts the connection (`daemon.status` `clients`, and `remote_connections` after `dial`) until the stream ends. It also ends the stream when it stops, with a `close` frame carrying `error` first.

**Frame.** A 4-byte big-endian length of what follows (the type byte plus the payload), a 1-byte type, then the payload of at most 1 MiB (1048576 bytes). The header is the same for every stream kind.

| Type | Name | Direction | Payload |
|---|---|---|---|
| `1` | data | both ways | the bytes of the stream (a screen stream's: a 16-byte prefix and a JPEG, daemon to client) |
| `2` | input | client to daemon | one input event of a screen stream as JSON (not used by pipes) |
| `3` | resize | client to daemon | `{rows, cols}` as JSON (a shell's terminal size; ignored by an `adb` pipe); a screen stream's is `{width, height}` |
| `4` | close | both ways | JSON `{exit_code?, error?}`, or empty |

A frame with a length of 0, a payload over 1 MiB or an unknown type closes the stream: the daemon sends a `close` frame with `error` and ends the connection. A pipe never drops bytes: TCP's backpressure applies on each leg.

**Params.** `kind` is `pipe` or `screen` (see [Screen streams](#screen-streams)); an unknown kind is `usage`. A pipe's `target` is `adb`, `shell` or `physical.shell`; an unknown target is `usage`, and on a Windows daemon so are both shell targets ("shell streams need a Linux or macOS host"). `device` names a running emulator (a USB phone for `physical.shell` and a `physical` screen stream, an iOS simulator for a `simulator` screen stream). `command`, `tty`, `rows` and `cols` are for shell targets; `adb` refuses them with `usage`. `codecs`, `max_width`, `max_height`, `fps` and `watch_only` are for screen streams; a pipe refuses them with `usage`.

**The `adb` target.** `device` must be a running emulator (`not_found` when it doesn't exist or isn't running). The daemon connects to `127.0.0.1:<the instance's adb port>` (the port the emulator reports, not an assumed console port plus one) and copies data frames to the socket as bytes, and bytes from it as data frames. Resize and input frames are ignored. When the emulator's side closes, the daemon sends a `close` frame with the payload `{}` and ends the connection; a `close` frame or a hang-up from the client closes the socket. What the client sends is plain adb server protocol, so a laptop's adb can talk to the emulator through it.

**The `shell` and `physical.shell` targets.** The daemon runs `adb -s <serial> shell [-t] [command]` and connects its input and output to the stream. `shell`'s `device` is a running emulator (`not_found` when it doesn't exist or isn't running); `physical.shell`'s is a ready phone, named as every `physical.*` command names it: its serial, or its model when only one phone has it (`not_found` when it isn't connected or ready, and for an emulator or a Jidr device, including one that `adb` lists by a TCP serial; `usage` when several phones share the model). Everything is checked and started before the answer, so a missing device or an adb that can't run is an ordinary error.

- With `tty: true`, or with no `command` and `tty` not `false`, adb runs under a pseudo-terminal the daemon opens, `rows` x `cols` large (default 24 x 80; `usage` when either is 0), with `TERM=xterm-256color`; `tty: true` with a `command` is `adb shell -t <command>`. Data frames from the client are the terminal's input, and the terminal's output (stdout and stderr together) comes back as data frames. A `resize` frame `{rows, cols}` sets the terminal's size and sends `SIGWINCH` to adb; a resize frame that isn't `{rows, cols}` with both above 0 closes the stream with an `error`.
- With `tty: false`, or with a `command` and no `tty`, adb runs on plain pipes: its stdout and stderr both come back as data frames, and resize frames are ignored. A **command gets no stdin** (a stream has no half-close, so a client couldn't end it): adb's stdin is empty, a command that reads it sees the end at once, and the client's data frames are ignored. A `tty: false` shell with no command keeps its stdin: data frames are its input.
- When adb exits, the daemon sends everything it printed, then a `close` frame `{exit_code}` (a process ended by a signal is `128` plus the signal), and ends the connection. A `close` frame or a hang-up from the client kills adb and sends nothing back.

### Screen streams

`kind: "screen"` streams a device's screen as JPEG frames (#140, D53). Its `target` is `emulator` (a Jidr device), `physical` (a USB phone) or `simulator` (an iOS simulator); any other target is `usage`. For `emulator`, `device` must be a running emulator: `not_found` when it doesn't exist or isn't running. For `physical`, `device` is a ready phone, named as every `physical.*` command names it: its serial, or its model when only one phone has it (`not_found` when it isn't connected or ready, and for an emulator or a Jidr device; `usage` when several phones share the model). For `simulator`, `device` is a booted simulator, named as every `simulator.*` command names it: its UDID, or its name when only one simulator has it (`not_found` when there is none, and with `details: {udid, state}` when it isn't booted); simulator screen streams work on macOS hosts only, and elsewhere every one is `sdk` ("iOS simulators are not supported on this platform"), as the input commands are. The phone or the simulator is looked up once, when the stream opens. The other params, all optional:

| Param | Meaning |
|---|---|
| `codecs` | What the client decodes, in order of preference; default `["jpeg"]`. The daemon takes the first one it produces (only `jpeg` so far): a list without `jpeg`, or an empty one, is `usage` |
| `max_width`, `max_height` | The largest frame the client wants, in pixels, as shown (after rotation). The daemon keeps the aspect ratio and never goes above the device's size. Without either, frames are the device's size; a side left out doesn't limit. Below 2 (0 or 1) is `usage`: a JPEG's sides are even, so there could be no frame |
| `fps` | The client's frame-rate cap; the daemon's own cap is 30 for an emulator, 4 for a phone and 3 for a simulator, and a higher value is taken as the cap. 0 is `usage` |
| `watch_only` | `true`: the client only watches. The stream doesn't count as using the device (see [the end of this section](#watch-only-streams)), and a `touch`, `key`, `text` or `wheel` event closes it with the `error` "this stream is watch-only"; acks, resizes, `keyframe` and unknown events work as on any stream. Default `false`. A daemon older than the param refuses it with `usage` (unknown field), so a client sends it only when it is `true` |

`command`, `tty`, `rows` and `cols` are a pipe's and are `usage` on a screen stream. Everything is checked and the capture started before the answer, so a missing device is an ordinary error (for a phone, its first `screencap` is taken before the answer, and an error there is the answer's error; likewise a simulator's first screenshot).

The result is `{stream, kind, target, codec, width, height}`: `codec` is `"jpeg"`. For an emulator, `width` x `height` is the device's own size in its natural orientation (`hw.lcd.width` x `hw.lcd.height` in its `config.ini`, else its hardware profile's); for a phone or a simulator, its screen in pixels as its first capture shows it (turned when the phone was held in landscape). Neither is the size of the frames.

**Data frames** (daemon to client) are a 16-byte prefix, all big-endian, then one whole JPEG; the whole payload is at most 1 MiB:

| Bytes | Field |
|---|---|
| 0 | `version`: 1 |
| 1 | `flags`: bit 0 keyframe (always set for JPEG); bit 1 reserved for a frame split over several data frames (a later codec, only when the client asked for it); clients ignore other bits |
| 2 | rotation in quarter turns, 0 to 3, the way the frame is shown (the emulator's skin rotation); always 0 for a phone or a simulator, whose frames turn with it |
| 3 | reserved, 0 |
| 4–5, 6–7 | width and height of this image: even numbers (an odd side loses its last row or column) |
| 8–11 | `seq`: 1 for the first frame, +1 per frame sent |
| 12–15 | `captured_ms`: when the daemon got the frame from the device, in milliseconds since the stream opened (the daemon's clock) |

The JPEG's quality is 70; a frame that would be over 1 MiB with its prefix is encoded again at lower quality, down to 40, and skipped after that (it uses no `seq`).

**Acks and the newest frame.** The daemon sends a frame only while fewer than **two** frames are unacknowledged, and at most `fps` frames a second. A client acknowledges a frame with the input event `{"type": "ack", "seq": n}` once it has shown it: that acknowledges frame `n` and every frame before it. While it waits, the daemon keeps only the newest frame from the device and encodes it when it sends it, so a client that acks late gets a recent frame, never a backlog: a slow link lowers the frame rate instead of adding latency. An ack for a `seq` not sent yet is accepted: it also covers those frames when they come. An emulator sends its current screen as the first frame, then a frame only when the screen changes, and the daemon never sends a frame twice: a still emulator screen sends no new frames (a settled home screen can be silent for a minute), so a client mustn't read silence as a hang.

**Input frames** (client to daemon) are one JSON event each, `type` deciding the rest. Unknown types and unknown fields are ignored, so later clients can add events and fields, but not new values of an existing field. Malformed JSON, a known type with a field missing or of the wrong type (`{"type": "key", "key": "a"}` without `action`), a value the daemon doesn't know for `action` (`touch` `cancel`, `key` `repeat`), a `touch` with `x` or `y` outside 0 to 1 (fractions of the frame as shown) or a `pointer` above 9 close the stream with a `close` frame carrying `error`. The events, and what each does on an emulator (through its gRPC `streamInputEvent`, in the order they arrive):

| Event | On an emulator |
|---|---|
| `touch {action: "down"\|"move"\|"up", pointer, x, y}` | A finger (`pointer` 0 to 9 tells fingers apart) at `x`, `y` (fractions of the frame as shown), mapped to the device's panel pixels through the rotation of the newest frame sent, so clients don't need the rotation rules. `down` and `move` press it, `up` lifts it. A touch before the first data frame is dropped (the client has nothing to point at). When the emulator doesn't take input fast enough and its queue (64 events) fills, a `move` is dropped so acks keep being read; a `down`, an `up` and every other event wait for room. When the stream ends with fingers still down (a client gone mid-gesture), the daemon lifts each where it was last sent; one it can't lift within a second is lifted by the emulator after 120 s |
| `key {key, action: "down"\|"up"\|"press"}` | A key by its W3C `KeyboardEvent.key` value (`Enter`, `ArrowLeft`, `a`), as the desktop app's player sends it; a key the emulator doesn't know does nothing and doesn't close the stream |
| `text {text}` | Unicode text, typed as key presses |
| `wheel {dx, dy}` | The mouse wheel, in pixels of scroll as a window reports them, **40 a notch**: the daemon sends 3 emulator units a pixel (120 a notch), rounded. The emulator's signs: positive `dy` is the wheel's top turned away from the user, positive `dx` to the left |
| `ack {seq}` | See above |
| `keyframe {}` | Reserved for a later codec; ignored on JPEG |

Android's hardware buttons are the `key.press` command, not stream input. When the device stops taking input, the stream closes with `error` ("the device stopped taking input"). Data frames from the client are ignored.

**On a phone** there is no live touch, so input becomes `physical.*` commands, one per gesture, run in order as a client's calls would be (one that fails is skipped; the stream stays open). A touch's fractions map to the pixels of the phone's screen as the newest frame sent shows it, so taps follow the phone when it turns; a touch before the first data frame is dropped.

| Event | On a phone |
|---|---|
| `touch` | A `down` and the `up` of the same `pointer` are one gesture: `physical.tap` where it went down when the finger moved less than 0.015 of the frame (the distance in fractions of the frame's width and height) within 500 ms; a long press when it moved that little but stayed down 500 ms or longer: `physical.swipe` from that point to itself, `duration_ms` the time between the two (up to 10000); else `physical.swipe` from there to where it was lifted, `duration_ms` the time between the two (1 to 10000). `move` only moves the end point. Other fingers, while one is down, are ignored |
| `key` | `down` or `press` of `Enter`, `Backspace`, `Tab`, `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight` or `Escape` (back) is `physical.key`; other keys, and every `up`, do nothing |
| `text` | `physical.text` (adb `input text`) with the printable ASCII characters; a newline is `physical.key` `enter` and a tab `physical.key` `tab`, between the `physical.text` calls of the text around them; the other characters are dropped (logged once a stream) |
| `wheel`, `keyframe` | Ignored |

At most 8 gestures wait for their commands; later ones are dropped, so slow commands never hold up the frames. When the stream ends, the gestures still waiting are dropped, not run (a command already running finishes).

**On a simulator** input becomes `simulator.*` commands by the same gesture rule, run in order as a client's calls would be (one that fails is skipped; the stream stays open), through Jidr's XCTest runner. Touches map to the screenshot's pixels, the units `simulator.tap` and `simulator.swipe` take. The first command builds and starts the runner when it isn't running yet (a minute or two): meanwhile frames keep coming and at most 8 gestures wait, later ones are dropped. Gestures still waiting when the stream ends are dropped, not run.

| Event | On a simulator |
|---|---|
| `touch` | As on a phone, with `simulator.tap` and `simulator.swipe` (which takes at least 10 ms); a long press (a tap held 500 ms or longer) is `simulator.tap` with `duration_ms` the time the finger was down (up to 10000) |
| `key` | `down` or `press` of `Enter`, `Backspace`, `Tab`, `Escape`, `GoHome` (the home button), `AudioVolumeUp` or `AudioVolumeDown` is `simulator.key`; other keys (`Home` and `Delete` included: on a keyboard they move the caret and delete forwards), and every `up`, do nothing |
| `text` | `simulator.text`, any characters |
| `wheel`, `keyframe` | Ignored |

**Resize frames** (client to daemon) are `{width, height}`: a new `max_width` and `max_height`. Unknown fields are ignored; a resize without both, or with one of them below 2, closes the stream with an `error`. The daemon restarts the capture at the new size: the next frames have it (a frame already on its way may still have the old one).

**A phone's frames** come from `adb exec-out screencap` in a loop: one capture at a time, each with a 10 s timeout, starting at most `fps` times a second (every 250 ms at the cap of 4). Each PNG is scaled down to fit `max_width` x `max_height` (a box filter) and encoded as JPEG like an emulator's frames. A capture that fails is tried again 2 s later, and the stream stays open: a phone that is unplugged sends no frames until it comes back or the client closes the stream.

**A simulator's frames** come from `simctl io <udid> screenshot --type=png` in a loop the same way: one screenshot at a time, each with a 15 s timeout, starting at most `fps` times a second and never less than 350 ms apart (so a little under 3 a second at the cap), scaled to the box and sent as JPEG. A failed screenshot is tried again 2 s later and the stream stays open (a simulator that shuts down sends no frames until it boots again or the client closes the stream).

**The end.** When an emulator stops, the daemon sends a `close` frame with the payload `{}` and ends the connection, also when its frames end with an error because it stopped (the daemon no longer runs it, or its process exited within 2 s of the error); when its capture fails otherwise, a `close` frame with `error`. A `close` frame or a hang-up from the client stops the capture.

While a stream is open its device counts as in use: auto-hibernate (D42) doesn't stop it, and its idle time restarts when the stream ends. `physical.shell` and phone and simulator screen streams have no Jidr device to protect.

<a id="watch-only-streams"></a>A screen stream opened with `watch_only: true` is the exception: opening it, watching it and closing it leave the device's idle time as it was, so the device auto-hibernates on time while it is watched, and the stream then ends as when the device stops (`close` with `{}`). Anything else that counts as use still does, another stream on the same device included.

On a remote connection (after `dial`, or over TLS) every successful `stream.open` writes one `{"event": "stream", "kind", "target", "device", …}` line to the audit log, next to the `connection` and destructive `command` lines.

## Transfers

`transfer.*` moves files between a client and the daemon's machine without sharing a disk (#136, D53). A file goes into the transfers folder, `<data>/transfers/`, and the commands that take a path are then given the path the upload returned. Every connection can use it, local ones included, and nothing in it touches a path outside the folder.

- `transfer.upload {name, size, sha256}` starts an upload and answers `{id, path, chunk_size, offset}`. `name` is one file name (no separators, `:`, `"<>|?*`, control characters, `.` or `..`), `sha256` is 64 hex characters. `path` is where the file will be (`<transfers>/<sha256>/<name>`), `chunk_size` is 1048576. `offset` is how many bytes the daemon already holds: 0 for a new upload, the bytes stored so far for one that was cut (a dropped connection or a daemon restart), and `size` when the content with this hash is already in the folder (then no byte is sent, and `finish` answers at once; a copy under another name is linked to `name`). The daemon hashes the stored file before it says so. Two uploads of the same content under different names get separate ids. Connections that upload the same content under the same name at the same time get the same `id`: the first `finish` places the file and answers each of them, and a `write` after that is `offset_mismatch` with `offset == size`, so the others go on to `finish`. When the same content is open under other names too, that first `finish` places the file under each of those names as well (#169).
- `transfer.put {sync, path, size, sha256}` uploads a file into a remote sync's staging folder (see Synced folders) and answers like `transfer.upload`, plus `placed` (below): `{id, path, chunk_size, offset, placed}`, then, unless `placed`, the same `transfer.write` and `transfer.finish`. `sync` is the sync's full id; only the connection that started that sync may put into it (`usage` on any other connection, local ones included), and a sync that doesn't exist or has ended is `not_found`. `path` is relative to the staging folder, with `/` between its parts: not empty, not starting with `/`, at most 4096 bytes, no empty, `.` or `..` part, and each part a name `transfer.upload` takes (no `\`, `:`, `"<>|?*` or control characters) that Windows can also hold (not `CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9` or `LPT0`–`LPT9`, with or without an extension, and not ending in `.` or a space); anything else is `usage`. The answer's `path` is the file in the staging folder, `<staging>/<path>`. The unfinished upload is `<id>.part` in the transfers folder's root, never in staging, so the sync never sees a half-written file and puts of one content to several paths don't share it. `finish` checks the size and the SHA-256, then places the file in one rename: it is hard-linked (or copied, where links fail) to a temporary name in the transfers folder and renamed over whatever is at `path`, creating the folders above it (never through a link that leads out of the staging folder; `path` naming a folder there is `usage`). The content is also kept as `<sha256>/<name>`, `name` being `path`'s last part, so a later put of the same content, to any path or into a later sync, is placed at once, and so is an empty file (`size` 0; a `sha256` that isn't the empty file's is `usage` with `details.reason: "hash_mismatch"`). The answer says which: `placed: true` when the file is already in place (then `offset == size`, nothing is left open and there is nothing to `write` or `finish`: its `id` names no upload, so `finish` on it is `not_found`); `placed: false` for a put that is now open, which needs `write` while `offset < size` and then `finish`, even when it already holds every byte. The `path` `finish` answers is the staging file. Only the connection that opened a put may `write` or `finish` it (`usage` on any other). When the sync ends (for any reason, its connection closing included), its open puts go with it: their `.part` files are deleted, and `write` and `finish` on them are `not_found`. An open put counts against the 4 open uploads of its connection; a placed one doesn't. `transfer.list` shows an open put with its staging `path`.
- `transfer.write {id, offset, data}` (an `id` from `transfer.upload` or `transfer.put`) appends one chunk (base64, at most 1 MiB decoded) and answers `{offset, window}`: the bytes now stored, and how many writes of one upload may be in flight at once (4). `offset` must equal the bytes stored; otherwise it is `usage` with `details: {reason: "offset_mismatch", offset}`, so a client that lost an answer resumes from the right place. The daemon may handle the requests of a connection out of order, so a chunk that starts past the bytes stored is first held for the ones before it (#180): up to `window - 1` chunks of an upload, starting at most 3 MiB past the bytes stored, for at most 5 s. It is refused as above when they don't come in time or when one of them fails, and at once when it can't be held. A client sends the first chunk alone and more at once only if the answer has `window`: a server without it refuses every chunk that isn't next. A chunk past `size` is `usage` with `details.reason: "past_size"`. An unknown or expired `id` is `not_found`: call `transfer.upload` (or `transfer.put`, for a put) again.
- `transfer.finish {id}` checks the size and the SHA-256 and moves the file into place (a put's into its staging folder, above): `{path, size}`. A short upload is `usage` with `details: {reason: "incomplete", offset}`; a wrong hash deletes the upload and is `usage` with `details.reason: "hash_mismatch"`. On Windows, a file already in that place that another process has open is `busy`; the upload stays, so the same `finish` can be tried again.
- `transfer.read {path, offset?, len?}` answers `{data, eof}`: base64 of `len` bytes from `offset` (default 0), `len` clamped to `chunk_size`. `eof` is true when the chunk reaches the end of the file.
- `transfer.list` answers `{files: [{path, name, size, sha256, modified}], uploads: [{id, path, size, offset}]}`: the finished files and the open uploads. A file at the folder's root (a default output of a confined connection) is listed with `sha256: null`. Remote syncs' staging folders (`sync/`) aren't listed.
- `transfer.delete {path}` deletes a file or a folder of the transfers folder (not the folder itself) and the folder that is left empty, and answers `{deleted: true}`. It is marked destructive. In a staging folder, see below. A file that `transfer.upload` gave to more than one connection is held by each of them until it deletes it or closes (#169): a delete while another connection still holds it (or, for a folder, any file in it) deletes nothing and answers `{deleted: false, in_use: true}`, and the file is deleted when its last holder lets go of it, by its own delete or by closing. A file nobody else holds is deleted at once, as before. On Windows, a file another process has open (`adb push` reading it, say) is `busy`: try again.

`transfer.read` and `transfer.delete` take an absolute `path` inside the folder, in any letter case where the file system ignores case. A relative path, one with `..`, one outside the folder and one that resolves outside it through a symlink are `usage`, and nothing outside the folder is looked at; a path inside that doesn't exist is `not_found`.

Limits, all `usage` with `details.reason`: `transfers_full` when the folder (finished files and unfinished uploads) would go past the `transfers_max_mb` setting (`details: {max_mb, used_bytes}`), `too_many_uploads` when a connection already holds 4 open uploads (resuming one of them isn't a fifth), `hash_mismatch` as above. They aren't `resource_exhausted`, which is the RAM budget. The daemon counts the folder's bytes at most every 5 seconds and adds what was written (and takes off what was deleted) since, so `transfers_full` can lag a change made outside `transfer.*` by up to 5 seconds. The daemon removes every file in the folder (finished or not) that was last written more than 24 hours ago, once an hour and at start; a file that `transfer.upload` finds again as known is touched, so it lives another day.

`sync/` holds remote syncs' staging folders (`sync/<sync id>/`, see Synced folders) and belongs to the sync provider. The 24-hour expiry skips it: a staging file lives as long as its sync, and the folder goes when the sync ends (or moves to the sync that replaces it). At start the daemon removes `sync/` and everything in it, since no sync outlives a restart. `transfer.list` doesn't show it. An output param of a confined connection can't name it (`reason: "reserved"`, below). `transfer.delete` of a path in a staging folder is allowed only on the connection that started that sync, and then the folder a deletion leaves empty stays (the sync would delete it on the device, with any files that are only there). On every other connection, and for a path under `sync/` that belongs to no running sync, it is `usage`; so are `sync/` itself and a staging folder itself (stop the sync with `file.sync.stop`). Staging files count against `transfers_max_mb` like any file; a file hard-linked into staging from a `<sha256>` folder counts once per link.

### Audit lines of a remote sync

A destructive command on a remote connection writes one `command` line to the audit log before it runs. A client that mirrors a folder can send thousands of `transfer.delete`s, so those are grouped (#182). It applies only to a `transfer.delete` whose path, with links resolved, is inside the staging folder of a sync that the same connection owns, whether or not the file is still there. The first one writes the usual line at once. Those that follow within 60 s are counted, and then one more `command` line is written for them, with the usual keys and:

| Key | Meaning |
|---|---|
| `sync` | The sync's id |
| `count` | How many `transfer.delete` commands the line stands for (a command that deletes a folder is one) |
| `since` | When the first of them came (RFC 3339); `time` is when the line was written |

So each sync writes at most two such lines in 60 s, however many files go, and a line without `count` stands for one command. The counted line is written early when the sync ends, its connection closes or the daemon stops; a daemon that is killed loses the count, not the first line. Every other `transfer.delete` has its own line, also while a group is open: a path outside the connection's own staging folders, one that leads out through `..` or a link, another connection's staging folder, a staging folder itself and invalid params. A counted delete that then fails with anything but `not_found` writes its own line as well.

### Remote connections and paths

On a remote connection (one that sent `dial`, or a TLS connection, D57) with the setting `remote_paths: confined` (the default), every param a command declares as a path (`commands.list` `paths`; each entry of an array) must name a place inside the transfers folder: an absolute path with no `..`, whose real location (symlinks followed) is under `<data>/transfers/`. A path that doesn't exist yet, such as an output file, is checked through its nearest existing parent. Otherwise the call is `usage` with `details: {param, reason: "outside_transfers"}`, before the device lock is taken. An output param (`out`) can't name a `<sha256>` folder or a `*.part` file of the folder, which `transfer.upload` keeps for itself, or anything under `sync/`, remote syncs' staging folders: that is `usage` with `details: {param, reason: "reserved"}`. With `remote_paths: trusted`, and on every local connection, any path is accepted. Two more rules apply to remote connections whatever the setting: `settings.set` carrying `remote_paths` or `transfers_max_mb` is `usage` (change them on the server), so a confined connection can't lift its own confinement, and `file.sync.start` with a `local` folder is `usage` ("not available on remote hosts yet"): a command whose `pathNote` is `local_folder` is refused only when one of its path params is present and not null. Without `local` it starts a remote sync into a staging folder (see Synced folders).

An output with no `path` on such a connection (`media.screenshot`, `media.record`, `physical.screenshot`, `physical.record`, `simulator.screenshot`, `simulator.record`, and the `output` of `device.logs`) is written to the transfers folder instead of `~/Pictures/Jidr`, `~/Movies/Jidr` or the logs folder, which the first such call creates if no upload has; the result's `path` is that file, to fetch with `transfer.read`. `inline` outputs are unchanged. On a confined connection `simulator.push_file` and `simulator.pull_file` also resolve the app container's path (symlinks followed) and refuse, as `usage`, one that leaves the container.

Confinement is not a security boundary on a Mac server that has Xcode: a simulator app runs as a host process under the service account, so someone who can install and launch an app on a simulator (`simulator.install`, `simulator.launch`) can make it read or write any file that account can. The transfers folder and the container check keep a well-behaved client, and an agent that follows the rules, away from the server's files; they don't stop a client that is allowed to run its own code on the host.

## Jobs

Commands marked *long-running* don't block. After validation and locking they answer:

```json
← {"jsonrpc":"2.0","id":7,"result":{"job":"4b0c…","pending":true}}
```

The job holds the device lock until it ends. Follow it with `jobs.wait` (blocks until it ends, or `timeout_s`), `jobs.get`, or events. Cancel it with `jobs.cancel`: the work stops and the device stays as it was. A job ends `succeeded` (with `result`), `failed` (with `error`, same shape as above) or `cancelled`.

## Events

`events.subscribe {"topics": ["device.", "job."]}` (prefixes; empty = everything) makes the daemon push notifications on that connection:

```json
← {"jsonrpc":"2.0","method":"event","params":{"topic":"device.boot","data":{"device":"…","stage":"adb_online","progress":0.5}}}
```

Subscribing again replaces the filter. Topics:

| Topic | Data |
|---|---|
| `device.status` | `{device, name, status}`: status is `{state: stopped\|starting\|booting\|running\|stopping\|hibernated\|crashed, …}` |
| `device.boot` | `{device, stage: spawned\|grpc_ready\|adb_online\|booted, progress}` |
| `device.boot_failed` | `{device, error}` |
| `device.crashed` | `{device, report: {kind, reason, exit_code, log, …}}`; never restarted (D9) |
| `device.created`, `device.deleted`, `device.updated` | `{device, name}` |
| `device.hibernated` | `{device, name}`: saved and stopped by `device.hibernate` or auto-hibernate |
| `device.hook_failed` | `{device, provider, error}`: a provider's after-boot hook failed |
| `pool.leased`, `pool.released` | `{lease, device, base?}`: a pool clone was leased, or released (by `pool.release` or the reaper) |
| `job.started` | `{job, kind, device}` |
| `job.progress` | `{job, progress, message}`, plus `bytes {done, total}` while downloading; a download sends at most 4 a second |
| `job.finished` | the full job |
| `job.cancelling` | `{job}` |
| `logcat` | `{device, line}` (only after `logcat.follow`); `device` is the phone's serial when following a phone |
| `logcat.end` | `{device, exit_code, stderr}`: a followed log ended because `adb logcat` did (the device stopped, or the phone was unplugged). `exit_code` is null when a signal ended it |
| `physical.connected` | `{serial, state}`: adb sees a new physical phone (`state`: `ready`, `unauthorized`, `offline`, `no_permissions`, `connecting`, `other`) |
| `physical.changed` | `{serial, state}`: a phone's state changed (it accepted the RSA prompt, went offline…) |
| `physical.disconnected` | `{serial}`: the phone is gone (unplugged, rebooting) |
| `simulator.added` | `{udid, name?, state?}`: a new simulator (created by Jidr or elsewhere) |
| `simulator.changed` | `{udid, state, slim?}`: a simulator's state changed (`booted`, `booting`, `shutdown`, `shutting_down`, `unavailable`), or `simulator.slim` / `unslim` changed `slim` |
| `simulator.removed` | `{udid}`: a simulator was deleted |
| `simulator.leased`, `simulator.released` | `{lease, udid, name?}`: a simulator lease began, or ended (by `simulator.release`, `simulator.delete` or the reaper) |
| `file.sync.started` | the new sync, as `file.sync.list` shows it |
| `file.sync.progress` | `{id, device, phase: mirror\|change, done, total}`: files copied so far in the first copy or a batch of changes |
| `file.sync.synced` | `{id, device, pushed, removed}`: the first copy or a batch of changes reached the device |
| `file.sync.error` | `{id, device, error, repeated?}`: a copy or the watcher failed; the sync keeps watching. `repeated: true` when the error is the one reported before (a file that never copies fails at each retry) |
| `file.sync.stopped` | `{id, device, reason: requested\|device_stopped\|device_deleted\|folder_gone\|watch_failed\|client_gone}` (`client_gone`: the connection that started a remote sync closed) |
| `events.lagged` | `{missed}`: the connection fell behind and events were dropped |

## Connection-scoped methods

These act on the calling connection and aren't in `commands.list`:

| Method | Params | Effect |
|---|---|---|
| `dial` | `{ssh_client?, ssh_connection?}` | A notification (no `id`, no answer), allowed only as the first line of a connection: marks it remote (D53) and records the SSH source for the audit log. A second `dial`, one after any other request, one with an `id`, one with invalid params (an unknown key, a wrong type), or one on a TLS connection (D57) closes the connection |
| `pair` | `{secret, name?}` | Pairs the client's key (D57). Allowed only on a TLS connection whose key isn't paired, before `hello`; `usage` on any other connection (a socket, a `dial` connection, a paired TLS connection), which stays open; on a paired TLS connection, before or after `hello`, with `details.reason: "already_paired"`, so a client whose key the server already trusts can go on to `hello` (its name stays; a secret that names a pending token spends it, as a successful `pair` would, so that token can't pair another key; the answer is the same whether or not the secret named a token). `secret` is the last 32 hex digits of a token from `server.pair`; `name` is the name the client asks for (host-name rules: letters, digits, `.`, `_`, `-`, at most 63, starting with a letter or digit). The client's name is `server.pair`'s `name`, else this `name`, else `client-<first 8 hex of its key's pin>`; a taken name gets `-2`, `-3` and so on. Answers `{name}`: the key is in `clients.json` and the connection is paired (it may say `hello`, then anything a `dial` connection may). A token works once and until its `expires_at`. A wrong, used or expired secret answers `usage` with `details.reason: "pair_refused"`, writes an audit line `pair_failed` (with `peer` and `pin`, never the secret) and closes the connection; the pending tokens stay as they were. Invalid params or a bad `name` are `usage` and close the connection too. When `clients.json` can't be read or written the answer is `unexpected` with a message that names no path (the daemon log says why), the token stays unused, and the connection closes. A success writes an audit line `paired` with `name`, `pin` and `peer` |
| `hello` | `{version, protocol?, client?}` | Handshake (above) |
| `commands.list` | — | Every command below, with its params schema and, for commands that take a file path on the daemon's machine, `paths` (D53) |
| `events.subscribe` | `{topics?: string[]}` | Push matching events to this connection |
| `logcat.follow` | `{device, filter?: string[], lines?: number}` | Push `logcat` events for a running device, or a ready phone by serial, until the connection closes. `lines`: start with only the last N lines (counted before `filter`) instead of the whole buffer |
| `daemon.shutdown` | — | Stop the daemon (allowed before `hello`; `usage` on a remote connection) |
| `stream.open` | `{kind, target, device, command?, tty?, rows?, cols?, codecs?, max_width?, max_height?, fps?, watch_only?}` | Turns the connection into a binary stream after its answer (see [Streams](#streams)): a pipe, or a device's screen as JPEG frames (`kind: "screen"`, [Screen streams](#screen-streams)); allowed only as the first request after `hello`, on local and remote connections |

## Commands

Providers register commands with an id, a label, a params JSON Schema and three flags: `destructive` (MCP refuses it unless allowed, D5), `longRunning` and `locksDevice`. A command that takes a file path also declares it: `paths` maps each path param to `"in"` (the daemon reads it) or `"out"` (the daemon writes it); a param of array type declares every entry. Optional `pathNote` is `local_folder` (a folder on the daemon's machine, never transferred) or `may_be_folder` (an `in` path may be a folder). Both are omitted when empty. The daemon core provides the commands below; `jidr-widgets` (sensors, phone, network, media, microphone, snapshots) and `jidr-root` (root modes) add theirs when they land. `commands.list` is always the source of truth.

<!-- commands:begin (generated from commands.list; JIDR_UPDATE_DOCS=1 cargo nextest run -p jidr protocol_doc) -->

### `app.*`

#### `app.inspect`

Package name of an APK on this machine

| Param | Type | Required | Description |
|---|---|---|---|
| `apk` | string | yes | Path of the APK on this machine. |

Paths: `apk` (in)

#### `app.launch`

Launch an installed app by package (or APK)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `package` | string |  | Package to launch, e.g. `com.example.shop`. |
| `apk` | string |  | Or an APK on this machine whose package to launch. |

Paths: `apk` (in)

#### `app.uninstall`

Uninstall an app and its data · locks the device · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `package` | string | yes | Package name, e.g. `com.example.shop`. |

### `audio.*`

#### `audio.inject`

Play a WAV (or raw PCM) file as the device's microphone until it ends or audio.stop · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `path` | string | yes | A WAV file on this machine: 8-, 16-, 24- or 32-bit PCM or 32/64-bit float, mono or stereo, 8–48 kHz. Or headerless 16-bit little-endian PCM with `sample_rate`. |
| `loop` | boolean |  | Start again at the end, until `audio.stop`. |
| `sample_rate` | integer |  | Headerless PCM only: its sample rate in Hz (8000–48000). |
| `channels` | integer |  | Headerless PCM only: 1 (mono, the default) or 2 (stereo). |

Paths: `path` (in)

#### `audio.stop`

Stop the audio playing into the microphone

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

### `base.*`

#### `base.create`

Save a running device as a read-only base for pool clones (snapshot jidr-base, animations off) · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `from_device` | string | yes | A running device to make the base from (any root mode; a Magisk source must pass `su -c id`). It is stopped; the base is a copy of it. |
| `name` | string | yes | The base's name. |

#### `base.delete`

Delete a base (none of its clones may be leased) · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `base` | string | yes | Base name or id. |

#### `base.list`

Bases, how many clones each has leased and expected_mb, what a clone is expected to cost against host.budget

No params.

### `battery.*`

#### `battery.get`

Battery level, charger and health

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `battery.set`

Set battery level, charging and health

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `level` | integer |  | Charge level, 0–100 %. |
| `charging` | boolean |  | Shorthand: `true` plugs in AC, `false` unplugs. |
| `charger` | `none` \| `ac` \| `usb` \| `wireless` |  |  |
| `health` | `good` \| `failed` \| `dead` \| `overvoltage` \| `overheated` |  |  |

### `cache.*`

#### `cache.import`

Add a local file to the download cache (offline Magisk, D30)

| Param | Type | Required | Description |
|---|---|---|---|
| `path` | string | yes | A local file to add to the download cache (e.g. a Magisk APK for offline use). |
| `sha256` | string |  | Its expected SHA-256; the import fails if the file doesn't match. |

Paths: `path` (in)

#### `cache.list`

Files in the download cache (by SHA-256)

No params.

#### `cache.prune`

Delete cached downloads (they're downloaded again when needed)

| Param | Type | Required | Description |
|---|---|---|---|
| `older_than_days` | integer |  | Only remove downloads older than this many days (default: all). |

### `camera.*`

#### `camera.get`

Camera sources used at the next start

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `camera.set`

Use the host webcam (or the emulated camera) at the next start · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `back` | CameraSource |  |  |
| `front` | CameraSource |  |  |

### `clipboard.*`

#### `clipboard.get`

The device clipboard text

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `clipboard.set`

Set the device clipboard text

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `text` | string | yes |  |

### `daemon.*`

#### `daemon.status`

Daemon version, uptime, device counts, server mode, remote connections, the transfers folder and the TLS listener

No params.

### `dev.*`

#### `dev.get`

Developer toggles: show taps, pointer location, layout bounds, animation scale

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `dev.set`

Set developer toggles

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `show_taps` | boolean |  | Show touches (`show_touches`). |
| `pointer_location` | boolean |  | Pointer location overlay. |
| `layout_bounds` | boolean |  | Show layout bounds (`debug.layout`). |
| `animation_scale` | number |  | Window, transition and animator scales (0, 0.5, 1, 1.5, 2, 5, 10). |

### `device.*`

#### `device.clone`

Copy a stopped device under a new name; keep_snapshot makes a copy-on-write clone that resumes that snapshot · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device to copy (must be stopped). |
| `name` | string | yes | Name of the copy. |
| `keep_snapshot` | string |  | Keep this snapshot (name or id): a copy-on-write clone whose first start resumes it, in seconds (D42). Without it the copy cold-boots. |

#### `device.connect_info`

gRPC endpoint, token and adb serial of a running device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `device.create`

Create a device from a profile and a system image

| Param | Type | Required | Description |
|---|---|---|---|
| `name` | string | yes | Unique device name. |
| `image` | string | yes | System image: `35`, `35:google_apis`, `37.0:google_apis:arm64-v8a` or `system-images;android-35;google_apis;arm64-v8a`. A bare API level such as `37` also finds `android-37.0`. |
| `profile` | string |  | Hardware profile id (`profile.list`); default `phone-6.1-fhd`. |
| `ram_mb` | integer |  | RAM in MB (overrides the profile). |
| `cpus` | integer |  | Virtual CPU cores (overrides the profile). |
| `width` | integer |  | Screen width in pixels (overrides the profile). |
| `height` | integer |  | Screen height in pixels (overrides the profile). |
| `density` | integer |  | Screen density in dpi (overrides the profile). |
| `data_mb` | integer |  | Data partition size in MB (overrides the profile). |
| `root_mode` | `none` \| `adb` \| `magisk` |  | Default: the `default_root_mode` setting (`adb` unless changed), or `none` when that is `adb` and the image doesn't allow adb root (D7). |
| `agent_owned` | boolean |  | Agents may run destructive commands on it (D5). |

#### `device.delete`

Delete a device and its data · locks the device · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `device.details`

A device's settings, config.ini, status and disk usage

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `device.edit`

Rename a device or change its hardware (stopped) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |
| `name` | string |  | New name. |
| `ram_mb` | integer |  | RAM in MB (overrides the profile). |
| `cpus` | integer |  | Virtual CPU cores (overrides the profile). |
| `width` | integer |  | Screen width in pixels (overrides the profile). |
| `height` | integer |  | Screen height in pixels (overrides the profile). |
| `density` | integer |  | Screen density in dpi (overrides the profile). |
| `agent_owned` | boolean |  |  |
| `auto_hibernate_minutes` | integer |  | Hibernate this device after so many idle minutes (0 = never); `null` follows the `auto_hibernate_minutes` setting. |

#### `device.hibernate`

Save a running device's whole state and stop it; device.start resumes it in seconds · long-running (job) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `device.list`

All devices with their status

No params.

#### `device.logs`

Zip a device's settings, emulator and crash logs and logcat for a bug report

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `output` | string |  | Where to write the zip (default: Jidr's logs folder). |

Paths: `output` (out)

#### `device.props.get`

A device's build props (model, brand, fingerprint…) and whether a restart is pending

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `device.props.set`

Set a Full-root device's build props; the next start (a cold boot) applies them · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id (must be in `magisk` mode). |
| `props` | BuildProps |  | The whole set: fields left out (or empty) report the stock value. |

#### `device.reset`

Factory reset: wipe all user data · locks the device · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `device.start`

Start a device and wait until it has booted · long-running (job) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |
| `cold_boot` | boolean |  | Ignore the quick-boot snapshot. |
| `force` | boolean |  | Start even past the host RAM budget (`resource_exhausted` otherwise). |

#### `device.stop`

Stop a device, saving its quick-boot state · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

### `file.*`

#### `file.flash`

Flash a zip: a Magisk or Zygisk module installs and reboots a Full-root device; recovery, Riru and image zips are refused; anything else is copied to /sdcard/Download · long-running (job) · locks the device · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id (must be running). |
| `path` | string | yes | A local zip: a Magisk or Zygisk module installs on a Full-root device; recovery, Riru and image zips are refused; anything else is copied to /sdcard/Download. |

Paths: `path` (in)

#### `file.install`

Install an APK on a running device · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `apk` | string | yes | Path of the APK on this machine (the base APK of a split app). |
| `splits` | string[] |  | Paths of the app's split APKs, installed together with `apk`. |
| `replace` | boolean |  | Replace an installed app (`-r`); `false` refuses to (`-R`). |
| `grant_permissions` | boolean |  | Grant runtime permissions (`-g`). |
| `downgrade` | boolean |  | Allow a version downgrade (`-d`). |

Paths: `apk` (in), `splits` (in)

#### `file.pull`

Copy a file from a running device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `remote` | string | yes |  |
| `local` | string | yes |  |

Paths: `local` (out)

#### `file.push`

Copy a file to a running device (default /sdcard/Download/)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `local` | string | yes | Local file. |
| `remote` | string |  | Device path; default `/sdcard/Download/`. |

Paths: `local` (in)

#### `file.sync.list`

Folder syncs and their state

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string |  | Only this device's syncs (name or id). |

#### `file.sync.start`

Keep a folder on this machine copied to a running device: a first full copy, then every change (one way)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id (must be running). |
| `local` | string |  | Folder on this machine (an absolute path). Required on a local connection; refused on a remote one, which leaves it out and fills the returned `staging` folder instead. |
| `remote` | string |  | Folder on the device; default `/sdcard/Download/<the local folder's name>`. Required without `local`. |
| `ignore` | string[] |  | More file or folder names to skip at any depth (exact names, not patterns), besides `.git`, `node_modules` and `.DS_Store`. |
| `no_default_ignore` | boolean |  | Sync `.git`, `node_modules` and `.DS_Store` too. |
| `max_files` | integer |  | Refuse a folder with more files than this, after skips (default 10000). |
| `replace` | uuid |  | A remote sync (one with a staging folder) to stop first, such as the one this client started before it reconnected. It must be this client's (the same TLS key or ssh address) and on the same device. An id that names no sync is ignored. |

Paths: `local` (in) · a folder on the daemon's machine, never transferred

#### `file.sync.stop`

Stop a folder sync

| Param | Type | Required | Description |
|---|---|---|---|
| `id` | string | yes | Sync id (`file.sync.list`), or its first characters when they name one sync. |

### `fingerprint.*`

#### `fingerprint.remove`

Lift the finger off the sensor

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `fingerprint.scenario`

Play a fingerprint scenario to the app that is authenticating: recognized, unrecognized, dirty, partial, insufficient, too_fast or too_slow

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |
| `scenario` | `recognized` \| `unrecognized` \| `dirty` \| `partial` \| `insufficient` \| `too_fast` \| `too_slow` | yes | What the finger does on the sensor. |
| `finger` | integer |  | The finger touched for `recognized` (default 1, an enrolled one) and `unrecognized` (default 10, one that isn't enrolled), 1–10. |

#### `fingerprint.touch`

Touch the sensor with an enrolled finger (recognised) or another (unrecognised)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `finger` | integer |  | Enrolled finger id (1–10). `touch` only. |

### `gps.*`

#### `gps.get`

The current GPS fix

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `gps.route`

Replay a GPX or KML route at a chosen speed · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `path` | string | yes | A `.gpx` or `.kml` file on this machine. |
| `speed` | number |  | Playback speed multiplier (1, 2, 4…). |
| `loop` | boolean |  | Start again from the first point at the end. |
| `mps` | number |  | Metres per second at 1× (default 10, a city drive). |

Paths: `path` (in)

#### `gps.route_control`

Change the running route's speed, pause or loop

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `speed` | number |  |  |
| `paused` | boolean |  |  |
| `loop` | boolean |  |  |

#### `gps.route_stop`

Stop the running route replay

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `gps.set`

Set the GPS location

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `latitude` | number | yes | Decimal degrees, −90…90. |
| `longitude` | number | yes | Decimal degrees, −180…180. |
| `altitude` | number |  | Metres above sea level. |
| `bearing` | number |  | Degrees clockwise from north. |
| `speed` | number |  | Metres per second. |

### `host.*`

#### `host.budget`

Host RAM, the device budget and what each running device uses

No params.

### `identity.*`

#### `identity.get`

The device's Android ID and IMEI (no root needed)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `identity.set`

Change the device's Android ID as every installed app reads it (needs Shell or Full root; restarts the Android framework; kept across cold boots) · long-running (job) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id (Shell root or Full root). |
| `android_id` | string | yes | New Android ID: 16 hexadecimal digits. Every installed app reads it (its SSAID), as does `settings get secure android_id`. Restarts the Android framework. |

### `image.*`

#### `image.install`

Install a system image (and the emulator if missing) · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `image` | string | yes | `35`, `35:google_apis`, `36.1:google_apis` or a full `system-images;…` package. A bare API level such as `37` also finds `android-37.0`. |

#### `image.list`

System images for this host, installed or available

| Param | Type | Required | Description |
|---|---|---|---|
| `available` | boolean |  | Include images that aren't installed (needs network; falls back to installed images when offline). |

### `input.*`

#### `input.gamepad.connect`

Forward a game controller on this computer to the device until input.gamepad.disconnect · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |
| `controller` | integer |  | Which controller: an `id` from `input.gamepad.list`. Default: the first one connected. |

#### `input.gamepad.disconnect`

Stop forwarding the game controller to the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `input.gamepad.get`

Whether a game controller is being forwarded to the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `input.gamepad.list`

List the game controllers connected to this computer

No params.

#### `input.screen`

The screen size in pixels with the current rotation applied: the space input.tap and input.swipe use

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `input.swipe`

Swipe on the screen (screen pixels)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `x1` | integer | yes |  |
| `y1` | integer | yes |  |
| `x2` | integer | yes |  |
| `y2` | integer | yes |  |
| `duration_ms` | integer |  | How long the swipe takes (default 300 ms). |

#### `input.tap`

Tap the screen (screen pixels)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `x` | integer | yes | Screen pixels from the left. |
| `y` | integer | yes | Screen pixels from the top. |

#### `input.text`

Type text into the focused field

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `text` | string | yes | Printable ASCII (`adb shell input text`); set other text with `clipboard.set` and paste it. |

### `jobs.*`

#### `jobs.cancel`

Cancel a running job

| Param | Type | Required | Description |
|---|---|---|---|
| `job` | uuid | yes | Job id. |

#### `jobs.get`

A job's state, progress and result

| Param | Type | Required | Description |
|---|---|---|---|
| `job` | uuid | yes | Job id. |

#### `jobs.list`

Running jobs (and finished ones with all=true)

| Param | Type | Required | Description |
|---|---|---|---|
| `all` | boolean |  | Include finished jobs. |

#### `jobs.wait`

Wait for a job to finish and return it

| Param | Type | Required | Description |
|---|---|---|---|
| `job` | uuid | yes |  |
| `timeout_s` | integer |  | Give up after this many seconds and return the job as it is. |

### `key.*`

#### `key.press`

Press a hardware key (back, home, volume, D-pad, media…)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `key` | string | yes | `back`, `home`, `recents`, `volume_up`, `volume_down`, `mute`, `power`, `menu`, `dpad_up\|down\|left\|right\|center`, `play_pause`, `next`, `previous`, `enter`, `delete`, a letter or digit, or a W3C key name the emulator knows (`Escape`, `Tab`, `PageDown`, `F1`…). |

### `logcat.*`

#### `logcat.clear`

Clear the device log

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `logcat.dump`

Dump the device log

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `lines` | integer |  | Only the last N lines. |
| `filter` | string[] |  | logcat filter specs, e.g. `["ActivityManager:I", "*:S"]`. |

### `media.*`

#### `media.record`

Record the screen and the device's audio until media.record_stop or max_seconds: MP4 (H.264, AAC) on macOS, WebM (VP9, Vorbis, up to 180 s) elsewhere · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `path` | string |  | Where to save the recording: MP4 on macOS (default `~/Movies/Jidr/<device> <time>.mp4`), WebM elsewhere (default `~/Videos/Jidr/<device> <time>.webm`). |
| `max_seconds` | integer |  | Stop on its own after this many seconds (default 3600; at most 180 off macOS, the emulator's limit). |
| `fps` | integer |  | Frames per second (default 30). |
| `audio` | boolean |  | Also record the device's audio (AAC; default true). If the emulator's audio stream fails, the recording goes on without it. Off macOS the WebM always has the emulator's audio track. |

Paths: `path` (out)

#### `media.record_stop`

Stop the screen recording and save it

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `media.screenshot`

Save a PNG of the screen, or return it inline

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `path` | string |  | Where to save the PNG (default `~/Pictures/Jidr/<device> <time>.png`). |
| `inline` | boolean |  | Return the PNG in the answer (`png`, base64) instead of saving a file. |
| `max_size` | integer |  | Fit the image in a square of this many pixels, keeping its aspect ratio. |

Paths: `path` (out)

### `network.*`

#### `network.get`

Wi-Fi, mobile data and speed profile

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `network.proxy.clear`

Remove the device's global HTTP proxy

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `network.proxy.get`

The device's global HTTP proxy, or null when there is none

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `network.proxy.set`

Send the device's HTTP(S) traffic through a proxy (10.0.2.2 is this Mac), e.g. Burp or mitmproxy

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `host` | string | yes | Hostname or IPv4 address as the device sees it: `10.0.2.2` is this Mac, `127.0.0.1` the device itself (with `adb reverse`). |
| `port` | integer | yes |  |

#### `network.set`

Turn Wi-Fi or mobile data on/off and set the speed/delay profile

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `wifi` | boolean |  |  |
| `mobile` | boolean |  | Mobile data. |
| `profile` | Profile |  |  |

#### `network.shaping.get`

Packet loss and bad DNS on the device's networks (needs Shell or Full root; through the on-device helper)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `network.shaping.set`

Drop a percentage of the device's outgoing packets and make DNS slow or fail, on Wi-Fi and mobile data (netem; needs Shell or Full root; kept across cold boots) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id (Shell root or Full root). |
| `loss_pct` | number |  | Percent of outgoing packets to drop, 0–100 (decimals allowed); 0 removes the loss. Omitted: unchanged. |
| `dns` | DnsMode |  | DNS: `normal`, `slow` (each query delayed by `dns_delay_ms`) or `fail` (no answers, lookups time out). Omitted: unchanged. |
| `dns_delay_ms` | integer |  | The DNS delay for `slow`, 1–30000 ms (default 3000, or the device's current one). Given alone, it means `slow`. |

### `phone.*`

#### `phone.call`

Simulate an incoming call or change its state

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `number` | string | yes | Phone number, digits with optional leading +. |
| `action` | CallAction |  |  |

#### `phone.gsm`

Mobile signal bars (0–4) and data/voice registration

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `signal` | integer |  | Mobile signal bars, 0 (none) to 4 (great). |
| `data` | `unregistered` \| `home` \| `roaming` \| `searching` \| `denied` \| `off` \| `on` |  |  |
| `voice` | `unregistered` \| `home` \| `roaming` \| `searching` \| `denied` \| `off` \| `on` |  |  |

#### `phone.sms`

Deliver an SMS to the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `from` | string | yes | Sender number. |
| `text` | string | yes |  |

### `physical.*`

#### `physical.connect_info`

The adb serial and adb binary to reach a ready phone directly

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The phone's adb serial (`physical.list`), or its model when only one connected phone has it. |

#### `physical.details`

One phone's details, with its screen size

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The phone's adb serial (`physical.list`), or its model when only one connected phone has it. |

#### `physical.install`

Install an APK on a phone

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `apk` | string | yes | Path of the APK on this machine (the base APK of a split app). |
| `splits` | string[] |  | Paths of the app's split APKs, installed together with `apk`. |
| `replace` | boolean |  | Replace an installed app (`-r`); `false` refuses to (`-R`). |
| `grant_permissions` | boolean |  | Grant runtime permissions (`-g`). |
| `downgrade` | boolean |  | Allow a version downgrade (`-d`). |

Paths: `apk` (in), `splits` (in)

#### `physical.key`

Press a key on a phone (back, home, power…)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `key` | string | yes | `back`, `home`, `recents`, `power`, `volume_up`, `volume_down`, `enter`, `delete`, a W3C key name (`GoBack`, `ArrowUp`…), a `KEYCODE_*` name or an Android key code. |

#### `physical.list`

Physical Android phones adb sees (USB debugging on): state, model, Android version, battery

No params.

#### `physical.logcat`

Dump a phone's log

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `lines` | integer |  | Only the last N lines. |
| `filter` | string[] |  | logcat filter specs, e.g. `["ActivityManager:I", "*:S"]`. |

#### `physical.pull`

Copy a file from a phone

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `remote` | string | yes | Path on the phone. |
| `local` | string | yes | Where to save it on this machine. |

Paths: `local` (out)

#### `physical.push`

Copy a file to a phone (default /sdcard/Download/)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `local` | string | yes | Local file. |
| `remote` | string |  | Where on the phone (default `/sdcard/Download/`). |

Paths: `local` (in)

#### `physical.reboot`

Reboot a phone

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The phone's adb serial (`physical.list`), or its model when only one connected phone has it. |

#### `physical.record`

Record a phone's screen to MP4 (adb screenrecord) until physical.record_stop or max_seconds · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `path` | string |  | Where to save the MP4 (default `~/Movies/Jidr/<model> <time>.mp4`). |
| `max_seconds` | integer |  | Stop on its own after this many seconds (1–180, Android's limit; default 180). |

Paths: `path` (out)

#### `physical.record_stop`

Stop a phone's screen recording and save it

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The phone's adb serial (`physical.list`), or its model when only one connected phone has it. |

#### `physical.screen`

A phone's screen size in pixels with the current rotation applied: the space physical.tap and physical.swipe use

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The phone's adb serial (`physical.list`), or its model when only one connected phone has it. |

#### `physical.screenshot`

Save a PNG of a phone's screen (adb screencap), or return it inline

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `path` | string |  | Where to save the PNG (default `~/Pictures/Jidr/<model> <time>.png`). |
| `inline` | boolean |  | Return the PNG in the answer (`png`, base64) instead of saving a file. |
| `max_size` | integer |  | Fit the image in a square of this many pixels, keeping its aspect ratio. |

Paths: `path` (out)

#### `physical.shell`

Run a shell command on a phone (as the shell user) · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `command` | string | yes | One shell command line, run as the shell user (no root). |

#### `physical.swipe`

Swipe on a phone's screen (screen pixels)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `x1` | integer | yes |  |
| `y1` | integer | yes |  |
| `x2` | integer | yes |  |
| `y2` | integer | yes |  |
| `duration_ms` | integer |  | How long the swipe takes (default 300 ms). |

#### `physical.tap`

Tap a phone's screen (screen pixels)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `x` | integer | yes | Screen pixels from the left. |
| `y` | integer | yes | Screen pixels from the top. |

#### `physical.text`

Type text into a phone's focused field

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `text` | string | yes | Printable ASCII to type into the focused field. |

#### `physical.ui_dump`

A phone's UI hierarchy as uiautomator XML

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The phone's adb serial (`physical.list`), or its model when only one connected phone has it. |

### `pool.*`

#### `pool.get`

Lease a throwaway clone of a base, booted from its snapshot; returns its serial. Release it when done · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `base` | string | yes | Base name or id. |
| `ttl_s` | integer |  | Lease lifetime in seconds. Without it the lease lasts as long as this client connection, plus 2 minutes. |
| `timeout_s` | integer |  | How long to wait for room in the RAM budget (default 120 s). |

#### `pool.list`

Current leases

No params.

#### `pool.release`

Give a leased clone back: it is stopped and deleted

| Param | Type | Required | Description |
|---|---|---|---|
| `lease` | uuid |  | The lease id from `pool.get`. |
| `device` | string |  | Or the pool device's name or id. |

#### `pool.renew`

Extend a lease. Without ttl_s, a connection lease in its grace period moves to this connection (busy while its connection is open)

| Param | Type | Required | Description |
|---|---|---|---|
| `lease` | uuid | yes |  |
| `ttl_s` | integer |  | New lifetime from now, in seconds (default 2 h for a TTL lease). Without it, a connection lease in its grace period moves to this connection. |

### `profile.*`

#### `profile.list`

Built-in hardware profiles

No params.

### `root.*`

#### `root.auto_grant`

Grant every app root without a prompt on a Full-root device (D22, off by default) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id (must be in `magisk` mode). |
| `enabled` | boolean | yes | Grant every app root without a prompt (D22, off by default). |

#### `root.cacert.install`

Trust a CA certificate (PEM or DER, e.g. Burp's) as a system cert on a running Full-root device; restarts it · long-running (job) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id (must be in `magisk` mode and running). |
| `path` | string | yes | A CA certificate, PEM or DER (`.pem`, `.crt`, `.cer`, `.der`), e.g. Burp's or mitmproxy's. |

Paths: `path` (in)

#### `root.cacert.list`

The CA certificates Jidr added to a running Full-root device and whether each is trusted

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `root.cacert.remove`

Remove a CA certificate Jidr added (or all of them); restarts the device · long-running (job) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id (must be in `magisk` mode and running). |
| `cert` | string |  | The certificate: its store file name (`a4ac454c.0`), subject hash or SHA-256 (or a unique prefix of 8+ hex digits). Leave out with `all`. |
| `all` | boolean |  | Remove every certificate Jidr installed (and the module). |

#### `root.cacert.verify`

Check that every CA certificate Jidr added is in the system store apps read · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `root.helper.status`

Start the rooted on-device helper if needed (Shell or Full root) and report its version, uid and SELinux context

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `root.module.install`

Install a Magisk module zip and reboot (Full-root devices only) · long-running (job) · locks the device · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id (must be in `magisk` mode). |
| `path` | string | yes | A local Magisk module zip. |

Paths: `path` (in)

#### `root.set`

Set a device's root mode (applied live if it is running; the next start is a cold boot) · long-running (job) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |
| `mode` | `none` \| `adb` \| `magisk` | yes | `none`, `adb` (images that allow it) or `magisk`. |
| `magisk_sha256` | string |  | SHA-256 of a Magisk APK already in the download cache (the CLI imports it with `--magisk <path>` before calling this); overrides the pinned release (D30, offline). Without it, a device that is in Full root with an APK chosen this way keeps it. |

#### `root.status`

Show a device's root mode and health

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `root.verify`

Check a running device's root against its mode · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `root.writable_system`

Make /system writable on a shell-root (adb) device (-writable-system + adb remount), or back to read-only; cold boots it if running · long-running (job) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id (must be in `adb` root mode, on API 31 or later, to enable). |
| `enabled` | boolean | yes | `true`: boot with a writable `/system` (`-writable-system` + `adb remount`). `false`: back to the read-only stock system image. |

### `sdk.*`

#### `sdk.accept_license`

Record consent to a license text by its SHA-256 (D8)

| Param | Type | Required | Description |
|---|---|---|---|
| `id` | string | yes | License id, e.g. `android-sdk-license`. |
| `sha256` | string | yes | SHA-256 of the license text you were shown (from `sdk.licenses`). |

#### `sdk.install`

Install SDK packages into Jidr's private SDK · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `packages` | string[] | yes | SDK package paths, e.g. `emulator`, `system-images;android-35;google_apis;arm64-v8a`. |

#### `sdk.licenses`

Licenses still to accept before installing packages, with their text

| Param | Type | Required | Description |
|---|---|---|---|
| `packages` | string[] | yes | SDK package paths, e.g. `emulator`, `system-images;android-35;google_apis;arm64-v8a`. |

#### `sdk.status`

Where the SDKs are, emulator version, hypervisor, free disk

No params.

### `sensor.*`

#### `sensor.get`

Read a sensor value

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `sensor` | `acceleration` \| `gyroscope` \| `magnetic_field` \| `temperature` \| `proximity` \| `light` \| `pressure` \| `humidity` | yes |  |

#### `sensor.rotate`

Rotate the device (0, 90, 180, 270°)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `angle` | integer | yes | Device rotation in degrees: 0, 90, 180 or 270 (counter-clockwise). |

#### `sensor.set`

Set a motion or environment sensor value

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `sensor` | `acceleration` \| `gyroscope` \| `magnetic_field` \| `temperature` \| `proximity` \| `light` \| `pressure` \| `humidity` | yes |  |
| `values` | number[] | yes | Values in the sensor's units (3 for vectors, 1 for scalars). |

### `server.*`

#### `server.clients`

The TLS clients paired with this server and whether each is connected (D57); not on remote connections

No params.

#### `server.listen`

Show, move or stop the TLS listener of a server daemon (D57); not on remote connections · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `addr` | string |  | Where to listen, `ip:port` (a Tailscale or VPN address is best; port 0 picks a free one). Saved in `listen.json` (with the picked port for port 0), so it survives restarts. |
| `off` | boolean |  | Stop listening; open connections stay until they close. |

#### `server.pair`

Mint a one-time token that pairs a TLS client with this server (D57); not on remote connections · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `name` | string |  | The client's name on this server; without it, the name the client asks for, else `client-<8 hex of its key>`. A taken name gets `-2`, `-3`… |
| `ttl_s` | integer |  | How long the token works, in seconds: 60 to 3600 (default 600). |
| `address` | string |  | The address clients dial (`ip`, `host`, `ip:port` or `host:port`; without a port, the listener's). Required when the listener is on `0.0.0.0` or `::`. |

#### `server.revoke`

Unpair a TLS client and close its open connections (D57); not on remote connections · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `name` | string | yes | The paired client's name, as `server.clients` lists it. |

### `settings.*`

#### `settings.get`

Daemon-wide settings: default root mode, quick boot on stop, RAM budget, auto-hibernate

No params.

#### `settings.set`

Change daemon-wide settings (only the fields given)

| Param | Type | Required | Description |
|---|---|---|---|
| `default_root_mode` | `none` \| `adb` \| `magisk` |  | Root mode for `device.create` without `root_mode`. |
| `quick_boot` | boolean |  | Save a quick-boot snapshot on stop (D29); from each device's next start. |
| `budget_percent` | integer |  | Share of host RAM running devices may use, 10–100 percent (D42). |
| `auto_hibernate_minutes` | integer |  | Hibernate running devices idle this many minutes; 0 = off. |
| `remote_paths` | `confined` \| `trusted` |  | Which paths remote connections may name: `confined` (the transfers folder only, the default) or `trusted` (D53). |
| `transfers_max_mb` | integer |  | Largest size of the transfers folder in MB (finished files and open uploads), at least 1 (default 8192) (D53). |

### `simulator.*`

#### `simulator.add_media`

Add photos, videos or contacts

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `files` | string[] | yes | Photos, videos or vCard contacts. |

Paths: `files` (in)

#### `simulator.appearance`

Get or set light or dark mode

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `mode` | string |  | `light` or `dark`; without it the current one is returned. |

#### `simulator.apps`

Installed apps

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The simulator's UDID (`simulator.list`), or its name when only one simulator has it. |

#### `simulator.boot`

Boot a simulator and wait until it's ready · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `force` | boolean |  | Start even past the host RAM budget. |

#### `simulator.clone`

Copy a shut-down simulator (apps, data and settings); slim makes the copy slim · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `name` | string | yes | The copy's name. |
| `slim` | boolean |  | Slim the copy (a copy doesn't keep its source's slimming): it is booted for that and shut down again. Needs iOS 18.5 or later. |
| `force` | boolean |  | Boot it for slimming even past the host RAM budget. |

#### `simulator.connect_info`

The UDID and platform of a booted simulator

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The simulator's UDID (`simulator.list`), or its name when only one simulator has it. |

#### `simulator.content_size`

Get or set the text size (Dynamic Type)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `size` | string |  | `extra-small` … `extra-extra-extra-large`, `accessibility-medium` …, `increment` or `decrement`; without it the current one is returned. |

#### `simulator.create`

Create a simulator · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `name` | string | yes |  |
| `device_type` | string |  | Device type id or name, e.g. `iPhone 17 Pro` (default: the newest iPhone the runtime supports). |
| `runtime` | string |  | Runtime id, name or version, e.g. `iOS 26.1` or `26.1` (default: the newest iOS runtime with a regular iPhone, or with `device_type`). |
| `boot` | boolean |  | Boot it once created. |
| `agent_owned` | boolean |  | Agents may erase and delete it without `--allow-destructive` (D5). MCP sets this for simulators an agent creates. |
| `slim` | boolean |  | Slim it (D51): turn off about 170 background services a test simulator doesn't need, so it uses about 1 GB instead of 4. Needs iOS 18.5 or later; it boots and reboots the simulator. |
| `force` | boolean |  | Start even past the host RAM budget. |

#### `simulator.delete`

Delete a simulator (force for one Jidr didn't create) · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `force` | boolean |  | Required for a simulator Jidr didn't create. |

#### `simulator.details`

One simulator's details

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The simulator's UDID (`simulator.list`), or its name when only one simulator has it. |

#### `simulator.device_types`

Simulator device types (iPhone 17 Pro, iPad Air…)

No params.

#### `simulator.erase`

Erase a simulator's apps, data and settings (force for one Jidr didn't create) · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `force` | boolean |  | Required for a simulator Jidr didn't create. |

#### `simulator.input_prepare`

Start the XCTest input runner on a booted simulator (built once per Xcode version; tap and friends start it on demand) · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The simulator's UDID (`simulator.list`), or its name when only one simulator has it. |

#### `simulator.install`

Install a simulator build (.app, or a .zip holding one)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `app` | string | yes | A simulator build: an `.app` folder, or a `.zip` holding one. |

Paths: `app` (in) · may be a folder

#### `simulator.key`

Press home, volume or a text key (enter, backspace, tab)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `key` | string | yes | `home`, `volume_up`, `volume_down`, `enter`, `backspace`, `tab` (or `GoHome`, `Enter`, `Backspace`…). |

#### `simulator.launch`

Launch an app

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `bundle` | string | yes |  |
| `args` | string[] |  | Arguments passed to the app. |
| `relaunch` | boolean |  | Quit it first if it's running. |

#### `simulator.lease`

Get your own fresh, booted simulator for this session; it's shut down and deleted when the lease ends (this connection closes, or ttl_s) · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device_type` | string |  | Device type id or name (default: the newest iPhone). |
| `runtime` | string |  | Runtime id, name or version (default: the newest iOS runtime with a regular iPhone, or with `device_type`). |
| `name` | string |  | The simulator's name (default `Jidr agent <id>`). |
| `ttl_s` | integer |  | Lease lifetime in seconds. Without it the lease lasts as long as this client connection, plus 2 minutes. |
| `slim` | boolean |  | Slim it (D51): turn off about 170 background services a test simulator doesn't need, so it uses about 1 GB instead of 4. Needs iOS 18.5 or later; it boots and reboots the simulator. |
| `force` | boolean |  | Start even past the host RAM budget. |

#### `simulator.leases`

Simulator leases

No params.

#### `simulator.list`

iOS, tvOS, watchOS and visionOS simulators on this Mac (Xcode's device set): state, runtime, whether Jidr created or leased them

No params.

#### `simulator.location_clear`

Stop a route and clear the simulated location

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The simulator's UDID (`simulator.list`), or its name when only one simulator has it. |

#### `simulator.location_route`

Move along a route (GPX/KML file or points) at a speed

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `file` | string |  | A GPX or KML file. |
| `points` | number[][] |  | Or the points as `[lat, lon]` pairs. |
| `speed_mps` | number |  | Speed in metres per second (default 20). |

Paths: `file` (in)

#### `simulator.location_set`

Set the simulated location

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `lat` | number | yes |  |
| `lon` | number | yes |  |

#### `simulator.log`

Recent lines of a simulator's log

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `seconds` | integer |  | How far back, in seconds (default 60). |
| `lines` | integer |  | Only the last N lines. |
| `predicate` | string |  | A `log` predicate, e.g. `process == "MyApp"`. |

#### `simulator.open_url`

Open a URL or deep link

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `url` | string | yes | A URL or deep link, e.g. `myapp://settings`. |

#### `simulator.pasteboard`

Get or set the pasteboard text

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `text` | string |  | Text to put on the pasteboard; without it the current text is returned. |

#### `simulator.privacy`

Grant, revoke or reset an app's permission without a prompt

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `action` | string | yes | `grant`, `revoke` or `reset`. |
| `service` | string | yes | `all`, `calendar`, `contacts`, `contacts-limited`, `location`, `location-always`, `photos`, `photos-add`, `media-library`, `microphone`, `motion`, `reminders` or `siri`. |
| `bundle` | string |  | The app (required for grant and revoke). |

#### `simulator.pull_file`

Copy a file out of an app's data container

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `bundle` | string | yes |  |
| `remote` | string | yes | Path inside the app's data container, e.g. `Documents/log.txt`. |
| `local` | string | yes | Where to save it on this Mac. |

Paths: `local` (out)

#### `simulator.push_file`

Copy a file into an app's data container (default Documents/)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `bundle` | string | yes | The app whose data container receives the file. |
| `local` | string | yes | A file on this Mac. |
| `remote` | string |  | Path inside the app's data container (default `Documents/`). |

Paths: `local` (in)

#### `simulator.push_notification`

Send an app a push notification

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `bundle` | string | yes |  |
| `payload` | any | yes | The payload, with an `aps` object, e.g. `{"aps": {"alert": "Hi"}}`. |

#### `simulator.record`

Record a simulator's screen (QuickTime, H.264) until simulator.record_stop or max_seconds · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `path` | string |  | Where to save the QuickTime movie (default `~/Movies/Jidr/<name> <time>.mov`). |
| `max_seconds` | integer |  | Stop on its own after this many seconds (default 600). |

Paths: `path` (out)

#### `simulator.record_stop`

Stop a simulator's screen recording and save it

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The simulator's UDID (`simulator.list`), or its name when only one simulator has it. |

#### `simulator.release`

End a simulator lease: the simulator is shut down and deleted

| Param | Type | Required | Description |
|---|---|---|---|
| `lease` | uuid |  | The lease id from `simulator.lease`. |
| `device` | string |  | Or the leased simulator's UDID or name. |

#### `simulator.rename`

Rename a simulator

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `name` | string | yes |  |

#### `simulator.renew`

Extend a simulator lease. Without ttl_s, a connection lease in its grace period moves to this connection (busy while its connection is open)

| Param | Type | Required | Description |
|---|---|---|---|
| `lease` | uuid | yes | The lease id from `simulator.lease`. |
| `ttl_s` | integer |  | New lifetime from now, in seconds (default 2 h for a TTL lease). Without it, a connection lease in its grace period moves to this connection. |

#### `simulator.rotate`

Rotate a simulator

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `orientation` | string | yes | `portrait`, `landscape_left`, `landscape_right` or `portrait_upside_down`. |

#### `simulator.runtime_download`

Download a simulator runtime with Xcode (`xcodebuild -downloadPlatform`, about 8 GB) · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `platform` | string |  | `iOS`, `tvOS`, `watchOS` or `visionOS` (default `iOS`). |
| `version` | string |  | A specific OS version, e.g. `26.1` (default: the one this Xcode wants). |

#### `simulator.runtimes`

Installed simulator runtimes

No params.

#### `simulator.screenshot`

Save a PNG of a simulator's screen, or return it inline

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `path` | string |  | Where to save the PNG (default `~/Pictures/Jidr/<name> <time>.png`). |
| `inline` | boolean |  | Return the PNG in the answer (`png`, base64) instead of saving a file. |
| `max_size` | integer |  | Fit the image in a square of this many pixels, keeping its aspect ratio. |

Paths: `path` (out)

#### `simulator.shutdown`

Shut a simulator down

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The simulator's UDID (`simulator.list`), or its name when only one simulator has it. |

#### `simulator.slim`

Slim a simulator: turn off about 170 background services it doesn't need, so it uses about 1 GB instead of 4 (iOS 18.5 or later; it reboots) · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `force` | boolean |  | A shut-down simulator is booted for it (and shut down again): boot it even past the host RAM budget. |

#### `simulator.status_bar`

Override what the status bar shows (time, signal, battery), or clear it

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `clear` | boolean |  | Remove every override. |
| `time` | string |  | e.g. `9:41`, or an ISO date. |
| `data_network` | string |  | `hide`, `wifi`, `3g`, `4g`, `lte`, `lte-a`, `lte+`, `5g`, `5g+`, `5g-uwb`, `5g-uc`. |
| `wifi_bars` | integer |  | 0–3. |
| `cellular_bars` | integer |  | 0–4. |
| `operator_name` | string |  |  |
| `battery_state` | string |  | `charging`, `charged` or `discharging`. |
| `battery_level` | integer |  | 0–100. |

#### `simulator.swipe`

Swipe on a simulator's screen (screenshot pixels)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `x1` | number | yes |  |
| `y1` | number | yes |  |
| `x2` | number | yes |  |
| `y2` | number | yes |  |
| `duration_ms` | integer |  | How long the swipe takes (default 300 ms). |

#### `simulator.tap`

Tap a simulator's screen (screenshot pixels); duration_ms for a long press

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `x` | number | yes | Screenshot pixels from the left. |
| `y` | number | yes | Screenshot pixels from the top. |
| `duration_ms` | integer |  | Hold this long (a long press). |

#### `simulator.terminate`

Quit an app

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `bundle` | string | yes | The app's bundle id, e.g. `com.example.app`. |

#### `simulator.text`

Type text into the focused field of the app in front

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `text` | string | yes | Text to type into the focused field (any characters). |

#### `simulator.trust_cert`

Trust a CA certificate (for a debugging proxy)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `cert` | string | yes | A CA certificate (PEM or DER), e.g. a debugging proxy's. |

Paths: `cert` (in)

#### `simulator.ui_tree`

The UI element tree of the app in front (type, identifier, label, value, frame in screenshot pixels)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | The simulator's UDID (`simulator.list`), or its name when only one simulator has it. |

#### `simulator.uninstall`

Uninstall an app

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `bundle` | string | yes | The app's bundle id, e.g. `com.example.app`. |

#### `simulator.unslim`

Turn a slim simulator's background services back on (it reboots) · long-running (job)

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `force` | boolean |  | A shut-down simulator is booted for it (and shut down again): boot it even past the host RAM budget. |

### `snapshot.*`

#### `snapshot.delete`

Delete a snapshot · locks the device · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `name` | string | yes | Snapshot name. |

#### `snapshot.list`

Snapshots with their root-mode tags, sizes and thumbnails

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |

#### `snapshot.load`

Restore a snapshot (refused when it was taken under another root mode) · long-running (job) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `name` | string | yes | Snapshot name. |

#### `snapshot.save`

Save a snapshot of a running device · long-running (job) · locks the device

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes |  |
| `name` | string | yes | Snapshot name. |

### `transfer.*`

#### `transfer.delete`

Delete a file or folder in the transfers folder · **destructive**

| Param | Type | Required | Description |
|---|---|---|---|
| `path` | string | yes | A file or folder in the transfers folder (an absolute path). |

#### `transfer.finish`

Check an upload's sha256 and move it into place (a put's into its staging folder); returns its path

| Param | Type | Required | Description |
|---|---|---|---|
| `id` | uuid | yes | The upload id from `transfer.upload` or `transfer.put`. |

#### `transfer.list`

Files in the transfers folder and the open uploads

No params.

#### `transfer.put`

Start (or resume) uploading a file into a remote sync's staging folder at a relative path; known content or an empty file is placed at once (placed: true)

| Param | Type | Required | Description |
|---|---|---|---|
| `sync` | uuid | yes | The remote sync whose staging folder gets the file (its full id). |
| `path` | string | yes | Where in the staging folder: a relative path with `/` separators. |
| `size` | integer | yes | The file's size in bytes. |
| `sha256` | string | yes | The file's SHA-256, 64 hex characters. |

#### `transfer.read`

Read a chunk (at most 1 MiB, base64) of a file in the transfers folder

| Param | Type | Required | Description |
|---|---|---|---|
| `path` | string | yes | A file in the transfers folder (an absolute path). |
| `offset` | integer |  | Where to start; default 0. |
| `len` | integer |  | How many bytes; default and most 1 MiB. |

#### `transfer.upload`

Start (or resume) uploading a file into the transfers folder; a known sha256 answers offset == size

| Param | Type | Required | Description |
|---|---|---|---|
| `name` | string | yes | The file's name: one path component, no separators. |
| `size` | integer | yes | The file's size in bytes. |
| `sha256` | string | yes | The file's SHA-256, 64 hex characters. |

#### `transfer.write`

Append one base64 chunk (at most 1 MiB) to an upload, at the offset it holds

| Param | Type | Required | Description |
|---|---|---|---|
| `id` | uuid | yes | The upload id from `transfer.upload` or `transfer.put`. |
| `offset` | integer | yes | Where this chunk starts: the bytes stored so far, or up to 3 MiB past them while the chunks before it are in flight. |
| `data` | string | yes | The chunk, base64, at most 1 MiB decoded. |

### `ui.*`

#### `ui.dump`

The UI hierarchy as uiautomator XML

| Param | Type | Required | Description |
|---|---|---|---|
| `device` | string | yes | Device name or id. |
<!-- commands:end -->

## Changelog

| Version | Change |
|---|---|
| 0.1 | Initial protocol: hello, errors, jobs, events, core device/sdk/image/profile/file/logcat/jobs commands. |
| 0.1 (additive) | Phase 5b: `cache.list`, `cache.import`, `cache.prune`, `device.logs`. No existing command changed. |
| 0.1 (additive) | G15: `root.auto_grant` (D22 "auto-grant all", from the root provider). No existing command changed. |
| 0.1 (additive) | B4: `settings.get` / `settings.set {default_root_mode?, quick_boot?}` (daemon-wide, `settings.json`). `device.create` without `root_mode` uses `default_root_mode` (still `adb` by default, `none` where adb root isn't allowed); `quick_boot: false` launches with `-no-snapshot-save` from a device's next start. |
| 0.1 (additive) | B5: `Job.bytes {done, total}` and a `bytes` field on `job.progress` while a job downloads (`image.install`, `sdk.install`); absent otherwise. G14: `image.list` fills `pristine_ramdisk_sha256` for installed images, and `device.details` gains `pristine_ramdisk_sha256`. G16: the command reference now lists every provider's commands (widgets, root), generated by `cargo nextest run -p jidr protocol_doc`. No existing field changed meaning. |
| 0.1 (additive) | Phase 9f: `device.props.get`, `device.props.set` (a Full-root device's build props, from the root provider). No existing command changed. |
| 0.1 (additive) | `network.proxy.get`, `network.proxy.set {host, port}`, `network.proxy.clear` (the device's global HTTP proxy, from the widgets provider). No existing command changed. |
| 0.1 (additive) | `root.cacert.install {path}`, `root.cacert.list`, `root.cacert.verify`, `root.cacert.remove {cert?, all?}` (CA certificates in a Full-root device's system store, from the root provider). No existing command changed. |
| 0.1 (additive) | Phase 13a (D42): new error code `resource_exhausted` (-32009, CLI exit 9) from `device.start` past the host RAM budget; `device.start` gains `force`. New `host.budget` → `{total_mb, available_mb, budget_percent, budget_mb, used_mb, devices: [{id, name, expected_mb, measured_mb?}]}`. `settings` gains `budget_percent` (default 75, 10–100). `Device` gains `footprint_mb` (peak of its last run); `HardwareProfile` gains `audio`, `camera_back`, `camera_front`; `LaunchPrefs` gains `audio`. New profile `agent-lean`. No existing field changed meaning. |
| 0.1 (additive) | Phase 13b (D42): `device.clone` gains `keep_snapshot` (a snapshot name or id with a non-empty `ram.bin`): a copy-on-write clone that keeps only that snapshot (and its root-mode tag), drops `default_boot` and the locks, and rewrites the AVD name and folder in its ini files. `LaunchPrefs` gains `resume_snapshot`: the next start launches with `-snapshot <id>` (and no exit save into it), then it is cleared. Without `keep_snapshot`, `device.clone` is unchanged. |
| 0.1 (additive) | Phase 13c (D42): new device state `hibernated` (not active; uses no RAM) and event `device.hibernated`. New `device.hibernate` (long-running, locks the device): a named snapshot `jidr-hibernate` via SnapshotService, refused with `sdk` (the device keeps running) when its `ram.bin` is empty, then an exit without the quick-boot save; `device.start` resumes it (`-snapshot jidr-hibernate`) and the snapshot's root tag is kept (D29); `device.stop` leaves it hibernated, `device.reset` discards it. `settings` gains `auto_hibernate_minutes` (0 = off, the default); `Device` and `device.edit` gain `auto_hibernate_minutes` (`0` = never, `null` = the setting). `resource_exhausted` details gain `hibernate_candidates: [{id, name, idle_s}]`, the longest-idle running devices first. |
| 0.1 (additive) | Phase 13d (D42): new commands from the pool provider: `base.create {from_device, name}` (long-running), `base.list`, `base.delete {base}` (destructive), `pool.get {base, ttl_s?, timeout_s?}` (long-running) → `{lease, device, serial, connect}`, `pool.release {lease \| device}`, `pool.renew {lease, ttl_s?}`, `pool.list`. A lease without `ttl_s` is tied to the calling connection and expires 2 minutes after it closes; the daemon reaps expired leases every 30 s and stays up while any exist (D4). `Device` gains `base` (read-only; `device.start` refuses it) and `pool_base`. Events `pool.leased`, `pool.released`. A full budget makes `pool.get` wait, then fail with `resource_exhausted`. |
| 0.1 (fix) | `root.set` (mode `magisk`) and `root.verify`: `magisk_version` is now the version alone (`30.7`), not the raw `magisk -v` output (`30.7:MAGISK:R`). The field and its type are unchanged. |
| 0.1 (additive) | #25: `root.writable_system {device, enabled}` (long-running, locks the device) → `{device, writable_system, changed, applied: "unchanged" \| "next_boot" \| "live", system_writable?}`: a writable `/system` on an `adb`-root device (`-writable-system` launch option, then `adb remount` from the boot hook), stored in the existing `RootState.writable_system`. Enabling is refused with `usage` unless the device is in `adb` mode on an image that allows adb root, at API 31 or later; changing it forces a cold boot (D29). `root.set` to `none` or `magisk` resets `writable_system` to `false`, and `base.create` refuses a source with it on (`usage`). No existing field changed meaning. |
| 0.1 (additive) | #68, Phase 13f (D42): `base.create` accepts a Full-root (`magisk`) source, which it used to refuse with `usage`. It fails with `usage` when the source's patched ramdisk is missing and with `root_failed` when the shell's `su -c id` isn't uid 0. The base's `launch.ramdisk` and `root.patched_ramdisk_path` point at its own copy of the patched ramdisk, and each `pool.get` clone's at another copy in the clone's folder; `pool.get` fails with `not_found` when the base's copy is gone. Result shapes are unchanged. |
| 0.1 (additive) | #70: `audio.inject {device, path, loop?, sample_rate?, channels?}` (long-running) plays a WAV (8/16/24/32-bit PCM or float, mono or stereo, 8–48 kHz; 24/32-bit and float are converted to 16-bit) or headerless 16-bit PCM as the device's microphone over gRPC `injectAudio`, and ends with `{path, duration_s, played_s, loops, stopped, sample_rate, channels, format, converted_from}`; `audio.stop {device}` → `{stopped}` ends it. Unsupported files are `usage`; a microphone another client already feeds is `busy`. From the widgets provider; no existing command changed. |
| 0.1 (additive) | #26 (ADR-0003, D44): `root.helper.status {device}` → `{device, name, root_mode, helper: {version, protocol, sha256, pid, uid, selinux?, arch}, port}` starts the rooted on-device helper if needed (root provider). `network.shaping.get {device}` and `network.shaping.set {device, loss_pct}` (locks the device) → `{loss_pct, interfaces: [{name, qdisc?, loss_pct}]}` drop a percentage of outgoing packets through the helper (`tc … netem`, widgets provider; `loss_pct` is null when interfaces differ). They need root mode `adb` or `magisk` (`usage` otherwise, and when the kernel lacks netem, with `error.data.helper_error`); a helper that can't start as root is `root_failed`. No existing command changed. |
| 0.1 (additive) | #72 (ADR-0004): `file.flash {device, path}` (root provider; long-running, locks the device, destructive) reads a local zip's file list and routes it: a Magisk or Zygisk module on a `magisk` device installs (`magisk --install-module`, cold boot, a check that Magisk loaded it) → `{device, kind, action: "module_installed", installed, module: {id, name, version, zygisk}, zygisk_enabled, note, verification}`; a module on any other device, or any other file, is copied to `/sdcard/Download/` → `{device, kind, action: "pushed", remote, note}`. `kind` is `magisk_module`, `zygisk_module` or `other`. Recovery, Riru and OTA/factory image zips are refused with `usage` and `error.data.kind` (`recovery`, `riru_module`, `image`), as are module zips with `module.prop` in a subfolder or an invalid or `jidr_` id. `root.module.install` runs the same checks before touching the device (it used to hand any zip to Magisk) and its result gains `module`, `zygisk_enabled` and `note`; existing fields are unchanged. |
| 0.1 (additive) | #92 (D46, proposed): physical phones over plain adb, from the new `physical` provider in the daemon. `physical.list` → `[PhysicalDevice]` (`{serial, state: ready \| unauthorized \| offline \| no_permissions \| connecting \| other, connection: usb \| wifi, model?, manufacturer?, product?, android?, api?, abi?, battery?: {level, charging}, usb?, hint?}`), `physical.details {device}` (adds `screen: {width, height, density?}`), `physical.connect_info {device}` → `{serial, adb_path}`, `physical.screenshot {device, path?}` → `{path, width, height}`, `physical.record {device, path?, max_seconds?}` (long-running; `screenrecord`, at most 180 s) → `{path, seconds}` and `physical.record_stop {device}`, `physical.install`, `physical.push`, `physical.pull`, `physical.logcat` (same params and results as `file.install`, `file.push`, `file.pull`, `logcat.dump`), `physical.shell {device, command}` (destructive) → `{exit_code, stdout, stderr}`, `physical.reboot`, `physical.tap {device, x, y}`, `physical.swipe {device, x1, y1, x2, y2, duration_ms?}`, `physical.key {device, key}`, `physical.text {device, text}`. New events `physical.connected`, `physical.changed`, `physical.disconnected`. `logcat.follow` also accepts a ready phone's serial (its `logcat` events then carry the serial as `device`). No existing command's result changed. |
| 0.1 (additive) | #19: `identity.get {device}` → `{android_id, imei}` (each null when unknown; no root needed) and `identity.set {device, android_id}` (a job; locks the device) → the same, widgets provider. `android_id` (16 hex digits, any case, returned in lower case) is given to every installed app as its SSAID through the rooted on-device helper (helper method `identity.android_id.set`, which restarts the Android framework) and then set as the global setting. It needs root mode `adb` or `magisk` (`usage` otherwise); a bad ID is `usage` with `error.data.field: "android_id"`. The IMEI is read only. No existing command changed. |
| 0.1 (additive) | #17 (D44): `network.shaping.set` gains optional `dns` (`normal` \| `slow` \| `fail`) and `dns_delay_ms` (1–30000, default 3000; alone it means `slow`), and `loss_pct` becomes optional: a field left out keeps the device's current value, and giving none is `usage`. Both commands' results gain `dns` and `dns_delay_ms` (null when interfaces differ, or when DNS isn't `slow`), and each interface gains `dns` and `dns_delay_ms`. `Device` gains `network_shaping {loss_pct, dns, dns_delay_ms?}` (absent when off): what `set` stored, re-applied by the widgets boot hook after every boot (skipped when the kernel already has it; reported as `device.hook_failed` when the root mode is `none`). Clearing (`0` and `normal`) forgets it, and on a `none` device works without the helper, returning `interfaces: []`. The helper's protocol becomes 2 (internal). With no interface that has a default route (Wi-Fi and mobile data off, or not up yet), both commands now fail with `usage` instead of `unexpected` (`helper_error: "usage"`); and they also cover interfaces that still have Jidr's qdisc after losing their route, so clearing leaves none behind. No existing field changed meaning. |
| 0.1 (additive) | #27: synced folders, from the new `sync` provider in the daemon. `file.sync.start {device, local, remote?, ignore?, no_default_ignore?, max_files?}` → the sync `{id, device, name, local, remote, state, files, bytes, ignore, pushed, removed, started_at, last_synced_at?, last_error?}` keeps a host folder copied to a running device (one way: a first copy, then each change, deletions included); `file.sync.stop {id}` (an id or a unique prefix) → the sync as it was; `file.sync.list {device?}` → `[sync]`. A folder past `max_files` (10000) is `usage` with `details.max_files`. New events `file.sync.started`, `file.sync.progress`, `file.sync.synced`, `file.sync.error`, `file.sync.stopped`. Syncs end when their device stops and aren't resumed. No existing command changed. |
| 0.1 (additive) | #23: game controllers, widgets provider. `input.gamepad.list` → `{controllers: [{id, name, vendor?, product?}]}` (the controllers on this computer; macOS only for now, `usage` elsewhere). `input.gamepad.connect {device, controller?}` (long-running) replays the controller into the device as a virtual USB Xbox 360 controller, made with AOSP's `hid` command over `adb shell` (no root), until `input.gamepad.disconnect {device}` → `{disconnected}`, a cancel, the controller going away or the device stopping → `{controller, reports, ended: disconnected \| unplugged \| device_stopped}`; one per device (`busy`), `not_found` with no controller, `usage` when the guest has no `hid` command. `input.gamepad.get {device}` → `{connected}`. No existing command changed. |
| 0.1 (additive) | #28: `media.record` gains optional `audio` (default `true`): the device's audio from the emulator's gRPC `streamAudio` (48 kHz 16-bit stereo) is encoded to AAC in the same MP4, on the video's clock; silence fills the times the device plays nothing. Its result gains `audio` (bool): whether the file has an audio track. It's `false` when `audio` was `false`, when the device starts with `-no-audio`, or when the audio stream couldn't be opened, in which case the recording is video-only and the daemon logs a warning; an audio failure never fails the recording. No other field changed. |
| 0.1 (additive) | D50: iOS simulators, from the new `simulator` provider in the daemon (macOS with Xcode; `sdk` elsewhere). `simulator.list` → `[Simulator]` (`{udid, name, state: booted \| booting \| shutdown \| shutting_down \| unavailable, platform, runtime, runtime_id, device_type, device_type_id, jidr_owned, agent_owned, lease?, data_path?, hint?}`), `simulator.details {device}`, `simulator.connect_info {device}` → `{udid, name, platform}`, `simulator.runtimes`, `simulator.device_types`, `simulator.runtime_download {platform?, version?}` (long-running), `simulator.create {name, device_type?, runtime?, boot?, agent_owned?, force?}` (long-running), `simulator.lease {device_type?, runtime?, name?, ttl_s?, force?}` (long-running) → `{lease, udid, simulator, input: {ready, error?}}`, `simulator.release {lease \| device}`, `simulator.leases`, `simulator.clone`, `simulator.rename`, `simulator.boot {device, force?}` (long-running), `simulator.shutdown`, `simulator.erase` and `simulator.delete {device, force?}` (destructive), `simulator.screenshot {device, path?}` → `{path, width, height}`, `simulator.record {device, path?, max_seconds?}` (long-running, QuickTime) and `simulator.record_stop`, `simulator.install {device, app}` (`.app` or a zip of one), `simulator.uninstall`, `simulator.apps`, `simulator.launch`, `simulator.terminate`, `simulator.push_file`, `simulator.pull_file`, `simulator.log`, `simulator.open_url`, `simulator.location_set`, `simulator.location_route {device, file? \| points?, speed_mps?}`, `simulator.location_clear`, `simulator.appearance`, `simulator.content_size`, `simulator.status_bar`, `simulator.privacy`, `simulator.push_notification`, `simulator.pasteboard`, `simulator.add_media`, `simulator.trust_cert`, `simulator.input_prepare` (long-running), `simulator.tap`, `simulator.swipe`, `simulator.text`, `simulator.key`, `simulator.rotate`, `simulator.ui_tree`. Events `simulator.added`, `simulator.changed`, `simulator.removed`, `simulator.leased`, `simulator.released`. `host.budget` counts booted simulators (4096 MB each); `daemon` stays up while a simulator lease exists (D4). No existing command's result changed. |
| 0.1 (additive) | `simulator.open_url`'s result gains `confirmed` (bool) and, when `false`, `note`: simctl timed out waiting for the simulator to confirm, which used to fail the command with `sdk` although the URL usually opens. Without a named `runtime`, `simulator.create` and `simulator.lease` now pick the newest iOS runtime that has a regular numbered iPhone (or the named `device_type`), not simply the newest one. A lease or boot checks the RAM budget against a fresh simulator listing. No field changed meaning. |
| 0.1 (additive) | #123 (D23): `ImageRef` (each `image.list` entry, `Device.image`) gains optional `minor` (`android-36.1` → 1, `android-37.0` → 0) and `suffix` (`android-37.2-beta3` → `beta3`), both absent when the package has none, so existing JSON reads and writes the same and `api` stays the API level. `image.list` now includes API 37 and minor versions; previews and `-extN` builds stay out. The `image` selector of `device.create` and `image.install` accepts `36.1`, `37.0:google_apis`, `37.2-beta3:…`, and a bare `37` finds `android-37.0`. `image.install` also installs the latest `emulator` (and `platform-tools` when Jidr's SDK has none) into Jidr's SDK when the image's listed minimum emulator is newer than the one in use (Android 17 images need 37.2); they appear in its `installed` list. No existing field changed meaning. |
| 0.1 (additive) | #128 (D51): slim iOS simulators. New `simulator.slim {device, force?}` and `simulator.unslim {device, force?}` (long-running) → `{udid, slim, changed, services, simulator}` (`services`: how many `launchctl` changes were made; with `changed: false` there was no reboot). A runtime older than iOS 18.5, or another platform, is `usage` with `details.reason: "slim_unsupported"`; read-back changes lost at the reboot are `sdk` with `details.lost`. `simulator.create` and `simulator.lease` gain `slim`; `simulator.clone` gains `slim` and `force` and **becomes long-running** (it answers with a job, which `jidr-client`, the CLI and MCP follow). `Simulator` gains `slim` (bool). `simulator.erase` clears it. The `simulator.changed` event gains `slim` when slimming changed it. `host.budget` counts a booted simulator at max(1024 MB slim or 4096 MB stock, its measured footprint) and fills its `measured_mb`, which used to be absent. Admission of a slim boot or lease needs 1024 MB. No other field changed meaning. |
| 0.1 (additive) | #22 (D52): `fingerprint.scenario {device, scenario, finger?}` → `{scenario, finger?, delivered}` (widgets provider). `scenario` is `recognized` or `unrecognized` (a console touch and lift, every API; `finger` defaults to 1 and 10) or `dirty`, `partial`, `insufficient`, `too_fast`, `too_slow` (Android's biometric test session, API 31 and later, an enrolled finger needed; older APIs, a device without a sensor or without an enrolled finger are `usage`; an injector that isn't built is `not_found`). `delivered` says whether an authentication or detection was running (from `dumpsys fingerprint`), `null` when Android doesn't show it. No existing command changed. |
| 0.1 (additive) | D53, remote hosts phase 1 (MCP and the CLI drive devices only through the daemon): new `input.tap {device, x, y}` → `{tapped: [x, y]}`, `input.swipe {device, x1, y1, x2, y2, duration_ms?}` → `{swiped, duration_ms}`, `input.text {device, text}` → `{typed}` (printable ASCII, `usage` otherwise), `input.screen {device}` → `{width, height}` (screen pixels, rotation applied) and `ui.dump {device}` → `{xml}` for emulators (widgets provider), and `physical.screen {device}` and `physical.ui_dump {device}` for phones, with the same results. `media.screenshot`, `physical.screenshot` and `simulator.screenshot` gain `inline` and `max_size`: `max_size` (16 or more) fits the image in a square of that many pixels (keeping its aspect ratio; smaller images stay as they are), and with `inline: true` nothing is saved and the result is `{png, width, height, screen?}` instead of `{path, width, height}`: `png` is the PNG in base64, `screen` the screen's own size when `max_size` scaled the image. An inline PNG over 3 MB is `usage` (pass `max_size`), and `inline` with `path` is `usage`. Without `inline` and `max_size` nothing changed. |
| 0.1 (transport) | D54: on Windows the daemon listens on the named pipe `\\.\pipe\jidr-<16 hex digits of the SHA-256 of the lowercased data directory>`, readable and writable only by the current user, remote clients refused, instead of a Unix socket. Framing, methods, results and errors are unchanged. `daemon.status.socket` holds the pipe name there. |
| 0.1 (additive) | #50 (D55): `input.gamepad.list` and `input.gamepad.connect` read the host's controllers on Linux too (evdev through `gilrs`), not only on macOS. Other hosts still answer `usage`. No params or results changed. |
| 0.1 (additive) | #50 (D54): `input.gamepad.list` and `input.gamepad.connect` read the host's controllers on Windows too (XInput through `gilrs`: Xbox-compatible controllers only, and no Guide button). Hosts other than macOS, Linux and Windows still answer `usage`. No params or results changed. |
| 0.1 (additive) | #50 (D55): `media.record` works off macOS. There the emulator records WebM itself (console `screenrecord`: VP9 video, Vorbis audio, the device's resolution): the default path is `~/Videos/Jidr/<device> <time>.webm`, a given `path` must end in `.webm` (`usage` otherwise), recordings stop at 180 s, the emulator's limit, whatever `max_seconds` asks, and `audio` has no effect. The off-macOS result is `{path, format: "webm", fps, duration_s, width, height, audio: true, max_seconds}` (no `frames`). The macOS result gains `format: "mp4"`. Off macOS `media.record` used to fail with `sdk`. |
| 0.1 (additive) | #50 (D54): `sdk.status` gains `hypervisor_problem` (string or null): why the emulator can't use hardware virtualization and how to fix it, for `/dev/kvm` on Linux and the Windows Hypervisor Platform on Windows; null when it works, and always on macOS. On Windows, `hypervisor` and `hypervisor_problem` come from `emulator -accel-check`, run once per daemon. No existing field changed meaning. |
| 0.1 (additive) | #136 (D53): new connection-scoped notification `dial {ssh_client?, ssh_connection?}`, accepted once, as the first line of a connection, before `hello`: it marks the connection remote. A second `dial`, one after any request, or one with an `id` closes the connection. `hello` params gain optional `protocol`; on a remote connection `hello` compares `protocol` instead of `version`, and a mismatch is `daemon_stale` with `details: {remote: true, daemon_protocol, client_protocol, ...}`. `daemon_stale` details gain `remote` (false locally). `hello`'s result gains optional `host: {id, name, os, arch, version}`. `daemon.shutdown` on a remote connection is `usage`. The daemon writes `<logs>/audit.log`: one JSON line per remote `hello` and per destructive command a remote connection runs. No existing field changed meaning. |
| 0.1 (additive) | #136 (D53): `jidr daemon dial` (CLI only, no new command or method): writes the `dial` line, then copies bytes between stdin/stdout and the local endpoint, starting the daemon when none answers. `jidr daemon --server` (and `daemon run --server`) never exits when idle; it is a process flag, not a protocol change. |
| 0.1 (additive) | #136 (D53): `commands.list` rows gain optional `paths` (`{<param>: "in" \| "out"}`, omitted when empty) and `pathNote` (`local_folder` or `may_be_folder`, omitted when absent) on the 28 commands that take a file path. No behaviour changes; old clients ignore the fields, and a row without them reads as before. |
| 0.1 (additive) | #136 (D53): `settings.get` / `settings.set` gain `remote_paths` (`"confined"` default, or `"trusted"`) and `transfers_max_mb` (integer, default 8192, at least 1). An unknown `remote_paths` value or `transfers_max_mb: 0` is `usage`. Both are stored in `settings.json`. Existing fields and local connections are unchanged. |
| 0.1 (additive) | #136 (D53): new commands `transfer.upload`, `transfer.write`, `transfer.finish`, `transfer.read`, `transfer.list` and `transfer.delete` (provider `transfers`; see Transfers), working on every connection, and the folder `<data>/transfers/`. New `usage` reasons in `error.data.details.reason`: `transfers_full`, `too_many_uploads`, `hash_mismatch`, `offset_mismatch`, `past_size`, `incomplete`; `resource_exhausted` is unchanged. The daemon removes files in the folder older than 24 hours, hourly. Existing commands and errors are unchanged. |
| 0.1 (additive) | #136 (D53): on a remote connection with `remote_paths: confined`, a path param outside the transfers folder is `usage` with `details: {param, reason: "outside_transfers"}` (new `reason`); `settings.set` with `remote_paths` or `transfers_max_mb` is `usage` on a remote connection; `file.sync.start` is `usage` on a remote connection. Local connections are unchanged, and so is a remote one with `remote_paths: trusted` apart from the `settings.set` and `file.sync.start` rules, which still apply to it. |
| 0.1 (additive) | #136 (D53): on a remote connection with `remote_paths: confined`, an output with no `path` (`media.screenshot`, `media.record`, `physical.screenshot`, `physical.record`, `simulator.screenshot`, `simulator.record`, the `output` of `device.logs`) is written to the transfers folder (created if needed) instead of the host's capture or logs folder, and the result's `path` names it; `inline` is unchanged. `simulator.push_file` and `simulator.pull_file` on such a connection are `usage` when the resolved path (symlinks followed) leaves the app's container. Local connections and `remote_paths: trusted` are unchanged. No params or results changed. |
| 0.1 (additive) | #136 (D53): `pool.renew {lease, ttl_s?}` from a connection other than the holder's is now `busy` while the lease's connection is open (before, it was a silent no-op; the holder's own renew is still a no-op). A connection lease in its grace period (its connection closed) is re-bound by `pool.renew` **without `ttl_s`**: the caller's connection becomes the holder, `expires_at` is cleared, and the lease ends again 2 minutes after that connection closes. With `ttl_s`, an in-grace lease behaves as before (`expires_at` = now + `ttl_s`, same holder), so a one-shot `jidr pool renew --ttl` doesn't bind it to a process that exits. TTL leases are unchanged. |
| 0.1 (additive) | #136 (D53): new command `simulator.renew {lease, ttl_s?}` → the `SimLease`, with the same rules as `pool.renew`: `busy` from another connection while the holder's connection is open; without `ttl_s`, a connection lease in its grace period is re-bound to the caller's connection (`expires_at` cleared); with `ttl_s`, it is extended to now + `ttl_s` and keeps its holder; a TTL lease (every simulator lease after a daemon restart) is extended by `ttl_s` or 2 hours. |
| 0.1 (additive) | #136 (D53): review fixes to the transfers commands. `transfer.upload` also refuses a `name` with `:`, `"`, `<`, `>`, `|`, `?` or `*`, or that is not one path component on the host (`usage`), and answers `offset == size` only after hashing the stored file; two uploads of the same content under different names get separate ids. `transfer.list` also lists a regular file at the folder's root (not `*.part`), with `sha256: null`. On a confined remote connection an `out` path param naming a `<sha256>` folder or a `*.part` file of the transfers folder is `usage` with `details: {param, reason: "reserved"}` (new `reason`), and a path inside a folder that doesn't exist yet is accepted. `settings.transfers_max_mb` is documented as the cap of the whole folder (no behaviour change). |
| 0.1 (transport) | #136 (D53): a `jidr-client` connection to a host over `ssh` reconnects when it breaks: it re-runs `ssh` (waiting 1, 2, 4 ... up to 30 s between attempts), sends `hello` again and re-sends its `events.subscribe` calls. Calls in flight at the break fail with `unexpected` ("connection to <host> was lost", `details {lost: true, host}`); a call made while it is down fails the same way, and a job followed with `Client::run` is followed again with `jobs.wait` once the connection is back. Events published between the break and the new `events.subscribe` are lost. The client stops reconnecting on an error a retry can't fix (`details.ssh` of `auth`, `host_key` or `no_jidr`, or `daemon_stale`): later calls, and calls that wait for the connection (`Client::run` following a job, the retries of an upload or download), fail with that error; any other failure is waited for at most 2 minutes, then the waiting call fails with the last connection error. `ssh` runs with `ServerAliveInterval=15`, `ServerAliveCountMax=3` and `ConnectTimeout=10`, so a dead link ends the connection instead of hanging. A `usage` answer to `hello` that names `protocol`, and a server `jidr` without `daemon dial` (a clap error, `ssh` exit 2), are mapped by the client to `daemon_stale` with `details {remote: true, server_too_old: true}`. Server-side per-connection state (leases, `logcat.follow`) is not restored by the transport. Local connections never reconnect. No wire change. |
| 0.1 (additive) | #136 (D53): `daemon.status` also returns `os` (`macos`, `linux` or `windows`), `server` (true when the daemon was started with `--server`), `remote_connections` (open connections that sent `dial`), `transfers: {bytes, max_bytes}` (what the transfers folder holds and the `transfers_max_mb` cap, in bytes) and `gui_session` (macOS: whether `launchctl print gui/<uid>` finds a GUI session for the daemon's user; `null` elsewhere or when `launchctl` cannot run or takes over 2 s; `transfers.bytes` and `gui_session` may be up to 30 s old, since the daemon caches them; `JIDR_LAUNCHCTL` names the program, as for `daemon dial`). The CLI's `jidr server status` (not a protocol command) is built from these. |
| 0.1 (additive) | #136 (D53): `stream.open {kind, target, device, command?, tty?, rows?, cols?}`, a connection-scoped method (not in `commands.list`), allowed only as the first request after `hello` (`usage` after another request or a second time; "call hello first" before `hello`). After its result `{stream, kind, target}` the connection carries binary frames both ways: a 4-byte big-endian length (type byte plus payload), a 1-byte type (`1` data, `2` input, `3` resize, `4` close) and a payload of at most 1 MiB; a bad length or an unknown type closes the stream. `kind: "pipe"` with `target: "adb"` copies data frames to and from `127.0.0.1:<the emulator's adb port>`; `kind: "screen"` and the shell targets are `usage` until their phases land. A remote `stream.open` writes a `stream` line (`target`, `device`) to the audit log. When the emulator's side of an `adb` pipe closes, the `close` frame's payload is `{}`. The connection is NDJSON until a successful `stream.open`, then frames (Transport). New section "Streams". |
| 0.1 (additive) | #136 (D53): a device with an open `stream.open` stream is not idle for auto-hibernate (D42), and its idle time restarts when the last stream on it ends. |
| 0.1 (additive) | #136 (D53): `stream.open` with `kind: "pipe"` and `target: "shell"` (`device` a running emulator) or `"physical.shell"` (`device` a ready phone's serial or unique model, resolved like the `physical.*` commands) runs `adb -s <serial> shell [-t] [command]` for the stream; before this row both were `usage`. With `tty: true`, or no `command` and `tty` not `false`, adb runs under a PTY the daemon opens (`rows` x `cols`, default 24 x 80, `TERM=xterm-256color`; `rows` or `cols` of 0 is `usage`); data frames are its input and output, and a `resize` frame `{rows, cols}` sets the size and sends `SIGWINCH` to adb (a resize frame that isn't that closes the stream with `error`). With `tty: false`, or a `command` and no `tty`, adb runs on plain pipes: stdout and stderr both come back as data frames, and a command gets no stdin (adb's stdin is empty and data frames are ignored; a shell with no command keeps it). When adb exits, all its output is sent, then a `close` frame `{exit_code}` (`128` plus the signal for a process a signal ended); a client `close` or hang-up kills adb. An unknown phone serial, a stopped emulator and an emulator or Jidr device (by name or by a TCP serial) in `physical.shell` are `not_found`. On a Windows daemon both targets are `usage` ("shell streams need a Linux or macOS host"). |
| 0.1 (additive) | #136 (D58): `base.list` entries gain `expected_mb`, what a clone is expected to cost against `host.budget` (the measured peak of the base's last run, else its RAM plus 2048 MB). No existing field changed. |
| 0.1 (additive) | #163 (D57): audit lines gain `transport` (`"ssh"` for a connection bridged by `dial`); every other key keeps its name and meaning. |
| 0.1 (transport) | #163 (D57): a server daemon (`--server`) accepts remote connections over TLS at the address in `<data>/tls/listen.json` (see Transport, "TLS listener"): TLS 1.3, ALPN `jidr`, raw public keys pinned by `sha256:<hex>` of the SubjectPublicKeyInfo, the same NDJSON framing after the handshake. A TLS connection is remote from the start with a `dial` connection's rules (matched on `protocol`, confined paths, no `daemon.shutdown`, counted in `daemon.status` `remote_connections`), and a `dial` line on it closes it. Its audit lines carry `transport: "tls"`, `peer`, `pin` and `client_name`. A key that isn't in `<data>/tls/clients.json` is unpaired: its first request, whatever the method, is `usage` with `details.reason: "not_paired"` (new `reason`) and closes the connection; it is closed after 10 s and its lines are capped at 4 KiB; handshakes take at most 10 s and at most 8 run at once (past that, new connections wait), and at most 8 unpaired connections exist at once (past that, a new unpaired one is closed right after its handshake). Unix sockets, named pipes and `dial` connections are unchanged. |
| 0.1 (additive) | #163 (D57): new command `server.listen {addr?, off?}` → `{listening, addr, pin}` (**destructive**). With `addr` (`ip:port`; port 0 picks a free one) it stops the TLS listener, binds the address at once and saves it in `<data>/tls/listen.json` (for port 0, the bound address, so a restart keeps the port); the result's `addr` is the bound address and `pin` the server key's. With `off: true` it stops accepting and saves `{"addr": null}`; open TLS connections stay until they close. With neither it shows the state; while not listening, `addr` is the address in `listen.json` the daemon keeps trying (or `null`) and `pin` is `null`. `usage` for `addr` with `off: true`, an `addr` that isn't `ip:port`, a bind error (with the OS message; `listen.json` is unchanged and the listener it names starts again), on a remote connection (`dial` or TLS), on Windows, and on a daemon without `--server` ("run `jidr server install` first"). MCP refuses every `server.*` command without `--allow-destructive`, whatever the params (D5). |
| 0.1 (additive) | #163 (D57): new command `server.pair {name?, ttl_s?, address?}` → `{token, url, command, expires_at, pin}` (**destructive**). It mints a one-time pairing token for the TLS listener's key, kept only in the daemon's memory until it is used or expires: `token` is `jidr-pair-1.<64 hex pin>.<32 hex secret>`, `url` is `jidr://<address or the listener's address>` (IPv6 in brackets), `command` is the `jidr remote add <server> <url> --pair <token>` line to run on the client, `expires_at` is now plus `ttl_s` (60 to 3600, default 600) and `pin` is the server key's. `name` is the client's name on this server (host-name rules). `address` (`ip`, `host`, `ip:port` or `host:port`; without a port, the listener's) is what clients dial, and is required when the listener is on `0.0.0.0` or `::`. `usage` when the listener is off, for a bad `name`, `ttl_s` or `address`, on a wildcard listener without `address`, on a remote connection, on Windows and on a daemon without `--server`; `busy` (no `details`) when 8 tokens are already pending. |
| 0.1 (additive) | #163 (D57): new connection-scoped method `pair {secret, name?}` → `{name}` on a TLS connection whose key isn't paired (see Connection-scoped methods): a token's secret pairs the key, adds it to `<data>/tls/clients.json` (mode `0600`) and makes the connection paired (its unpaired slot is given back, the 4 KiB line cap and the 10 s deadline end, and `hello` is allowed). Not in `commands.list`. `usage` on any other connection, which stays open. When `clients.json` can't be read or written it is `unexpected` with a message that names no path, the token stays unused and the connection closes. Audit lines `paired` (`name`, `pin`, `peer`) and `pair_failed` (`pin`, `peer`). |
| 0.1 (additive) | #163 (D57): new `reason` `pair_refused` (`usage`): a `pair` with a wrong, used or expired secret; the connection then closes and the pending tokens are left alone. |
| 0.1 (additive) | #163 (D57): `daemon.status` also returns `listen`: `{addr, pin}` (the bound address and the server key's pin) while the TLS listener accepts, `null` otherwise. |
| 0.1 (additive) | #163 (D57): new command `server.clients {}` → `[{name, pin, paired_at, last_seen, connected}]`: the TLS clients paired with this server, as in `<data>/tls/clients.json`, and whether a TLS connection with each key is open. `last_seen` (`null` until the first one) is the time of the client's latest `hello`, saved in `clients.json` at most once a minute. `usage` on a remote connection (`dial` or TLS), on Windows and on a daemon without `--server`. |
| 0.1 (additive) | #163 (D57): new command `server.revoke {name}` → `{name, closed}` (**destructive**): removes the paired client `name` from `<data>/tls/clients.json` and closes its key's open TLS connections at once (`closed` is how many), stopping their requests in flight, which get no answer. An audit line `revoked` (`name`, `pin`, `closed`). `not_found` for a name that isn't paired; `usage` on a remote connection, on Windows and on a daemon without `--server`. |
| 0.1 (additive) | #163 (D57): every request on a paired TLS connection first checks that its key is still paired; one whose key is gone (revoked) is answered with `usage`, `details.reason: "not_paired"`, and the connection then closes. |
| 0.1 (transport) | #163 (D57): `jidr-client` connects to `jidr://host[:port]` hosts (default port 7444, IPv6 in brackets) over TLS: this install's key is `<data>/tls/client.key` (mode `0600`, created on first use), and only the server key named by the host's `pin` in `hosts.json` is accepted. The TCP connection and the handshake get 10 s together. Failures are `unexpected` with `details {tls, host}`: `tls` is `pin_mismatch` (the server's key isn't the pinned one), `unreachable` (no TCP connection) or `handshake`. A broken connection reconnects exactly like an `ssh` host's (1, 2, 4 ... up to 30 s; `hello` and the `events.subscribe` calls sent again), and a stream (`stream.open`) opens its own TLS connection with the same key. `pin_mismatch` and a `usage` answer with `details.reason: "not_paired"` (the client was revoked) stop the reconnecting, like `details.ssh` `auth`; `unreachable` and `handshake` are retried. `jidr_client::pair_host` pairs a new host: it checks the token's pin during the handshake, sends `pair` (with the client's own name only when one is given, never the host's alias), says `hello` and only then saves the host with its `pin`; on `pair_refused` it fails with `usage` ("the token was wrong, used or expired") and saves nothing. No wire change. |
| 0.1 (additive) | #163 (D57): new `reason` `already_paired` (`usage`): `pair` on a TLS connection whose key is already paired, before or after `hello`; the connection stays open, as before this row (only the `reason` is new). `jidr_client::pair_host` takes it as success: the handshake has checked the server's key against the token's pin, so it says `hello` and saves the host, and the token stays unused until it expires; a pairing whose `hello` or save failed can be run again. `jidr-client` also stops reconnecting to a `jidr://` host on `daemon_stale`, as for an `ssh` host. |
| 0.1 (additive) | #136 (D53): `file.sync.start`'s `local` is optional in its schema. On a local connection it is still required (`usage` without it, as before). On a remote connection `file.sync.start` without `local` (and with `remote`, then required: `usage` without it) starts a remote sync into a new staging folder, `<transfers>/sync/<id>/`; with `local` it stays `usage` ("not available on remote hosts yet"). |
| 0.1 (additive) | #136 (D53): the sync result (`file.sync.start`, `file.sync.list`, `file.sync.started`) gains optional `staging`, the staging folder of a remote sync, omitted for a sync of a local folder. `local` is still present: for a remote sync it is the staging folder. |
| 0.1 (additive) | #136 (D53): `file.sync.start` gains optional `replace` (a sync id): a remote sync with that id is stopped first (`file.sync.stopped` with `reason: "requested"`), a sync of a local folder is `usage`, an unknown id is ignored; `replace` together with `local` is `usage`. |
| 0.1 (additive) | #136 (D53): `file.sync.stopped` gains `reason: "client_gone"`: the connection that started a remote sync closed. A remote sync's staging folder is deleted whenever the sync ends, before `file.sync.stopped`. |
| 0.1 (additive) | #136 (D53): on a remote connection, a command whose `pathNote` is `local_folder` (`file.sync.start`) is refused only when one of its path params is present and not null (before, whatever the params), with the same `usage` message. |
| 0.1 (additive) | #136 (D53): `sync/` in the transfers folder (remote syncs' staging folders) is reserved: an output param of a confined remote connection under it is `usage` with `details: {param, reason: "reserved"}`, as a `<sha256>` folder or a `*.part` file already were. |
| 0.1 (additive) | #136 (D53): `transfer.list` no longer shows `sync/` (before this, a folder there was listed as if it held finished uploads). |
| 0.1 (additive) | #136 (D53): the 24-hour expiry of the transfers folder skips `sync/`: a staging file lives as long as its sync. At start the daemon removes `sync/` and everything in it. Staging files still count against `transfers_max_mb` (a hard-linked file once per link). |
| 0.1 (additive) | #136 (D53): `transfer.delete` of a path in a staging folder (`sync/<id>/…`) is allowed only on the connection that started that remote sync, and leaves the folder a deletion empties in place; on any other connection, for a path under `sync/` that belongs to no running sync, and for `sync/` or a staging folder itself, it is `usage`. Other paths are unchanged. |
| 0.1 (additive) | #136 (D53): new command `transfer.put {sync, path, size, sha256}` → `{id, path, chunk_size, offset}` (provider `transfers`; see Transfers): an upload into remote sync `sync`'s staging folder at the relative `path`, then the usual `transfer.write` / `transfer.finish`. Only the connection that started the sync may put (`usage`); an unknown or ended sync is `not_found`; a `path` that is empty, absolute, longer than 4096 bytes, has an empty, `.` or `..` part, or a part `transfer.upload` wouldn't take as a name or Windows reserves (`CON`, `NUL`, `COM1`…, a trailing dot or space) is `usage`. Its `.part` is `<id>.part` in the transfers folder's root; `finish` places the file with one rename (a hard link or a copy to a temporary name in the root first), replacing a file there, and keeps the content in `<sha256>/<name>`. Known content answers `offset == size` and is placed at once (`finish` optional). When the sync ends first, `write` and `finish` are `not_found` and the part is deleted. A put counts against the connection's 4 open uploads unless placed at once. `transfer.write` and `transfer.finish` take a put's `id` too; `transfer.list`'s `uploads` show a put with its staging `path`. `transfer.upload` is unchanged. |
| 0.1 (additive) | #136 (D53): review fixes to remote syncs. `transfer.put`'s result gains `placed` (bool): `true` when the file was placed at once (known content, and now every empty file, `size` 0, whose `sha256` must then be the empty file's, else `usage` with `details.reason: "hash_mismatch"`); such a put opens nothing, so its `id` names no upload and `transfer.finish` on it is `not_found` (before, `finish` answered `{path, size}`, and an empty file stayed open until `write`/`finish`). `placed: false`: an open put, to `write` and `finish` as before. `transfer.write` and `transfer.finish` on a put's `id` are `usage` on a connection other than the one that opened it (`transfer.upload` ids unchanged). When a remote sync ends, for any reason, its open puts' `.part` files and entries are deleted at once (before, they stayed until `write`/`finish` or the 24-hour expiry). `file.sync.start` with `replace` naming a remote sync moves that sync's staging folder to the new sync's (before, it was deleted and the new one started empty). The `not_found` message for an unknown upload id names `transfer.put` too. `sync/` is recognised in any letter case (reserved outputs, expiry, `transfer.list`, `transfer.delete` ownership). The `transfers_max_mb` check uses a byte count at most 5 seconds old plus the writes and deletes since. A remote sync's staging folder is deleted after its watcher has stopped, still before `file.sync.stopped`. |
| 0.1 (additive) | #136 (D53): `file.sync.start` with `replace` naming a remote sync that another client started, or one on another device than `device`, is now `usage` and leaves that sync running (before, any remote connection could replace any remote sync and adopt its staging folder). A client is the same on each of its connections (a TLS client by its key's pin, a `dial` client by the address in `ssh_connection` or `ssh_client`), so a client that reconnects still replaces its own sync; one that reconnects over ssh from another address can't. The message names no other client. |
| 0.1 (additive) | #163 (D57): `pair` on a TLS connection whose key is already paired now spends the pending token whose secret it sends, as a successful `pair` does (before, that token stayed usable until it expired). The answer is still `usage` with `details.reason: "already_paired"`, whether or not the secret named a token, and the connection stays open; `jidr_client::pair_host` still takes it as success. |
| 0.1 (additive) | #140 (D53): `stream.open` gains `kind: "screen"` with `target: "emulator"` (`physical` and `simulator` are `usage`, "not available yet") and the optional params `codecs` (default `["jpeg"]`; none the daemon produces is `usage`), `max_width`, `max_height` and `fps` (capped at 30; 0 is `usage`), which a pipe refuses with `usage`; a screen stream refuses `command`, `tty`, `rows` and `cols` with `usage`. Its result gains `codec` (`"jpeg"`), `width` and `height` (the device's own size), absent from a pipe's result. Data frames carry a 16-byte prefix (version 1, flags, rotation, width and height (even), `seq`, `captured_ms`) and a JPEG; the daemon sends while fewer than two frames are unacknowledged (input event `ack {seq}` acknowledges `seq` and every earlier frame), at most `fps` a second, always the newest frame. A resize frame `{width, height}` restarts the capture at that size. Input events are JSON; unknown types and fields are ignored, malformed JSON, an out-of-range touch or a bad resize close the stream with `error`; touches, keys, text and the wheel are checked and dropped for now. The device stopping closes it with `{}`. The unknown-kind message says `use "pipe" or "screen"`. The audit log's `stream` line gains `kind`. See Streams, "Screen streams". |
| 0.1 (additive) | #140 (D53): input events on screen streams reach the emulator (gRPC `streamInputEvent`) instead of being dropped: `touch` maps its fractions of the frame as shown to panel pixels through the newest sent frame's rotation (`down` and `move` press, `up` lifts; a touch before the first data frame is dropped), `key` (W3C name; an unknown one doesn't close the stream) and `text` (Unicode) are keyboard events, `wheel` `dx`/`dy` are pixels of scroll, 40 a notch, sent as 3 emulator units a pixel (120 a notch). `keyframe` stays ignored. When the device stops taking input the stream closes with `error`. See Streams, "Screen streams". |
| 0.1 (additive) | #140 (D53): screen streams take `target: "physical"`: `device` is a ready USB phone, named as `physical.*` commands name it and looked up once (`not_found` when it isn't connected or ready, `usage` when several phones share the model), instead of `usage` "not available yet". Frames are `adb exec-out screencap` in a loop (10 s timeout per capture, `fps` capped at 4; a failed capture is retried after 2 s and the stream stays open), scaled to the box and sent as JPEG with rotation 0; the result's `width` and `height` are the screen as the first capture shows it. Input becomes `physical.*` commands: a `down` and its `up` are `physical.tap` (moved less than 0.015 of the frame) or `physical.swipe` (`duration_ms` the time between them, 1–10000), in pixels of the newest frame sent, `move` only moves the end point; `key` `down`/`press` of `Enter`, `Backspace`, `Tab`, the arrows and `Escape` (back) is `physical.key`, other keys do nothing; `text` is `physical.text` with its printable ASCII only; `wheel` and `keyframe` are ignored; at most 8 gestures wait, later ones are dropped. A phone's screen stream keeps no device from auto-hibernating. See Streams, "Screen streams". |
| 0.1 (additive) | #140 (D53): screen streams take `target: "simulator"` on macOS hosts: `device` is a booted iOS simulator, named as `simulator.*` commands name it and looked up once (`not_found` when there is none, with `details: {udid, state}` when it isn't booted), instead of `usage` "not available yet"; on other hosts the open is `sdk` ("iOS simulators are not supported on this platform"). Frames are `simctl io <udid> screenshot` in a loop (15 s timeout per screenshot, at most every 350 ms, `fps` capped at 3; a failed screenshot is retried after 2 s and the stream stays open), scaled to the box and sent as JPEG with rotation 0; the result's `width` and `height` are the screen in pixels as the first screenshot shows it. Input becomes `simulator.*` commands through the XCTest runner, by the phones' gesture rule: `simulator.tap` or `simulator.swipe` in screenshot pixels; `key` `down`/`press` of `Enter`, `Backspace`, `Tab`, `Escape`, `GoHome`, `AudioVolumeUp` and `AudioVolumeDown` is `simulator.key`, other keys do nothing; `text` is `simulator.text` with any characters; `wheel` and `keyframe` are ignored. While the runner builds on first use frames keep coming and at most 8 gestures wait, later ones are dropped. A simulator's screen stream keeps no device from auto-hibernating. See Streams, "Screen streams". |
| 0.1 (additive) | #140 (D53): review fixes to screen streams. A phone's or a simulator's tap held 500 ms or longer within the tap slop is a long press: `physical.swipe` from the point to itself, `simulator.tap` with `duration_ms` (the time held, up to 10000). A phone's `text` sends a newline as `physical.key` `enter` and a tab as `physical.key` `tab` between its `physical.text` chunks instead of dropping them. Gestures still waiting when a phone's or a simulator's stream ends are dropped, not run. When an emulator's stream ends with fingers down, the daemon lifts them; a full input queue drops touch `move`s only. An emulator's frames ending with an error because it stopped close the stream with `{}`, not `error`. `max_width`, `max_height` and a resize's sides below 2 are `usage` (a resize closes the stream with `error`), not only 0. Documented: a still emulator screen sends no new frames; a known input type with a missing or mistyped field, or an unknown `action` value, closes the stream; an ack for a `seq` not sent yet covers it when it comes. See Streams, "Screen streams". |
| 0.1 (additive) | #169 (D53): uploads of one content by several connections at once. `transfer.upload` of the same content and name on another connection while it is open returns the same `id`, and that upload stays open until each of them has finished it or closed; `transfer.finish` of an upload another connection finished first answers `{path, size}` (before, `not_found`), and `transfer.write` to a finished upload is `usage` with `details: {reason: "offset_mismatch", offset: size}` (before, `usage` without a reason). The first `finish` of a content that is also open under other names places it under those names too (before, their `write` and `finish` were `not_found`). A file `transfer.upload` gave is held by each connection that uploaded it until that connection deletes it or closes: `transfer.delete` of a file (or a folder holding a file) another connection holds deletes nothing and answers `{deleted: false, in_use: true}`, and the file goes when its last holder deletes it or closes. Otherwise `transfer.delete` answers `{deleted: true}` as before. |
| 0.1 (additive) | #182 (D53): the audit log groups a remote sync's `transfer.delete`s inside its own staging folder. The first is a `command` line as before; those that follow within 60 s share one `command` line with the new keys `sync`, `count` and `since`, written early when the sync ends, its connection closes or the daemon stops. Every other destructive command, and every `transfer.delete` anywhere else or refused, keeps its own line, and existing keys keep their names and meaning. No command, param or result changes. See Transfers, "Audit lines of a remote sync". |
| 0.1 (additive) | #180 (D53): several `transfer.write`s of one upload in flight at once. The result gains `window` (4), how many may be. A chunk that starts past the bytes stored, by at most 3 MiB, is held for up to 5 s until the chunks before it are stored and then appended; before, it was refused at once with `offset_mismatch`, as it still is when they don't come or one of them fails, when it starts further ahead, or when 3 chunks of the upload are held already. A chunk that starts before the bytes stored is refused as before. A client that waits for each answer sees no difference; one that doesn't must have seen `window` first, since an older server holds nothing. No param or error code changes. |
| 0.1 (additive) | #188 (D53, D54): on a Windows host, `transfer.finish`, `transfer.delete` and a `transfer.put` that is placed at once are `busy` when another process has open the file they replace or delete (before, `unexpected`); the upload or file stays, and the same call can be tried again. Where the file system ignores letter case (Windows, macOS by default), a `path` whose start differs from the transfers folder's only in case is inside it: `transfer.read`, `transfer.delete` and the path params of a confined connection take it (before, `usage`). Where case matters nothing changes. |
| 0.1 (additive) | #203 (D42, D53): `stream.open` with `kind: "screen"` gains the optional `watch_only` (default `false`). With `true` the stream isn't activity for auto-hibernate, neither while it is open nor when it opens or ends, and a `touch`, `key`, `text` or `wheel` event closes it with `error` "this stream is watch-only". It is accepted for every screen target (a phone or a simulator doesn't auto-hibernate, so only the input rule applies there) and is `usage` on a pipe. Streams without it are unchanged. A daemon that predates it refuses the unknown field with `usage`; `jidr-client` sends it only when it is set and doesn't retry without it. The app's Library preview uses it. |
| 0.1 (additive) | No method, param or result changed. `logcat.subscribe` and `logcat -f` go on after a line that isn't valid UTF-8, with `U+FFFD` for the bytes that aren't; before, no line after it arrived. |
| 0.1 (additive) | No method, param or result changed. CLI: `device shell <name> <command…>` and `phone shell <serial> <command…>` on this machine, without `--json`, copy adb's stdout and stderr byte for byte as they arrive (before, both were decoded as UTF-8 with replacement characters, printed when the command ended, and stdout lost or gained a final newline). `phone shell` runs adb itself from `physical.connect_info` for this instead of calling `physical.shell`, so its 120 s limit no longer applies there. |
| 0.1 (additive) | No method, param or result changed. CLI: with `--json`, a `device shell` or `phone shell` command that exits non-zero prints one document (before, a success envelope and then an error): the error envelope, with the `{stdout, stderr, exit_code}` in `result` beside `error`. Still exit 1. |
| 0.1 (additive) | `logcat.follow` gains the optional `lines`: start with only the last N log lines (`logcat -T N`, counted before `filter`) instead of the whole buffer. Without it nothing changes. The CLI sends it for `logcat -f -n N` and `phone logcat -f -n N`, which ignored `-n` before; a daemon that predates it refuses the field with `usage`. |
| 0.1 (additive) | No method, param or result changed. `app.launch` starts an app whose launcher activity has a `$` in its name (a nested class); before, the device's shell cut the name and the launch failed. |
| 0.1 (additive) | `file.install` and `physical.install` gain the optional `splits` (default `[]`): paths of the split APKs of the app whose base APK is `apk`, installed together in one session (`adb install-multiple`). A remote client uploads them like `apk`, and `remote_paths: confined` applies to each. A path that isn't a file is `usage`. An install refused with `INSTALL_FAILED_MISSING_SPLIT` now says in its message that the splits are missing; `data` is unchanged. Without `splits` nothing else changes. |
| 0.1 (additive) | `file.install` and `physical.install` with `replace: false` now refuse to replace an installed app (`adb install -R`, failing with `INSTALL_FAILED_ALREADY_EXISTS`); before, Android 9 and later replaced it anyway. An omitted `replace` replaces in both: `physical.install` now declares the default `true`, as it behaved on Android 9 and later (on a phone with Android 8.1 or older an omitted `replace` refused, and now replaces). A refused install keeps Android's explanation: the message is `install failed: <code>: <explanation>` and `data` gains `detail`, absent when Android gives none. `app.launch` for a package that isn't installed is `not_found` "<package> is not installed on <device>" (before, "has no launcher activity"). |
| 0.1 (additive) | `input.screen`, `physical.screen` and the `screen` size of an inline screenshot take the rotation from the window manager (`dumpsys window displays`, default display), with `dumpsys input` as the fallback. Before, on API 37, a turned screen was reported in its natural orientation. Params and results are unchanged. |
| 0.1 (additive) | `ui.dump` and `physical.ui_dump` calls for one device take turns (before, two at once killed each other's `uiautomator` and one failed). A call that waits for its turn longer than the command's dump timeout (60 s) is `busy`. Params and results are unchanged. |
| 0.1 (additive) | RAM budget (D42): a device's remembered `footprint_mb` now counts for at most its guest RAM plus 4096 MB in `expected_mb` (`host.budget`, `device.start`, `base.list`, `pool.get`); a running device's live measurement still counts in full. `device.edit` with a different `ram_mb` clears `footprint_mb`. The `resource_exhausted` message is reworded. No param, result field or error code changes. |
| 0.1 (additive) | `device.stop`: when the emulator is killed, or runs into its kill timer, before it finished writing the quick-boot snapshot, the unfinished `default_boot` is removed (the next start cold boots) and the result, still the `Device`, gains `state_saved: false`. The field is absent otherwise. No param or error code changes. |
| 0.1 (additive) | `LaunchPrefs` gains `resumed` (present only when `true`): the last boot resumed a named snapshot, so `device.stop` saves the quick-boot state itself. It is stored, so this no longer gets lost when the daemon restarts or a stop fails. |
| 0.1 (additive) | D42: a device with a running job (`media.record`, `gps.route`, `input.gamepad.connect`, any long-running command that names it) or a `logcat.follow` is not idle for auto-hibernate, and its idle time restarts when that ends. Before, only the command's arrival counted. No command, param or result changes. |
| 0.1 (additive) | D42: `device.reset` of a base, and `device.delete` of a base or a leased clone, fail with `usage` (use `base.delete` or `pool.release`). |
| 0.1 (additive) | D42: pool leases are saved in `<data>/pool-leases.json`. After a daemon restart they keep their id and, for a TTL lease, their `expires_at`; a connection lease becomes a TTL lease ending within the 2 minute grace period, as simulator leases do. Before, every clone got a new lease with that grace period. No command, param or result changes. |
| 0.1 (additive) | A download's `job.progress` events are sent at most 4 times a second, plus its first and last; before, one for every chunk. `jobs.get` still has the latest numbers. No method, param or result changed. |
| 0.1 (additive) | No method, param or result changed. Only `physical.list` and `physical.details` read the phones' batteries; before, every `physical.*` command for one phone waited for all of them first. |
| 0.1 (additive) | No method, param or result changed. On a Windows host the RAM reading behind `host.budget` and admission is reused for 5 s, so `available_mb` can be that old; before, each check started PowerShell. |
| 0.1 (additive) | `logcat.dump`, `logcat.follow` and `physical.logcat` refuse a `filter` entry that starts with `-` with `usage`; before, logcat read it as an option. Filter specs (`Tag:I`, `*:S`) are unchanged. |
| 0.1 (transport) | D57: an unpaired TLS connection closes after its first line that isn't a valid request (the error is still sent; before, it stayed open for the rest of its 10 s), its last answer gets 500 ms to be read, and its unpaired slot is given back after that. Paired TLS, `ssh` and local connections are unchanged. |
| 0.1 (additive) | D53: `camera.set` with `webcam0` or `webcam1` is `usage` on a remote connection; before, a remote client could choose the server's webcam. The other sources, and a webcam chosen on the server, work as before. |
| 0.1 (additive) | `key.press` refuses a name the emulator doesn't know as `usage` (before, any run of letters and digits answered as if pressed and did nothing): use one of its own names, a letter or digit, or a W3C key name the emulator turns into a key code. `input.text` and `physical.text` now type a literal `%s` as written instead of a space. No param or result changes. |
| 0.1 (additive) | No method, param or result changed. CLI: `logcat -f` and `phone logcat -f` print every line they receive. Before, lines were dropped without a message when stdout was slow to take them (a pager, a busy pipe). |
| 0.1 (additive) | New event `logcat.end` on a connection that called `logcat.follow`: `{device, exit_code, stderr}`, sent when `adb logcat` ends by itself, for example because the device stopped. Before, nothing said so. The CLI's `logcat -f` and `phone logcat -f` now end there with an error (exit 1) instead of waiting forever; a client that ignores unknown topics sees no change. |
| 0.1 (additive) | No method, param or result changed. CLI: in `jidr shell`, Ctrl-C ends `record`, `gps route`, `gamepad connect` and `logcat -f` as it does outside the shell (before, a recording, a route or a controller went on in the daemon). `logcat -f` there uses a connection of its own, so the daemon stops following when it ends. |
| 0.1 (additive) | No method, param or result changed. CLI: after the connection to a remote host breaks and comes back, `logcat -f` and `phone logcat -f` send `logcat.follow` again with `lines: 1` (a follow ends with its connection); before, they ran on without printing another line. |
| 0.1 (additive) | No method, param or result changed. CLI: with `--json`, a command line that can't be parsed prints the `usage` error object on stdout (before, only text on stderr; still exit 2). A closed stdout (`jidr … \| head`) no longer makes the CLI panic with exit 101: it stops writing and keeps the command's own exit code; `logcat -f` and a remote host's shell end with 0. A closed stderr doesn't either. |
| 0.1 (additive) | Synced folders (#27): paths that fail to copy are sent again after 1 s, doubling to 60 s, apart from new changes, and a failed copy (or a changed folder with more than `max_files` files) no longer keeps the rest of its batch from being sent. After three failed files in a row, or when adb can't reach the device, the rest waits for the next try. `last_error` now stays until everything has arrived (before, the next batch that worked cleared it and the failed files were dropped), and each failed try emits `file.sync.error`, with the new `repeated: true` when the message is the same as before. A path deleted from a folder that is copied in the same batch is now deleted on the device too. `pushed` and `removed` also count what a partly failed batch did. No param or result shape changes. |
| 0.1 (additive) | No method, param or result changed. `media.screenshot` without `inline` fails with `unexpected` when the display is off, as with `inline` it already did; before, it saved an empty file and succeeded. |
| 0.1 (additive) | No method, param or result changed. `app.launch` of an app with several launcher activities, where Android answers with its chooser, starts the first of them; before, it started the chooser. |
| 0.1 (additive) | No method, param or result changed. A KML route (`gps.route`, `simulator.route`) is its lines, else its `gx:Track`s, else its single points, else any other coordinates (a polygon). Before, every `<coordinates>` in the file was joined, pins included, and `gx:Track` was read only without any. |
| 0.1 (additive) | No method, param or result changed. `input.gamepad.connect` ends with `device_stopped` when its device stops, also with the controller untouched; a WebM `media.record` (Linux, Windows) ends when its device stops, with the length up to then. Before, both ran on (the recording to its time limit). |
| 0.1 (additive) | `media.screenshot` shows the screen the way Android does, in the space `input.tap` uses. Before, when Android turned the screen and the device itself was not turned (an app that forces landscape, or a locked rotation), the image kept the device's orientation, with its content on its side. When Android doesn't say within 5 s how the screen is turned, it still does. Params and results are unchanged. |
| 0.1 (additive) | D42, D51: `host.budget`, `device.start` and `pool.get` list the simulators first when nothing has yet, so booted ones count from the daemon's start. They wait at most 2 s for that; a slower listing counts from the next call on. No command, param or result changes. |
| 0.1 (additive) | D42, D51: a simulator that was let in (`simulator.lease`, `boot`, `create`, `slim`) counts in `host.budget` and in admissions until it is listed as booted or its request ends. No command, param or result changes. |
| 0.1 (additive) | A hung emulator (alive, gRPC not answering) no longer makes `device.stop` wait forever: it gets 2 min to exit, also when it doesn't answer the shutdown request, and is then killed (at once when it refuses the request or can't be reached). Saving or restoring a snapshot (`snapshot.save`, `snapshot.load`, `device.hibernate`, `base.create`) fails when the emulator doesn't answer within 10 s, or doesn't finish within 5 min; heartbeats it misses meanwhile don't count as `unresponsive`. After an `unresponsive` crash it is killed without being asked to save, and `device.crashed` arrives. Cancelling a start and its boot timeout also work while a gRPC call hangs. No param or result shape changes. |
| 0.1 (transport) | D57: both ends of a TLS connection use TCP keepalive (15 s idle, 15 s apart, 3 probes), so a lost link closes it within about a minute: on the server its leases start their grace, and a client's waiting call fails and the client reconnects. No change to the wire format; older daemons and clients are unaffected. |
| 0.1 (transport) | D57 (#290): on Linux, both ends of a TLS connection also end it when data they sent stays unacknowledged for 60 s, or when the other end reads nothing for that long while data waits for it. Before, a link lost with data on its way took about 15 minutes to close there (macOS and Windows already end it within about a minute). A connection that turned into a stream (`stream.open`) has no such limit, so that its output can be paused. No change to the wire format; older daemons and clients are unaffected. |
| 0.1 (additive) | Root: `root.auto_grant {enabled: true}` on an image without `adb root` (Play Store) is `usage` and stores nothing (before, it was stored and could never apply); `enabled: false` there succeeds. |
| 0.1 (additive) | Root: `device.reset` of a Full-root device sets `root.health` to `unverified` (`verified_at` stays). `root.status` gains the optional `note`, present on a Full-root device whose health isn't `ok`. |
| 0.1 (additive) | Root: the boot hook no longer replaces a Magisk APK chosen with `magisk_sha256` with the pinned release, and neither does `root.set` to `magisk` without `magisk_sha256` on a device already in that mode; when that APK is no longer in the download cache it is `usage`. |
| 0.1 (additive) | RAM: a device created from a profile with an Android 17 or later image gets at least 3072 MB (`agent-lean` and `small-phone-5` had 2048), and one with less than 4096 MB gets `-lowram` in `launch.extra_args`, so that the emulator keeps that RAM instead of raising it to 4 GB. `ram_mb` in `device.create` and `device.edit` is kept as given. Existing devices change only when their RAM is edited. |
| 0.1 (additive) | RAM budget (D42): on macOS `measured_mb` (`host.budget`) and a device's `footprint_mb` count guest RAM once (before, mostly twice), so they are about 2 GB lower for the same device. A remembered `footprint_mb` now also counts for at least the device's guest RAM in `expected_mb`. |
| 0.1 (additive) | Synced folders (#289): when the device can't be prepared for a copy (an `rm` or `mkdir` fails), only what is ready is pushed; the rest is sent again after 1 s, doubling to 60 s. Before, all of the batch was pushed all the same, maybe to the wrong place, and again at each retry. The error now says what the device answered. No command, param or result changes. |
| 0.1 (additive) | `device.start` and `device.stop` find a device whose emulator was still launching when the last daemon ended: start returns it as running and stop ends it. Before, start said it was already running in another emulator, and stop did nothing. A hibernated device whose resume was cut off by a daemon restart no longer goes back to the hibernated state at a later start. No command, param or result changes. |
