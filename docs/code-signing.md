# Code signing policy

Jidr is applying to the SignPath Foundation to sign its Windows files. Until it is accepted, they are unsigned: check them against the `SHA256SUMS.txt` of the [release](https://github.com/jidr-dev/jidr/releases/latest).

Once it is accepted: free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

## What is signed

- **Windows:** `jidr.exe`, `jidr-gui.exe` and the MSI, once SignPath accepts Jidr. Windows then shows "SignPath Foundation" as the publisher.
- **macOS:** the app and the DMG are signed with an Apple Developer ID and notarized by Apple.
- **Linux:** the files are not signed. Each release has their SHA-256.

Only files built from this repository are signed. GitHub Actions builds them from the release's tag, with the workflow in [`release.yml`](../.github/workflows/release.yml).

## Team

| Role | Who |
|---|---|
| Authors and reviewers | [AbdurahmanAlmehdi](https://github.com/AbdurahmanAlmehdi) |
| Approvers | [AbdurahmanAlmehdi](https://github.com/AbdurahmanAlmehdi) |

Every change from someone else is a pull request that a reviewer approves before it is merged. An approver approves each release before it is signed.

## Privacy

Jidr has no accounts and no telemetry. It sends nothing about you or your devices to the Jidr project. It connects to other computers only for what you use:

- **Google** (`dl.google.com`): the list of Android images, and the emulator and images you download.
- **GitHub:** Magisk, when you choose Full root, and the latest release, when you click "Check for updates".
- **OpenStreetMap:** the map in the GPS panel. You can set another map server.
- **Your own servers,** if you add remote hosts.

What you do inside a virtual device is between you and the apps in it.

## Changes to your computer

The Windows installer needs no administrator rights. It installs to `%LOCALAPPDATA%\Programs\Jidr`, adds that folder to your user `PATH` and adds a Start menu shortcut. To remove it, use Settings › Apps. [Jidr on Windows](cli.md#windows) has the details.

## Report a problem

If a signed file looks wrong, or you think the signing was misused, report it privately as [SECURITY.md](../SECURITY.md) describes.
