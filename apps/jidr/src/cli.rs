//! Command-line definition (hand-written clap; every command is a thin call
//! over the daemon protocol).

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "jidr",
    // Usage lines say `jidr` on Windows too, not `jidr.exe`.
    bin_name = "jidr",
    version,
    about = "Android emulators with one-click root, for people, CI and AI agents",
    after_help = "Exit codes: 0 ok · 1 unexpected · 2 usage · 3 not found · 4 busy · 5 boot timeout · 6 sdk · 7 root failed · 8 daemon stale · 9 resource exhausted"
)]
pub struct Cli {
    /// Machine-readable output: {"jidr_json": 1, "ok": …, "result"|"error": …}.
    #[arg(long, global = true)]
    pub json: bool,
    /// Only these fields of the result, as JSON: `name,status.state` (of each
    /// entry of a list). Turns on --json.
    #[arg(long, global = true, value_name = "FIELDS", value_delimiter = ',')]
    pub fields: Vec<String>,
    /// Only print results and errors (no progress).
    #[arg(long, short, global = true)]
    pub quiet: bool,
    /// Replace a running daemon of another version without asking.
    #[arg(long, global = true, env = "JIDR_RESTART_STALE")]
    pub restart_stale: bool,
    /// Run the command on this saved remote host (`jidr remote ls`); a device
    /// written `host/device` picks its host by itself.
    #[arg(long, global = true, env = "JIDR_HOST", value_name = "HOST")]
    pub host: Option<String>,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// Run or control the Jidr daemon (started automatically when needed).
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonCmd>,
        /// Run as a server (D53): never exit when idle. For `daemon` and `daemon run`.
        #[arg(long, global = true)]
        server: bool,
    },
    /// Create, start, stop and manage devices.
    Device {
        #[command(subcommand)]
        cmd: DeviceCmd,
    },
    /// Install an APK on a running device.
    Install {
        device: String,
        /// The APK, or the base APK of a split app.
        apk: PathBuf,
        /// The app's split APKs, installed together with the base.
        splits: Vec<PathBuf>,
        /// Fail if the app is already installed (default: replace it).
        #[arg(long)]
        no_replace: bool,
        /// Grant all runtime permissions.
        #[arg(long)]
        grant: bool,
        /// Allow a version downgrade.
        #[arg(long)]
        downgrade: bool,
    },
    /// Copy a file to a device (default destination /sdcard/Download/).
    Push {
        /// Device name or id.
        device: String,
        /// File on this machine.
        local: PathBuf,
        /// Destination on the device.
        remote: Option<String>,
    },
    /// Copy a file from a device.
    Pull {
        /// Device name or id.
        device: String,
        /// Path on the device.
        remote: String,
        /// Where to save it on this machine.
        local: PathBuf,
    },
    /// Keep a folder on this machine copied to a running device, one way:
    /// a first full copy, then every change, until you stop it or the device
    /// stops. Skips .git, node_modules and .DS_Store.
    Sync {
        #[command(subcommand)]
        cmd: SyncCmd,
    },
    /// Flash a zip (ADR-0004): a Magisk or Zygisk module installs and
    /// reboots a Full-root device; recovery (TWRP), Riru and OTA/factory
    /// image zips are refused (exit 2); anything else, or a module on a device
    /// without Full root, is copied to /sdcard/Download.
    Flash {
        /// Device name or id.
        device: String,
        zip: PathBuf,
    },
    /// Show, follow or clear the device log.
    Logcat {
        /// Device name or id.
        device: String,
        /// Only the last N lines.
        #[arg(long, short = 'n')]
        lines: Option<u32>,
        /// Filter spec, e.g. `ActivityManager:I` (repeatable).
        #[arg(long = "filter")]
        filter: Vec<String>,
        /// Keep streaming new lines.
        #[arg(long, short)]
        follow: bool,
        /// Clear the log instead of showing it.
        #[arg(long, conflicts_with_all = ["follow", "lines"])]
        clear: bool,
    },
    /// Physical Android phones adb sees (USB debugging on): list them,
    /// screenshots and recordings, input, apps, files, logcat, a shell.
    Phone {
        #[command(subcommand)]
        cmd: PhoneCmd,
    },
    /// iOS simulators on this Mac (needs Xcode): list, boot, lease one per
    /// agent session, screenshots and recordings, apps, files, location,
    /// appearance, permissions, push notifications.
    #[command(alias = "simulator")]
    Sim {
        #[command(subcommand)]
        cmd: SimCmd,
    },
    /// List and install system images.
    Image {
        #[command(subcommand)]
        cmd: ImageCmd,
    },
    /// Hardware profiles.
    Profile {
        #[command(subcommand)]
        cmd: ProfileCmd,
    },
    /// The Android SDK Jidr uses.
    Sdk {
        #[command(subcommand)]
        cmd: SdkCmd,
    },
    /// Root a device: adb root or Magisk.
    Root {
        #[command(subcommand)]
        cmd: RootCmd,
    },
    /// Device snapshots, tagged with their root mode.
    Snapshot {
        #[command(subcommand)]
        cmd: SnapshotCmd,
    },
    /// CA certificates in a Full-root device's system store (Burp, mitmproxy, …).
    Cert {
        #[command(subcommand)]
        cmd: CertCmd,
    },
    /// The device's global HTTP proxy (Burp, mitmproxy, …).
    Proxy {
        #[command(subcommand)]
        cmd: ProxyCmd,
    },
    /// The fingerprint sensor: touch it, lift the finger, or play a scenario
    /// (dirty, partial, too fast…) to the app that is authenticating.
    Finger {
        #[command(subcommand)]
        cmd: FingerCmd,
    },
    /// Network conditions set inside the guest by the rooted on-device helper.
    Network {
        #[command(subcommand)]
        cmd: NetworkCmd,
    },
    /// A device's Android ID and IMEI (Identifiers); `--android-id`
    /// changes the Android ID (needs Shell or Full root).
    Identity {
        /// Device name or id.
        device: String,
        /// New Android ID, 16 hex digits, as every installed app reads it.
        /// Restarts the Android framework.
        #[arg(long)]
        android_id: Option<String>,
    },
    /// The device's location: set a point, or replay a GPX or KML route.
    Gps {
        #[command(subcommand)]
        cmd: GpsCmd,
    },
    /// Save a PNG of a running device's screen (default ~/Pictures/Jidr).
    Screenshot {
        /// Device name or id.
        device: String,
        /// Where to save it.
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    /// Record a running device's screen and audio until Ctrl-C: MP4 with
    /// H.264 and AAC on macOS (default ~/Movies/Jidr), WebM with VP9 and
    /// Vorbis on Linux (default ~/Videos/Jidr, at most 180 s).
    Record {
        /// Device name or id.
        device: String,
        /// Where to save it (`.webm` on Linux).
        #[arg(long, short)]
        output: Option<PathBuf>,
        /// Stop after this many seconds (default 3600; Linux stops at 180).
        #[arg(long)]
        seconds: Option<u64>,
        /// Frames per second (1–60, default 30).
        #[arg(long)]
        fps: Option<u32>,
        /// Video only: leave out the device's audio.
        #[arg(long)]
        no_audio: bool,
    },
    /// Play an audio file as a device's microphone (WAV, or raw 16-bit PCM).
    Audio {
        #[command(subcommand)]
        cmd: AudioCmd,
    },
    /// Touch, keys, text and the UI tree of a running device, in screen
    /// pixels with the current rotation applied (`jidr input screen`).
    Input {
        #[command(subcommand)]
        cmd: InputCmd,
    },
    /// Drive a device with a game controller connected to this Mac.
    Gamepad {
        #[command(subcommand)]
        cmd: GamepadCmd,
    },
    /// The download cache (Magisk APKs and other pinned files, by SHA-256).
    Cache {
        #[command(subcommand)]
        cmd: CacheCmd,
    },
    /// Host RAM, the device budget and what each running device uses (D42).
    Budget,
    /// Throwaway clones of a base for agents and CI: lease one, use its
    /// serial, release it (D42).
    Pool {
        #[command(subcommand)]
        cmd: PoolCmd,
    },
    /// Read-only bases that pool clones are made from.
    Base {
        #[command(subcommand)]
        cmd: BaseCmd,
    },
    /// Daemon-wide settings, shared with the desktop app.
    Settings {
        #[command(subcommand)]
        cmd: SettingsCmd,
    },
    /// Remote hosts: Macs and Linux machines running Jidr that this machine
    /// reaches over ssh (D53) or a paired TLS connection (D57). Use one with
    /// `--host <name>` or `<name>/<device>`.
    Remote {
        #[command(subcommand)]
        cmd: RemoteCmd,
    },
    /// Run this computer as a Jidr server for remote hosts (D53): check how
    /// it is set up, and pair clients with its TLS listener (D57).
    Server {
        #[command(subcommand)]
        cmd: ServerCmd,
    },
    /// Check that this computer can run devices: the emulator, hardware
    /// virtualization (HVF, KVM or the Windows Hypervisor Platform) and how
    /// to fix it. Runs without the daemon.
    Doctor,
    /// Remove Jidr's daemon, MCP entries, caches and logs; `--purge` also
    /// deletes every Jidr device and its private SDK. Never touches Android
    /// Studio's SDK or devices.
    Uninstall {
        /// Also delete all Jidr data: devices, private SDK, settings.
        #[arg(long)]
        purge: bool,
        /// Don't ask for confirmation.
        #[arg(long, short)]
        yes: bool,
    },
    /// Long-running operations.
    Jobs {
        #[command(subcommand)]
        cmd: JobsCmd,
    },
    /// Serve MCP on stdio for AI agents: this machine and every saved host, by
    /// `host/device` (add to Claude: `claude mcp add jidr -- jidr mcp`; only
    /// one saved host, `jidr mcp --host <name>`).
    Mcp {
        /// Allow destructive commands (reset, delete…) on devices the agent didn't create (D5).
        #[arg(long)]
        allow_destructive: bool,
    },
    /// Find a protocol command (the same list the GUI and MCP see). With
    /// words that 10 or fewer match, shows their params too:
    /// `jidr commands install apk`, `jidr commands device.start`.
    Commands {
        /// Only commands with all these words in their id, description or params.
        words: Vec<String>,
    },
    /// Print what an AI agent needs to know to use this version of Jidr, or
    /// one of its further guides. With `--out`, write a skill that tells an
    /// agent to read it here: `jidr skill --out .claude/skills` for Claude Code
    /// in this project, `.agents/skills` for Codex and Cursor, and the same
    /// folders in your home folder for every project.
    Skill {
        /// A further guide, instead of the basics.
        guide: Option<Guide>,
        /// Write a short skill to <DIR>/jidr/SKILL.md instead of printing. It
        /// stays right after an upgrade.
        #[arg(long, value_name = "DIR", conflicts_with = "guide")]
        out: Option<PathBuf>,
    },
    /// Call any protocol command directly: `jidr call device.list` or
    /// `jidr call device.start '{"device":"Phone"}'`.
    Call {
        method: String,
        /// Params as a JSON object.
        params: Option<String>,
    },
    /// Interactive shell: run `jidr` commands without the `jidr` prefix,
    /// with `use <device>`, tab completion and history. With a file (or
    /// piped input) it runs each line in order and stops at the first failure.
    Shell {
        /// A script of shell lines (`#` starts a comment).
        script: Option<PathBuf>,
    },
    /// Print shell completions.
    Completions { shell: clap_complete::Shell },
}

#[derive(Debug, Subcommand)]
pub enum DaemonCmd {
    /// Run the daemon in the foreground (what auto-start runs).
    Run,
    /// Bridge stdin and stdout to the daemon, starting it if needed (what `ssh host jidr daemon dial` runs, D53).
    Dial,
    /// Stop the running daemon. Running devices keep running.
    Stop,
    /// Daemon version, uptime and device counts.
    Status,
}

#[derive(Debug, Subcommand)]
pub enum ServerCmd {
    /// Show whether the daemon runs in server mode, the hypervisor (KVM) or
    /// Xcode, the SDK and images, the RAM budget, remote connections and the
    /// transfers folder. With `--host` it checks that host's daemon.
    Status,
    /// Run the daemon in server mode as a service of this user (a systemd
    /// user unit on Linux, a LaunchAgent on a Mac), start it now and at every
    /// login or boot. Needs no root. Runs on this machine only.
    Install,
    /// Stop the service and remove its file. Runs on this machine only.
    Uninstall,
    /// Show, start, move or stop the TLS listener that paired clients reach
    /// without ssh (D57). It is off until `--addr` names an address; a
    /// Tailscale or VPN address is best. Runs on this machine only.
    Listen {
        /// Where to listen: `ip:port`, or an IP for port 7444 (port 0 picks a
        /// free one). Saved, so it survives restarts.
        #[arg(long, value_name = "IP:PORT", conflicts_with = "off")]
        addr: Option<String>,
        /// Stop listening; open connections stay until they close.
        #[arg(long)]
        off: bool,
    },
    /// Make a one-time pairing token and print the `jidr remote add` line to
    /// run on the client. Needs the listener. Runs on this machine only.
    Pair {
        /// The client's name on this server (default: the name the client
        /// gives with `--as`, else `client-<8 hex>`).
        #[arg(long)]
        name: Option<String>,
        /// How long the token works: `90s`, `30m`, `1h` (1 minute to 1 hour;
        /// default 10 minutes).
        #[arg(long)]
        ttl: Option<String>,
        /// The address clients dial (`ip`, `host`, `ip:port` or `host:port`);
        /// needed when the listener is on 0.0.0.0 or ::.
        #[arg(long)]
        address: Option<String>,
    },
    /// The clients paired with the TLS listener; `rm` removes one. Runs on
    /// this machine only.
    Clients {
        #[command(subcommand)]
        sub: Option<ClientsCmd>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ClientsCmd {
    /// Unpair a client and close its open connections at once.
    Rm {
        /// Client name (`jidr server clients`).
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum RemoteCmd {
    /// Save a host after checking that it answers (ssh, `jidr daemon dial`,
    /// its version and devices); nothing is saved when the check fails. A
    /// `jidr://` host is paired with the token `jidr server pair` printed.
    Add {
        /// Name to use with `--host` and `<name>/<device>`.
        name: String,
        /// `ssh://[user@]host[:port]`, or `jidr://host[:port]` with `--pair`.
        url: String,
        /// The pairing token from `jidr server pair` (`jidr://` URLs only).
        #[arg(long, value_name = "TOKEN")]
        pair: Option<String>,
        /// This machine's name on the server, with `--pair` (default: the
        /// server's choice).
        #[arg(long = "as", value_name = "NAME", requires = "pair")]
        client_name: Option<String>,
    },
    /// The saved hosts.
    #[command(alias = "list")]
    Ls,
    /// Forget a host (nothing changes on the host itself).
    Rm {
        /// Saved host name (`jidr remote ls`).
        name: String,
    },
    /// Connect to a host and report its version, devices and RAM budget.
    Test {
        /// Saved host name (`jidr remote ls`).
        name: String,
    },
    /// Reach an emulator on a host with the adb on this computer: listens on
    /// 127.0.0.1, runs `adb connect` to it and stops (`adb disconnect`) on
    /// Ctrl-C.
    Adb {
        /// `<host>/<device>` (a plain device name with `--host`).
        device: String,
        /// The local port to listen on (default: a free one outside 5555-5585).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RootModeArg {
    None,
    Adb,
    Magisk,
}

impl RootModeArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Adb => "adb",
            Self::Magisk => "magisk",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RemotePathsArg {
    Confined,
    Trusted,
}

impl RemotePathsArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confined => "confined",
            Self::Trusted => "trusted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

impl OnOff {
    pub fn enabled(self) -> bool {
        self == Self::On
    }
}

#[derive(Debug, Args)]
pub struct Hardware {
    /// RAM in MB.
    #[arg(long = "ram")]
    pub ram_mb: Option<u32>,
    /// CPU cores.
    #[arg(long)]
    pub cpus: Option<u32>,
    /// Screen width in pixels.
    #[arg(long)]
    pub width: Option<u32>,
    /// Screen height in pixels.
    #[arg(long)]
    pub height: Option<u32>,
    /// Screen density in dpi.
    #[arg(long)]
    pub density: Option<u32>,
}

#[derive(Debug, Args)]
pub struct Selection {
    /// Device names or ids.
    pub names: Vec<String>,
    /// Every device.
    #[arg(long, conflicts_with = "names")]
    pub all: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Guide {
    /// Install an app and check a screen or flow.
    AppTesting,
    /// Devices of an agent's own, and several at once.
    AgentDevices,
    /// Root, Magisk, an app's HTTPS traffic.
    Root,
    /// iOS simulators.
    Ios,
    /// Phones on USB.
    Phones,
    /// Devices on another machine.
    Remote,
    /// Installing Jidr.
    Setup,
}

#[derive(Debug, Subcommand)]
pub enum DeviceCmd {
    /// Create a device.
    Create {
        /// Name of the new device.
        name: String,
        /// System image: `35`, `35:google_apis`, `35:google_apis_playstore` or a full package.
        #[arg(long, short)]
        image: String,
        /// Hardware profile id (`jidr profile list`).
        #[arg(long, short)]
        profile: Option<String>,
        #[command(flatten)]
        hw: Hardware,
        /// Data partition in MB.
        #[arg(long)]
        data_mb: Option<u32>,
        /// Root mode (default: `jidr settings`' default root mode, adb unless
        /// changed; none where the image doesn't allow adb root). Magisk runs
        /// the Full-root setup right after creating.
        #[arg(long, value_enum)]
        root: Option<RootModeArg>,
        /// Let AI agents run destructive commands on it.
        #[arg(long)]
        agent_owned: bool,
    },
    /// Start devices and wait until they've booted.
    Start {
        #[command(flatten)]
        sel: Selection,
        /// Ignore the quick-boot snapshot.
        #[arg(long)]
        cold_boot: bool,
        /// Return as soon as the boot job starts.
        #[arg(long, conflicts_with = "timeout")]
        no_wait: bool,
        /// Give up (and stop the boot) after this many seconds.
        #[arg(long)]
        timeout: Option<u64>,
        /// Start even past the host RAM budget.
        #[arg(long)]
        force: bool,
    },
    /// Stop devices (saves their quick-boot state).
    Stop {
        #[command(flatten)]
        sel: Selection,
    },
    /// Save devices' whole state and stop them; `device start` resumes them
    /// in seconds. A hibernated device uses no RAM.
    Hibernate {
        #[command(flatten)]
        sel: Selection,
    },
    /// List devices.
    #[command(alias = "ls")]
    List {
        /// Also list the devices of every saved remote host (`jidr remote ls`),
        /// with a HOST column; a host that doesn't answer is listed as
        /// unreachable. Not with `--host`.
        #[arg(long)]
        all_hosts: bool,
    },
    /// Settings, status and disk usage of a device.
    Details {
        /// Device name or id.
        device: String,
    },
    /// Copy a stopped device.
    Clone {
        /// Device name or id.
        device: String,
        /// Name of the copy.
        name: String,
        /// Keep this snapshot: an instant copy-on-write clone whose first
        /// start resumes it (otherwise the copy cold-boots).
        #[arg(long)]
        keep_snapshot: Option<String>,
    },
    /// Factory reset: wipe all user data.
    Reset {
        /// Device name or id.
        device: String,
        /// Don't ask for confirmation.
        #[arg(long, short)]
        yes: bool,
    },
    /// Delete devices and their data.
    Delete {
        #[command(flatten)]
        sel: Selection,
        /// Don't ask for confirmation.
        #[arg(long, short)]
        yes: bool,
    },
    /// Rename a device or change its hardware (while stopped).
    Edit {
        /// Device name or id.
        device: String,
        /// New name.
        #[arg(long)]
        rename: Option<String>,
        #[command(flatten)]
        hw: Hardware,
        /// Let AI agents run destructive commands on it.
        #[arg(long)]
        agent_owned: Option<bool>,
        /// Hibernate it after this many idle minutes (0 = never).
        #[arg(long, conflicts_with = "auto_hibernate_default")]
        auto_hibernate: Option<u32>,
        /// Follow the global auto-hibernate setting again.
        #[arg(long)]
        auto_hibernate_default: bool,
    },
    /// gRPC endpoint, token and adb serial of a running device.
    ConnectInfo {
        /// Device name or id.
        device: String,
    },
    /// Run a shell command on a running device, or open an interactive shell
    /// without one.
    Shell {
        /// Device name or id.
        device: String,
        /// The command line to run.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Zip a device's settings, emulator and crash logs and logcat (for bug reports).
    Logs {
        /// Device name or id.
        device: String,
        /// Where to write the zip (default: Jidr's logs folder).
        #[arg(long)]
        zip: Option<PathBuf>,
    },
}

/// `jidr phone …`: every command takes the phone's adb serial (or its
/// model, when only one connected phone has it).
#[derive(Debug, Subcommand)]
pub enum PhoneCmd {
    /// Phones adb sees, with their state, model, Android version and battery.
    #[command(alias = "ls")]
    List,
    /// One phone's details, with its screen size.
    Details { phone: String },
    /// Save a PNG of the screen (default ~/Pictures/Jidr).
    Screenshot {
        phone: String,
        /// Where to save it.
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    /// Record the screen to MP4 until Ctrl-C (Android stops it at 180 s).
    Record {
        phone: String,
        /// Where to save it (default ~/Movies/Jidr).
        #[arg(long, short)]
        output: Option<PathBuf>,
        /// Stop after this many seconds (1–180).
        #[arg(long)]
        seconds: Option<u32>,
    },
    /// Install an APK.
    Install {
        phone: String,
        /// The APK, or the base APK of a split app.
        apk: PathBuf,
        /// The app's split APKs, installed together with the base.
        splits: Vec<PathBuf>,
        /// Fail if the app is already installed (default: replace it).
        #[arg(long)]
        no_replace: bool,
        /// Grant all runtime permissions.
        #[arg(long)]
        grant: bool,
        /// Allow a version downgrade.
        #[arg(long)]
        downgrade: bool,
    },
    /// Copy a file to the phone (default destination /sdcard/Download/).
    Push {
        phone: String,
        /// File on this machine.
        local: PathBuf,
        /// Destination on the phone.
        remote: Option<String>,
    },
    /// Copy a file from the phone.
    Pull {
        phone: String,
        /// Path on the phone.
        remote: String,
        /// Where to save it on this machine.
        local: PathBuf,
    },
    /// Show or follow the phone's log.
    Logcat {
        phone: String,
        /// Only the last N lines.
        #[arg(long, short = 'n')]
        lines: Option<u32>,
        /// Filter spec, e.g. `ActivityManager:I` (repeatable).
        #[arg(long = "filter")]
        filter: Vec<String>,
        /// Keep streaming new lines.
        #[arg(long, short)]
        follow: bool,
    },
    /// Run a shell command, or open an interactive shell without one.
    Shell {
        phone: String,
        /// The command line to run.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Reboot the phone.
    Reboot { phone: String },
    /// Tap at screen pixels.
    Tap { phone: String, x: u32, y: u32 },
    /// Swipe between two points (screen pixels).
    Swipe {
        phone: String,
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        /// Duration in milliseconds (default 300).
        #[arg(long)]
        ms: Option<u32>,
    },
    /// Press a key: back, home, recents, power, volume_up, enter, …
    Key { phone: String, key: String },
    /// Type text into the focused field (printable ASCII).
    Text { phone: String, text: String },
    /// The screen size in pixels, rotation applied.
    Screen { phone: String },
    /// What is on the screen: one line per element that has a text or can be
    /// used, with its center for `tap`.
    Tree {
        phone: String,
        /// Everything, as uiautomator's XML (about ten times as long).
        #[arg(long)]
        full: bool,
    },
}

/// `jidr sim …`: every command takes the simulator's UDID (or its name,
/// when only one simulator has it).
#[derive(Debug, Subcommand)]
pub enum SimCmd {
    /// Simulators in Xcode's device set, with their state, runtime and
    /// whether Jidr created or leased them.
    #[command(alias = "ls")]
    List,
    /// One simulator's details.
    Details { sim: String },
    /// Installed simulator runtimes.
    Runtimes,
    /// Device types (iPhone 17 Pro, iPad Air…).
    DeviceTypes,
    /// Download a simulator runtime with Xcode (about 8 GB).
    RuntimeDownload {
        /// iOS, tvOS, watchOS or visionOS.
        #[arg(default_value = "iOS")]
        platform: String,
        /// A specific OS version, e.g. 26.1.
        #[arg(long)]
        version: Option<String>,
    },
    /// Create a simulator (unless named: the newest iPhone Pro on the newest iOS runtime that has one).
    Create {
        /// Name of the new simulator.
        name: String,
        /// Device type name or id, e.g. "iPhone 17 Pro".
        #[arg(long = "type")]
        device_type: Option<String>,
        /// Runtime name, version or id, e.g. 26.1.
        #[arg(long)]
        runtime: Option<String>,
        /// Boot it once created.
        #[arg(long)]
        boot: bool,
        /// Slim it: turn off about 170 background services it doesn't need
        /// (about 1 GB instead of 4; iOS 18.5 or later).
        #[arg(long)]
        slim: bool,
    },
    /// Get a fresh, booted simulator of your own; it's shut down and deleted
    /// when the lease ends. Prints its UDID.
    Lease {
        /// Device type name or id.
        #[arg(long = "type")]
        device_type: Option<String>,
        /// Runtime name, version or id.
        #[arg(long)]
        runtime: Option<String>,
        /// The simulator's name.
        #[arg(long)]
        name: Option<String>,
        /// Lease lifetime: `90s`, `30m`, `2h`.
        #[arg(long, default_value = "2h")]
        ttl: String,
        /// Slim it: turn off about 170 background services it doesn't need
        /// (about 1 GB instead of 4; iOS 18.5 or later).
        #[arg(long)]
        slim: bool,
        /// Boot even past the host RAM budget.
        #[arg(long)]
        force: bool,
    },
    /// End a lease (by lease id or simulator): the simulator is deleted.
    Release { lease_or_sim: String },
    /// Current simulator leases.
    Leases,
    /// Copy a shut-down simulator.
    Clone {
        sim: String,
        /// Name of the copy.
        name: String,
        /// Slim the copy (it's booted for that, then shut down).
        #[arg(long)]
        slim: bool,
    },
    /// Slim a simulator: turn off about 170 background services it doesn't
    /// need, so it uses about 1 GB instead of 4 (iOS 18.5 or later; it
    /// reboots).
    Slim {
        sim: String,
        /// Boot it past the host RAM budget if it's shut down.
        #[arg(long)]
        force: bool,
    },
    /// Turn a slim simulator's background services back on (it reboots).
    Unslim {
        sim: String,
        /// Boot it past the host RAM budget if it's shut down.
        #[arg(long)]
        force: bool,
    },
    /// Rename a simulator.
    Rename {
        sim: String,
        /// New name.
        name: String,
    },
    /// Boot a simulator and wait until it's ready.
    Boot {
        sim: String,
        /// Boot even past the host RAM budget.
        #[arg(long)]
        force: bool,
    },
    /// Shut a simulator down.
    Shutdown { sim: String },
    /// Erase apps, data and settings.
    Erase {
        sim: String,
        /// Needed for a simulator Jidr didn't create.
        #[arg(long)]
        force: bool,
    },
    /// Delete a simulator.
    #[command(alias = "rm")]
    Delete {
        sim: String,
        /// Needed for a simulator Jidr didn't create.
        #[arg(long)]
        force: bool,
    },
    /// Show it in Xcode's Simulator app.
    Open { sim: String },
    /// Save a PNG of the screen (default ~/Pictures/Jidr).
    Screenshot {
        sim: String,
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    /// Record the screen (QuickTime) until Ctrl-C.
    Record {
        sim: String,
        /// Where to save it (default ~/Movies/Jidr).
        #[arg(long, short)]
        output: Option<PathBuf>,
        /// Stop after this many seconds.
        #[arg(long)]
        seconds: Option<u32>,
    },
    /// Install a simulator build (.app, or a .zip holding one).
    Install { sim: String, app: PathBuf },
    /// Uninstall an app by bundle id.
    Uninstall { sim: String, bundle: String },
    /// Installed apps.
    Apps { sim: String },
    /// Launch an app by bundle id.
    Launch {
        sim: String,
        bundle: String,
        /// Quit it first if it's running.
        #[arg(long)]
        relaunch: bool,
        /// Arguments for the app.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Quit an app.
    Terminate { sim: String, bundle: String },
    /// Copy a file into an app's data container (default Documents/).
    Push {
        sim: String,
        bundle: String,
        /// File on this machine.
        local: PathBuf,
        /// Path in the app's data container.
        remote: Option<String>,
    },
    /// Copy a file out of an app's data container.
    Pull {
        sim: String,
        bundle: String,
        /// Path in the app's data container.
        remote: String,
        /// Where to save it on this machine.
        local: PathBuf,
    },
    /// Recent lines of the simulator's log.
    Log {
        sim: String,
        /// How far back, in seconds (default 60).
        #[arg(long)]
        seconds: Option<u32>,
        /// Only the last N lines.
        #[arg(long, short = 'n')]
        lines: Option<u32>,
        /// A `log` predicate, e.g. 'process == "MyApp"'.
        #[arg(long)]
        predicate: Option<String>,
    },
    /// Open a URL or deep link.
    OpenUrl { sim: String, url: String },
    /// Set the simulated location.
    Location {
        sim: String,
        #[arg(allow_hyphen_values = true)]
        lat: f64,
        #[arg(allow_hyphen_values = true)]
        lon: f64,
    },
    /// Move along a GPX or KML route.
    Route {
        sim: String,
        file: PathBuf,
        /// Metres per second (default 20).
        #[arg(long)]
        speed: Option<f64>,
    },
    /// Stop a route and clear the simulated location.
    LocationClear { sim: String },
    /// Show or set light or dark mode.
    Appearance {
        sim: String,
        #[arg(value_parser = ["light", "dark"])]
        mode: Option<String>,
    },
    /// Override the status bar (or --clear).
    StatusBar {
        sim: String,
        /// e.g. 9:41.
        #[arg(long)]
        time: Option<String>,
        /// 0–100.
        #[arg(long)]
        battery: Option<u8>,
        /// e.g. wifi, lte, 5g, hide.
        #[arg(long)]
        network: Option<String>,
        /// Remove every override.
        #[arg(long)]
        clear: bool,
    },
    /// Grant, revoke or reset a permission: `privacy <sim> grant photos com.example.app`.
    Privacy {
        sim: String,
        #[arg(value_parser = ["grant", "revoke", "reset"])]
        action: String,
        service: String,
        bundle: Option<String>,
    },
    /// Send a push notification (a JSON file with an `aps` object).
    Notify {
        sim: String,
        bundle: String,
        payload: PathBuf,
    },
    /// Show the pasteboard text, or set it.
    Pasteboard { sim: String, text: Option<String> },
    /// Add photos, videos or contacts.
    AddMedia {
        sim: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Trust a CA certificate (for a debugging proxy).
    TrustCert { sim: String, cert: PathBuf },
    /// Tap at screenshot pixels (starts the XCTest input runner on first use).
    Tap {
        sim: String,
        x: f64,
        y: f64,
        /// Hold this long (a long press).
        #[arg(long)]
        ms: Option<u32>,
    },
    /// Swipe between two points (screenshot pixels).
    Swipe {
        sim: String,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        /// Duration in milliseconds (default 300).
        #[arg(long)]
        ms: Option<u32>,
    },
    /// Type text into the focused field.
    Text { sim: String, text: String },
    /// Press home, volume_up, volume_down, enter, backspace or tab.
    Key { sim: String, key: String },
    /// Rotate: portrait, landscape_left, landscape_right, portrait_upside_down.
    Rotate { sim: String, orientation: String },
    /// What the app in front shows: one line per element that has a text or
    /// can be used, with its center for `tap`.
    Tree {
        sim: String,
        /// Every element, with its frame in screenshot pixels.
        #[arg(long)]
        full: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PoolCmd {
    /// Lease a clone of a base and boot it from the base's snapshot; prints
    /// its serial.
    Get {
        base: String,
        /// Lease lifetime: `90s`, `30m`, `2h`.
        #[arg(long, default_value = "2h")]
        ttl: String,
        /// Wait this many seconds for room in the RAM budget.
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Give a clone back (by lease id or device name): it is stopped and deleted.
    Release { lease_or_device: String },
    /// Extend a lease.
    Renew {
        lease: String,
        /// New lifetime from now: `90s`, `30m`, `2h`.
        #[arg(long, default_value = "2h")]
        ttl: String,
    },
    /// Current leases.
    Ls,
}

#[derive(Debug, Subcommand)]
pub enum BaseCmd {
    /// Save a running device (any root mode) as a base: snapshot
    /// `jidr-base` with animations off. The device is stopped.
    Create {
        /// Device name or id.
        device: String,
        /// Name of the new base.
        name: String,
    },
    /// Bases and their leased clones.
    Ls,
    /// Delete a base (no clone of it may be leased).
    Rm {
        base: String,
        /// Don't ask for confirmation.
        #[arg(long, short)]
        yes: bool,
    },
}

/// `90s`, `30m`, `2h`, `1d` or plain seconds, in seconds.
pub fn parse_duration(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let (num, mult) = match s.char_indices().last() {
        Some((i, 's')) => (&s[..i], 1),
        Some((i, 'm')) => (&s[..i], 60),
        Some((i, 'h')) => (&s[..i], 3600),
        Some((i, 'd')) => (&s[..i], 86_400),
        _ => (s, 1),
    };
    num.parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .map(|n| n * mult)
        .ok_or_else(|| format!("not a duration: {s:?} (use e.g. 90s, 30m, 2h)"))
}

#[derive(Debug, Subcommand)]
pub enum SettingsCmd {
    /// Show the settings.
    Get,
    /// Change settings; only the options given change.
    Set {
        /// Root mode for `jidr device create` without `--root`.
        #[arg(long, value_enum)]
        default_root: Option<RootModeArg>,
        /// Save a quick-boot snapshot when a device stops (from its next start).
        #[arg(long)]
        quick_boot: Option<bool>,
        /// Share of host RAM running devices may use, 10–100 percent.
        #[arg(long, value_parser = clap::value_parser!(u8).range(10..=100))]
        budget_percent: Option<u8>,
        /// Hibernate running devices idle this many minutes (0 = off).
        #[arg(long)]
        auto_hibernate_minutes: Option<u32>,
        /// Which paths remote connections may name: the transfers folder only
        /// (confined, the default) or any path the daemon's user can access.
        #[arg(long, value_enum)]
        remote_paths: Option<RemotePathsArg>,
        /// Largest size of the transfers folder in MB, finished files and open
        /// uploads (default 8192).
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        transfers_max_mb: Option<u32>,
    },
}

#[derive(Debug, Subcommand)]
pub enum CacheCmd {
    /// Cached downloads.
    List,
    /// Add a local file (e.g. a Magisk APK) for offline use.
    Import {
        path: PathBuf,
        /// Expected SHA-256 of the file.
        #[arg(long)]
        sha256: Option<String>,
    },
    /// Delete cached downloads.
    Prune {
        /// Only those older than this many days.
        #[arg(long)]
        older_than_days: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ImageCmd {
    /// System images for this Mac, installed or available.
    List {
        /// Only installed images (works offline).
        #[arg(long)]
        installed: bool,
    },
    /// Download and install a system image (and the emulator if needed).
    Install {
        image: String,
        /// Accept the licenses shown (prints each license id and hash).
        #[arg(long)]
        accept_licenses: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProfileCmd {
    /// Built-in hardware profiles.
    List,
}

#[derive(Debug, Subcommand)]
pub enum SdkCmd {
    /// Where the SDKs are, emulator version, hypervisor, free disk.
    Status,
    /// Licenses still to accept for these packages, with their text.
    Licenses { packages: Vec<String> },
    /// Install SDK packages into Jidr's private SDK.
    Install {
        packages: Vec<String>,
        /// Accept the licenses shown (prints each license id and hash).
        #[arg(long)]
        accept_licenses: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RootCmd {
    /// Switch root mode (cold boots the device).
    Set {
        /// Device name or id.
        device: String,
        #[arg(value_enum)]
        mode: RootModeArg,
        /// Use this Magisk APK instead of downloading the pinned release (offline, D30).
        #[arg(long)]
        magisk: Option<PathBuf>,
    },
    /// Writable /system on a shell-root (adb) device: `on` boots with
    /// `-writable-system` and runs `adb remount`; `off` goes back to the
    /// read-only stock system image. Cold boots a running device.
    WritableSystem {
        /// Device name or id.
        device: String,
        #[arg(value_enum)]
        state: OnOff,
    },
    /// Check that root works.
    Verify {
        /// Device name or id.
        device: String,
    },
    /// Root mode and health.
    Status {
        /// Device name or id.
        device: String,
    },
    /// Start the rooted on-device helper if needed and show its version, uid
    /// and SELinux context (ADR-0003).
    Helper {
        /// Device name or id.
        device: String,
    },
    /// Grant every app root without a prompt on a Full-root device (D22, off by default).
    AutoGrant {
        /// Device name or id.
        device: String,
        /// `on` grants every app root; `off` restores Magisk's prompt.
        #[arg(value_enum)]
        state: OnOff,
    },
    /// Magisk modules on a Full-root device.
    Module {
        #[command(subcommand)]
        cmd: ModuleCmd,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModuleCmd {
    /// Install a Magisk or Zygisk module zip on a running Full-root device,
    /// reboot it and check that Magisk loaded the module. `jidr flash` takes
    /// any zip and does the same with a module.
    Install {
        /// Device name or id.
        device: String,
        zip: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub enum SnapshotCmd {
    /// List a device's snapshots.
    List {
        /// Device name or id.
        device: String,
    },
    /// Save a snapshot of a running device.
    Save {
        /// Device name or id.
        device: String,
        /// Name for the snapshot.
        name: String,
    },
    /// Restore a snapshot (refused if taken under another root mode).
    Load {
        /// Device name or id.
        device: String,
        /// Snapshot name (`jidr snapshot list`).
        name: String,
    },
    /// Delete a snapshot.
    Delete {
        /// Device name or id.
        device: String,
        /// Snapshot name (`jidr snapshot list`).
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum CertCmd {
    /// Trust a CA certificate (PEM or DER) as a system cert; restarts the device.
    Install {
        /// Device name or id.
        device: String,
        file: PathBuf,
    },
    /// The CA certificates Jidr added and whether each is trusted.
    List {
        /// Device name or id.
        device: String,
    },
    /// Check that every one of them is in the system store apps read.
    Verify {
        /// Device name or id.
        device: String,
    },
    /// Remove one (by file name, subject hash or SHA-256) or `--all`; restarts the device.
    Remove {
        /// Device name or id.
        device: String,
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        cert: Option<String>,
        #[arg(long)]
        all: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProxyCmd {
    /// Send the device's HTTP(S) traffic through `[host:]port`; the host
    /// defaults to 10.0.2.2, this Mac as the emulator sees it.
    Set {
        /// Device name or id.
        device: String,
        /// Proxy as `[host:]port`.
        proxy: String,
    },
    /// Remove the proxy.
    Clear {
        /// Device name or id.
        device: String,
    },
    /// The current proxy.
    Show {
        /// Device name or id.
        device: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum FingerCmd {
    /// Rest a finger on the sensor until `finger remove`: an enrolled one
    /// is recognised, any other isn't.
    Touch {
        /// Device name or id.
        device: String,
        /// The finger, 1–10 (Settings enrolls 1 first).
        #[arg(long, default_value_t = 1)]
        finger: u8,
    },
    /// Lift the finger off the sensor.
    Remove {
        /// Device name or id.
        device: String,
    },
    /// Play a scenario to the app that is authenticating (lock screen,
    /// BiometricPrompt). Recognized and unrecognized touch the sensor; the
    /// others need Android 12 (API 31) or later and an enrolled fingerprint.
    Scenario {
        /// Device name or id.
        device: String,
        scenario: FingerScenario,
        /// The finger for recognized (default 1) and unrecognized (default 10).
        #[arg(long)]
        finger: Option<u8>,
    },
}

/// `jidr finger scenario`'s scenarios (`fingerprint.scenario`, D52).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FingerScenario {
    Recognized,
    Unrecognized,
    Dirty,
    Partial,
    Insufficient,
    #[value(alias = "too_fast")]
    TooFast,
    #[value(alias = "too_slow")]
    TooSlow,
}

impl FingerScenario {
    /// The protocol's name for it.
    pub fn wire(self) -> &'static str {
        match self {
            FingerScenario::Recognized => "recognized",
            FingerScenario::Unrecognized => "unrecognized",
            FingerScenario::Dirty => "dirty",
            FingerScenario::Partial => "partial",
            FingerScenario::Insufficient => "insufficient",
            FingerScenario::TooFast => "too_fast",
            FingerScenario::TooSlow => "too_slow",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum NetworkCmd {
    /// Drop PERCENT % of the device's outgoing packets on Wi-Fi and mobile
    /// data (0 removes it); without PERCENT, show the current loss. Needs
    /// Shell or Full root; kept across cold boots.
    Loss {
        /// Device name or id.
        device: String,
        percent: Option<f64>,
    },
    /// Make DNS slow or fail on Wi-Fi and mobile data: `slow` delays each
    /// query (--delay-ms, default 3000), `fail` drops them all so lookups
    /// time out, `normal` undoes it; without MODE, show it. Needs Shell or
    /// Full root; kept across cold boots.
    Dns {
        /// Device name or id.
        device: String,
        mode: Option<DnsArg>,
        /// The delay of each DNS query in ms (1–30000); implies `slow`.
        #[arg(long, value_name = "MS")]
        delay_ms: Option<u32>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum DnsArg {
    Normal,
    Slow,
    Fail,
}

impl DnsArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Slow => "slow",
            Self::Fail => "fail",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum AudioCmd {
    /// Play a WAV file (8–48 kHz, mono or stereo) as the microphone of a
    /// running device; waits until it ends.
    Inject {
        /// Device name or id.
        device: String,
        file: PathBuf,
        /// Start again at the end, until `jidr audio stop`.
        #[arg(long = "loop")]
        repeat: bool,
        /// Headerless 16-bit little-endian PCM: its sample rate in Hz.
        #[arg(long)]
        rate: Option<u32>,
        /// Headerless PCM: 1 (default) or 2 channels.
        #[arg(long, requires = "rate")]
        channels: Option<u16>,
        /// Print the job id and return; stop it with `jidr audio stop`.
        #[arg(long)]
        no_wait: bool,
    },
    /// Stop the audio playing into the microphone.
    Stop {
        /// Device name or id.
        device: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum GpsCmd {
    /// Put the device at a point, in decimal degrees.
    Set {
        /// Device name or id.
        device: String,
        /// Latitude, -90 to 90.
        #[arg(allow_negative_numbers = true)]
        lat: f64,
        /// Longitude, -180 to 180.
        #[arg(allow_negative_numbers = true)]
        lon: f64,
        /// Metres above sea level (default 0).
        #[arg(long, allow_negative_numbers = true)]
        altitude: Option<f64>,
    },
    /// Move along a GPX or KML route until it ends or Ctrl-C stops it. From
    /// another terminal, `gps pause`, `resume`, `speed` and `stop` control it.
    Route {
        /// Device name or id.
        device: String,
        /// A .gpx or .kml file.
        file: PathBuf,
        /// Playback speed as a multiplier, up to 64: 1 is 10 metres per
        /// second (36 km/h), 2 is twice that.
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// Start again at the end, until `jidr gps stop`.
        #[arg(long = "loop")]
        repeat: bool,
        /// Print the job id and return; stop it with `jidr gps stop`.
        #[arg(long)]
        no_wait: bool,
    },
    /// Hold the running route where it is.
    Pause {
        /// Device name or id.
        device: String,
    },
    /// Go on with a paused route.
    Resume {
        /// Device name or id.
        device: String,
    },
    /// Change the running route's speed (a multiplier, as `gps route --speed`).
    Speed {
        /// Device name or id.
        device: String,
        speed: f64,
    },
    /// Stop the running route; the device stays where it is.
    Stop {
        /// Device name or id.
        device: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum InputCmd {
    /// Tap at screen pixels.
    Tap {
        /// Device name or id.
        device: String,
        x: u32,
        y: u32,
    },
    /// Swipe between two points (screen pixels).
    Swipe {
        /// Device name or id.
        device: String,
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        /// Duration in milliseconds (default 300).
        #[arg(long)]
        ms: Option<u32>,
    },
    /// Type text into the focused field (printable ASCII).
    Text {
        /// Device name or id.
        device: String,
        text: String,
    },
    /// Press a key: back, home, recents, power, volume_up, enter, …
    Key {
        /// Device name or id.
        device: String,
        key: String,
    },
    /// The screen size in pixels, rotation applied.
    Screen {
        /// Device name or id.
        device: String,
    },
    /// What is on the screen: one line per element that has a text or can be
    /// used, with its center for `tap`.
    Tree {
        /// Device name or id.
        device: String,
        /// Everything, as uiautomator's XML (about ten times as long).
        #[arg(long)]
        full: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum GamepadCmd {
    /// The game controllers connected to this computer.
    List,
    /// Forward a controller to a running device, which sees an Xbox 360
    /// controller; runs until Ctrl-C or `jidr gamepad disconnect`.
    Connect {
        /// Device name or id.
        device: String,
        /// The controller's id from `jidr gamepad list` (default: the first).
        #[arg(long)]
        controller: Option<usize>,
        /// Print the job id and return; stop it with `jidr gamepad disconnect`.
        #[arg(long)]
        no_wait: bool,
    },
    /// Stop forwarding the controller.
    Disconnect {
        /// Device name or id.
        device: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum SyncCmd {
    /// Sync a folder to the device (default destination
    /// /sdcard/Download/<folder name>); waits for the first copy. Deleting
    /// on this machine deletes on the device. On a remote host it keeps
    /// running, sending each change, until Ctrl-C stops the sync.
    Start {
        /// Device name or id.
        device: String,
        /// Folder on this machine.
        local: PathBuf,
        /// Destination folder on the device.
        remote: Option<String>,
        /// Also skip this file or folder name at any depth (repeatable).
        #[arg(long = "ignore", value_name = "NAME")]
        ignore: Vec<String>,
        /// Sync .git, node_modules and .DS_Store too.
        #[arg(long)]
        no_default_ignore: bool,
        /// Refuse a folder with more files than this (default 10000).
        #[arg(long, value_name = "N")]
        max_files: Option<u64>,
        /// Return as soon as the sync starts, before the first copy ends
        /// (not on a remote host, where the sync runs while this command runs).
        #[arg(long)]
        no_wait: bool,
    },
    /// Stop a sync, by its id or the first characters of it.
    Stop { id: String },
    /// Running syncs, of every device or one.
    List {
        /// Device name or id (default: every device).
        device: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum JobsCmd {
    /// Running jobs.
    List {
        /// Include finished jobs.
        #[arg(long)]
        all: bool,
    },
    /// Wait for a job and print its result.
    Wait {
        /// Job id (`jidr jobs list`).
        job: String,
    },
    /// Cancel a job.
    Cancel {
        /// Job id (`jidr jobs list`).
        job: String,
    },
}

/// Where a command names a device. `remote.rs` reads these to pick the host
/// of `host/device` and strips the prefix in place, so no command has to know
/// about hosts and no argv is ever scanned: a file argument like
/// `mini/app.apk` stays a file. The matches below list every variant, so a new
/// command has to say whether it takes a device.
impl Cmd {
    /// Whether Ctrl-C ends it with work of its own: a recording is saved, a
    /// route or a controller is stopped.
    pub fn ends_on_ctrl_c(&self) -> bool {
        match self {
            Cmd::Record { .. }
            | Cmd::Phone {
                cmd: PhoneCmd::Record { .. },
            }
            | Cmd::Sim {
                cmd: SimCmd::Record { .. },
            } => true,
            Cmd::Gps {
                cmd: GpsCmd::Route { no_wait, .. },
            }
            | Cmd::Gamepad {
                cmd: GamepadCmd::Connect { no_wait, .. },
            } => !no_wait,
            _ => self.follows_log(),
        }
    }

    /// `logcat -f`, on a device or a phone.
    pub fn follows_log(&self) -> bool {
        matches!(
            self,
            Cmd::Logcat {
                follow: true,
                clear: false,
                ..
            } | Cmd::Phone {
                cmd: PhoneCmd::Logcat { follow: true, .. },
            }
        )
    }

    /// The command's single device argument (device, phone or simulator), if it has one.
    pub fn device_mut(&mut self) -> Option<&mut String> {
        match self {
            Cmd::Device { cmd } => match cmd {
                DeviceCmd::Details { device }
                | DeviceCmd::Clone { device, .. }
                | DeviceCmd::Reset { device, .. }
                | DeviceCmd::Edit { device, .. }
                | DeviceCmd::ConnectInfo { device }
                | DeviceCmd::Shell { device, .. }
                | DeviceCmd::Logs { device, .. } => Some(device),
                DeviceCmd::Create { .. }
                | DeviceCmd::Start { .. }
                | DeviceCmd::Stop { .. }
                | DeviceCmd::Hibernate { .. }
                | DeviceCmd::List { .. }
                | DeviceCmd::Delete { .. } => None,
            },
            Cmd::Install { device, .. }
            | Cmd::Push { device, .. }
            | Cmd::Pull { device, .. }
            | Cmd::Flash { device, .. }
            | Cmd::Logcat { device, .. }
            | Cmd::Identity { device, .. }
            | Cmd::Screenshot { device, .. }
            | Cmd::Record { device, .. } => Some(device),
            Cmd::Sync { cmd } => match cmd {
                SyncCmd::Start { device, .. } => Some(device),
                SyncCmd::List { device } => device.as_mut(),
                SyncCmd::Stop { .. } => None,
            },
            Cmd::Remote {
                cmd: RemoteCmd::Adb { device, .. },
            } => Some(device),
            Cmd::Phone { cmd } => cmd.phone_mut(),
            Cmd::Sim { cmd } => cmd.sim_mut(),
            Cmd::Root { cmd } => match cmd {
                RootCmd::Set { device, .. }
                | RootCmd::WritableSystem { device, .. }
                | RootCmd::Verify { device }
                | RootCmd::Status { device }
                | RootCmd::Helper { device }
                | RootCmd::AutoGrant { device, .. }
                | RootCmd::Module {
                    cmd: ModuleCmd::Install { device, .. },
                } => Some(device),
            },
            Cmd::Snapshot { cmd } => match cmd {
                SnapshotCmd::List { device }
                | SnapshotCmd::Save { device, .. }
                | SnapshotCmd::Load { device, .. }
                | SnapshotCmd::Delete { device, .. } => Some(device),
            },
            Cmd::Cert { cmd } => match cmd {
                CertCmd::Install { device, .. }
                | CertCmd::List { device }
                | CertCmd::Verify { device }
                | CertCmd::Remove { device, .. } => Some(device),
            },
            Cmd::Proxy { cmd } => match cmd {
                ProxyCmd::Set { device, .. }
                | ProxyCmd::Clear { device }
                | ProxyCmd::Show { device } => Some(device),
            },
            Cmd::Finger { cmd } => match cmd {
                FingerCmd::Touch { device, .. }
                | FingerCmd::Remove { device }
                | FingerCmd::Scenario { device, .. } => Some(device),
            },
            Cmd::Network { cmd } => match cmd {
                NetworkCmd::Loss { device, .. } | NetworkCmd::Dns { device, .. } => Some(device),
            },
            Cmd::Audio { cmd } => match cmd {
                AudioCmd::Inject { device, .. } | AudioCmd::Stop { device } => Some(device),
            },
            Cmd::Gps { cmd } => match cmd {
                GpsCmd::Set { device, .. }
                | GpsCmd::Route { device, .. }
                | GpsCmd::Pause { device }
                | GpsCmd::Resume { device }
                | GpsCmd::Speed { device, .. }
                | GpsCmd::Stop { device } => Some(device),
            },
            Cmd::Input { cmd } => match cmd {
                InputCmd::Tap { device, .. }
                | InputCmd::Swipe { device, .. }
                | InputCmd::Text { device, .. }
                | InputCmd::Key { device, .. }
                | InputCmd::Screen { device }
                | InputCmd::Tree { device, .. } => Some(device),
            },
            Cmd::Gamepad { cmd } => match cmd {
                GamepadCmd::Connect { device, .. } | GamepadCmd::Disconnect { device } => {
                    Some(device)
                }
                GamepadCmd::List => None,
            },
            Cmd::Base { cmd } => match cmd {
                BaseCmd::Create { device, .. } => Some(device),
                BaseCmd::Ls | BaseCmd::Rm { .. } => None,
            },
            // Pool leases and bases belong to one host: `--host` names it.
            // `jidr call` carries its device in `params.device` (remote.rs).
            Cmd::Daemon { .. }
            | Cmd::Image { .. }
            | Cmd::Profile { .. }
            | Cmd::Sdk { .. }
            | Cmd::Cache { .. }
            | Cmd::Budget
            | Cmd::Pool { .. }
            | Cmd::Settings { .. }
            | Cmd::Remote { .. }
            | Cmd::Server { .. }
            | Cmd::Doctor
            | Cmd::Uninstall { .. }
            | Cmd::Jobs { .. }
            | Cmd::Mcp { .. }
            | Cmd::Commands { .. }
            | Cmd::Skill { .. }
            | Cmd::Call { .. }
            | Cmd::Shell { .. }
            | Cmd::Completions { .. } => None,
        }
    }

    /// The device names of `device start|stop|hibernate|delete` (empty for every other command).
    pub fn device_names_mut(&mut self) -> &mut [String] {
        match self {
            Cmd::Device { cmd } => match cmd {
                DeviceCmd::Start { sel, .. }
                | DeviceCmd::Stop { sel, .. }
                | DeviceCmd::Hibernate { sel, .. }
                | DeviceCmd::Delete { sel, .. } => &mut sel.names,
                DeviceCmd::Create { .. }
                | DeviceCmd::List { .. }
                | DeviceCmd::Details { .. }
                | DeviceCmd::Clone { .. }
                | DeviceCmd::Reset { .. }
                | DeviceCmd::Edit { .. }
                | DeviceCmd::ConnectInfo { .. }
                | DeviceCmd::Shell { .. }
                | DeviceCmd::Logs { .. } => &mut [],
            },
            Cmd::Daemon { .. }
            | Cmd::Install { .. }
            | Cmd::Push { .. }
            | Cmd::Pull { .. }
            | Cmd::Sync { .. }
            | Cmd::Flash { .. }
            | Cmd::Logcat { .. }
            | Cmd::Phone { .. }
            | Cmd::Sim { .. }
            | Cmd::Image { .. }
            | Cmd::Profile { .. }
            | Cmd::Sdk { .. }
            | Cmd::Root { .. }
            | Cmd::Snapshot { .. }
            | Cmd::Cert { .. }
            | Cmd::Proxy { .. }
            | Cmd::Finger { .. }
            | Cmd::Network { .. }
            | Cmd::Identity { .. }
            | Cmd::Gps { .. }
            | Cmd::Screenshot { .. }
            | Cmd::Record { .. }
            | Cmd::Audio { .. }
            | Cmd::Input { .. }
            | Cmd::Gamepad { .. }
            | Cmd::Cache { .. }
            | Cmd::Budget
            | Cmd::Pool { .. }
            | Cmd::Base { .. }
            | Cmd::Settings { .. }
            | Cmd::Remote { .. }
            | Cmd::Server { .. }
            | Cmd::Doctor
            | Cmd::Uninstall { .. }
            | Cmd::Jobs { .. }
            | Cmd::Mcp { .. }
            | Cmd::Commands { .. }
            | Cmd::Skill { .. }
            | Cmd::Call { .. }
            | Cmd::Shell { .. }
            | Cmd::Completions { .. } => &mut [],
        }
    }
}

impl PhoneCmd {
    fn phone_mut(&mut self) -> Option<&mut String> {
        match self {
            PhoneCmd::Details { phone }
            | PhoneCmd::Screenshot { phone, .. }
            | PhoneCmd::Record { phone, .. }
            | PhoneCmd::Install { phone, .. }
            | PhoneCmd::Push { phone, .. }
            | PhoneCmd::Pull { phone, .. }
            | PhoneCmd::Logcat { phone, .. }
            | PhoneCmd::Shell { phone, .. }
            | PhoneCmd::Reboot { phone }
            | PhoneCmd::Tap { phone, .. }
            | PhoneCmd::Swipe { phone, .. }
            | PhoneCmd::Key { phone, .. }
            | PhoneCmd::Text { phone, .. }
            | PhoneCmd::Screen { phone }
            | PhoneCmd::Tree { phone, .. } => Some(phone),
            PhoneCmd::List => None,
        }
    }
}

impl SimCmd {
    fn sim_mut(&mut self) -> Option<&mut String> {
        match self {
            SimCmd::Details { sim }
            | SimCmd::Clone { sim, .. }
            | SimCmd::Slim { sim, .. }
            | SimCmd::Unslim { sim, .. }
            | SimCmd::Rename { sim, .. }
            | SimCmd::Boot { sim, .. }
            | SimCmd::Shutdown { sim }
            | SimCmd::Erase { sim, .. }
            | SimCmd::Delete { sim, .. }
            | SimCmd::Open { sim }
            | SimCmd::Screenshot { sim, .. }
            | SimCmd::Record { sim, .. }
            | SimCmd::Install { sim, .. }
            | SimCmd::Uninstall { sim, .. }
            | SimCmd::Apps { sim }
            | SimCmd::Launch { sim, .. }
            | SimCmd::Terminate { sim, .. }
            | SimCmd::Push { sim, .. }
            | SimCmd::Pull { sim, .. }
            | SimCmd::Log { sim, .. }
            | SimCmd::OpenUrl { sim, .. }
            | SimCmd::Location { sim, .. }
            | SimCmd::Route { sim, .. }
            | SimCmd::LocationClear { sim }
            | SimCmd::Appearance { sim, .. }
            | SimCmd::StatusBar { sim, .. }
            | SimCmd::Privacy { sim, .. }
            | SimCmd::Notify { sim, .. }
            | SimCmd::Pasteboard { sim, .. }
            | SimCmd::AddMedia { sim, .. }
            | SimCmd::TrustCert { sim, .. }
            | SimCmd::Tap { sim, .. }
            | SimCmd::Swipe { sim, .. }
            | SimCmd::Text { sim, .. }
            | SimCmd::Key { sim, .. }
            | SimCmd::Rotate { sim, .. }
            | SimCmd::Tree { sim, .. } => Some(sim),
            SimCmd::List
            | SimCmd::Runtimes
            | SimCmd::DeviceTypes
            | SimCmd::RuntimeDownload { .. }
            | SimCmd::Create { .. }
            | SimCmd::Lease { .. }
            | SimCmd::Release { .. }
            | SimCmd::Leases => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// Regression: `-f` was claimed by both `--filter` and `--follow`; clap
    /// panics on that at runtime in debug builds. Checks every subcommand.
    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    /// Regression: on Windows the usage line said `jidr.exe`, but `jidr` for
    /// the same line in `jidr shell`.
    #[test]
    fn usage_lines_name_jidr_whatever_the_binary_is_called() {
        let e = Cli::try_parse_from(["C:/Jidr/jidr.exe", "jobs", "wait"]).unwrap_err();
        assert!(e.to_string().contains("Usage: jidr jobs wait"), "{e}");
    }

    #[test]
    fn root_writable_system_takes_on_or_off() {
        let cli = Cli::try_parse_from(["jidr", "root", "writable-system", "Phone", "on"]).unwrap();
        match cli.cmd {
            Cmd::Root {
                cmd: RootCmd::WritableSystem { device, state },
            } => {
                assert_eq!(device, "Phone");
                assert!(state.enabled());
            }
            other => panic!("{other:?}"),
        }
        assert!(
            Cli::try_parse_from(["jidr", "root", "writable-system", "Phone", "maybe"]).is_err()
        );
    }

    /// #28: `--no-audio` turns the device's audio off; it's on by default.
    #[test]
    fn record_flags() {
        let cli =
            Cli::try_parse_from(["jidr", "record", "Phone", "--no-audio", "--fps", "60"]).unwrap();
        let Cmd::Record { no_audio, fps, .. } = cli.cmd else {
            panic!("not record");
        };
        assert_eq!((no_audio, fps), (true, Some(60)));
        let cli = Cli::try_parse_from(["jidr", "record", "Phone"]).unwrap();
        let Cmd::Record { no_audio, .. } = cli.cmd else {
            panic!("not record");
        };
        assert!(!no_audio);
    }

    #[test]
    fn audio_inject_flags() {
        let cli = Cli::try_parse_from([
            "jidr",
            "audio",
            "inject",
            "Phone",
            "a.pcm",
            "--rate",
            "16000",
            "--channels",
            "2",
            "--loop",
        ])
        .unwrap();
        let Cmd::Audio {
            cmd:
                AudioCmd::Inject {
                    rate,
                    channels,
                    repeat,
                    no_wait,
                    ..
                },
        } = cli.cmd
        else {
            panic!("not audio inject");
        };
        assert_eq!(
            (rate, channels, repeat, no_wait),
            (Some(16_000), Some(2), true, false)
        );
        // --channels describes headerless PCM, so it needs --rate.
        assert!(
            Cli::try_parse_from(["jidr", "audio", "inject", "P", "a.wav", "--channels", "2"])
                .is_err()
        );
        assert!(Cli::try_parse_from(["jidr", "audio", "stop", "P"]).is_ok());
    }

    #[test]
    fn gps_flags() {
        let gps = |args: &[&str]| {
            let all = ["jidr", "gps"].iter().chain(args);
            match Cli::try_parse_from(all).map(|c| c.cmd) {
                Ok(Cmd::Gps { cmd }) => Ok(cmd),
                Ok(other) => panic!("{other:?}"),
                Err(e) => Err(e),
            }
        };
        // South and west are negative, and options may come in between.
        let set = ["set", "Phone", "-33.86", "--altitude", "-2.5", "-151.2"];
        let GpsCmd::Set {
            lat, lon, altitude, ..
        } = gps(&set).unwrap()
        else {
            panic!("not gps set");
        };
        assert_eq!((lat, lon, altitude), (-33.86, -151.2, Some(-2.5)));

        let GpsCmd::Route {
            speed,
            repeat,
            no_wait,
            ..
        } = gps(&["route", "Phone", "a.gpx"]).unwrap()
        else {
            panic!("not gps route");
        };
        assert_eq!((speed, repeat, no_wait), (1.0, false, false));
        let GpsCmd::Route { speed, repeat, .. } =
            gps(&["route", "Phone", "a.kml", "--speed", "0.5", "--loop"]).unwrap()
        else {
            panic!("not gps route");
        };
        assert_eq!((speed, repeat), (0.5, true));

        for ok in [&["pause", "P"][..], &["resume", "P"], &["stop", "P"]] {
            assert!(gps(ok).is_ok(), "{ok:?}");
        }
        for bad in [&["set", "P", "1"][..], &["route", "P"], &["speed", "P"]] {
            assert!(gps(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn gamepad_flags() {
        let cli = Cli::try_parse_from(["jidr", "gamepad", "connect", "Phone", "--controller", "2"])
            .unwrap();
        let Cmd::Gamepad {
            cmd:
                GamepadCmd::Connect {
                    device,
                    controller,
                    no_wait,
                },
        } = cli.cmd
        else {
            panic!("not gamepad connect");
        };
        assert_eq!(
            (device.as_str(), controller, no_wait),
            ("Phone", Some(2), false)
        );
        assert!(Cli::try_parse_from(["jidr", "gamepad", "list"]).is_ok());
        assert!(Cli::try_parse_from(["jidr", "gamepad", "disconnect", "P"]).is_ok());
        assert!(Cli::try_parse_from(["jidr", "gamepad", "connect"]).is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("2h"), Ok(7200));
        assert_eq!(parse_duration("30m"), Ok(1800));
        assert_eq!(parse_duration("90s"), Ok(90));
        assert_eq!(parse_duration("45"), Ok(45));
        assert_eq!(parse_duration("1d"), Ok(86_400));
        for bad in ["", "h", "0m", "-1h", "2 hours"] {
            assert!(parse_duration(bad).is_err(), "{bad:?}");
        }
    }

    /// Regression: docs/root.md shows `jidr root auto-grant <device> on|off`,
    /// which used to fail to parse.
    #[test]
    fn root_auto_grant_parses() {
        for (arg, want) in [("on", true), ("off", false)] {
            let cli = Cli::try_parse_from(["jidr", "root", "auto-grant", "Phone", arg]).unwrap();
            match cli.cmd {
                Cmd::Root {
                    cmd: RootCmd::AutoGrant { device, state },
                } => {
                    assert_eq!(device, "Phone");
                    assert_eq!(state.enabled(), want);
                }
                other => panic!("{other:?}"),
            }
        }
        for bad in [vec!["Phone"], vec!["Phone", "maybe"], vec!["Phone", "true"]] {
            let args = ["jidr", "root", "auto-grant"].into_iter().chain(bad);
            assert!(Cli::try_parse_from(args).is_err());
        }
    }
}
