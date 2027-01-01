---
name: jidr-app-testing
description: "Test an Android app on a Jidr emulator: install an APK or run a Flutter or React Native app on the device's adb serial, then check a flow with screenshot, tap, swipe, type and the UI tree, and clean up the devices you created. Also covers iOS apps on a Jidr-leased iOS simulator (macOS with Xcode). Use when the user asks to run their Android or iOS app on an emulator and check that a screen or flow works, reproduce a bug on a device, or verify a UI change. Needs the jidr skill for creating and starting devices."
---

# Testing an app on a Jidr device

Use the jidr skill to get a running device first. Note its adb serial (`emulator-55xx`): `jidr device list` shows it in the SERIAL column. Use that serial everywhere below, never a guessed `emulator-5554`, which may be a device the user is using.

## 1. Get the app onto the device

An APK:

```bash
jidr install Phone build/app-release.apk --grant     # --grant: all runtime permissions
jidr install Phone base.apk split_config.arm64_v8a.apk split_config.en.apk   # split APKs: the base first, all in one command
jidr call app.launch '{"device":"Phone","package":"com.example.app"}'
```

Flutter (debug build with hot reload; the serial is the `-d` id):

```bash
flutter run -d emulator-5556
```

React Native: start Metro, then run `npx react-native run-android` with the serial (`--deviceId emulator-5556` on older CLIs, `--device emulator-5556` on newer ones; `--help` says which). With Expo, `npx expo run:android --device` asks which device to use.

For repeatable runs, turn animations off first:

```bash
jidr call dev.set '{"device":"Phone","animation_scale":0}'
```

## 2. Check the flow: look, act, look again

Repeat until the flow is done: take a screenshot, find the element, act on it, take another screenshot to see what happened. Don't act twice without looking in between.

With the Jidr MCP tools (when connected):

| Step | Tool |
|---|---|
| Look | `screenshot {device}`: the image, fitted in 1024×1024 |
| Find | `ui_dump {device}`: one line per element with its text, `#id`, state and the point to tap |
| Tap / swipe | `tap {device, x, y}`, `swipe {device, x1, y1, x2, y2}`: coordinates in the screenshot image (or `coords: "device"` for device pixels) |
| Type | `type_text {device, text, enter?}` into the focused field |
| Keys | `press_key {device, key}`: `GoBack`, `GoHome`, `Enter`… |
| Logs | `logcat_tail {device, lines?, filter?}` |

With the CLI (screen pixels; the screenshot is full size, so its coordinates match):

```bash
jidr --json screenshot Phone                                # read result.path to see it
jidr input tree Phone                                       # what is on screen, with the x,y to tap
jidr input tap Phone 540 1200
jidr input swipe Phone 540 1600 540 600 --ms 300
jidr input text Phone 'hello world'
jidr input key Phone back
jidr logcat Phone -n 200 --filter flutter:V
```

Tips:

- Each line of the UI tree ends with the element's centre and state: `*Button "Sign in" #submit 360,540 disabled` (`*`: can be tapped). Tap those points rather than guessing from the picture. `--full` (MCP: `full: true`) prints the whole XML, rarely worth its length.
- `ui_dump` takes several seconds. Use screenshots to follow progress and the tree only to find what to tap.
- If the app crashed or the screen didn't change, read the log before trying again: `jidr logcat Phone -n 200` (look for `FATAL EXCEPTION` or `AndroidRuntime`).
- A rotation check: `jidr call sensor.rotate '{"device":"Phone","angle":90}'`, screenshot, then back to `0`.
- A maps or delivery flow: `jidr gps set Phone 32.8872 13.1913`, or play a drive with `jidr gps route Phone ~/drive.gpx --speed 2 --no-wait` and end it with `jidr gps stop Phone`. Grant the app location first (`--grant` on install).
- A voice or speech flow: start it in the app, then play a WAV into the microphone with `jidr audio inject Phone ~/prompt.wav --no-wait` (8–48 kHz, mono or stereo); it plays as the app reads the microphone. End it with `jidr audio stop Phone`. Devices made with the `agent-lean` profile have no audio.
- A fingerprint login: enroll a finger once. Set a PIN (`adb -s emulator-5556 shell locksettings set-pin 1111`), open `adb -s emulator-5556 shell am start -a android.settings.FINGERPRINT_ENROLL`, enter the PIN, step through the intro, then repeat `jidr finger touch Phone` and `jidr finger remove Phone` until Android says the fingerprint was added. Then open the app's fingerprint prompt and play `jidr finger scenario Phone recognized` (succeeds), `unrecognized` (fails) or `dirty`, `partial`, `insufficient`, `too-fast`, `too-slow` (help messages; API 31 or later). With MCP: `command_run {command: "fingerprint.scenario", params: {device, scenario}}`, with `_` in the names (`too_fast`). "Nothing was authenticating" means the prompt wasn't open.
- To retry a flow from the same state, save a snapshot before it and load it between tries (`jidr snapshot save Phone start`, `jidr snapshot load Phone start`).

Report what you checked with the final screenshot, and the log lines for any failure.

## An iOS app on a simulator

On a Mac with Xcode, lease a simulator of your own (`jidr --json sim lease --slim`, or the MCP tool `simulator_lease`, which slims it by default so it uses about 1 GB of RAM instead of 4; iOS 18.5 or later) and use its `udid` as `device` everywhere. Build the app for the simulator (for example `xcodebuild -scheme MyApp -sdk iphonesimulator -destination id=<udid> build`, or `flutter build ios --simulator`), then install and launch it:

```bash
jidr sim install 0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30 build/Build/Products/Debug-iphonesimulator/MyApp.app
jidr sim launch 0D3F5A1C-7E2B-4C91-9A64-2B8E1F6D7C30 com.example.myapp
```

The loop is the same: `screenshot`, `ui_dump` (with MCP; `jidr sim tree` with the CLI) to find what to tap, then `tap`, `swipe` and `type_text`. There's no Back key on iOS: tap the app's own back button, or `press_key GoHome`. `type_text` types any text. Grant permissions up front instead of tapping the prompt with `command_run simulator.privacy {device, action: "grant", service: "photos", bundle}`, open deep links with `simulator.open_url`, and read the log with `logcat_tail` (`jidr sim log`). Release the simulator when done (`simulator_release`, or `jidr sim release`).

## 3. Clean up

Delete only the devices you created in this session (D5: devices you create are yours to delete). Leave the user's own devices running and untouched, and say what you removed.

```bash
jidr device stop Phone
jidr device delete Phone --yes
```

If the user wants to keep looking at the result, leave your device running and tell them its name instead.
