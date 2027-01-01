# Remote hosts

Remote hosts are in **beta**: they work from the CLI, the app and AI agents, but the app can't show a remote device's screen yet ([#140](https://github.com/jidr-dev/jidr/issues/140)), and the commands can still change. [What doesn't work yet](#what-doesnt-work-yet) has the full list.

Jidr can run its devices on another Mac or Linux machine and drive them from this one over `ssh` (D53). This guide covers how it fits together, setting up a server, adding it on your laptop, using it from the CLI and from an AI agent, and what doesn't work yet. The full list of options is in [cli.md](cli.md#remote-hosts) and [mcp.md](mcp.md#remote-hosts); this page doesn't repeat it.

## How it works

```
laptop: jidr (CLI), the app or jidr mcp  --ssh-->  server: jidr daemon dial  -->  jidr daemon --server  -->  emulators, simulators
```

The server runs one Jidr daemon that owns its devices. Your laptop never talks to a port on the server: the CLI, the app and `jidr mcp` start `ssh <host> jidr daemon dial`, which bridges the SSH session to the daemon's socket, and the same JSON-RPC protocol the local CLI uses runs over it. Authentication is your own `ssh` key; nothing listens for strangers. (A server can also listen for paired clients over TLS instead: see [Without SSH](#without-ssh-the-tls-listener).) A remote connection is confined to the server's transfers folder, and files named on the command line (an APK, a screenshot path) are copied for you. The Jidr app lists saved hosts and their devices too (see [In the app](#in-the-app)).

## Prerequisites

- A server: a Linux machine with KVM, or a Mac, with `jidr` installed and set up as below. Android emulators need a hypervisor; iOS simulators need a Mac with Xcode.
- A client: your Mac, Linux or Windows machine with `jidr` and a working `ssh`. Windows clients' tests run on Linux and macOS only (see [What doesn't work yet](#what-doesnt-work-yet)).
- `ssh` access from the client to the server with a key (it never asks for a password), and `jidr` on the server's non-interactive `PATH`.
- Both sides on the same release, or close to it; a mismatch fails with a message that says which side to upgrade.

## Setting up a server

A server is a Mac or a Linux machine where `jidr daemon --server` keeps running, so a client can reach it over `ssh` at any time. `jidr server install` sets that up for the current user and never asks for root:

```bash
jidr server install     # write the service, start it now and at every login or boot
jidr server status      # check it (see below)
jidr server uninstall   # stop it and remove the service file
```

The service runs the absolute path of the `jidr` you ran `install` with, so install from the copy you want to keep. If that copy moves, or you upgrade to one at another path, run `jidr server install` again: it rewrites the file and restarts the service. Run again with nothing changed, it says the server is already installed and does nothing. `install` and `uninstall` act on this machine only; they refuse `--host`. Windows can't be a server (`jidr server install` is a usage error there).

### Linux

`install` writes the systemd user unit `~/.config/systemd/user/jidr.service`, runs `systemctl --user enable --now jidr.service` and `loginctl enable-linger`, so the daemon runs at boot without anyone logged in. It warns when your user isn't in the `kvm` group (and `/dev/kvm` isn't open to everyone); add it (`sudo usermod -aG kvm $USER`), then restart your user manager (`sudo systemctl restart user@$(id -u).service`) or reboot, since emulators need KVM. Logging out and in again isn't enough: lingering keeps the manager, and so the service, running with the groups it started with. `uninstall` disables the unit and removes the file; it leaves lingering on, because other services of yours may use it (`loginctl disable-linger` turns it off). `jidr uninstall` runs it first when the unit exists.

The unit has `Restart=on-failure` and `KillMode=process`: a crash restarts the daemon after 5 s, `jidr daemon stop` (a clean exit) leaves it stopped until the next boot or `systemctl --user start jidr`, and stopping the service doesn't kill running emulators, which outlive the daemon (D4). If the daemon crashes or is stopped with `jidr daemon stop`, the emulators keep running; the next daemon adopts them.

Gate 0a (2026-12-07) ran on an AWS `m8i.2xlarge` in `eu-central-1` (Ubuntu 24.04, 8 vCPU, KVM inside the EC2 VM, so nested virtualization): the daemon answered over `ssh <host> jidr daemon dial`, and an API 33 `google_apis` `x86_64` emulator booted under `-gpu swiftshader` in 39 s. That run used a debug build linked into `/usr/local/bin` and the daemon `dial` started itself, not the `jidr.service` unit. Not checked yet: that the unit starts at boot with lingering on, and the Linux release tarball.

**`jidr` on the ssh `PATH`.** A non-interactive `ssh <host> jidr daemon dial` uses the server's default `PATH`, not your shell's. On Ubuntu `/usr/local/bin` is on it (gate 0a used it); `~/.local/bin` and `~/.cargo/bin` were not checked. If `jidr` lives elsewhere, `jidr server install` warns and `jidr remote add` fails with `no_jidr`. Either add the folder in `~/.bashrc` (above the early return that Debian's default file has for non-interactive shells), or put the absolute path in the key's forced command (see [the `authorized_keys` line](#the-authorized_keys-line)).

### macOS

`install` writes the LaunchAgent `~/Library/LaunchAgents/ly.jidr.daemon.plist` (`RunAtLoad` and `KeepAlive` with `SuccessfulExit` false, so launchd starts the daemon when you log in and restarts it after a crash, but not after `jidr daemon stop`, which exits cleanly; `AbandonProcessGroup`, so emulators keep running when the agent is unloaded; `ProcessType` `Interactive`, so launchd doesn't throttle the daemon's CPU and I/O) and loads it with `launchctl bootstrap gui/<uid>`, where `<uid>` is the owner of your home directory. An agent belongs to a user's GUI session: the iOS simulator and its input runner are meant to be started from that session. `uninstall` runs `launchctl bootout` and removes the plist; `jidr uninstall` runs it first when the plist exists. When `install` replaces a running agent it retries `launchctl bootstrap` a few times, since launchd can still be unloading the old one.

You need the agent when nobody is logged in: it starts the daemon at login and keeps it alive. Gate 0a (2026-12-07, an M1 Pro MacBook over `ssh localhost`, Xcode 27.1, iOS 26.1 simulator) found that a daemon started from a bare SSH session, with no LaunchAgent, also booted simulators and tapped while its owner was logged in at the console: the simulator service runs in the owner's GUI session and any session of the same user reaches it. With the agent, `dial` kickstarted `ly.jidr.daemon`, a simulator was created and booted in 98 s, and taps worked. That run used a hand-made plist, not `jidr server install`. **The same with nobody logged in is untested** (gate 0b, an EC2 Mac; GAPS N10).

**`jidr` on the ssh `PATH`.** Over a non-interactive `ssh`, macOS's `PATH` is `/usr/bin:/bin:/usr/sbin:/sbin`, so Homebrew's `/opt/homebrew/bin/jidr` is not found by `ssh <host> jidr daemon dial` (`jidr remote add` fails with `no_jidr`). `jidr server install` warns when the folder of the `jidr` it installs isn't on that `PATH`. Either add it in `~/.zshenv` (`export PATH="/opt/homebrew/bin:$PATH"`), or put the absolute path in the key's forced command (see [the `authorized_keys` line](#the-authorized_keys-line)).

Two Mac settings decide whether the server comes back by itself after a restart, and `install` warns about each:

- **FileVault.** With FileVault on, the Mac waits for a password at the console after a restart before anything else starts, `ssh` included. A server nobody sits at needs FileVault off. Jidr can't turn it off for you.
- **Automatic login.** The agent loads into a GUI session, so a user has to be logged in. Turn on automatic login (System Settings > Users & Groups) for the account that runs the server; it can't be turned on while FileVault is on.

`jidr server status` shows `Warning:` when the daemon has no GUI session.

This setup is **not checked yet** on a Mac with nobody logged in, with `-gpu host` and no display, or on an EC2 Mac (gate 0b, GAPS N10): the steps above follow how launchd and the simulator tools are documented to work, not a run on such a machine.

### How `install` and `dial` work together

Clients reach the server by running `jidr daemon dial` over `ssh`. When a daemon is already running, `dial` connects to it. When none is, it starts one:

- **On a Mac with the LaunchAgent installed**, `dial` asks launchd (`launchctl kickstart gui/<uid>/ly.jidr.daemon`) instead of starting a daemon of its own, so the daemon is the agent's and lives in the GUI session. If launchd refuses, for instance because nobody is logged in so the agent isn't loaded, `dial` prints a warning with launchctl's message on stderr and starts an ordinary detached daemon, as on a Mac without the agent, so the server can still be reached. That daemon is outside the GUI session, so iOS simulators may not work (untested with nobody logged in, see [macOS](#macos)), and it isn't in server mode. If you log in while it runs, the agent's daemon finds the socket taken and exits, and launchd tries it again about every 10 seconds until the detached daemon exits (after 10 idle minutes: no running devices, connected clients, jobs or leases) and the agent's takes over. To switch at once, run `jidr daemon stop` on the Mac: running devices stay up and the agent's daemon adopts them.
- **On a Mac without the agent, and on Linux**, `dial` starts an ordinary detached daemon, which is not in server mode and exits when idle. With the Linux service installed and running, `dial` finds the daemon systemd keeps; if `jidr server status` says the daemon isn't in server mode, check `systemctl --user status jidr.service`.

### The `authorized_keys` line

Give each client a key that can only run `jidr daemon dial`. In the server user's `~/.ssh/authorized_keys`:

```
command="/opt/homebrew/bin/jidr daemon dial",restrict ssh-ed25519 AAAA… me@laptop
```

Use the absolute path of the `jidr` the service runs (here a Homebrew install on a Mac; `/usr/local/bin/jidr` on Linux). `restrict` turns off port, agent and X11 forwarding, a pty and `~/.ssh/rc`; `command=` makes every login run the bridge whatever the client asks for. The absolute path also avoids the ssh `PATH` problem above: over a non-interactive `ssh`, macOS's `PATH` is `/usr/bin:/bin:/usr/sbin:/sbin` and doesn't include `/opt/homebrew/bin`. The server confines a remote connection to its transfers folder, and this key is what makes that confinement hold: a full login could run `jidr` on the server without it.

Don't let a client's environment through either: leave `JIDR_*` (and anything wider) out of sshd's `AcceptEnv`, and keep `PermitUserEnvironment` off. `jidr daemon dial` guards against it anyway: in an ssh session (`SSH_CONNECTION` or `SSH_CLIENT` set) it ignores the `JIDR_*` overrides that name a program (`JIDR_DAEMON_BIN`, `JIDR_LAUNCHCTL`), starts the daemon from its own `jidr`, and passes that daemon no `JIDR_*` variable but `JIDR_HOME`. A variable can't tell where it came from, so an override set in the `command=` itself is ignored the same way; `JIDR_HOME` there still works.

### Tailscale, not open ports

Don't put `ssh` on the public internet for this. Put the server and your clients on a [Tailscale](https://tailscale.com) network (or another VPN) and save the host by its tailnet name: `jidr remote add mini ssh://me@mini`. Nothing then listens for strangers, and you don't forward any port.

### Confinement is not a boundary on a Mac server with Xcode

On a Mac server that has Xcode, confinement isn't a boundary. A simulator app runs as a host process under the service account, so whoever can install one (`simulator.install`) and launch it (`simulator.launch`) can read the server's files. Jidr doesn't refuse those commands on a confined connection. Give a key to a client only if you would let it run code as the server's user.

## Checking a server: `jidr server status`

Run it on the server, or from your own machine with `--host`:

```bash
jidr server status               # this machine
jidr --host mini server status   # the saved host "mini"
jidr --json server status
```

It reports what a server needs, from the daemon that answers:

- **Daemon**: its version, pid, uptime and operating system.
- **Server mode**: whether the daemon was started with `jidr daemon --server`. Without it the daemon exits when idle, so a remote client finds it gone.
- **Hypervisor**: KVM on Linux (HVF on a Mac), and why it isn't usable when it isn't (for example, the user isn't in the `kvm` group).
- **Xcode** (Mac only): whether Xcode's simulator tools answer.
- **Android SDK and images**: the SDK the daemon uses, its emulator version and the installed system images.
- **RAM budget**: what running devices use of the budget.
- **Remote connections**: the open connections that arrived over `ssh` (`jidr daemon dial`).
- **Transfers folder**: how much of the `transfers_max_mb` cap the files uploaded by remote clients use.
- **GUI session** (Mac only): whether the daemon's user has a GUI session. Simulators are expected to need one, and emulators probably do too, so a Mac server needs a logged-in user (or automatic login). Gate 0a never tested a Mac with nobody logged in (gate 0b, GAPS N10), so that need is untested. The check runs `launchctl print gui/<uid>` (the program in `JIDR_LAUNCHCTL`, if set).

Anything that would stop remote use is listed as a `Warning:` line (and in `warnings` with `--json`). The command works whether or not a daemon was running: it starts one as every command does, but a daemon it starts is not in server mode, so on a server check the one the service manager keeps running.

## Adding a server on your laptop

On the server, run `jidr server install` and check it (`jidr server status`). Then give your laptop's key the `authorized_keys` line from above, and on the laptop:

```bash
jidr remote add mini ssh://me@mini          # checks ssh, jidr and the protocol, then saves it
jidr remote ls                              # the saved hosts
jidr remote test mini                       # version, devices and RAM budget
jidr remote rm mini                         # forget it (nothing changes on the server)
```

`remote add` saves the host in `hosts.json` in Jidr's data folder, and removes it again if the check fails. The names `any` and `local` are reserved and refused. The error names the cause: an untrusted host key (connect once with plain `ssh` to accept it), a refused key, a server without `jidr` on its `PATH`, or an unreachable host. The URL form is `ssh://[user@]host[:port]`; host names and the exact rules are in [cli.md](cli.md#remote-hosts).

## Using a server from the CLI

Put `--host` before any command, or write a device as `host/device`:

```bash
jidr --host mini server status                   # is the server ready
jidr --host mini image list --installed          # the images on the server
jidr --host mini device create Pixel --image 35  # create a device there
jidr --host mini device start Pixel              # boot it and wait
jidr --host mini install Pixel app.apk           # app.apk is uploaded, installed, then the copy is deleted
jidr input tap mini/Pixel 540 1200               # host/device picks the host
jidr --host mini screenshot Pixel -o shot.png    # taken on the server, saved here
jidr --host mini pull Pixel /sdcard/Download/report.txt ./report.txt
jidr device list --all-hosts                     # this machine and every saved host
JIDR_HOST=mini jidr device list                  # every command of this shell goes to mini
```

On a Mac server, iOS simulators work the same way:

```bash
jidr --host mini sim list
jidr --host mini sim screenshot <udid> -o shot.png
```

To use the adb on your laptop (Android Studio, `adb install`, `adb logcat`) with an emulator on the server, forward its adb port and leave the command running:

```bash
jidr remote adb mini/Pixel                       # mini/Pixel is at 127.0.0.1:50123 (adb -s 127.0.0.1:50123 …), connected with /opt/homebrew/bin/adb
adb -s 127.0.0.1:50123 logcat                    # from another terminal
```

It listens on `127.0.0.1` only, on a free port outside 5555-5585 unless you give `--port`, and runs `adb connect` for you when it finds an adb: the first one on your `PATH` that runs, then Jidr's SDK's, then Android Studio's. The `PATH` comes first because that is the adb you type next: a different version would restart the adb server and drop the connection. The output names the adb it used. Ctrl-C disconnects and stops the forward. Without an adb it prints the `adb connect` line to run.

Files you name move for you: an input file is uploaded and removed after the command, and an output file is downloaded to the path you gave. Which commands do this, and the limits (a file is sent again each time; a folder is refused except for `sim install`), are in [cli.md](cli.md#remote-hosts).

### Several clients on one server

A synced folder (`jidr --host mini sync start …`) belongs to the client that started it. After a dropped connection only that client can start it again in place of the old one (keeping the server's copy), and only on the same device; any other client gets an error that names nobody, and the sync runs on. The server knows a client the same way on each of its connections: a TLS client by its key, an `ssh` client by its address as `ssh` reports it. Every `ssh` key logs in as the same user on the server, and the server can't see which key was used, so `ssh` clients behind one address count as one client, and a laptop that reconnects from another address can't take its sync back: stop the old one (`jidr --host mini sync list`, then `sync stop <id>`) and start again.

A plain upload (an input file, `transfer.upload`) isn't tied to a client: it is named by its content's hash, a client that sends the same bytes resumes or reuses it (even after the server's daemon restarts), and its hash is checked before it is used, so another client can't change what you uploaded.

## Using a server from an AI agent

`jidr mcp` serves this machine and every saved host: an agent passes `mini/<device>` (a device name, a phone's serial or a simulator's UDID) to `screenshot`, `tap`, `ui_dump` and the other device tools, and MCP connects to `mini` the first time a call names it. So an agent that runs `jidr mcp` can reach every host in your `hosts.json`. A host you add while it runs works without a restart. `jidr mcp --host mini` serves the server's devices alone: add it to Claude Code with `claude mcp add jidr-mini -- jidr mcp --host mini`. `pool_get {base, host: "mini"}` and `simulator_lease {host: "mini"}` lease a device on `mini` and return its `device_ref` (`mini/<name>`) for the other tools; leases on a host survive a dropped connection either way. Screenshots come back inline either way. The routing, file handling and lease rules are in [mcp.md](mcp.md#remote-hosts).

An agent doesn't have to pick the host. `hosts_list` shows this machine and every saved host with its connection, OS, Jidr version and free RAM budget (a host that doesn't answer in 10 s has an `error`). `pool_get {base, host: "any"}` asks every host at once for its budget and its bases and leases on the one that has the base and the most free room (`simulator_lease {host: "any"}`: the Mac with the most free room); a host that can't be reached is skipped. Its result's `placed` says where it went and what every host said, and if that host filled up meanwhile, or its connection failed before the lease was asked for, the next one that fits is tried once. The ranking is in [mcp.md](mcp.md#placement-host-any).

## In the app

The Jidr app connects to every saved host in the background when it starts, and the sidebar shows one section per host under its name, state and RAM budget ("mac-mini · connected · 3 of 12 GB"), this machine first. With no saved host the sidebar looks as it always did.

**Settings › Hosts** (also in the command palette as "Remote hosts", and behind the "Open Settings" link of a host that needs attention) manages the same `hosts.json` as `jidr remote`:

- **Add host…** takes a name and an address. `user@host` (made `ssh://user@host`) or `ssh://user@host:port` is saved at once. `jidr://host:port` asks for the pairing token from `jidr server pair` on the server and pairs first (see [Pairing a client](#pairing-a-client)); nothing is saved if pairing fails. The token field is masked, and the app neither keeps nor logs the token. Names follow the CLI's rules (`any` and `local` are reserved), and a refused name or address shows the CLI's error. Then the app starts the host's connection and tests it. Unlike `jidr remote add`, a host whose first test fails stays saved, so you can fix the cause and press Test again, or remove it.
- Each host shows its URL, its state (connecting, connected, unreachable, or needs attention) and its last test: Jidr version, protocol, devices and RAM budget, or the error. An error with a known fix says it: an unknown host key (run `ssh <host>` once in a terminal to accept it), `jidr` not on the server's non-interactive `PATH`, or a server that no longer trusts this machine (`not_paired`: pair again with a new token).
- **Test** runs the same check as `jidr remote test`; a host that was unreachable or needed attention and now answers is connected again at once.
- **Remove** asks first, then stops the host's connection, removes it from `hosts.json` and closes its devices' tabs. Nothing changes on the server.

The page reads `hosts.json` again each time it opens, so hosts added or removed with `jidr remote` show up (and are connected or dropped) without restarting the app.

**A saved host's devices** are driven through the host's connection, like this machine's: start, stop, hibernate, edit, snapshots, root, the widget panels, a phone's keys, taps and tools, and a simulator's boot, shutdown, slim and delete all run on the host. A device's tab opens with its toolbar, widget panels and logcat (followed over a second connection to the host), and a placeholder where the screen goes: "This device runs on mini. Its screen comes in a later version." A phone's and a simulator's views show the same placeholder in place of their preview. Files move for you, as with `--host`: an APK, a file to push, a GPX route or a certificate you pick is uploaded first; a file you pull is saved where you chose on this machine; screenshots and recordings are saved on this machine, in `~/Pictures/Jidr` and `~/Movies/Jidr` (`~/Videos/Jidr` off macOS).

A few things only work with this machine's devices. On a saved host they are hidden, and an ⓘ mark in their place says why on hover:

- **New devices and bases.** A host's section has no "+", and its devices have no "Save as base…": run `jidr --host mini device create …` or `jidr --host mini base create …` in a terminal. The New device sheet, and the image downloads it starts (with their SDK licence prompt), make devices on this machine only.
- **Clipboard sharing**, which talks to the emulator directly.
- **A phone's Logcat and Shell**, which open a terminal with this machine's `adb`: run `jidr phone logcat mini/<serial>` or `jidr phone shell mini/<serial> <command>` instead (`phone shell` without a command needs a macOS or Linux client).
- **Open in Simulator**, which opens this machine's Simulator app.

A folder synced from the widget panel needs a device on this machine too: on a saved host's device the host answers that `file.sync.start` is not available on remote hosts yet. Use `jidr --host mini sync start …` (see [Synced folders](#what-doesnt-work-yet)).

## Without SSH: the TLS listener

A server can also take clients directly, without `ssh` accounts or `authorized_keys` lines (D57). The server's daemon listens on a TCP address you choose, over TLS 1.3, and only accepts clients you have paired with a one-time token. Once a client is paired, everything above works the same way: `--host`, `host/device`, file moves, `jidr remote adb`, the shells and `jidr mcp --host`.

```
laptop: jidr (CLI) or jidr mcp  --TLS-->  server: jidr daemon --server (listening on 100.64.0.5:7444)  -->  emulators, simulators
```

### Setting it up

The listener runs in a server daemon (`jidr server install`, above) on Linux or macOS; Windows can't be a server. It is off until you name an address. Use the server's Tailscale (or other VPN) address, so only machines on your tailnet can reach the port:

```bash
tailscale ip -4                              # 100.64.0.5, say
jidr server listen --addr 100.64.0.5         # port 7444 unless you give one: 100.64.0.5:7444
jidr server listen                           # is it on, where, and the server key's pin
jidr server status                           # also shows the listener and how many clients are paired
jidr server listen --off                     # stop accepting; open connections stay until they close
```

The address is saved, so the listener comes back when the daemon restarts (with port 0, the port it picked is saved). The server's key is made the first time (`tls/server.key` in Jidr's data folder, mode 0600). `0.0.0.0` and `::` (every interface) work but print a warning; never forward the port to the internet. `listen`, `pair` and `clients` act on the server you run them on and refuse `--host`.

A host firewall can drop the port while `jidr server listen` says it listens; clients then get `unreachable` or a handshake timeout. Let it in on the VPN interface only:

- Fedora or RHEL (`firewalld`): `sudo firewall-cmd --permanent --zone=<the tailscale0 interface's zone> --add-port=7444/tcp`, then `sudo firewall-cmd --reload`.
- Ubuntu with `ufw` on: `sudo ufw allow in on tailscale0 to any port 7444 proto tcp`.
- macOS with the Application Firewall on: allow `jidr` under System Settings > Network > Firewall > Options. A server nobody is logged in to never shows the prompt, so add it by hand.

### Pairing a client

On the server, make a token:

```bash
jidr server pair --name laptop
# On the client, run:
#
#   jidr remote add mini jidr://100.64.0.5:7444 --pair jidr-pair-1.<64 hex>.<32 hex>
#
# The token works once, until 2026-12-08T12:10:00Z. …
```

Run the printed line on the client. It connects to the address, checks that the server's key is the one the token names (so a machine in the middle can't pose as the server), sends the token's secret, saves the host with the server key's pin, and then runs the same check as `jidr remote test`. The token works once and expires after 10 minutes (`--ttl 30m`, at most an hour). If the listener is on `0.0.0.0`, give `--address` the address clients dial. `--name` names the client on the server; without it the client's `--as <name>` is used, else `client-<8 hex of its key>`. The name `mini` in the printed line is only the server's own host name: pick any name for the host on the client.

The client's key is made on first use (`tls/client.key` in its data folder, mode 0600 on Linux and macOS; on Windows it relies on your user profile folder's permissions and isn't checked), one per install, and used for every `jidr://` host. Then:

```bash
jidr remote ls                               # TRANSPORT tls
jidr --host mini device list
jidr remote test mini                        # mini: tls ok, jidr …
```

### Listing and removing clients

```bash
jidr server clients                          # name, key, paired, last seen, connected
jidr server clients rm laptop                # unpair it and close its connections now
```

A removed client's next command fails with "this client's key is not paired with the server" (exit 2). To pair it again, make a new token, and on the client `jidr remote rm mini` and `jidr remote add … --pair <token>`. If you only removed the host on the client (or a pairing's check failed before the host was saved), the server still trusts its key: `remote add … --pair <token>` with a new token adds the host again, the client keeps its name on the server, and the token is spent as a pairing would spend it, so nobody else can pair with it.

### What a paired client may do

Exactly what an `ssh` client with the `authorized_keys` line above may do. Its connection is remote: paths are confined to the server's transfers folder (unless the server's `remote_paths` is `trusted`), and `daemon.shutdown`, the remote-path settings and every `server.*` command are refused, so a client can't pair others, list or remove clients, or move the listener. Those need the server itself. So does the server's webcam: `camera.set` with `webcam0` or `webcam1` is refused on every remote connection, `ssh` included. To give a device the webcam, run `jidr call camera.set '{"device":"Pixel","back":"webcam0"}'` on the server; the device keeps it from its next start. The same caveat applies: [confinement is not a boundary](#confinement-is-not-a-boundary-on-a-mac-server-with-xcode) on a Mac server with Xcode, so pair only machines you would let run code as the server's user.

### Threat model, in short

- **Who can connect:** anyone who reaches the port can start a TLS handshake, but only a paired key gets further; an unknown key may only try a token. There is no unauthenticated mode, not even on a LAN.
- **Pairing:** the token holds the server key's hash and a 128-bit secret, so the client checks the server before it sends the secret, and the secret can't be guessed. A leaked token works once and for at most an hour; `jidr server clients` shows every pairing.
- **A lost laptop:** `jidr server clients rm <name>` removes its key and closes its connections at once.
- **An agent on the server:** `jidr mcp` refuses every `server.*` command without `--allow-destructive`, so a local agent can't open the listener or mint tokens.
- **Before pairing:** at most 8 handshakes at once, each with 10 s to finish; at most 8 unpaired connections, each with 10 s to pair, lines of at most 4 KiB and one answer before it is closed (a ninth is closed at once, so they can't keep paired clients out); at most 8 tokens wait at once.
- **Key files:** both keys are mode 0600 in Jidr's data folder (a Windows client's key relies on the user profile folder's permissions instead) and are not encrypted: anyone who can read them can already run `jidr` as that user.
- **Not covered:** someone who already runs code as the server's user (they have the daemon's socket), and floods of connections (use a VPN address).

The protocol details are under "TLS listener" in [control-protocol.md](control-protocol.md).

## What doesn't work yet

What is not there yet:

- **No remote player in the app yet.** The app lists saved hosts and their devices and drives them through the host ([In the app](#in-the-app)), but shows a placeholder where a remote device's, phone's or simulator's screen goes (phase 2, [#140](https://github.com/jidr-dev/jidr/issues/140)). The daemon already streams a device's screen (an emulator, a USB phone or, on a Mac, an iOS simulator) as JPEG frames over a `stream.open` connection (`kind: "screen"`, see [Screen streams](control-protocol.md#screen-streams)); the app will use it. Until then the app hides what needs this machine (new devices and bases, clipboard sharing, a phone's Logcat and Shell, Open in Simulator) on a saved host, and the widget panel's synced folders work only with this machine's devices (a host answers that `file.sync.start` is not available on remote hosts yet): use `jidr --host mini sync start …`. The Windows app (installed from the MSI) connects to hosts the same way, but those connections are untested: no CI job connects a Windows client to a host.
- **Interactive shells need a macOS or Linux client.** `jidr phone shell mini/<serial>` without a command opens a shell on the phone through a stream (raw terminal, window resizes, the shell's exit code); on a Windows client it is a usage error (exit 2), give it a command. `jidr device shell mini/<name>` (an emulator) works the same way through a `shell` stream; with a command (`jidr device shell mini/<name> echo hi`) it runs with no PTY and no stdin, like `phone shell … <command…>`, on every client. Neither interactive form runs inside `jidr shell`.
- **Synced folders run in the foreground.** `jidr --host mini sync start Pixel ./dist` keeps running while it syncs and Ctrl-C stops it (a second Ctrl-C, or 10 seconds without an answer, quits at once; the server ends the sync when the connection closes); there is no `--no-wait`, and the sync ends when the connection is gone for good. After a dropped connection the sync starts again and keeps the server's copy, so files you deleted meanwhile are deleted on the device too. The server takes only names Windows could hold too: a name with `:`, `\`, `"<>|?*` or a control character, one ending in `.` or a space, or a Windows device name (`CON`, `NUL`, `AUX`, `COM1`, `LPT1`…, with any extension, so `aux.c` too) isn't synced (each change prints "Couldn't sync …"), though a local sync takes it. See [cli.md](cli.md#remote-hosts).
- **adb forwarding is for emulators.** `jidr remote adb` reaches a running emulator's adb port, not its console or gRPC ports, and not a USB phone (use `jidr phone shell` for a phone).
- **Placement is MCP's only.** `host: "any"` places `pool_get` and `simulator_lease` leases; the CLI has no `--host any` and the app doesn't place yet. Persistent devices (`device.create`, `device.start`) go where you name them, and there is no budget shared across hosts: two agents placing at once can pick the same host, where `pool.get` waits for room.
- **Folders.** Pulling a folder from a device is not supported on a host, and `push` of a folder is refused.
- **Windows clients are supported, but only partly tested:** CI on Windows runs the `jidr remote` and `--host` tests through a fake `ssh`, and a `jidr://` client against a small test server. Synced folders, streams, pairing and multi-host MCP with a host that answers are tested on Linux and macOS only, and no CI job connects a Windows client to a real server. Over `ssh` they have no connection sharing. Windows can't be a server.
- **The TLS listener has no key rotation.** A server key can't be replaced without pairing every client again, and client keys don't expire (see [Without SSH](#without-ssh-the-tls-listener)).
- **Events published while a connection was down are lost**, and a recording does not survive a lost connection. A call in flight when the link drops fails with "connection to <host> was lost".
- **Local-only commands.** `doctor`, `uninstall`, `server install|uninstall|listen|pair|clients` and `daemon run|stop` act on the machine you run them on and refuse `--host`.

The server's confinement also isn't a boundary on a Mac with Xcode (see above).

## Measuring a screen stream

Gate 0b measures screen streams before the desktop app plays remote screens (#140). The probe is an example in `jidr-client`, built from a checkout and not installed:

```bash
cargo run -p jidr-client --example screen_probe -- --host mini --device Pixel --size 400
cargo run -p jidr-client --example screen_probe -- --host mini --device Pixel --size 800 --seconds 30
```

`--host` is a host from `jidr remote list`; leave it out to measure the local daemon (the baseline without a link). `--target` is `emulator` (the default), `physical` (a phone's serial) or `simulator` (a UDID). `--size` (400 or 800) is the longest side of the frames asked for, and `--seconds` (default 30) how long the stream is held: scroll an app on the device meanwhile. The probe acks each frame as it arrives, as a player does once it has shown one, then prints one JSON line, like this one (made-up figures):

```json
{"host":"mini","target":"emulator","device":"Pixel","size":400,"codec":"jpeg","device_size":[1080,2400],"frame_size":[180,400],"seconds":30.0,"frames":720,"fps":24.0,"mbit_s":4.2,"frame_bytes":{"min":14012.0,"median":21730.0,"max":30544.0},"jitter_ms":{"median":2.1,"p95":9.8,"max":31.0},"rtt_ms":0.6,"closed":null}
```

- `fps` and `mbit_s` are over the whole hold; `mbit_s` counts the frames as sent (framing, prefix and JPEG).
- `frame_bytes` are the JPEGs' sizes.
- `jitter_ms` is each frame's arrival minus its capture time (`captured_ms`), both relative to the first frame.
- `rtt_ms` is the median of 5 `daemon.status` calls, the link's round trip.
- `closed` is the stream's close when it ended before the time was up.

The gate passes at 20 fps or more at 400 px within 15 Mbit/s. A server older than screen streams answers `daemon_stale` ("needs jidr 0.12.0"), and only when it refuses the way such a server does (no `stream.open`, or `codecs` an unknown field). A server built from a checkout before v0.12.0 still says 0.11.0, but its other refusals, such as `not_found` for a mistyped `--device` or a stopped emulator, come back as they are. An emulator's screen that doesn't change sends no frames, so keep the app scrolling for the whole hold.

## What gate 0a measured

Gate 0a (2026-12-07) is a hands-on check of this design on two real servers, using the merged code (`jidr 0.11.0`, debug builds). Every figure below is from that run.

- **Linux server:** an AWS `m8i.2xlarge` (`eu-central-1`, 8 vCPU, 30.8 GB, Ubuntu 24.04), API 33 `google_apis` `x86_64`, `-gpu swiftshader`, 1080x2400. The box runs KVM inside an EC2 VM (nested virtualization) and renders in software, so its boot and CPU figures are an **upper bound**: bare metal or a machine with a GPU should do better.
- **Mac server:** an M1 Pro MacBook (16 GB, Apple Silicon), reached over `ssh localhost`, Xcode 27.1, an API 35 `google_apis` `arm64-v8a` emulator (`-gpu host`) and an iPhone 17 Pro simulator on iOS 26.1.
- **Client:** the same MacBook, to the Linux box over the internet (about 55 to 60 ms per round trip).

### Emulator boot

| Server | Result |
|---|---|
| Linux box | first cold boot 39 s (`device start`, `-gpu swiftshader`) |
| Mac | `device start` 32 s |

### Per-call overhead

Measured with a small probe that sent 100 to 200 `daemon.status` calls over `ssh` with `ControlMaster`, against the same calls on the daemon's socket.

| Path | Extra time per call |
|---|---|
| loopback `ssh` on the Linux box | +0.17 ms |
| `ssh localhost` on the Mac | +0.5 ms |
| laptop to the AWS box | about 60 ms per call, about one round trip |

Connecting to the AWS box took 1.04 s with a new `ControlMaster` and 230 to 270 ms with a warm one. `jidr --host box device list` took 1.36 s cold and 0.38 to 0.45 s warm.

### Upload speed

100 MB of random bytes, sent in 1 MiB base64 chunks.

| Path | Upload | Download |
|---|---|---|
| over `ssh` on the Linux box (loopback, the stand-in for a LAN) | 30.6 MB/s | 31.9 MB/s |
| over `ssh localhost` on the Mac | 14.2 MB/s | 15.5 MB/s |
| laptop to the AWS box, `jidr --host box push` | 1.10 MB/s | |
| laptop to the AWS box, `jidr --host box pull` | | 3.3 MB/s |

Over the internet an upload runs at about half the raw `ssh` rate (2.1 MB/s with `cat`): base64 adds a third, and in the version measured each 1 MiB chunk waited one round trip for its answer before the next was sent. Since [#180](https://github.com/jidr-dev/jidr/issues/180) up to three chunks are in flight when both sides have the change (not measured again yet); base64 still caps an upload at about three quarters of the raw rate. On a fast local link neither matters. Pulled files were byte-identical.

### Simulators (Mac)

- **From the LaunchAgent:** with a hand-made plist, the first `dial` ran `launchctl kickstart gui/<uid>/ly.jidr.daemon` and launchd started the daemon. `sim create ... --boot` took 98 s. The first `sim tap` took 95 s because it builds the XCTest runner for this Xcode; later taps took 1 to 6 s. Taps were checked on screenshots.
- **From a bare SSH session** (no agent; the daemon was started by `dial` itself): boot and taps worked too, while the owner was logged in at the console. With nobody logged in this is **not checked yet** (see [macOS](#macos)).
- **Units:** `sim tap` takes pixels, the same units as the centers in `sim tree` and its frames with `--full`. Taps given in points land in the wrong place.

### End to end

Install an APK, tap, take a screenshot and pull a file worked on both servers.

| Step on the Linux box (CLI on the laptop with `--host`) | Time |
|---|---|
| `install` of an 8.5 KB APK | 1.23 s |
| `input tap` | 0.49 s |
| screenshot (`media.screenshot`; 1080x2400 PNG, 1.8 MB, downloaded) | 1.90 s |

On the Mac server, with an Android emulator: `install` 3.13 s, `input tap` 0.32 s, `push` of 100 MB 12.2 s and `pull` 8.4 s. On the simulator only tap and screenshot were run; `sim install`, `push` and `pull` were not.

### Not checked yet

Don't rely on any of these until a later check records them:

- The Linux release tarball, and `jidr server install` itself on a real server (gate 0a used a debug build, a hand-made plist and the daemon `dial` started).
- A real two-machine LAN: loopback `ssh` on each server stood in for it.
- A Mac with nobody logged in, `-gpu host` with no display, and an EC2 Mac (gate 0b, GAPS N10).
- A Linux `~/.local/bin` or `~/.cargo/bin` on the ssh `PATH`.
