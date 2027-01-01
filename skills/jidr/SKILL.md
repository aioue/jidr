---
name: jidr
description: "Run, watch and drive Android emulators with Jidr (CLI `jidr`, the Jidr desktop app, MCP server `jidr mcp`). Use when the user mentions Jidr or a Jidr device, or asks for an Android phone or tablet emulator to run something on, an emulator screenshot, logcat, rotation, snapshots, or starting and stopping a device. Also covers USB-connected physical phones (`jidr phone`) and iOS simulators on a Mac with Xcode (`jidr sim`): use it when asked to boot or test on an iOS simulator with Jidr. For testing an app's flows on a device, also load jidr-app-testing."
---

# Jidr

Jidr (جذر) runs Android emulators, optionally rooted. A daemon owns every device. The desktop app, the `jidr` CLI and the MCP server (`jidr mcp`) are thin clients over the same protocol, so a device started from one shows up in all of them. Today Jidr ships for macOS on Apple Silicon (arm64 images), for x86_64 Linux, and for x86_64 Windows 11 (the desktop app and `jidr.exe` in an unsigned per-user MSI, in releases that list one). Docs: https://github.com/jidr-dev/jidr (`docs/cli.md`, `docs/mcp.md`, `docs/control-protocol.md`).

If `jidr` isn't on the `PATH`, ask the user to install Jidr (https://jidr.ly, or `brew install --cask abdurahmanalmehdi/tap/jidr`; the Mac app also carries it at `Jidr.app/Contents/Helpers/jidr`). Windows and Linux: [references/install.md](references/install.md).

**Prefer the CLI.** It covers every command, needs no setup and works in scripts. `jidr call <method> '<json>'` reaches any protocol command that has no subcommand. A Jidr device is not an Android Studio AVD: `emulator -list-avds` doesn't list it. A `.jidr` file is a script for `jidr shell` (one `jidr` command per line, without the `jidr`); `jidr shell file.jidr` runs it and stops at the first failing line. Interactively, prefer one-shot `jidr` commands over the shell.

## Find or create a device

```bash
jidr device list                 # NAME, STATUS, IMAGE, ROOT, SERIAL (the adb serial while running)
jidr device list --fields name,status.state,runtime.adb_serial   # JSON with only these fields; works on any command
jidr profile list                # phone-6.1-fhd, phone-6.7-qhd, small-phone-5, tablet-11, agent-lean
jidr image list --installed      # images already downloaded (works offline)
```

Reuse a stopped device whose form factor fits the app. Otherwise create one from an installed image, so nothing has to download:

```bash
jidr -q device create Phone --image 35 --profile phone-6.1-fhd --agent-owned
jidr -q device start Phone --timeout 300    # waits for boot, prints the line with the adb serial
```

- `--image` takes `35`, `35:google_apis`, `35:google_apis_playstore` or a full `system-images;…` package. Android 17 is `37` (or `37.0`); point releases have a minor version, like `36.1` or `37.1:google_apis_ps16k` (16 KB page size). `jidr image list` prints what to pass.
- `--agent-owned` marks the device as yours, so you (or the MCP server) may delete it later (D5).
- Installing a new image downloads 1–2 GB and needs the user to accept Google's SDK license. Ask before `jidr image install`, and never pass `--accept-licenses` for them.

## Let the user watch

The daemon runs devices headless. To see the screen, the user opens the Jidr app and then the device's player window (on macOS: `open -a Jidr`). Tell them that's where to look.

## Look, act and read logs

```bash
jidr --json screenshot Phone                                  # result.path is the PNG; read it to see the screen
jidr call sensor.rotate '{"device":"Phone","angle":90}'       # 0, 90, 180 or 270
jidr input key Phone back                                     # back, home, recents, enter, power, volume_up…
jidr input tap Phone 540 1200                                 # screen pixels (jidr input screen Phone)
jidr input text Phone 'hello world'                           # printable ASCII into the focused field
jidr input tree Phone                                         # what is on screen: text, #id, state and the x,y to tap
jidr call app.launch '{"device":"Phone","package":"com.example.app"}'
jidr logcat Phone -n 200 --filter ActivityManager:I
jidr logcat Phone --clear
```

`jidr screenshot` takes `-o <file.png>`; without it the PNG goes to the user's Pictures/Jidr folder. `jidr input swipe Phone 540 1600 540 600` scrolls; `jidr skill get jidr-app-testing` has the loop.

To keep a folder on the Mac copied to a running device while you edit it (web assets, fixtures), use `jidr sync start Phone <folder> [device-folder]` (default `/sdcard/Download/<folder name>`); it waits for the first copy, then mirrors each change, deletions included, until `jidr sync stop <id>` or the device stops. It skips `.git`, `node_modules` and `.DS_Store` and refuses folders with more than 10000 files. `jidr sync list` shows what's syncing. Sync only folders the user named.

Other protocol commands work the same way through `jidr call`: `network.set`, `battery.set`, `clipboard.set`, `media.record` / `media.record_stop` (or `jidr record <device>`, with the device's audio unless `--no-audio`) and more. `jidr gps set <device> <lat> <lon>` sets the location, and `jidr gps route <device> <file.gpx|kml> [--speed 2] [--loop]` replays a route (it waits until the end; with `--no-wait` it returns, and `jidr gps pause|resume|stop <device>` and `jidr gps speed <device> 4` control it). `jidr audio inject <device> <file.wav>` plays a WAV as the device's microphone (`jidr audio stop <device>` ends it). `jidr finger scenario <device> recognized|unrecognized|dirty|partial|insufficient|too-fast|too-slow` plays a fingerprint scenario to the app that is asking for one (an enrolled finger is needed; all but the first two need API 31 or later). `jidr gamepad connect <device>` lets a game controller on this computer drive the device until `jidr gamepad disconnect <device>`. `jidr commands <words>` finds one and shows its params (`jidr commands clipboard`); without words it lists them all. A call with a missing param fails with `missing field <name>`, which tells you what to add.

## Snapshots, stop and clean up

```bash
jidr snapshot save Phone before-login
jidr snapshot load Phone before-login
jidr snapshot list Phone
jidr device stop Phone                       # saves the quick-boot state
jidr device delete Phone --yes               # only a device you created
```

## More

Read one of these before you start, when the task needs it:

- `jidr skill get jidr-app-testing`: install an app, or run a Flutter or React Native one, and check a screen or flow.
- `jidr skill get jidr-agent-devices`: a device of your own instead of the user's, several at once, or a start that failed with exit 9 (not enough RAM).
- `jidr skill get jidr-root`: root, Magisk and its modules, an app's HTTPS traffic through a proxy, packet loss, the Android ID.
- [references/ios.md](references/ios.md) (`jidr skill get jidr references/ios.md`): an iOS simulator of your own, on a Mac with Xcode.
- [references/phones.md](references/phones.md) (`jidr skill get jidr references/phones.md`): a phone plugged in over USB. It is the user's own: use it only when they ask.
- [references/remote.md](references/remote.md) (`jidr skill get jidr references/remote.md`): devices on another Mac or Linux machine, `--host` and `host/device`.
- [references/install.md](references/install.md) (`jidr skill get jidr references/install.md`): installing Jidr, mostly on Windows.

## MCP instead of the CLI

If the Jidr MCP server is connected (Claude Code: `claude mcp add jidr -- jidr mcp`), its tools do the same: `command_run` runs any protocol command (`device.create`, `device.start`…), and `screenshot`, `tap`, `swipe`, `type_text`, `press_key`, `ui_dump` and `logcat_tail` drive a device directly (or a USB phone, by its serial, or an iOS simulator, by its UDID). `simulator_lease` and `simulator_release` get and give back an iOS simulator of your own. `screenshot` returns the image itself, so you don't need to read a file. Plain `jidr mcp` also serves every saved host: name a device there `host/device` (`hosts_list` lists the hosts), use the `device_ref` that `pool_get` and `simulator_lease` return, and see `jidr skill get jidr-agent-devices` for `host: "any"`, which leases on whichever host has room. For a device on a host (and with `jidr mcp --host`), the file paths you give (an apk to install, a screenshot to save) are local paths on this machine: the files are moved to and from the host for you. Devices and simulators created through `command_run device.create` or `simulator.create` are agent-owned automatically.

## Exit codes (with `--json`)

0 ok · 1 unexpected · 2 usage (bad params, missing `--yes`) · 3 not found or not running (start it) · 4 busy (another job holds the device) · 5 boot timeout · 6 SDK, download or license · 7 root failed · 8 stale daemon (rerun with `--restart-stale`) · 9 resource exhausted (the machine's RAM budget is full; see jidr-agent-devices).

## Don't

- Don't delete, reset or wipe a device you didn't create in this session (`device delete`, `device reset`, `app.uninstall`, `snapshot delete`) without asking. Devices you created are yours to clean up; say what you removed.
- Don't stop a device the user is using or watching. Leave the user's devices as you found them.
- Don't change the root mode of the user's devices: `jidr root set` cold-boots them.
- Don't create Jidr devices with Android Studio's tools or in its AVD folder. Jidr keeps its own SDK and devices and only reads Android Studio's.
