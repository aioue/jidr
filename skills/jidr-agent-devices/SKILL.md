---
name: jidr-agent-devices
description: "Get an Android emulator of your own with Jidr instead of using the user's: lease a throwaway clone of a base (`jidr pool get`), use its serial, renew and release it, or create a persistent lean device. Covers the host RAM budget, `resource_exhausted` (exit 9) and hibernating idle devices. Use when you need a device for testing, CI or parallel agents, when several agents or devices share one machine, or when a start fails because the machine is full. Load jidr for the basics."
---

# Devices of your own

Many devices can share one machine (D42), but RAM is the limit: a default phone costs about 4 to 6 GB of host memory, a lean one about 2.5 to 4 GB. Use a device that is yours, never one the user is working on. Don't attach to `emulator-5554` or any serial you didn't get from the commands below, and don't stop, hibernate or delete the user's devices.

## Throwaway: lease a clone of a base

A base is a snapshotted device that clones resume from in seconds. See which exist:

```bash
jidr base ls                         # BASE, IMAGE, PROFILE, ROOT, LEASED
```

If there's none, ask the user before making one: it stops the device it is made from. They can make it themselves, or let you:

```bash
jidr -q device create agent-base --image 35 --profile agent-lean --agent-owned
jidr -q device start agent-base --timeout 300
jidr base create agent-base android-35    # snapshot jidr-base, animations off; stops agent-base
```

Then lease a clone, use the serial it prints, and give it back:

```bash
jidr --json pool get android-35 --ttl 1h     # result.serial, result.lease.id, result.device.name
adb -s emulator-5556 shell getprop sys.boot_completed
jidr pool renew 4b0c1d2e-0000-4000-8000-000000000000 --ttl 1h     # long task: extend the lease
jidr pool release android-35-a1b2c3           # by device name or lease id; the clone is deleted
jidr pool ls                                  # your leases and when they expire
```

- The serial in `result.serial` is the only device you may touch. Pass it to adb (`adb -s <serial>`), Flutter (`flutter run -d <serial>`) or Gradle (`ANDROID_SERIAL=<serial>`).
- A lease ends at its TTL (default `2h` from the CLI). The daemon then stops and deletes the clone, so renew it before a long run. Always release when you're done.
- Nothing you do in a clone reaches the base or other clones. Each clone starts from the base's saved state.
- A clone has its base's root mode (`ROOT` in `jidr base ls`). For a Full-root (Magisk) clone, run root commands with `adb -s <serial> shell su -c '<cmd>'`. Making a Magisk base works the same way, from a running device that `jidr root set <device> magisk` rooted; on a Play Store image the user must have chosen Forever in Magisk's prompt.

## Persistent: a lean device

When the device must keep its state between sessions (an account you logged into, a long-lived test setup), create your own with the lean profile (720×1280, 2 GB, no audio or cameras):

```bash
jidr -q device create agent-phone --image 35 --profile agent-lean --agent-owned
jidr -q device start agent-phone --timeout 300
jidr device hibernate agent-phone           # saves everything and frees its RAM; start resumes in seconds
jidr device start agent-phone
```

Hibernate your device when you pause for a while instead of leaving it running. `jidr device stop` also saves quick-boot state, but resuming a hibernated device is faster.

## The machine is full

`jidr device start` exits **9** (`resource_exhausted`) when starting would go past the RAM budget (75% of host RAM by default). `jidr pool get` first waits up to `--timeout` seconds (120 by default), then exits 9.

```bash
jidr budget                          # what each running device is expected to use and uses now
jidr --json device start agent-phone # on exit 9: error.data.devices, error.data.hibernate_candidates
```

What to do, in order:
1. Release clones you leased and no longer need, and hibernate or stop your own idle devices (`hibernate_candidates` lists the longest-idle running devices; only touch the ones you created).
2. Use the `agent-lean` profile instead of a default one.
3. Wait and retry (`jidr pool get … --timeout 600`).
4. Only if the user agrees: `jidr device start <name> --force`. It can make the whole machine swap.

## With MCP or `jidr call`

With the MCP server (`jidr mcp`), `pool_get {base}` and `pool_release {lease | device}` do the same as the CLI. Without `ttl_s`, the lease lasts as long as your MCP session; if the session ends without a release, the daemon deletes the clone 2 minutes later. Other commands go through `command_run`: `base.list`, `pool.renew`, `device.hibernate`, `host.budget`. If your connection to the daemon dropped, `command_run pool.renew {lease}` (for an iOS lease, `simulator.renew {lease}`) without `ttl_s` within those 2 minutes moves the lease to your new connection; with `ttl_s` it only extends the time. `busy` means the old connection is still open, so the lease isn't yours to take. `pool_get` and `simulator_lease` take a `host` (a saved host's name, or `"local"`) to lease on that machine; their result says `host` (`null` for this machine) and `device_ref` (`mini/<name>` or `mini/<udid>` on a saved host): pass `device_ref` as `device` to every other tool, and release with the `lease` id or that `device_ref`, which go to the right host. When a remote host's `ssh` connection drops, the MCP server renews the leases you took there through MCP by itself once the link is back, so you don't need to; a call made while the link is down waits for it or fails with `data.lost: true`, and you can retry it. A `command_run` that returns `pending` (a `pool.get` still booting at `timeout_s`) is followed by MCP: call `jobs_wait {job}` for its result (and the files it wrote); the lease is recorded and kept across reconnects as soon as the job ends.

Every command above is also a protocol command for scripts:

```bash
jidr call host.budget
jidr call pool.list
jidr call device.hibernate '{"device":"agent-phone"}'
```

## Across hosts (MCP)

When `jidr mcp` also serves saved hosts (`hosts_list` shows them, each with its free RAM budget), it can pick the machine for you:

- Use `pool_get {base, host: "any"}` (or `simulator_lease {host: "any"}`) when any machine will do, for example when this one is full or several agents test at once. It leases on the host that can take the device with the most free room; `placed` in the result says which host and what every host answered. `not_found` (no host has the base) or `sdk` (no host can lease a simulator) lists them in `data.candidates`. Name a host (`host: "mini"`) only when the task needs that machine.
- Pass the returned `device_ref` (`mini/<name>`, or the plain name on this machine) as `device` to every other tool and to `command_run`'s `params.device`. The `serial` belongs to that host: your local `adb` can't reach a device on another machine.
- Release by `lease` (`pool_release {lease}`, `simulator_release {lease}`) or by the `device_ref`: MCP sends it to the host the lease came from.
- The rule above holds on every host: never touch a device on any host that you didn't lease or create there, even when `device.list` on that host shows it.

## iOS: a simulator of your own

On a Mac with Xcode, `jidr --json sim lease` (MCP: `simulator_lease`) creates and boots a fresh iOS simulator for you and returns its `udid`; use only that UDID, and `jidr sim release` with it (MCP: `simulator_release`) when done. A CLI lease lasts 2 hours by default (`--ttl 30m`); an MCP lease ends with your session plus 2 minutes, and the simulator is deleted then. A lease is slim with `--slim` (MCP: slim by default): about 170 background services an app test doesn't need are off, so it uses about 1 GB instead of 4 and more fit (iOS 18.5 or later; slimming adds a minute or two). Ask for a stock one (`slim: false`, or leave out `--slim`) only when the test needs remote push from APNs, StoreKit, iCloud or Siri. Booted simulators count against the same RAM budget at the larger of 1 GB slim or 4 GB stock and what they really use, so a full machine refuses one with exit 9 like an emulator.

## Don't

- Don't use, stop, hibernate or delete a device you didn't create or lease. Ask instead.
- Don't make a base from the user's device without asking: `base create` stops it.
- Don't leave leases or running devices behind. Release and stop what you started, and say what you removed.
- Don't use `--force` past the budget on your own.
