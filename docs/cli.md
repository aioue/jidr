# `jidr` command line

`jidr` drives everything the Jidr app can do, from a terminal or a CI script. It talks to the Jidr daemon, which it starts automatically when needed (D4). Run `jidr --help` or `jidr <command> --help` for every flag; `jidr completions zsh|bash|fish` prints shell completions.

## Quick start

```bash
jidr image list                                   # images for this machine
jidr image install 35 --accept-licenses           # API 35 google_apis
jidr device create Phone --image 35               # rooted with adb by default
jidr device start Phone                           # waits until booted
jidr install Phone app.apk
jidr logcat Phone -n 100
jidr device stop Phone
```

In CI, add `--json` and check the exit code:

```bash
jidr --json device start Phone --timeout 300 || exit $?
```

## Linux

On x86_64 Linux, Jidr ships the desktop app (`jidr-gui`) and the `jidr` binary: the CLI, the daemon and the MCP server (D49, D55). Everything above works the same way.

You need:

- an x86_64 machine with glibc 2.35 or later (Ubuntu 22.04, Debian 12, Fedora 36 or newer);
- KVM (see below);
- about 10 GB of free disk space for the SDK and one system image;
- for the app, a desktop session (X11 or Wayland). File pickers use the XDG desktop portal (`xdg-desktop-portal` and your desktop's backend).

The [latest release](https://github.com/jidr-dev/jidr/releases/latest) has three packages, each with a `.sha256`:

- **AppImage** (`Jidr-<version>-x86_64.AppImage`): `chmod +x` it and run it. The first run copies `jidr` and the on-device helper to `~/.local/share/Jidr/appimage/<version>`, so the daemon keeps running after the app quits; use that `jidr` for the CLI and MCP.
- **`.deb`** (`jidr_<version>_amd64.deb`, Debian and Ubuntu): `sudo apt install ./jidr_<version>_amd64.deb`. It installs to `/usr/lib/jidr`, links `jidr` and `jidr-gui` into `/usr/bin`, and adds Jidr to the app menu.
- **Tarball**, for any distribution:

```bash
version=X.Y.Z   # the latest release, without the v
name=jidr-$version-x86_64-unknown-linux-gnu
curl -fLO https://github.com/jidr-dev/jidr/releases/download/v$version/$name.tar.gz
curl -fLO https://github.com/jidr-dev/jidr/releases/download/v$version/$name.tar.gz.sha256
sha256sum --check $name.tar.gz.sha256
mkdir -p ~/.local/opt ~/.local/bin
tar -xzf $name.tar.gz -C ~/.local/opt
ln -sf ~/.local/opt/$name/jidr ~/.local/bin/jidr
ln -sf ~/.local/opt/$name/jidr-gui ~/.local/bin/jidr-gui
cp -r ~/.local/opt/$name/share/. ~/.local/share/   # Jidr in the app menu
jidr --version
```

Link `jidr` and `jidr-gui` onto your `PATH`, don't copy them on their own: the daemon finds the on-device helper in `helper/` next to the binary's real path, and the app finds `jidr` next to its own. `~/.local/bin` is on the `PATH` of most distributions; if it isn't, add it. To upgrade, unpack the new release the same way and run the `ln -sf` line again; if a daemon of the old version is still running, the next command says so and `--restart-stale` replaces it.

**KVM.** The emulator needs hardware virtualization through `/dev/kvm`:

```bash
ls -l /dev/kvm                 # must exist
sudo usermod -aG kvm $USER     # if it belongs to the kvm group and you aren't in it; log out and back in
```

If `/dev/kvm` doesn't exist, turn on Intel VT-x or AMD-V in the BIOS/UEFI settings and load the `kvm_intel` or `kvm_amd` module; in a VM or cloud instance, enable nested virtualization. `jidr doctor` and `jidr sdk status` report `"hypervisor": true` once it works, or say what to fix in `hypervisor_problem`, and `device start` names KVM in its error when the emulator stops for lack of it.

**SDK and images.** Jidr downloads Google's emulator, platform tools and system images itself, after you accept their license, into `~/.local/share/Jidr/sdk` (D3, D8). If Android Studio's SDK is at `~/Android/Sdk` (or `ANDROID_HOME`), Jidr reads it and never changes it. On an x86_64 host, `--image 35` means the `x86_64` image; `x86_64` images from API 30 on run most arm64-only apps through Google's ARM translation. Root works the same as on the Mac, Full root included.

```bash
jidr image install 35 --accept-licenses
jidr device create Phone --image 35
jidr device start Phone
```

**What's different from the Mac.** The app uses your desktop's title bar, and shortcuts use Ctrl where the Mac uses ⌘. iOS simulators need a Mac, so this computer's section has none; a saved Mac host's section lists its simulators. Devices render in software (`-gpu swiftshader`) on a host without a display, so they need no GL drivers. With a display (`DISPLAY` or `WAYLAND_DISPLAY`) they use the host GPU, and fall back to `swiftshader` once if it fails. Screen recordings of a device (`jidr record`, `media.record`) are WebM (VP9 video, Vorbis audio) made by the emulator itself, saved to `~/Videos/Jidr`, and stop at 180 s, the emulator's limit, or when the device stops. A `-o` path must end in `.webm`. Screenshots work as on the Mac, and so does `phone record` for USB phones. Game controllers work if your user can read their `/dev/input/event*` device, as desktop sessions allow. USB phones need the usual udev rules (`android-sdk-platform-tools-common` on Debian and Ubuntu). Logs are in `~/.local/share/Jidr/logs`.

**MCP.** Add Jidr to Claude Code with `claude mcp add jidr -- jidr mcp` (or the full path, `~/.local/bin/jidr`, if Claude Code doesn't see your `PATH`). The `.mcpb` bundle for Claude Desktop is macOS-only, since Claude Desktop has no official Linux build. See [mcp.md](mcp.md).

## Windows

On x86_64 Windows, Jidr ships as an unsigned per-user MSI and as a zip (D54). The MSI, `jidr-<version>-x86_64.msi`, holds the desktop app `jidr-gui.exe`, `jidr.exe` (the CLI, the daemon and the MCP server), the on-device helper and the licences. The zip, `jidr-<version>-x86_64-pc-windows-msvc.zip`, is for a CLI-only install. GitHub releases carry the MSI from the first release after the installer landed; check the release's assets. `winget install Jidr.Jidr` installs the same MSI, and `winget upgrade Jidr.Jidr` updates it; Microsoft reviews each version first, so winget can be behind the latest release. Everything in the Quick start above works the same way.

You need:

- Windows 11 on x64 (Windows 10 22H2 isn't blocked, but it's untested);
- the Windows Hypervisor Platform turned on in Windows Features, and virtualization turned on in the BIOS/UEFI;
- about 10 GB of free disk space for the SDK and one system image;
- for USB phones, the maker's USB driver.

### The MSI

The [latest release](https://github.com/jidr-dev/jidr/releases/latest) has `jidr-<version>-x86_64.msi` and its `.sha256` (both are also in `SHA256SUMS.txt`). In PowerShell:

```powershell
$version = "X.Y.Z"   # the latest release, without the v
$name = "jidr-$version-x86_64.msi"
Invoke-WebRequest "https://github.com/jidr-dev/jidr/releases/download/v$version/$name" -OutFile $name
Invoke-WebRequest "https://github.com/jidr-dev/jidr/releases/download/v$version/$name.sha256" -OutFile "$name.sha256"
Get-FileHash $name -Algorithm SHA256   # compare with the .sha256 file
```

Then double-click the MSI, or run `msiexec /i $name`. It installs without administrator rights to `%LOCALAPPDATA%\Programs\Jidr`, adds that folder to your user `PATH` (open a new terminal, then `jidr --version` and `jidr doctor`) and adds a "Jidr" shortcut to the Start menu that opens the app. `jidr.exe` and its `helper\` folder stay together there: the daemon finds the on-device helper next to it.

The MSI isn't signed, so SmartScreen may say "Windows protected your PC". Check the `.sha256` first, then choose "More info", then "Run anyway".

To upgrade, install a newer MSI: it replaces the old version in place and leaves one entry in Settings › Apps (it refuses to install an older version over a newer one). It closes the app and stops the daemon; running devices keep running, and the new daemon adopts them. To uninstall, use Settings › Apps (or `msiexec /x <the MSI>`): it closes the app, stops running devices and the daemon, removes the program files, the `PATH` entry and the shortcut, and keeps `%LOCALAPPDATA%\Jidr` (devices, the SDK, caches and logs). To remove those too, run `jidr uninstall --purge` before you remove the app: it stops devices and the daemon, removes Jidr's MCP entries, caches and logs, and deletes devices, the private SDK and any iOS simulators Jidr created (see `uninstall` below).

Before you upgrade or uninstall, quit the agent apps that run `jidr mcp` from `%LOCALAPPDATA%\Programs\Jidr` (Claude Desktop, Claude Code, Cursor). The MSI doesn't stop them, and a running `jidr.exe mcp` keeps the file in use, so Windows then asks for a restart.

**Moving from the zip.** If you installed the zip below before, remove it first, or its `jidr.exe` stays ahead of the MSI's on your `PATH`. Stop the daemon, delete `$HOME\Jidr\bin`, take it off your user `Path`, then install the MSI:

```powershell
jidr daemon stop
$bin = "$HOME\Jidr\bin"
Remove-Item $bin -Recurse -Force
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
[Environment]::SetEnvironmentVariable("Path", ((($userPath -split ";") | Where-Object { $_ -and $_.TrimEnd("\") -ine $bin }) -join ";"), "User")
```

Then point every MCP entry that names `$HOME\Jidr\bin\jidr.exe` at `%LOCALAPPDATA%\Programs\Jidr\jidr.exe` ([mcp.md](mcp.md)). Don't keep both installs.

### The zip

For a command-line-only install, take `jidr-<version>-x86_64-pc-windows-msvc.zip` (it has a `.sha256`) from the same release. In PowerShell:

```powershell
$version = "X.Y.Z"   # the latest release, without the v
$name = "jidr-$version-x86_64-pc-windows-msvc"
Invoke-WebRequest "https://github.com/jidr-dev/jidr/releases/download/v$version/$name.zip" -OutFile "$name.zip"
Invoke-WebRequest "https://github.com/jidr-dev/jidr/releases/download/v$version/$name.zip.sha256" -OutFile "$name.zip.sha256"
Get-FileHash "$name.zip" -Algorithm SHA256   # compare with the .sha256 file
Expand-Archive "$name.zip" -DestinationPath "$env:TEMP\jidr-unpack" -Force
$bin = "$HOME\Jidr\bin"
New-Item -ItemType Directory -Force $bin | Out-Null
Copy-Item "$env:TEMP\jidr-unpack\$name\*" $bin -Recurse -Force
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (($userPath -split ";") -notcontains $bin) { [Environment]::SetEnvironmentVariable("Path", "$userPath;$bin", "User") }
# open a new terminal, then:
jidr --version
jidr doctor
```

`jidr.exe` and its `helper\` folder must stay together in `$HOME\Jidr\bin`: the daemon finds the on-device helper in `helper\` next to it. To upgrade, run the same steps with the new version: they overwrite the files in that folder and add nothing to `Path` twice, so the new version is the one that runs. Stop the daemon first (`jidr daemon stop`; devices keep running), because Windows won't overwrite a running `jidr.exe`. A daemon of the old version that is still running is reported by the next command, and `--restart-stale` replaces it. The path to `jidr.exe` stays `C:\Users\<you>\Jidr\bin\jidr.exe` across upgrades.

The zip isn't signed either, so SmartScreen may say "Windows protected your PC" the first time `jidr.exe` runs. Choose "More info", then "Run anyway", or check the `.sha256` first as above.

**Hypervisor.** The emulator needs the Windows Hypervisor Platform. `jidr doctor` and `jidr sdk status` report `"hypervisor": true` once it works, or say what to fix in `hypervisor_problem`. Jidr never changes Windows settings for you.

**SDK and images.** Jidr's own SDK is in `%LOCALAPPDATA%\Jidr\data\sdk` (devices and other data are next to it in `%LOCALAPPDATA%\Jidr\data`), downloads are cached in `%LOCALAPPDATA%\Jidr\cache`, and logs are in `%LOCALAPPDATA%\Jidr\logs`. Android Studio's SDK (`%LOCALAPPDATA%\Android\Sdk`) is only read, never written (D3). Images are x86_64 (`--image 35`). In a Windows desktop session (console or Remote Desktop, `SESSIONNAME` set) devices use the host GPU (`-gpu host`) and fall back to `swiftshader` once if it fails; without a session, and on CI (`CI` or `GITHUB_ACTIONS` set), they render in software (`-gpu swiftshader`) and need no GL drivers.

**What's different from the Mac.** iOS simulators need a Mac: `jidr sim` commands are there but fail with an `sdk` error, because there are no simulators to list. Game controllers work through XInput, so only Xbox-compatible controllers are seen, and the Guide button isn't read (`jidr gamepad`, not yet tried with a physical controller). Screen recordings of a device (`jidr record`, `media.record`) are WebM, as on Linux (D55). `jidr mcp` is `jidr.exe mcp`; see [mcp.md](mcp.md) for Claude Code's and Claude Desktop's setup.

## Commands

| Command | What it does |
|---|---|
| `device create <name> --image <img> [--profile id] [--ram MB] [--cpus N] [--width px] [--height px] [--density dpi] [--data-mb MB] [--root none\|adb\|magisk] [--agent-owned]` | Create a device. `<img>` is `35`, `35:google_apis`, `35:google_apis_playstore`, `35:google_apis:arm64-v8a` or a full `system-images;…` package. Newer images have a minor API version: `36.1` (Android 16 QPR2), `37.0` (Android 17), `37.1:google_apis_ps16k`; a bare `37` means `37.0`. Tags ending in `_ps16k` are 16 KB page-size images. |
| `device start <names…> \| --all [--cold-boot] [--no-wait] [--timeout s] [--force]` | Start and wait for boot. `--timeout` cancels the boot and exits 5. `--no-wait` returns the boot job id. Past the host RAM budget it exits 9 unless `--force`. `--all` leaves out bases and says so. A device is expected to cost its last run's peak, at most its guest RAM plus 4 GB (plus 2 GB before its first measured run); `device edit --ram` forgets the peak. |
| `device stop <names…> \| --all` | Stop, saving quick-boot state (D29). Flushes the guest's storage (`sync`) first, so settings changed just before the stop survive the next start. If the emulator is killed (after 120 s) before it finished saving, the unfinished quick-boot state is removed, a warning says it was not saved (`state_saved: false` in `--json`), and the next start is a cold boot. |
| `device hibernate <names…> \| --all` | Save each running device's whole state under the snapshot `jidr-hibernate`, check it holds memory, then stop it without the quick-boot save (D42). It uses no RAM; `device start` resumes it in seconds. `device stop` leaves it hibernated; `device reset` discards the state. Auto-hibernate after idle minutes: `settings set --auto-hibernate-minutes N` (off by default) or per device `device edit <name> --auto-hibernate N` (`0` = never, `--auto-hibernate-default` follows the setting). Idle means no Jidr command for the device, none still running (such as a recording, a GPS route, a game controller or a followed `logcat`), no open stream and no player attached; the app's live preview in the Library doesn't count. |
| `device list [--all-hosts]` (alias `device ls`), `device details <name>`, `device connect-info <name>` | Status, settings and disk usage; the gRPC endpoint/token and adb serial of a running device. |
| `device shell <name> [command…]` | A shell command on a running device, or an interactive shell without one. With a command it behaves like `phone shell <phone> <command…>`: no stdin, `--json` prints `{ "stdout", "stderr", "exit_code" }`, and a non-zero exit code is exit 1 (`unexpected`) with `details.exit_code`, on this machine and on a host. Without `--json` the output is copied byte for byte as it arrives, so `device shell Phone cat /system/bin/toybox > toybox` gives the file. When whatever reads that output goes away (`\| head -1`), the command is ended and `jidr` exits 0: the command's own exit code is then not known. Without one, on this machine it is the daemon's `adb -s <serial> shell` on your terminal (exit 1 when adb fails or is killed by a signal); on a remote host (`device shell mini/<name>`) a `shell` stream, see [Remote hosts](#remote-hosts). |
| `device clone <name> <new> [--keep-snapshot snap]`, `device edit <name> [--rename n] [--ram …] [--agent-owned bool] [--auto-hibernate N \| --auto-hibernate-default]` | Copy or change a stopped device. With `--keep-snapshot` the copy is a copy-on-write clone (APFS / reflink; a full copy after a disk check elsewhere) that keeps that snapshot and resumes it on its first start, in seconds (D42); without it the copy cold-boots. |
| `device reset <name> --yes`, `device delete <names…> \| --all --yes` | Destructive: wipe data, or delete. Without `--yes` they ask on a terminal and refuse otherwise. A base can't be reset; neither a base nor a leased clone can be deleted this way (use `base rm` or `pool release`), and `delete --all` leaves them out and says so. |
| `install <name> <apk> [splits…] [--no-replace] [--grant] [--downgrade]` | Install an APK. For an app made of split APKs, give the base APK first and then its splits: they are installed together. A signature mismatch fails with `details.signature_mismatch = true`. |
| `push <name> <local> [remote]`, `pull <name> <remote> <local>` | Copy files (push defaults to `/sdcard/Download/`). |
| `sync start <name> <local> [remote] [--ignore NAME…] [--no-default-ignore] [--max-files N] [--no-wait]`, `sync stop <id>`, `sync list [name]` | Keep a folder on this Mac copied to a running device, one way (default destination `/sdcard/Download/<folder name>`). On a remote host `sync start` keeps running until Ctrl-C. See [Synced folders](#synced-folders). |
| `logcat <name> [-n N] [--filter spec…] [-f] [--clear]` | Dump, follow (`-f`) or clear the log. `-f -n N` starts with the last N lines, counted before `--filter`. `-f` ends with exit 1 when the device stops (the server needs this version too). When the connection to a remote host drops and comes back, `-f` goes on from the last line and says on stderr that lines from in between may be missing. |
| `flash <name> <zip>` | Flash a zip (`file.flash`, ADR-0004). A Magisk or Zygisk module installs on a running Full-root device, which reboots; Jidr then checks that Magisk loaded it. Recovery (TWRP, GApps), Riru and OTA/factory image zips are refused with exit 2 and the reason; a module zip with `module.prop` in a subfolder or an invalid id is refused with the fix. A module on a device without Full root, and any other zip, is copied to `/sdcard/Download`. See [root.md](root.md#flashable-zips). |
| `phone list`, `phone details <phone>` | USB phones adb sees (USB debugging on, #92): serial, state (`ready`, `unauthorized`, `offline`, `no_permissions`…), model, Android version and battery; `details` adds the screen size. A phone that isn't ready gets a hint (unlock it and tap Allow on the USB debugging prompt…). See [Phones](#phones). |
| `screenshot <name> [-o path]` | Save a PNG of a running device's screen (`media.screenshot`, default `~/Pictures/Jidr`). With the display off it fails and saves nothing. |
| `record <name> [-o path] [--seconds N] [--fps N] [--no-audio]` | Record a running device's screen and audio to MP4 (H.264 + AAC, `media.record`, default `~/Movies/Jidr`) until Ctrl-C or `--seconds` (default 3600). On Linux and Windows it's WebM (VP9 + Vorbis, default `~/Videos/Jidr`, in your home folder on Windows), made by the emulator and stopped at 180 s; there `--no-audio` has no effect. The audio is what the device plays, from the emulator (48 kHz stereo), with silence while it plays nothing. An `-o` path that already exists exits 2, also with `--host`. `--no-audio` records video only; a device that starts with `-no-audio` (the `agent-lean` profile) or an audio stream that fails also gives a video-only file, and the result says `no audio`. |
| `phone screenshot <phone> [-o path]`, `phone record <phone> [-o path] [--seconds N]` | A PNG of the screen (default `~/Pictures/Jidr`), or an MP4 (`screenrecord`, default `~/Movies/Jidr`) until Ctrl-C or `--seconds` (Android stops it at 180 s). |
| `phone install <phone> <apk> [splits…] [--no-replace] [--grant] [--downgrade]`, `phone push <phone> <local> [remote]`, `phone pull <phone> <remote> <local>` | Apps and files, as `install`, `push` and `pull` do for devices. |
| `phone logcat <phone> [-n N] [--filter spec…] [-f]`, `phone shell <phone> [command…]`, `phone reboot <phone>` | The log, a shell command (an interactive `adb shell` without one; exit 1 when the command fails; without `--json`, a command on a phone of this machine has its output copied byte for byte as it arrives) and a reboot. On a remote host (`phone shell mini/<serial>`) the interactive shell is a `physical.shell` stream: see [Remote hosts](#remote-hosts). |
| `phone tap <phone> <x> <y>`, `phone swipe <phone> <x1> <y1> <x2> <y2> [--ms N]`, `phone key <phone> <key>`, `phone text <phone> <text>` | Input in screen pixels; keys as `back`, `home`, `recents`, `power`, `volume_up`, `enter`, a W3C name or a `KEYCODE_*`. |
| `phone screen <phone>`, `phone tree <phone>` | The screen size with the current rotation applied (`physical.screen`), and what is on the screen (`physical.ui_dump`), as `input tree` shows it; `--full` prints the XML. |
| `image list [--installed]`, `image install <img> [--accept-licenses]` | System images, API 29–37 (D23). `image list` prints each one as the `<img>` that `install` and `device create` take, e.g. `37.0:google_apis`. Previews (`-betaN`) aren't listed. When an image needs a newer emulator than the one in use (Android 17 needs 37.2), `image install` downloads it into Jidr's SDK too. |
| `profile list` | Built-in hardware profiles (D24). `agent-lean` (720×1280, 2 GB, or 3 GB from Android 17 on, 2 cores, no audio or cameras) takes the least host RAM: on a Mac, an idle Android 17 one used about 3.7 GB, one with `--ram 2048` 2.7 GB and one with 4 GB 4.2 GB, and a phone with more RAM grows further as apps open. |
| `budget` | Host RAM, the device budget (`settings set --budget-percent`, 75% by default) and what each running device is expected to use and uses now (D42). Booted iOS simulators count too, at the larger of 1 GB slim or 4 GB stock and their measured footprint (D51), so slim ones leave room for more. |
| `settings get`, `settings set [--default-root m] [--quick-boot b] [--budget-percent n] [--auto-hibernate-minutes n] [--remote-paths confined\|trusted] [--transfers-max-mb n]` | Daemon-wide settings, kept in `settings.json`. `--remote-paths` (default `confined`) says which paths a remote connection may name: only the transfers folder, or any path the daemon's user can reach; `--transfers-max-mb` (default 8192, at least 1) caps the size of the transfers folder, finished files and open uploads together (D53). See [Transfers](control-protocol.md#transfers). A remote connection can change neither. |
| `sdk status`, `sdk licenses <pkgs…>`, `sdk install <pkgs…> [--accept-licenses]` | The SDK Jidr uses (its private one; Android Studio's is only read, D3). `sdk status` includes `hypervisor` and, when it doesn't work, `hypervisor_problem`: what to fix. |
| `doctor` | Checks this computer without the daemon: the emulator Jidr would use, hardware virtualization (HVF on macOS, `/dev/kvm` on Linux, the Windows Hypervisor Platform on Windows) and how to fix it. On Windows it runs `emulator -accel-check`, says to turn on "Windows Hypervisor Platform" in Windows Features and virtualization in the BIOS/UEFI when WHPX isn't usable (Jidr never changes Windows settings, D54), notes a Windows 10 build (only Windows 11 is tested), and tips that a Microsoft Defender exclusion for Jidr's folders speeds devices up (a tip: Jidr can't read the exclusions without administrator rights). |
| `uninstall [--purge] [--yes]` | Stop devices and the daemon, remove Jidr's MCP entries (Claude Code, Cursor, Claude Desktop: `%APPDATA%\Claude\claude_desktop_config.json` on Windows, with a `jidr` or `jidr.exe` command), the skill that `skill --out` wrote to `~/.agents/skills` or Claude Code's own folder (not in projects), caches and logs; `--purge` also deletes devices, the private SDK (D31) and the iOS simulators Jidr created, never other ones (`--json`: `deleted_simulators`, and `left_simulators` for any it couldn't delete). On Windows it stops the adb server first, which would otherwise keep a log file open. When this machine has the server's service file (`jidr server install`), it runs `server uninstall` first, or the service would restart the daemon; `--json` then has `server_service`, the file removed. |
| `root set <name> none\|adb\|magisk`, `root verify <name>`, `root status <name>`, `root auto-grant <name> on\|off` | Root modes (provided by the root engine). `auto-grant` grants every app root without a prompt on a Full-root device (D22, off by default; `root.auto_grant`). |
| `root module install <name> <zip>` | Install a Magisk or Zygisk module on a running Full-root device (`root.module.install`): it reboots, and Jidr checks that Magisk loaded the module. Exit 2 on a device without Full root, or for a zip that isn't a module. Doesn't ask first, like `flash`, which does the same with a module zip and also takes other zips. |
| `root helper <name>` | Start the rooted on-device helper if needed and show its version, uid and SELinux context (`root.helper.status`, ADR-0003). Needs root mode `adb` or `magisk`. |
| `root writable-system <name> on\|off` | A writable `/system` on an `adb`-root device (`-writable-system` + `adb remount`); `off` goes back to the read-only stock image. Cold boots a running device (D29); refused with exit code 2 on `none`/`magisk` devices, Play Store images and images older than API 31. See docs/root.md. |
| `snapshot list\|save\|load\|delete <name> [snapshot]` | Snapshots tagged with their root mode (provided by the widgets provider). |
| `base create <device> <name>`, `base ls`, `base rm <name> --yes` | Bases (D42): `create` saves a running device (any root mode; a Full-root source must pass `su -c id`, see [root.md](root.md#magisk-bases)) as a read-only base with snapshot `jidr-base`, animations off, and stops the device. A base can't be started; `rm` refuses while clones of it are leased. |
| `pool get <base> [--ttl 2h] [--timeout s]`, `pool release <lease\|device>`, `pool renew <lease> [--ttl 2h]`, `pool ls` | Throwaway clones of a base for agents and CI (D42): `get` makes a copy-on-write clone, resumes the base snapshot (seconds) and prints its serial; the lease lasts `--ttl` (default 2 h), then the daemon stops and deletes the clone. A full RAM budget makes `get` wait up to `--timeout` (120 s), then exit 9. The daemon stays up while leases exist (D4). Leases are saved (`pool-leases.json`), so after a daemon restart a `--ttl` lease keeps its id and end time; a lease tied to a connection gets the 2 minute grace period. `renew` can exit 4 (`busy`) when another open connection still holds the lease. |
| `cert install <name> <file>`, `cert list <name>`, `cert verify <name>`, `cert remove <name> <cert>\|--all` | CA certificates in a Full-root device's system store (root engine, `root.cacert.*`); install and remove restart the device. See docs/root.md. |
| `proxy set <name> [host:]port`, `proxy clear <name>`, `proxy show <name>` | The device's global HTTP proxy (widgets provider, `network.proxy.*`). The host defaults to `10.0.2.2`, this Mac. |
| `network loss <name> [percent]` | Drop `percent` % of the device's outgoing packets on Wi-Fi and mobile data (`0` removes it), or show the current loss without `percent` (`network.shaping.*`, through the on-device helper). Needs root mode `adb` or `magisk` and API 31 or later (API 30's kernel has no netem: exit 2). Kept across cold boots until you set `0`. See docs/root.md. |
| `network dns <name> [normal\|slow\|fail] [--delay-ms MS]` | Bad DNS on Wi-Fi and mobile data: `slow` delays each DNS query (`--delay-ms`, 1–30000, default 3000, Genymotion's "bad DNS" profile; `--delay-ms` alone means `slow`), `fail` drops them so lookups time out, `normal` undoes it; without a mode, show it. Needs root mode `adb` or `magisk` and API 31 or later (API 30's kernel has no netem or prio qdisc: exit 2). Kept across cold boots the same way as the loss, and independent of it. |
| `identity <name> [--android-id id]` | Without `--android-id`, show the device's Android ID and IMEI (`identity.get`, no root needed). `--android-id` (16 hex digits) gives that ID to every installed app (its SSAID) and to `settings get secure android_id`, restarting the Android framework (`identity.set`, a job, through the on-device helper; needs root mode `adb` or `magisk`). It's kept across cold boots. The IMEI is read only. See docs/root.md. |
| `finger touch <name> [--finger N]`, `finger remove <name>`, `finger scenario <name> <scenario> [--finger N]` | The fingerprint sensor (widgets provider, `fingerprint.*`). `touch` rests finger N (default 1) on the sensor until `remove`. `scenario` plays one to the app that is authenticating (lock screen, BiometricPrompt): `recognized` and `unrecognized` touch and lift (finger 1 and 10 by default), `dirty`, `partial`, `insufficient`, `too-fast` and `too-slow` need API 31 or later and an enrolled fingerprint (exit 2 otherwise). It says when nothing was authenticating. See [Fingerprint](#fingerprint). |
| `gps set <name> <lat> <lon> [--altitude M]` | Put the device at a point, in decimal degrees (`gps.set`). |
| `gps route <name> <file.gpx\|kml> [--speed X] [--loop] [--no-wait]`, `gps pause\|resume\|stop <name>`, `gps speed <name> <X>` | Replay a GPX or KML route and control it while it plays (widgets provider, `gps.*`). See [Location and routes](#location-and-routes). |
| `audio inject <name> <file> [--loop] [--rate Hz [--channels 1\|2]] [--no-wait]`, `audio stop <name>` | Play a WAV as the device's microphone (widgets provider, `audio.*`); `--rate` reads the file as headerless 16-bit PCM. See [Microphone](#microphone). |
| `input tap <name> <x> <y>`, `input swipe <name> <x1> <y1> <x2> <y2> [--ms N]`, `input text <name> <text>`, `input key <name> <key>` | Input on a running device in screen pixels (`input.*`, `key.press`), as `phone tap` and the others do for phones; `input screen <name>` prints the screen size with the current rotation applied, the space these coordinates use. Keys as `back`, `home`, `recents`, `power`, `volume_up`, `enter` or a W3C name; text is printable ASCII. |
| `input tree <name> [--full]` | What is on the screen (`ui.dump`): one line per element that has a text or can be used, with its `#id`, state and center for `input tap` ([the format](mcp.md#the-screen-in-a-few-lines)). `--full` prints uiautomator's XML, about ten times as long. |
| `gamepad list`, `gamepad connect <name> [--controller ID] [--no-wait]`, `gamepad disconnect <name>` | Drive a running device with a game controller connected to this computer (widgets provider, `input.gamepad.*`). See [Game controller](#game-controller). |
| `jobs list [--all]`, `jobs wait <job>`, `jobs cancel <job>` | Long-running operations. |
| `commands [words…]` | Protocol commands (what the GUI and MCP see) with all the words in their id or description (or else their params), one line each; 10 or fewer come with their params: `jidr commands install apk`, `jidr commands device.start`. `--json` prints their JSON Schemas. |
| `skill [guide]` | What an AI agent needs to know to use this version (D43), from the binary itself: the basics, or a further guide (`app-testing`, `agent-devices`, `root`, `ios`, `phones`, `remote`, `setup`). Needs no daemon. |
| `skill --out <dir>` | Write a short skill to `<dir>/jidr/SKILL.md`, for the agent that reads that folder: `.claude/skills` (Claude Code) or `.agents/skills` (Codex, Cursor and others) in a project, or the same in your home folder for every project. It says when to use Jidr, and to run `jidr skill`, so it can't go out of date. A skill of that name that it didn't write (from `npx skills add`, say) is left alone, and it exits 2. |
| `call <method> [params-json]` | Call any protocol command directly, e.g. `jidr call device.start '{"device":"Phone","cold_boot":true}'`. Follows jobs. `stream.open` is refused (usage): it turns the connection into a byte stream; use `device shell`, `phone shell` or `remote adb`. |
| `daemon [run] [--server]`, `daemon stop`, `daemon status`, `daemon dial` | Run the daemon in the foreground (`--server`: a server host's daemon never exits when idle), stop it (devices keep running), or show it. `dial` is what `ssh <host> jidr daemon dial` runs on a server (D53): it copies stdin and stdout to the local daemon, starting it when none runs (through `launchctl kickstart` on a Mac with the server's LaunchAgent installed; if that fails, it warns on stderr and starts one itself), and ends when either side closes. Its errors go to stderr, never stdout. |
| `server status` | Check a computer that serves devices to remote hosts (D53): the daemon, whether it runs in server mode, hardware virtualization (KVM on Linux) or Xcode's simulator tools (macOS), the SDK and installed images, the RAM budget, remote connections and the transfers folder's use; it warns about what would stop remote use, including a Mac daemon with no GUI session. A server daemon also shows its TLS listener (`TLS listener: <ip:port> (key sha256:…)`, `not accepting yet (retrying <ip:port>)` while the daemon keeps trying a saved address it can't bind yet, or `off`) and, on the server itself, how many clients are paired (D57). Works with `--host`. `--json` result: `{ daemon, server, hypervisor, xcode, sdk, budget, remote_connections, listen, listen_trying, paired_clients, transfers, gui_session, warnings }`, `listen` being `daemon.status`'s (`{ addr, pin }` or `null`), `listen_trying` the saved address the daemon keeps trying while it doesn't accept (else `null`; also `null` over `--host`), and `paired_clients` a count, or `null` when the daemon doesn't say (over `--host`, a daemon without `--server`, Windows). See [remote.md](remote.md#checking-a-server-jidr-server-status). |
| `server listen [--addr <ip:port> \| --off]` | The TLS listener of a server daemon (D57), which paired clients reach without ssh. Without a flag it shows the state; `--addr` stops the listener, binds the address and saves it, so it survives restarts (an IP alone gets port 7444; port 0 picks a free one, and that port is what is saved; `127.0.0.1:0` is for tests); `--off` stops accepting, and open connections stay until they close. Prefer a Tailscale or VPN address: `0.0.0.0` and `::` print a warning on stderr. Needs a server daemon (`jidr server install`); a plain daemon, Windows, a host name, or an address that can't be bound are usage errors (exit 2). `--json` result: `server.listen`'s `{ listening, addr, pin }`. See [remote.md](remote.md#without-ssh-the-tls-listener). |
| `server pair [--name <client>] [--ttl 10m] [--address <addr>]` | A one-time pairing token for the listener (D57): prints the `jidr remote add <server> jidr://<addr> --pair <token>` line to run on the client and when the token expires (`--ttl` from `1m` to `1h`, default 10 minutes; it works once). `--name` is the client's name on this server (default: the client's `--as`, else `client-<8 hex of its key>`; a taken name gets `-2`, `-3`). `--address` is the address clients dial (`ip`, `host`, `ip:port` or `host:port`), required when the listener is on `0.0.0.0` or `::`. The listener must be on (exit 2 otherwise); at most 8 tokens wait at once (exit 4). `--json` result: `server.pair`'s `{ token, url, command, expires_at, pin }`. |
| `server clients`, `server clients rm <name>` | The clients paired with the listener (D57): name, key pin, when it paired, when it last said `hello` and whether it is connected. `rm` unpairs one and closes its open connections at once; an unknown name is exit 3. `--json` results: `server.clients`'s `[ { name, pin, paired_at, last_seen, connected } ]` and `server.revoke`'s `{ name, closed }`. `listen`, `pair` and `clients` talk to this machine's daemon only and refuse `--host` and `JIDR_HOST` (exit 2). |
| `server install`, `server uninstall` | Set this machine up as a server (D53), without root: `install` writes a service for the current `jidr` (the `jidr` entry of the default ssh `PATH` or of `$PATH` that points at the same file, else the running file, so a symlinked install stays pinned to its link) that runs `jidr daemon --server` and starts it at once and at every login or boot; `uninstall` stops it and removes the file. On Linux it is the systemd user unit `~/.config/systemd/user/jidr.service` (`loginctl enable-linger` so it runs without a login, then `systemctl --user enable --now`; `Restart=on-failure`, `KillMode=process`) and warns when the user isn't in the `kvm` group and `/dev/kvm` isn't open to everyone. On macOS it is the LaunchAgent `~/Library/LaunchAgents/ly.jidr.daemon.plist` (`RunAtLoad`, `KeepAlive` with `SuccessfulExit` false, `AbandonProcessGroup`, `ProcessType` `Interactive`), loaded with `launchctl bootstrap gui/<uid>` (the uid of the home directory's owner), and warns when FileVault is on or automatic login is off. Both also warn when the folder of that `jidr` isn't on the PATH of a non-interactive `ssh` session (then `ssh <host> jidr daemon dial` fails with `no_jidr`) and say how to fix it. A second `install` for the same `jidr` changes nothing and says so; one from another `jidr` (moved or upgraded to another path) rewrites the file and restarts the service; a failed start puts the previous file back (or removes the new one when there was none), so the next `install` tries again. `uninstall` leaves lingering on (Linux) and does nothing when nothing is installed; `jidr uninstall` runs it first when the service file exists. Windows is a usage error (exit 2: servers are Linux and macOS). Both work without a daemon, act on this machine only and refuse `--host` and `JIDR_HOST` (exit 2). `--json` result: `{ platform, file, action, warnings }`, `action` being `installed`, `updated`, `unchanged`, `removed` or `not_installed`. See [remote.md](remote.md#setting-up-a-server). |
| `remote add <name> ssh://[user@]host[:port]`, `remote add <name> jidr://host[:port] --pair <token> [--as <client>]`, `remote ls`, `remote rm <name>`, `remote test <name>`, `remote adb <host>/<device> [--port N]` | The remote hosts this machine reaches over ssh (D53) or over a server's TLS listener (D57), kept in `hosts.json` in Jidr's data folder. `add` saves the host, runs the same check as `test` and removes the host again when the check fails (a Ctrl-C in the middle can leave it saved: `remote rm` it). A `jidr://` host is paired instead, with the token `jidr server pair` printed on the server: `add` checks the server's key against the token, pairs this machine's key (`--as` names it on the server), saves the host with the server's key pin, then runs the check; a failed pairing saves nothing, and a check that fails after a pairing keeps the host. `--pair` with an `ssh://` URL, and a `jidr://` URL without `--pair`, are usage errors (exit 2); a wrong, used or expired token is exit 2 with `error.data.reason` `pair_refused`. `ls` shows each host's transport (`ssh` or `tls`); `test` connects (ssh and `daemon dial`, or TLS) and reports the server's version, protocol, machine, devices and RAM budget; `adb` makes a running emulator on a host reachable by the adb on this computer (see below). See [Remote hosts](#remote-hosts). |
| `shell [script]` | Interactive shell, or run a script of commands; see [Shell](#shell). |
| `completions <shell>` | Shell completions. |

Global flags: `--json`, `--fields <a,b.c>` (JSON with only those fields, [below](#json-output---json)), `-q/--quiet` (no progress), `--restart-stale` (or `JIDR_RESTART_STALE=1`), `--host <name>` (or `JIDR_HOST=<name>`, [Remote hosts](#remote-hosts)).

## Remote hosts

Remote hosts are in **beta**. A remote host is another Mac or Linux machine that runs Jidr as a server and that this machine reaches over `ssh` with your own keys (D53). The [remote hosts guide](remote.md) walks through setting one up and using it. Save it once, then run any command on it:

```bash
jidr remote add mini ssh://me@mini.local     # checks ssh, jidr and the protocol, then saves it
jidr remote ls
jidr --host mini device list                 # the server's devices
jidr device details mini/Pixel               # one device, by host/device
JIDR_HOST=mini jidr device start Pixel       # every command of this shell goes to mini
jidr remote test mini                        # version, devices and RAM budget
jidr remote rm mini
```

- A host name starts with a letter or digit and is made of letters, digits, `.`, `_` and `-` (at most 63). `any` and `local` (in any case) are reserved: `remote add` refuses them (exit 2), because MCP's `host` param gives them a meaning: `any` is any host (placement) and `local` is this machine. A saved host that already has one of these names keeps working through its `name/` prefix. A host that isn't saved (`--host nope`, `remote rm nope`) is not found (exit 3). `jidr` must be on the server's `PATH` for a non-interactive `ssh`.
- This machine can be a Mac or a Linux machine (tested). A Windows client is untested and has no connection sharing: each command opens its own `ssh`.
- `ssh` is run with `BatchMode=yes` (it never asks for a password or a host-key answer), `ServerAliveInterval=15`, `ServerAliveCountMax=3` and `ConnectTimeout=10`, so a dead link ends the connection within about a minute. A broken connection is re-established in the background (waits of 1, 2, 4 … 30 s); a call that was in flight fails with "connection to <host> was lost" (`error.data.lost` is `true`), and a followed job (`start`, `install`, `record`, `audio inject`, `jobs wait`) goes on once the host is back; `start --timeout` still ends at its time, and says so when it could not cancel the boot. Events published while it was down are lost. A refused key, an untrusted host key, a server without `jidr` and a server that is too old end the reconnecting at once with that error; any other failure is waited for at most 2 minutes, then the command fails with the last error.
- Errors made by the client carry `error.data`: `ssh` (`host_key`, `auth`, `no_jidr` or `unreachable`) and `host` for an `ssh` failure; `remote: true` for a server of another release, with `command`, `server_version` and `needs_version` when it lacks a command, or `server_too_old: true` when its `jidr` or daemon predates remote support.
- `host/device` on a device argument picks the host and is removed before the command is sent; the same goes for every name of `device start|stop|hibernate|delete` (all names must be on one host) and for `params.device` of `jidr call`. A name that doesn't start with a saved host followed by `/` stays on this machine, so existing names, adb serials (`192.168.1.5:5555`) and file arguments (`jidr install Pixel mini/app.apk` installs the local file `mini/app.apk`) are never taken for a host. `host:device` is refused (exit 2).
- `--host` with a `host/device` of another host is a usage error (exit 2). With `--host mini`, a plain name means a device of `mini`. Pool leases and bases belong to one host: give `--host` for them.
- `doctor`, `uninstall`, `server install|uninstall|listen|pair|clients` and `daemon run|stop` act on this machine and refuse `--host` and `JIDR_HOST` (exit 2). `remote …` always works on the saved list.
- A `jidr://` host (D57) is reached over TLS 1.3 at the server's listener, with this install's key (`tls/client.key` in Jidr's data folder, made on first use) and the server key's pin saved by `remote add --pair`; nothing else changes: every command, `--host`, `host/device`, file moves, streams and `jidr mcp --host` work as over ssh, and a broken connection is re-established the same way. Both ends use TCP keepalive (a probe after 15 s idle, then every 15 s, three unanswered ending it), and on Linux a limit of 60 s on data the other end hasn't acknowledged, so a dead link ends the connection within about a minute, as over ssh. A Linux server or client also ends a connection whose other end, on any system, reads nothing for a minute while more data waits than fits in its buffers, such as a suspended `jidr`. It doesn't apply to shells, forwarded ports and screens, whose output may be paused (`| less`): with data on its way over a dead link, Linux can take about 15 minutes to end one of those. A server whose key changed (`error.data.tls` `pin_mismatch`) or that removed this machine (`jidr server clients rm` there; exit 2, `error.data.reason` `not_paired`) ends the reconnecting at once; pair again with a new token after `jidr remote rm <name>`. If the server still trusts this machine's key (the host was removed only here, or a pairing's check or save failed), `remote add --pair` with a new token adds the host again; the server keeps the client's name and the token is spent. TLS errors carry `error.data.tls` (`unreachable`, `handshake` or `pin_mismatch`) and `host`.
- A server that speaks another protocol than this client exits 8 and says which side to upgrade; `--restart-stale` never applies to a remote host (it would stop this machine's daemon, not the server's).
- `jidr shell --host mini` sends every line to `mini`, and a line can name another host with `--host` or `host/device`. In the shell, `use mini/Pixel` checks that `Pixel` exists on `mini` and then fills in `mini/Pixel` for the lines that take a device, so they go to that host; Tab completes host names (after `--host`, `remote rm|test` and as `host/` on a device argument) and the devices of hosts the shell has already connected to. A `use host/device` in a shell started with another `--host` conflicts with it (exit 2) until `use` alone clears the device.
- `jidr device list --all-hosts` (alias `device ls`) lists this machine's devices and those of every saved host, asked in parallel, with a HOST column (`local` for this machine). A host that doesn't answer (ssh down, a timeout after 30 s, an older server) is listed as `<host>: unreachable (<reason>)` and the exit is still 0; an error of this machine's own daemon still fails. With `--json` the result is `{ "devices": [ …each device with "host": null | "<name>" ], "unreachable": [ { "host", "error": { "code", "message", "data" } } ] }`. `--all-hosts` with `--host` or `JIDR_HOST` is a usage error (exit 2). This result and the `remote` results below are made by the CLI, not protocol results.
- `--json` results of `remote`: `ls` is `[ { "name", "url", "added_at", "transport", "pin"? } ]` (`transport` is `ssh` or `tls`; `pin`, the server key's, only for a `jidr://` host), `add` is `{ "host": { …as in ls }, "test": … }`, `rm` is `{ "removed": "<name>" }` and `test` is `{ "host", "transport", "ssh" | "tls": "ok", "version", "protocol", "server", "devices", "running", "budget" }` (`budget` is `null` on a server that lacks `host.budget`).
- Files named on the command line move for you: `jidr --host mini install Pixel app.apk` uploads `app.apk` to the server, runs the command on that copy and deletes the copy afterwards; a file the command writes (`pull`, `screenshot`, `record`, `device logs --zip`) is downloaded to the local path you gave and deleted on the server. This covers `install`, `push`, `flash`, `pull`, `cache import`, `root set --magisk`, `root module install`, `cert install`, `audio inject`, `gps route`, `device logs`, `screenshot`, `record`, `phone install|push|pull|screenshot|record`, `sim install|push|pull|screenshot|record|route|add-media|trust-cert` and the paths of `jidr call`. Only a command that takes an app folder (`sim install`, a `.app`) sends a folder, zipped for the upload; a folder given to any other command (`push`, `phone push`) is a usage error (exit 2) on a host. `pull` into an existing folder saves the device file's name there, as it does locally; pulling a folder from a device is not supported on a host yet (a path ending in `/` is refused up front). A screenshot or recording with no path (and `device logs` without `--zip`) is saved in this machine's Pictures, Movies (a Mac) or Videos (elsewhere), or Downloads folder under the server's file name; a host with `remote_paths: trusted` needs the path given. Nothing changes without `--host`: no file is uploaded or downloaded, and the commands read and write the paths you give on this machine. Limits: a file is sent again each time, and the copy is deleted after the command, except a file the server already held (another command may be using it; the 24-hour clean-up removes it); an output that can't be downloaded stays on the server, and the error names its path; `audio inject --no-wait` and `gps route --no-wait` leave their upload on the server until the server's 24-hour clean-up, because the job may still be reading it; Ctrl-C on a `record` (or `gps route` or `gamepad connect`) usually ends `ssh` too, so the command reconnects, stops the job and fetches the recording (a second Ctrl-C while it reconnects gives up; if the host can't be reached again, the error names the file a recording with a path is kept in on the server for 24 hours); `push --remote`, `pull` sources and other paths on the device are device paths and are never transferred.
- `jidr mcp` serves this machine and every saved host (its device tools take `mini/<device>`); `jidr mcp --host mini` (or `JIDR_HOST`) serves only that host. Both move files like the commands above; see [mcp.md](mcp.md#remote-hosts).
- `jidr remote adb mini/Pixel [--port N]` forwards the adb port of a running emulator on `mini` to this computer: it listens on `127.0.0.1` only (never another interface), on `--port` or else a free port outside 5555-5585 (the range a local adb scans for emulators, which would list the forward as `emulator-N`), and gives each connection its own `adb` pipe to the emulator (`stream.open`). When an adb is found (the first one on the `PATH` that runs, then Jidr's own SDK's, then Android Studio's) it runs `adb connect 127.0.0.1:<port>` and prints `mini/Pixel is at 127.0.0.1:<port> (adb -s 127.0.0.1:<port> …), connected with <path of the adb>`; Ctrl-C runs `adb disconnect` and exits 0. With no adb it prints the port and the `adb connect` line to run. It opens one probe stream and closes it before it listens, so a device that is stopped or unknown (exit 3) and a server too old for streams (exit 8, `daemon_stale`) fail before anything is printed. The device must be running (exit 3 otherwise); a device on this computer (`remote adb Pixel` with no `--host`) and a USB phone's serial are usage errors (exit 2). It can't run inside `jidr shell`. `--json` prints one object when the forward is up: `{ "host", "device", "port", "adb_connected", "adb" }`, where `adb` is the path of the adb used, or null when none was found. The laptop's adb uses its own key, which the emulator accepts on `google_apis` images; a Play Store image may show an "Allow USB debugging?" prompt nobody can answer.
- `jidr device shell mini/<name>` without a command is an interactive shell on the host's running emulator, over a `shell` stream, and behaves like `phone shell mini/<serial>` below (PTY and raw mode on a terminal, the shell's exit code, `usage` on a Windows client). With a command (`jidr device shell mini/<name> echo hi`) it behaves like `phone shell <serial> <command…>`, here and on this machine: the command runs with no PTY and stdin is not sent (a command that reads stdin gets end-of-file at once, so `cat` returns; it can't read your terminal), its output (stdout and stderr together on a host) is copied to stdout as it arrives, a command that exits non-zero is exit 1 (`unexpected`) with `details.exit_code` holding its code (so a command's own `3` is never mistaken for "not found"), and `--json` prints one `{ "stdout", "stderr", "exit_code" }` object (`stderr` is empty on a host: the stream merges it into `stdout`). This works on every client, Windows included. A device that is not running is exit 3. An older server without `stream.open` is exit 8 (`daemon_stale`, upgrade the server).
- `jidr --host mini sync start Pixel <folder> [device-folder]` (or `mini/Pixel`) syncs a folder on this computer to a device on the host. The host can't read your folder, so this command does the watching: it keeps running, mirrors the folder into a staging folder on the host (`<transfers>/sync/<id>/`, which the host's own sync copies to the device) and sends each change, until you press Ctrl-C, which stops the sync, deletes the staging folder and exits 0. Ctrl-C works from the moment the command starts (one pressed while the sync is still starting stops it if it started); after it the command waits at most 10 seconds for the host to stop the sync, and a second Ctrl-C quits at once. Either way, and also when the Ctrl-C ended `ssh` too (as a terminal's does), it exits 0: the host ends a sync whose connection closed and deletes its staging folder. It prints the first copy's progress (on stderr), a line once the first copy is on the host, and one line per batch of changes (`Synced: sent 2 files (…), deleted 1 path.`, on stderr). `--ignore`, `--no-default-ignore` and `--max-files` work as they do here; `--no-wait` is a usage error (exit 2: the sync runs while the command runs). Content the host already holds is linked there, not sent again. A broken connection is waited for and the folder mirrored again once it is back: the new sync replaces the old one and keeps its staging folder, so files and folders you deleted while the connection was down are deleted on the device too. Only the client that started a sync may replace it (the host knows a `jidr://` client by its key and an `ssh` client by its address): when the connection comes back from another address over `ssh`, the command fails (exit 2); stop the old sync with `sync stop <id>` and start again. File and folder names must be ones Windows could hold too, whatever the host's OS: a name with `:`, `\`, `"<>|?*` or a control character, one ending in `.` or a space, and a Windows device name (`CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9`, `LPT0`–`LPT9`, with any extension, so `aux.c` or `con.h` too) aren't synced to a host: each change to one prints `Couldn't sync …` and the rest goes on (a local sync takes them). The sync also ends when the connection is gone for good, when its device stops or is deleted on the host, when someone runs `jidr sync stop` for it, or when the folder here is deleted: the command then fails with that reason (exit 3, `not_found`, with `error.data: {id, reason}`; a failed watcher here is exit 1). `--json` prints one object once the first copy is on the host, the sync as `sync list` shows it (`local` and `staging` are the host's staging folder), or the stopped sync on a Ctrl-C before that (`null` when the sync hadn't started, had already ended or couldn't be reached); a sync that ends on the host adds the error object. `jidr --host mini sync list` and `sync stop <id>` work as here; `LOCAL` is the staging folder. `sync start` on a host can't run inside `jidr shell` (exit 2); run it in a terminal.
- `jidr phone shell mini/<serial>` without a command is an interactive shell on the host's phone, over a `physical.shell` stream (`stream.open`). On a terminal (macOS or Linux client) it runs under a PTY: your terminal goes into raw mode (keys, Ctrl-C and arrow keys reach the phone), the phone's terminal follows your window size, and the terminal is restored when the shell ends; the command exits with the shell's exit code (a daemon error is printed and exits 1). With stdin not a terminal (`echo ls | jidr phone shell mini/<serial>`) there is no PTY and no raw mode, and the end of stdin sends `exit`. On a Windows client an interactive remote shell is a usage error (exit 2: "interactive remote shells need a macOS or Linux client for now; give a command"); `phone shell mini/<serial> <command…>` works everywhere. Inside `jidr shell`, an interactive remote shell (`device shell mini/<name>` or `phone shell mini/<serial>` with no command) is refused with a usage error (exit 2: it takes over the terminal and ends the process with the shell's code); run it in a terminal. A remote `device shell … <command…>` and `phone shell … <command…>` work in the shell like in the one-shot CLI and return to the prompt.

## Shell

`jidr shell` is an interactive shell, Jidr's take on Genymotion Shell. Each line is a `jidr` command without the `jidr` (a leading `jidr` is ignored, so pasted lines work). It uses the CLI's own command definitions over one daemon connection, so every command, flag, output and exit code is the same as in the one-shot CLI, and it adds nothing to the protocol.

```text
$ jidr shell
jidr> use Phone
Using Phone.
jidr (Phone)> device start --timeout 300
jidr (Phone)> proxy set 8080
jidr (Phone)> snapshot save before-login
jidr (Phone)> call sensor.rotate '{"angle":90}'
jidr (Phone)> --json device details
jidr (Phone)> exit
```

| Builtin | What it does |
|---|---|
| `use <device>` | Make it the current device, shown in the prompt; `use` alone clears it. |
| `source <file>` | Run a script (below) inside the shell. |
| `help [command]` | The builtins and commands, or a command's `--help`. |
| `exit [code]`, `quit`, Ctrl-D | Leave the shell. |

**The current device** is filled in for commands that take a device first (`device start`, `proxy set`, `snapshot save`, `install`, `logcat`, `root`, `cert` …) when the line doesn't name one: if the first argument is an existing device's name or id it is used as it is, otherwise the current device is put in front of the arguments (`proxy set 8080` runs `proxy set Phone 8080`). `device start`, `stop`, `hibernate` and `delete` take only device names, so the current device is filled in only when no name is given: with a name that doesn't exist, they say so and leave the current device alone. Lines with `--all` are left alone. `call <method> [params]` gets `"device"` added to its params when the method takes one and the params don't name it.

**Words** split like a POSIX shell without expansion: `'…'` is literal, `"…"` honours `\"` and `\\`, `\` escapes one character, and `#` at the start of a word begins a comment. There are no variables, pipes or `$(…)`; use your own shell for those.

**Completion and history.** Tab completes builtins, subcommands, flags, value choices (`root set Phone <Tab>`), device names, protocol methods from `commands.list` after `call`, and file paths. History is kept in `shell_history` in Jidr's data directory (`~/Library/Application Support/Jidr`, or `$JIDR_HOME/data`). Ctrl-C stops the running command (a job it started keeps running in the daemon, as when Ctrl-C ends a one-shot `jidr`; `jobs cancel` stops it) and the shell carries on. `record`, `gps route`, `gamepad connect` and `logcat -f` end as they do outside the shell: the recording is saved, the route, the controller or the log is stopped. A Ctrl-C while one of them is still starting counts too. A second Ctrl-C gives up waiting for that.

**Scripts.** `jidr shell setup.jidr`, piped input (`jidr shell < setup.jidr`, or `-` for stdin) and `source` run the lines in order, skipping blank lines and `#` comments, so `#!/usr/bin/env -S jidr shell` works as a first line. The first failing line stops the script: stderr says `setup.jidr:5: stopped here (exit code 3)` and `jidr shell` exits with that command's [exit code](#exit-codes). Ctrl-C stops a script the same way, except on a line that ends by itself on Ctrl-C (`record`, `gps route`, `gamepad connect`, `logcat -f`): ending it that way is a success, so the script goes on with the next line (a second Ctrl-C, or one while a file is still being uploaded, does stop it). `exit <code>` ends a script early. `--json` and `-q` given before `shell` apply to every line; with `--json`, each command prints its own envelope line. On Windows a backslash outside quotes is a plain character, so paths need no quotes unless they contain spaces (`source C:\Users\me\setup.jidr`); elsewhere it escapes the next character as in a POSIX shell.

```bash
# setup.jidr
device create Phone --image 35 --profile phone-6.1-fhd
use Phone
device start --timeout 300
proxy set 8080
snapshot save clean
```

## HTTP proxy

Point a running device at Burp, mitmproxy or any HTTP proxy on your Mac:

```bash
jidr proxy set Phone 8080             # 10.0.2.2:8080, the Mac's port 8080
jidr proxy set Phone 192.168.1.5:3128 # a proxy elsewhere on the network
jidr proxy show Phone
jidr proxy clear Phone
```

Inside the emulator `10.0.2.2` is the Mac's `127.0.0.1`, so Burp's default listener (`127.0.0.1:8080`) works as it is; `127.0.0.1` on the device is the device itself. The proxy is Android's global `http_proxy` setting: apps that use the system proxy (most HTTP stacks, WebView, Chrome) send their traffic through it, on Wi-Fi and mobile data. It takes effect at once and stays across restarts and snapshots until you clear it. To read HTTPS, apps must also trust the proxy's CA as a system certificate: `jidr cert install` on a Full-root device (see [CA certificates](#ca-certificates)).

## CA certificates

To read HTTPS from apps, trust the proxy's CA as a system certificate on a Full-root (Magisk) device:

```bash
jidr root set Phone magisk                   # once
jidr cert install Phone ~/Downloads/cacert.der   # Burp's CA (PEM or DER); restarts the device
jidr cert list Phone
jidr cert remove Phone a4ac454c.0            # or --all
```

`install` restarts the device and fails with exit code 7 (root failed) unless the certificate ends up in the store apps read. How it works on each Android version is in docs/root.md.

## Synced folders

Keep a folder on this Mac copied to a running device while you work on it, e.g. a web app's build output or test fixtures (#27):

```bash
jidr sync start Phone ~/code/site/dist                    # → /sdcard/Download/dist, waits for the first copy
jidr sync start Phone ./fixtures /sdcard/Android/data/com.example/files/fixtures --ignore build --no-wait
jidr sync list
jidr sync stop 4b0c1a2e                                   # the id, or its first characters
```

The first copy sends the whole folder; after that Jidr watches it and sends each batch of changes once the folder has been quiet for 300 ms (every 2 s at most while it keeps changing). Saving a file pushes it; deleting or renaming a file or folder on the Mac deletes the old path on the device too. Files that exist only on the device are left alone. The sync is one way: changes made on the device aren't copied back and are overwritten when the Mac's file changes.

To keep a mistake from copying a huge tree, `.git`, `node_modules` and `.DS_Store` are skipped at any depth (`--no-default-ignore` syncs them, `--ignore NAME` skips more exact names), symlinks aren't followed, and a folder with more than 10000 files after skips exits 2 with the limit (`--max-files N` raises it). One sync per device folder: syncing into a folder that's already synced, or one inside it, exits 2.

A sync lasts as long as its device runs. Stopping, hibernating or deleting the device (or a crash) ends it, and it doesn't resume at the next start or after the daemon restarts: run `sync start` again; its first copy sends the whole folder again.

A copy that fails (a full device, say) doesn't stop the rest of its batch. What didn't arrive is sent again after 1 s, then 2, 4 and so on up to once a minute; new changes don't wait for it. After three files in a row that fail, the rest of that try waits for the next one. `sync list` shows the last error until everything has arrived.

Under the hood these are the `file.sync.*` protocol commands, with `file.sync.*` events for progress and errors.

On a remote host (`jidr --host mini sync start Pixel ./dist`) the command keeps running instead of returning: it mirrors the folder into a staging folder on the host and sends each change until Ctrl-C, which stops the sync. `--no-wait` isn't available there. See [Remote hosts](#remote-hosts).

## Fingerprint

Enroll a fingerprint once: set a PIN (`adb -s <serial> shell locksettings set-pin 1111`), open fingerprint setup (`adb -s <serial> shell am start -a android.settings.FINGERPRINT_ENROLL`), enter the PIN, step through the intro, then repeat `jidr finger touch <name>` and `jidr finger remove <name>` until Android says the fingerprint was added. Then open the screen that asks for it, the lock screen or your app's fingerprint prompt, and play a scenario:

```bash
jidr finger scenario Phone recognized     # an enrolled finger: authentication succeeds
jidr finger scenario Phone unrecognized   # another finger: it fails (5 in a row lock the sensor for 30 s)
jidr finger scenario Phone dirty          # also partial, insufficient, too-fast, too-slow
```

`dirty`, `partial`, `insufficient`, `too-fast` and `too-slow` reach the app as fingerprint help (`onAuthenticationHelp`, or the text BiometricPrompt shows); the wording is Android's and changes between versions. They need Android 12 (API 31) or later and work on every root mode: Jidr runs a small program as the adb shell user that uses Android's biometric test session (D52), and installs nothing. If nothing was authenticating, Android drops the scenario and Jidr says so.

## Location and routes

```bash
jidr gps set Phone 32.8872 13.1913                    # latitude, longitude; negative is south or west
jidr gps route Phone drive.gpx --speed 2              # plays to the end; Ctrl-C stops it
jidr gps route Phone drive.kml --loop --no-wait       # prints the job id and returns
jidr gps pause Phone                                  # also: resume, stop
jidr gps speed Phone 4
```

A GPX file plays its track, else its route, else its way points. A KML file plays its lines, else its `gx:Track`s, else its pins, else any other coordinates (a polygon's outline).

`--speed` and `gps speed` take a multiplier above 0 and up to 64: 1 (the default) is 10 metres per second, 36 km/h. (`jidr sim route --speed` is in metres per second.) While `gps route` waits, control it from another terminal. One route plays at a time per device: a second `gps route` ends the first. `--loop` starts again at the end until `gps stop`; `jobs cancel` also ends a route. The device stays at the last point. With no route playing, `gps pause`, `resume` and `speed` exit 3 and `gps stop` says so and exits 0.

## Microphone

Play an audio file into a running device's microphone, for voice input, speech recognition or call tests:

```bash
jidr audio inject Phone ~/Desktop/hello.wav           # waits until it has played
jidr audio inject Phone ~/Desktop/hello.wav --loop --no-wait
jidr audio stop Phone
jidr audio inject Phone capture.pcm --rate 16000      # headerless 16-bit little-endian PCM, mono
```

Jidr streams the file over the emulator's gRPC `injectAudio`. WAV files can be 8- or 16-bit PCM (sent as they are), or 24/32-bit PCM or 32/64-bit float (converted to 16-bit), mono or stereo, at 8–48 kHz. Other files, other rates and more channels exit 2; convert them first, e.g. `afconvert -f WAVE -d LEI16@44100 in.m4a out.wav`. The audio plays as the device reads its microphone: start the app's recording before or after, and if nothing records, playback waits (the progress stops) until something does or you stop it. `--loop` repeats until `audio stop`; `jobs cancel` also ends it. One file plays at a time per device; a second `audio inject` exits 4. The Mac's own microphone isn't routed to the device (yet).

With an Android 37 image, Android Emulator 37.2.13 crashes if `audio inject` runs while no app is recording, and the device stops. Update the emulator (37.3.10 waits as described above), or start the recording first.

## Game controller

Play a game on the device with a controller connected to this computer (USB or Bluetooth: Xbox, PlayStation, Switch Pro and others macOS sees):

```bash
jidr gamepad list                      # the controllers on this computer, with their ids
jidr gamepad connect Phone             # the first controller drives Phone until Ctrl-C
jidr gamepad connect Phone --controller 1 --no-wait
jidr gamepad disconnect Phone
```

The device sees a USB Xbox 360 controller, whatever you hold: Android loads its stock key layout for it, and games read the left and right sticks, both triggers, the D-pad, A/B/X/Y, the bumpers, Back, Start, Guide and the stick clicks. Jidr adds that controller with Android's own `hid` command over `adb shell`, which needs no root, and replays every button and stick change into it. Disconnecting (or Ctrl-C) removes it from the device. One controller per device; a second `gamepad connect` exits 4. The job also ends when the controller is switched off or unplugged, or the device stops. Rumble isn't sent back to the controller. Reading controllers works on macOS, Linux and Windows. On Windows only XInput (Xbox-compatible) controllers are seen and the Guide button isn't read; DualShock, DualSense and generic HID pads don't show up. On Linux the controller's `/dev/input/event*` device must be readable by your user, which desktop sessions grant to the logged-in user.

## Phones

Jidr also shows the Android phones plugged into this Mac with USB debugging on (Settings › Developer options), next to the emulators, with everything plain `adb` can do:

```bash
jidr phone list
jidr phone screenshot R5CT1234ABC
jidr phone install "Pixel 8" app-debug.apk     # by model when only one phone has it
jidr phone logcat R5CT1234ABC -f
jidr phone shell R5CT1234ABC                   # interactive adb shell
```

Every command takes the phone's adb serial, or its model when only one connected phone has it. A phone that hasn't accepted this Mac's RSA key is listed as `unauthorized` and every other command exits 3 with what to do: unlock the phone and tap Allow on the "Allow USB debugging?" prompt. Phones paired for wireless debugging show up too (`connection: wifi`). Root modes, snapshots, the sensor and network widgets and hibernate are emulator-only. Under the hood these are the `physical.*` protocol commands (`jidr call physical.list`).

## iOS simulators

On a Mac with full Xcode, `jidr sim` shows and drives the simulators in Xcode's own device set (D50):

```bash
jidr sim list                                   # booted ones first; JIDR says jidr, agent or lease
jidr sim lease --slim                           # a fresh, booted, slim simulator of your own; prints its UDID
jidr sim screenshot <udid> -o shot.png
jidr sim install <udid> build/MyApp.app         # a simulator build, or a zip of one
jidr sim launch <udid> com.example.app
jidr sim tap <udid> 600 1400                    # screenshot pixels; also swipe, text, key, rotate, tree
jidr sim open <udid>                            # show it in Simulator
jidr sim slim <udid>                            # turn off ~170 background services: ~1 GB instead of 4 (reboots it)
jidr sim unslim <udid>                          # turn them back on (reboots it)
jidr sim release <udid>                         # shut it down and delete it
```

Every command takes the UDID, or the name when only one simulator has it. `jidr sim lease` lasts 2 hours by default (`--ttl`); agents use the MCP tool `simulator_lease` instead, whose lease ends with their session. Jidr only erases or deletes simulators it created, unless you pass `--force`. Input (`tap`, `swipe`, `text`, `key`, `rotate`, `tree`) goes through Jidr's XCTest runner, which is built on this Mac the first time (a minute or two, once per Xcode version). There's also `runtimes`, `runtime-download`, `create`, `clone`, `boot`, `shutdown`, `apps`, `push`, `pull`, `log`, `open-url`, `location`, `route` (GPX or KML), `appearance`, `status-bar`, `privacy`, `notify` (push notifications), `pasteboard`, `add-media` and `trust-cert`; `jidr sim --help` lists them. Under the hood these are the `simulator.*` protocol commands.

**Slim simulators (D51).** A stock simulator runs about 180 background services (Siri, Spotlight, iCloud, widgets, photo analysis…) and uses about 4 GB of RAM. `jidr sim slim` turns off the ones an app test doesn't need, using simslim's list, so it uses about 1 GB and a 16 GB Mac runs several more. It runs one `launchctl disable` per service inside the simulator, reboots it and checks the result; a shut-down simulator is booted for it and shut down again (`--force` boots it past the RAM budget). The services stay off across reboots, which only iOS 18.5 and later do, so older runtimes are refused (exit 2). Everything `jidr sim` does still works slim; what doesn't is remote push from APNs, StoreKit, iCloud, Siri, Spotlight, Health, Home, Wallet and Apple Account sign-in (`jidr sim unslim` turns them back on). `--slim` on `create`, `clone` and `lease` does it in one step; a clone doesn't keep its source's slimming. `jidr sim list` and `details` show which are slim, and `jidr budget` shows each booted simulator's measured footprint.

## Licenses (D8)

Images and the emulator are downloaded from Google on your machine, after you accept their license. On a terminal, `jidr image install` shows each license and asks. Headless, `--accept-licenses` prints each license id and the SHA-256 of its text, then records your consent. Read the texts first with `jidr sdk licenses <package>`. When a license text changes, Jidr asks again.

## JSON output (`--json`)

Every command prints exactly one JSON line (`logcat -f` prints one per log line; `sync start` on a remote host adds an error line when the sync ends on the host after its first copy):

```json
{"jidr_json": 1, "ok": true, "result": …}
{"jidr_json": 1, "ok": false, "error": {"code": "not_found", "exit_code": 3, "message": "no device named \"x\"", "data": null}}
```

A command line `jidr` can't parse is one of these too when `--json` is among its arguments (before any `--`): `code` `usage`, exit 2, with the parser's message. `--help` and `--version` stay text.

`--fields name,status.state` turns on `--json` and keeps only those fields of `result`, or of each of its entries when it is a list. A dot goes into an object or a list (`devices.measured_mb`). A field that isn't there is `null`:

```console
$ jidr device list --fields name,status.state
{"jidr_json":1,"ok":true,"result":[{"name":"Phone","status":{"state":"running"}}]}
```

`jidr_json` is the envelope version; it changes only on breaking changes (see the changelog below). `result` is the protocol result of the underlying command (docs/control-protocol.md), except for `remote …` and `device list --all-hosts`, described under [Remote hosts](#remote-hosts). Commands that act on several devices (`device start|stop|delete`) return an array. A `device shell` or `phone shell` command that exits non-zero prints the error object with the `{stdout, stderr, exit_code}` in a `result` field beside `error`.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | OK |
| 1 | Unexpected error |
| 2 | Usage: bad arguments or params, unknown command, missing `--yes` |
| 3 | Not found (device, image, job…), or the device isn't running |
| 4 | Busy: another operation holds the device (`error.data.holder` is the job) |
| 5 | Boot timeout |
| 6 | SDK, emulator, download or license problem |
| 7 | Root failed |
| 8 | Daemon stale: a daemon of another version is running (use `--restart-stale`); on a remote host, a different protocol or a server without a command (upgrade the older side, `error.data.remote` is `true`) |
| 9 | Resource exhausted: starting would go past the host RAM budget (`error.data.devices` lists what uses it; see `jidr budget`) |

**Closed stdout.** When whatever reads stdout goes away (`jidr logcat Phone | head -1`), `jidr` stops writing without a message. It is not an error: the command still does its work and exits with its own code, so 0 when it succeeded. `logcat -f` and a device or phone shell end at their next output, with 0 (the shell command's own exit code is then not known). Messages to a closed stderr (`2>&1 | head`) are dropped the same way. Any other failure to write stdout (a full disk) is reported on stderr and is not exit 0, except for `--help` and `--version`. An interactive shell on this machine is adb's own: it ends as adb does.

## Environment

| Variable | Effect |
|---|---|
| `JIDR_HOME` | Put all Jidr data under this directory (tests, portable setups) |
| `JIDR_LOG` | Daemon log filter, e.g. `debug` |
| `JIDR_DAEMON_BIN` | The `jidr` binary used to auto-start the daemon. `jidr daemon dial` ignores it in an ssh session and starts its own `jidr`, which then gets no `JIDR_*` but `JIDR_HOME` (see [remote.md](remote.md#the-authorized_keys-line)) |
| `JIDR_LAUNCHCTL` | The `launchctl` program `server install` and `uninstall` and `daemon dial` run on a Mac with the `ly.jidr.daemon` LaunchAgent, and the daemon runs to find its GUI session for `daemon.status` (tests point it at a fake). Ignored by `daemon dial` in an ssh session |
| `JIDR_SYSTEMCTL`, `JIDR_LOGINCTL` | The `systemctl` and `loginctl` programs `server install` and `uninstall` run on Linux (tests point them at fakes) |
| `JIDR_FDESETUP`, `JIDR_DEFAULTS`, `JIDR_ID`, `JIDR_KVM_DEVICE` | The probes behind `server install`'s warnings: `fdesetup status` (FileVault) and `defaults read /Library/Preferences/com.apple.loginwindow autoLoginUser` (automatic login) on a Mac, `id -nG` (the `kvm` group) and the permissions of `/dev/kvm` (`JIDR_KVM_DEVICE`) on Linux. A probe that can't run gives no warning, except that automatic login counts as off |
| `JIDR_SERVER_OS` | `linux` or `macos`: set up for that service manager instead of this machine's (anything else, `windows` included, is a usage error). For tests |
| `JIDR_SDK_REPO` | SDK repository mirror (default Google's) |
| `JIDR_RESTART_STALE` | Same as `--restart-stale` |
| `JIDR_HOST` | Same as `--host`: the saved remote host commands run on ([Remote hosts](#remote-hosts)) |
| `JIDR_SSH` | The `ssh` program used to reach remote hosts (default `ssh`; tests point it at a fake) |

## Changelog

| `jidr_json` | Change |
|---|---|
| 1 | Initial format. |
