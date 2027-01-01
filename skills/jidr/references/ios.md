# iOS simulators with Jidr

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
