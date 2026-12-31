/** The pages, in menu order. `only` takes the named `##` sections, in that
 * order; `except` takes the whole file without them. */
export const pages = [
  {
    slug: "getting-started",
    title: "Getting started",
    description: "Install Jidr on a Mac, Linux or Windows, then create, boot and root your first device.",
    source: "README.md",
    only: ["Install", "Quick start (CLI)"],
  },
  {
    slug: "linux",
    title: "Jidr on Linux",
    menu: "Linux",
    description: "The AppImage, .deb and tarball, KVM setup, and what differs from the Mac.",
    source: "docs/cli.md",
    only: ["Linux"],
  },
  {
    slug: "windows",
    title: "Jidr on Windows",
    menu: "Windows",
    description: "The MSI and the zip, the Windows Hypervisor Platform, and what differs from the Mac.",
    source: "docs/cli.md",
    only: ["Windows"],
  },
  {
    slug: "root",
    title: "Root modes",
    description: "No root, Shell root and Full root with Magisk: how each works, how to verify and revert it, certificates, modules and build properties.",
    source: "docs/root.md",
  },
  {
    slug: "cli",
    title: "CLI reference",
    description: "Every jidr command and flag, JSON output, exit codes, and guides for proxies, certificates, synced folders, routes and phones.",
    source: "docs/cli.md",
    except: ["Linux", "Windows", "iOS simulators", "Changelog"],
  },
  {
    slug: "ios-simulators",
    title: "iOS simulators",
    description: "List, lease, drive and slim Xcode's simulators from the jidr command line.",
    source: "docs/cli.md",
    only: ["iOS simulators"],
  },
  {
    slug: "mcp",
    title: "AI agents (MCP)",
    description: "Connect Claude and other agents to Jidr: setup, every tool, devices of their own, remote hosts and the safety policy.",
    source: "docs/mcp.md",
    except: ["Measured latency (not gated)"],
  },
  {
    slug: "remote-hosts",
    title: "Remote hosts",
    menu: "Remote hosts (beta)",
    description: "In beta. Run devices on another Mac or Linux machine and use them from this one, over ssh or TLS.",
    source: "docs/remote.md",
    except: ["Measuring a screen stream", "What gate 0a measured"],
  },
  {
    slug: "protocol",
    title: "Control protocol",
    description: "The JSON-RPC protocol the app, the CLI and the MCP server share: transport, errors, events, and every command with its parameters.",
    source: "docs/control-protocol.md",
    except: ["Changelog"],
  },
];
