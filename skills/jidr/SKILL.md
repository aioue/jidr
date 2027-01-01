---
name: jidr
description: "Run, watch and drive Android emulators with Jidr (CLI `jidr`, the Jidr desktop app, MCP server `jidr mcp`). Use when the user mentions Jidr or a Jidr device, or asks for an Android phone or tablet emulator to run something on, an emulator screenshot, logcat, rotation, snapshots, or starting and stopping a device. Also covers USB-connected physical phones (`jidr phone`) and iOS simulators on a Mac with Xcode (`jidr sim`): use it when asked to boot or test on an iOS simulator with Jidr. For testing an app's flows on a device, also load jidr-app-testing."
---

# Jidr

Jidr (جذر) runs Android emulators, optionally rooted. A daemon owns every device. The desktop app, the `jidr` CLI and the MCP server (`jidr mcp`) are thin clients over the same protocol, so a device started from one shows up in all of them. Today Jidr ships for macOS on Apple Silicon (arm64 images), for x86_64 Linux, and for x86_64 Windows 11 (the desktop app and `jidr.exe` in an unsigned per-user MSI, in releases that list one). Docs: https://github.com/jidr-dev/jidr (`docs/cli.md`, `docs/mcp.md`, `docs/control-protocol.md`).

If `jidr` isn't on the `PATH`, ask the user to install Jidr (https://jidr.ly, or `brew install --cask abdurahmanalmehdi/tap/jidr`). The macOS app also carries the CLI at `Jidr.app/Contents/Helpers/jidr`. On Windows (GitHub releases carry the MSI from the first release after the installer landed, so check the release's assets; winget is coming, not available yet) it is `jidr-<version>-x86_64.msi` from https://github.com/jidr-dev/jidr/releases/latest: check its `.sha256`, double-click it (no admin rights; SmartScreen may say "Windows protected your PC" because it is unsigned: "More info", then "Run anyway"), open a new terminal and run `jidr doctor`; the command is `jidr` or `jidr.exe`, and `jidr.exe mcp` is the MCP server. If the zip was installed before, it goes first: `jidr daemon stop`, delete `$HOME\Jidr\bin`, remove it from the user `Path` and update MCP entries that name it, then install the MSI. Upgrading or uninstalling the MSI closes the app and (on uninstall) stops devices and the daemon; agent apps running `jidr mcp` from its folder must be quit first. For a CLI-only install take `jidr-<version>-x86_64-pc-windows-msvc.zip`, unzip it and put the folder on the `PATH`. Windows needs the Windows Hypervisor Platform turned on, and has no iOS simulators.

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

`jidr screenshot` takes `-o <file.png>`; without it the PNG goes to the user's Pictures/Jidr folder. `jidr input swipe Phone 540 1600 540 600` scrolls; see jidr-app-testing for the loop.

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

## USB phones

Jidr also lists Android phones plugged into this Mac with USB debugging on, with what plain adb can do (no root, snapshots or sensor widgets):

```bash
jidr phone list                               # SERIAL, STATE, MODEL, ANDROID, BATTERY
jidr phone screenshot R5CT40ABCDE -o shot.png # read the PNG to see the screen
jidr phone tap R5CT40ABCDE 540 1200           # screen pixels; also swipe, key, text
jidr phone install R5CT40ABCDE app.apk
jidr phone logcat R5CT40ABCDE -n 200
```

`R5CT40ABCDE` stands for the serial from `jidr phone list`; the model name works too when only one connected phone has it.

A phone listed as `unauthorized` needs the user: they unlock it and tap Allow on the USB debugging prompt. A phone is the user's own device: use it only when they ask, never reboot it or run destructive shell commands on it without asking, and keep files you push under `/sdcard/Download/`.

## iOS simulators

On a Mac with full Xcode, Jidr also drives iOS simulators. Get one of your own, so parallel sessions never share a simulator:

```bash
jidr --json sim lease --slim                  # creates, boots and slims a fresh iPhone; result.udid is yours
jidr sim screenshot 0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30 -o shot.png
jidr sim install 0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30 build/MyApp.app
jidr sim launch 0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30 com.example.myapp
jidr sim tap 0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30 600 1400
jidr sim tree 0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30
jidr sim open-url 0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30 myapp://settings
jidr sim release 0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30
```

`0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30` stands for the UDID from `jidr sim lease` (or `jidr sim list`). Read the screenshot's PNG to see the screen. `install` takes a simulator build (an `.app`, or a zip of one), not an App Store `.ipa`. `tap` and `swipe` take screenshot pixels; there are also `text`, `key` (`home`, `enter`, `backspace`), `rotate` and `tree`, the UI elements of the app in front with frames in pixels. Pick a device with `--type "iPad Air 11-inch (M3)"` or a runtime with `--runtime 26.1` (`jidr sim device-types`, `jidr sim runtimes`). The first tap, text or tree on a simulator builds Jidr's XCTest runner (a minute or two, once per Xcode version); `jidr sim lease` does it for you. A CLI lease lasts 2 hours (`--ttl`); with MCP, `simulator_lease` lasts as long as your session. `jidr sim release` shuts it down and deletes it. `--slim` turns off about 170 background services a test doesn't need (iOS 18.5 or later), so the simulator uses about 1 GB of RAM instead of 4; leave it out only when the test needs remote push from APNs, StoreKit, iCloud or Siri. Tell the user they can watch it in the Jidr app's Simulators list or with `jidr sim open 0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30`. Never drive, erase or delete simulators you didn't lease: the others are the user's.

## Remote hosts

Another Mac or Linux machine running Jidr, reached over ssh. `jidr remote add mini ssh://me@mini.local` saves it (and checks it), `jidr remote ls` lists them. A server with a TLS listener is paired instead: the user runs `jidr server pair` on it and gives you the printed line, `jidr remote add mini jidr://100.64.0.5:7444 --pair <token>` (the token works once and expires in 10 minutes; never pair or remove clients on your own, and `jidr server listen`, `pair` and `clients` only run on the server itself). Then `jidr --host mini device list` (or `JIDR_HOST=mini`) runs a command there, and `host/device` (`jidr device details mini/Pixel`) names one device on it. `jidr device list --all-hosts` shows every machine's devices. Files move by themselves: `jidr --host mini install Pixel app.apk` uploads the apk, and `screenshot -o`, `pull` and `record` download their output to the path you gave. `jidr remote adb mini/Pixel` keeps running: it forwards the emulator's adb port to `127.0.0.1:<port>` on this computer and runs `adb connect` to it, so `adb -s 127.0.0.1:<port> …` works until you stop it (Ctrl-C disconnects); with `--json` it prints `{host, device, port, adb_connected, adb}` (`adb`: the path of the adb it used) once and keeps running, so start it in the background. `jidr device shell mini/Pixel [command…]` runs a command on the host's emulator like `phone shell` does (no stdin; a failing command is exit 1 with `details.exit_code`; `--json` prints `{stdout, stderr, exit_code}`); without a command it is an interactive shell that needs a terminal on a macOS or Linux client and can't run inside `jidr shell`. `jidr --host mini sync start Pixel <folder>` keeps running while it syncs (start it in the background; `--json` prints the sync once the first copy is on the host) and stops the sync on Ctrl-C; there is no `--no-wait` on a host, and it can't run inside `jidr shell`. `jidr server status` (with `--host mini` for a remote one) shows whether that machine is set up to serve: server mode, KVM or Xcode, images, RAM budget, remote connections, and warnings.

## MCP instead of the CLI

If the Jidr MCP server is connected (Claude Code: `claude mcp add jidr -- jidr mcp`), its tools do the same: `command_run` runs any protocol command (`device.create`, `device.start`…), and `screenshot`, `tap`, `swipe`, `type_text`, `press_key`, `ui_dump` and `logcat_tail` drive a device directly (or a USB phone, by its serial, or an iOS simulator, by its UDID). `simulator_lease` and `simulator_release` get and give back an iOS simulator of your own. `screenshot` returns the image itself, so you don't need to read a file. Plain `jidr mcp` also serves every saved host: name a device there `host/device` (`hosts_list` lists the hosts), use the `device_ref` that `pool_get` and `simulator_lease` return, and see jidr-agent-devices for `host: "any"`, which leases on whichever host has room. For a device on a host (and with `jidr mcp --host`), the file paths you give (an apk to install, a screenshot to save) are local paths on this machine: the files are moved to and from the host for you. Devices and simulators created through `command_run device.create` or `simulator.create` are agent-owned automatically.

## Exit codes (with `--json`)

0 ok · 1 unexpected · 2 usage (bad params, missing `--yes`) · 3 not found or not running (start it) · 4 busy (another job holds the device) · 5 boot timeout · 6 SDK, download or license · 7 root failed · 8 stale daemon (rerun with `--restart-stale`) · 9 resource exhausted (the machine's RAM budget is full; see jidr-agent-devices).

## Don't

- Don't delete, reset or wipe a device you didn't create in this session (`device delete`, `device reset`, `app.uninstall`, `snapshot delete`) without asking. Devices you created are yours to clean up; say what you removed.
- Don't stop a device the user is using or watching. Leave the user's devices as you found them.
- Don't change the root mode of the user's devices: `jidr root set` cold-boots them.
- Don't create Jidr devices with Android Studio's tools or in its AVD folder. Jidr keeps its own SDK and devices and only reads Android Studio's.
