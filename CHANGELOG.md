# Changelog

## [0.16.0](https://github.com/jidr-dev/jidr/compare/v0.15.0...v0.16.0) (2027-01-01)


### Features

* **client:** a short outline of the screen, and a search over the commands ([766ccd0](https://github.com/jidr-dev/jidr/commit/766ccd0ec8739a7ef0b585d0b49c11c89a35b542))
* **cli:** install one skill that leads to the others ([c10eaaf](https://github.com/jidr-dev/jidr/commit/c10eaaff3b670961d594363b42157dd53a8ce024))
* **cli:** jidr skill prints the agent skills, and tells agents about them ([076b321](https://github.com/jidr-dev/jidr/commit/076b321fab60ee93d2772860d7474e8116b263d6))
* **cli:** jidr skill prints the guides and writes the skill where told ([32f4721](https://github.com/jidr-dev/jidr/commit/32f4721c4e18c0149d7d1eec1dcafb610d17b68e))
* **cli:** short answers for agents and scripts ([3482cd2](https://github.com/jidr-dev/jidr/commit/3482cd2c03397b4c17601e53c4223186f7c882f3))
* less memory, short answers for agents, jidr skill, and a faster CI ([28840ba](https://github.com/jidr-dev/jidr/commit/28840bac473b66497474d34bc4789d10b211f7e8))
* **mcp:** answer once, briefly, and with what the next call needs ([f9dd026](https://github.com/jidr-dev/jidr/commit/f9dd0269fdb6d39a106a7f07bf2a042de98d0152))
* **site:** light pages everywhere, a dark mode, and an updated Genymotion comparison ([d0ef726](https://github.com/jidr-dev/jidr/commit/d0ef7268b235de15302dd25fae0a32b7a251ccfb))


### Bug Fixes

* **adb:** retry a UI dump while the screen is still moving ([e56c475](https://github.com/jidr-dev/jidr/commit/e56c4753a8a1ae1c6900d29596ea5095e1302543))
* **backend:** wait for Android's first-boot setup before a device counts as booted ([89e0d68](https://github.com/jidr-dev/jidr/commit/89e0d68b19cc5ba3483ceac907301f8bf4cb2d45))
* **daemon:** count a phone's guest RAM once on macOS ([e250929](https://github.com/jidr-dev/jidr/commit/e2509297af5e31ea5544c4e10a55a9e430f69be9))
* **daemon:** don't lose or roll back a device when the daemon restarts during its start ([9327690](https://github.com/jidr-dev/jidr/commit/932769090d0259022922a3c516cc11a52911b76a))
* **daemon:** let an Android 17 phone keep less than 4 GB of RAM ([ca623c5](https://github.com/jidr-dev/jidr/commit/ca623c5f89f7c885c63205e41742bbc9cc8be118))
* **deps:** update ab_glyph to match owned_ttf_parser ([d1fc2ae](https://github.com/jidr-dev/jidr/commit/d1fc2ae647a0edb5b99bdfdd2dfbb12a7e138854))
* join 6 fixes from aioue, and update every crate ([b0e8468](https://github.com/jidr-dev/jidr/commit/b0e8468dd74054f0e79541021a65cb859bc36d79))
* make widgets_core_commands reliable ([94c3ee7](https://github.com/jidr-dev/jidr/commit/94c3ee75dda81086ec9fb897f08f0f74bc5a0fbd))

## [0.15.0](https://github.com/jidr-dev/jidr/compare/v0.14.0...v0.15.0) (2026-12-30)


### Features

* **site:** Features, Releases and Docs pages, and a menu that opens them ([bfca679](https://github.com/jidr-dev/jidr/commit/bfca679cbcaf290a3b7a0ccca3df92a40066a5bc))
* **site:** Features, Releases and Docs pages, and a menu that opens them ([c9a738d](https://github.com/jidr-dev/jidr/commit/c9a738d5ef94443ccdd402535846a7ff1ad701b7))
* **site:** landing page with roots that grow on scroll, colour tiles and downloads for Mac, Linux and Windows ([ac0c308](https://github.com/jidr-dev/jidr/commit/ac0c3084b30e888fd0f05188e3a5cc32effa5fa8))
* **site:** language menu behind a globe button, one name per language, header on one line ([d4d3c4d](https://github.com/jidr-dev/jidr/commit/d4d3c4dcae433e67e1e2d5dcefdd74c9df2ae17e))
* **site:** new landing page for Mac, Linux and Windows, and a language menu ([f02fc72](https://github.com/jidr-dev/jidr/commit/f02fc72455988c9e3f2b7a4e013b6e30af055ab2))


### Bug Fixes

* **backend:** don't panic when the emulator accepts the shutdown ([36e38cc](https://github.com/jidr-dev/jidr/commit/36e38cc65b6a5a060977da5c450c41c951cd5646))
* **cli:** always fail when a followed log ends, also with the daemon ([5811888](https://github.com/jidr-dev/jidr/commit/5811888465ec15b7879ef791dc9208587a1ebb3f))
* **cli:** catch a Ctrl-C while a recording or a route is starting ([863ff9e](https://github.com/jidr-dev/jidr/commit/863ff9e9a05423b9b00a1aae9a25b1c02b38a907))
* **cli:** deny direct prints, and don't panic on a closed daemon log ([48e37f9](https://github.com/jidr-dev/jidr/commit/48e37f9d5364340fae6ec409b825f8818a04eff3))
* **cli:** end logcat -f on a Ctrl-C while lines wait, and queue them without a limit ([e82f09b](https://github.com/jidr-dev/jidr/commit/e82f09b91d6431fc4e208a0fa88ddf3ca1149d2b))
* **cli:** go on with logcat -f after a remote host reconnects ([70fc79f](https://github.com/jidr-dev/jidr/commit/70fc79f14989e1af86093f8a848925d833b0171e))
* **cli:** say when a server is too old to go on with a followed log ([b89903d](https://github.com/jidr-dev/jidr/commit/b89903dee19c19a0c6311dd4a965c278d06a8567))
* **cli:** stop a job again until it can be stopped ([2b14d62](https://github.com/jidr-dev/jidr/commit/2b14d620dda8c81929bdcf0f8d8845303a1546b7))
* **core:** let only a real path in a KML file hide the others ([38ca921](https://github.com/jidr-dev/jidr/commit/38ca921717d1e14704bca63e7f74286f507acedf))
* **daemon:** end every sync batch with an event, and keep failed deletions ([f39e2ad](https://github.com/jidr-dev/jidr/commit/f39e2ad889477f485930ff2a2ed0562bc415a1ee))
* **daemon:** list simulators for the budget until the poller has ([6099d78](https://github.com/jidr-dev/jidr/commit/6099d7842b7d797cfb11034358132c29900e9042))
* **daemon:** push nothing into a synced folder that couldn't be prepared ([3e1fcd8](https://github.com/jidr-dev/jidr/commit/3e1fcd884b67d4281cb1ff1289553edecdd39d53))
* **daemon:** push only into device folders of a sync that are ready ([6222cbb](https://github.com/jidr-dev/jidr/commit/6222cbb607587e5314e2113020b1401a9f13f194)), closes [#289](https://github.com/jidr-dev/jidr/issues/289)
* **daemon:** retry failed files of a synced folder apart from new changes ([76a45ac](https://github.com/jidr-dev/jidr/commit/76a45ac0798edd199325e7cfe4a7fdd0c429389c))
* **daemon:** wait at most 2 s for the simulators in a budget decision ([cd3ed31](https://github.com/jidr-dev/jidr/commit/cd3ed312a24f196e3bd994ac5c3934afce1b1d62))
* **input:** refuse unknown key names and type a literal %s as written ([4153120](https://github.com/jidr-dev/jidr/commit/41531207625ecee096e66f9cd190429f7bca50a9))
* join 15 reviewed fixes from aioue, with the conflicts resolved ([cea42bc](https://github.com/jidr-dev/jidr/commit/cea42bc8e0f7a3763cfa048e2103569015fef90a))
* **root:** keep the chosen Magisk APK when the build props change ([60c6986](https://github.com/jidr-dev/jidr/commit/60c6986d1311f7b06cc110133bea834c4cd9a05a))
* **tls:** notice a dead connection within a minute on Linux, also mid-send ([b4ad0f7](https://github.com/jidr-dev/jidr/commit/b4ad0f71a20e82f200faa7fce565eed39cbd6abf))
* **tls:** notice a dead connection within a minute on Linux, also mid-send ([95dc2e4](https://github.com/jidr-dev/jidr/commit/95dc2e4858ae3877b88bb931f73f7ff6891bf71a)), closes [#290](https://github.com/jidr-dev/jidr/issues/290)
* **ui:** don't lose a Cancel in Setup before the download has a job ([d2c4320](https://github.com/jidr-dev/jidr/commit/d2c432080d462753ed5889b54d466f0bd104fe7b))
* **ui:** end the Full root sheet's wait when a boot someone else started fails ([b3a7b5f](https://github.com/jidr-dev/jidr/commit/b3a7b5f632bbc562a9cfe1e8612b322d0aaee88d))
* **ui:** give the keyboard back at once when a sheet closes ([937c45b](https://github.com/jidr-dev/jidr/commit/937c45b293a3a1c4aaa51ed867587d84d4048775))
* **ui:** keep reading the device log while the daemon's health is checked ([e4b0bbf](https://github.com/jidr-dev/jidr/commit/e4b0bbf4715f12db3aa2e2518f0da2f618818a70))
* **ui:** keep the auto-grant toggle where it was when the change is refused ([74234f5](https://github.com/jidr-dev/jidr/commit/74234f52af82c53573026215f3241cd9a6f3da8a))
* **ui:** keep the keyboard in the palette, and screen readers off the page behind a sheet ([5be0748](https://github.com/jidr-dev/jidr/commit/5be0748475db24d14468a81e501d5c2c970d7bef))
* **ui:** keep the keyboard with the window and on the open sheet ([7acf4af](https://github.com/jidr-dev/jidr/commit/7acf4afc005be5d488228f700e3ed76586a2c98a))
* **ui:** make ⌘S work on the Snapshots page and always report a failed start ([20fb675](https://github.com/jidr-dev/jidr/commit/20fb67597b9017588cbfcc9637e05fc138f14535))
* **ui:** name the device a snapshot is saved of, whichever tab is open ([9f4e704](https://github.com/jidr-dev/jidr/commit/9f4e7048aec354c5639587f88fad7bb95c425d38))
* **ui:** say why root setup was refused instead of blaming the download ([7eb0d48](https://github.com/jidr-dev/jidr/commit/7eb0d48426452fddd934ddd1d877dfbc9cd5196a))
* **ui:** show each device's own Loop setting, and keep a typed proxy host ([aa498a1](https://github.com/jidr-dev/jidr/commit/aa498a1676f93cd77e24494fa24e94f3c64593a1))
* **widgets:** leave a screenshot alone when the rotation is unknown ([b8023cb](https://github.com/jidr-dev/jidr/commit/b8023cb2d39f6ec76c778e1a96a7a26427c3fcd2))
* **widgets:** refuse W3C keys the emulator has no key code for, and log their source ([658be94](https://github.com/jidr-dev/jidr/commit/658be949b1481b8c411428143324927917ce4b51))

## [0.14.0](https://github.com/jidr-dev/jidr/compare/v0.13.0...v0.14.0) (2026-12-29)


### Features

* **mcp:** warn when proxy_set's host is a saved host's name ([558d03a](https://github.com/jidr-dev/jidr/commit/558d03af784485cb8cab91facce1c3508ef3296c))


### Bug Fixes

* check agent_owned edits over MCP and logcat filters ([60829b9](https://github.com/jidr-dev/jidr/commit/60829b91a0b5695dbf996453ad020bef94e81bc7))
* **cli:** stop launchd from throttling the server daemon ([a7be652](https://github.com/jidr-dev/jidr/commit/a7be652168323ef21eb6f15c304bc405d3e3a6e0))
* **cli:** write the MCP config backup with owner-only permissions ([2ae772b](https://github.com/jidr-dev/jidr/commit/2ae772b947461bdf2ccb561df4b18abfc7d49e46))
* **daemon:** close an unpaired connection on its first invalid line ([774d6f8](https://github.com/jidr-dev/jidr/commit/774d6f829a289b3ec7d7f3450d1d8a464b61f382))
* **mcp:** place on the next host when the first is lost before the lease ([679a005](https://github.com/jidr-dev/jidr/commit/679a0051530770ea0e43a7784671497984537623))
* **mcp:** run a command on the device whose owner was checked ([3db2149](https://github.com/jidr-dev/jidr/commit/3db2149049076691a52fcc915a9c88e03140f0a0))
* **scripts:** find a sibling worktree's target/ on Linux ([58b7c12](https://github.com/jidr-dev/jidr/commit/58b7c120457d8a31a319a7cca995607011c4d67b))
* tighten checks in MCP, the daemon and uninstall ([a6db48e](https://github.com/jidr-dev/jidr/commit/a6db48edc4d0e904c18017762497ad6138b5f652))
* **widgets:** let only a local client choose the host webcam ([16d8e7b](https://github.com/jidr-dev/jidr/commit/16d8e7b067407cd1d772773d754b7326d2fb730f))

## [0.13.0](https://github.com/jidr-dev/jidr/compare/v0.12.0...v0.13.0) (2026-12-25)


### Features

* **cli:** install split APKs ([f9572e7](https://github.com/jidr-dev/jidr/commit/f9572e73428905505783cbf0c952f74680937af3))


### Bug Fixes

* **adb:** follow logcat past a line that isn't UTF-8 ([29e8d98](https://github.com/jidr-dev/jidr/commit/29e8d98766c5d9a0116a02f6f9a587f98190de7a))
* **adb:** follow logcat past a line that isn't UTF-8 ([df9cddc](https://github.com/jidr-dev/jidr/commit/df9cddcadc04bcfdce50745b5c6efd7d9fe9a48b))
* **adb:** install without -R where Android doesn't know it ([9478999](https://github.com/jidr-dev/jidr/commit/9478999676e6b9d4a9f34b65759e905874e68e04))
* **adb:** read the screen rotation from the window manager ([8d5b841](https://github.com/jidr-dev/jidr/commit/8d5b84158aa38764c07b203b0c9c7487541ff613))
* **adb:** refuse to replace with --no-replace and say why installs fail ([6ef28ee](https://github.com/jidr-dev/jidr/commit/6ef28ee7111c9a2f42be552cfbbfe1bb1ec1e4c4))
* **adb:** take turns for UI dumps of one device ([dbda0e4](https://github.com/jidr-dev/jidr/commit/dbda0e47c12aed626a1552c8989bb676e404ad79))
* **cli:** copy a local shell command's output as raw bytes ([9e5c868](https://github.com/jidr-dev/jidr/commit/9e5c868d94eb568184baf7394c4110c31e9bff14))
* **cli:** describe blank arguments and point boot timeouts at device logs ([fd4b887](https://github.com/jidr-dev/jidr/commit/fd4b887a925605f921cb20b2cac4a216e78396a0))
* **cli:** describe blank arguments and point boot timeouts at device logs ([2801f3a](https://github.com/jidr-dev/jidr/commit/2801f3a1f5fcf8fd39db891ff91cd14440b1285b))
* **cli:** don't add the current device to a mistyped name in `jidr shell` ([6d3c2a2](https://github.com/jidr-dev/jidr/commit/6d3c2a20cc6eafa0fb36467d3177705eed6aec42))
* **cli:** keep a local shell command's stdout when stderr is closed ([a584f28](https://github.com/jidr-dev/jidr/commit/a584f28fd545c966839351174d8ed5c9fdfec829))
* **cli:** leave bases and leased clones out of `--all` ([c6d0f6d](https://github.com/jidr-dev/jidr/commit/c6d0f6da704f2e560ae5719362f8d0a44f087ddc))
* **cli:** print one JSON document when a shell command fails ([c4fad9e](https://github.com/jidr-dev/jidr/commit/c4fad9e5a10e079087e95f18010899bf849a3fde))
* **cli:** start logcat -f at the last lines given with -n ([51cf765](https://github.com/jidr-dev/jidr/commit/51cf765b9a12889dfea5c1b2b6f70896930393ef))
* **daemon:** cold boot when an unfinished quick-boot state can't be removed ([c1adf3c](https://github.com/jidr-dev/jidr/commit/c1adf3c53fc17f9eeaf98234a4505af840bae6fe))
* **daemon:** don't auto-hibernate a device while a command runs on it ([1c533c1](https://github.com/jidr-dev/jidr/commit/1c533c13b18ae130d7eed5d110591304d44ee9fb))
* **daemon:** don't keep a quick-boot snapshot cut off by stop ([5541184](https://github.com/jidr-dev/jidr/commit/5541184eed3d5b65e07e8cadc1ca182569b138ee))
* **daemon:** don't overflow the age in cache.prune ([70ad20d](https://github.com/jidr-dev/jidr/commit/70ad20df63cb42783e83f9a7845943d0dbefbac2))
* **daemon:** don't overflow the age in cache.prune, and keep the fuzz test off real simulators ([a688f87](https://github.com/jidr-dev/jidr/commit/a688f87878df3614af8dde675a83bde325dbfae5))
* **daemon:** don't read every phone's battery before each phone command ([d93dbc2](https://github.com/jidr-dev/jidr/commit/d93dbc2de02c16359e07d30d224f8d686e138d44))
* **daemon:** keep a hibernated device hibernated across a daemon restart ([95283af](https://github.com/jidr-dev/jidr/commit/95283af92c755b77022acff6c777215d87cdf621))
* **daemon:** keep pool leases across a daemon restart ([b0963ee](https://github.com/jidr-dev/jidr/commit/b0963eea8d66a9bc2c4a7b19f7b71cdd4b8dac6e))
* **daemon:** keep saving the quick-boot state of a resumed device ([0c10573](https://github.com/jidr-dev/jidr/commit/0c10573f12c6b1dff19ee7dc16ef3784936011bc))
* **daemon:** limit the remembered footprint in the RAM budget ([22735df](https://github.com/jidr-dev/jidr/commit/22735dfd18697864cd4af30d3e3ba2d7b399db01))
* **daemon:** refuse reset and delete on bases and leased clones ([520f72b](https://github.com/jidr-dev/jidr/commit/520f72b84ccb9232bacb482806a8d80a368fbd16))
* don't act on a device or phone that wasn't named ([2dd2d6a](https://github.com/jidr-dev/jidr/commit/2dd2d6ac90e205e1bad1885fdf45708d549f1fd6))
* don't reload the app for every chunk of a download ([fc76e7b](https://github.com/jidr-dev/jidr/commit/fc76e7bf611adc74ad767a02a7e372e29511ba61))
* don't start PowerShell for every RAM budget check on Windows ([5806196](https://github.com/jidr-dev/jidr/commit/58061964a981bcca5bf1edcdca2daf8b876f8565))
* join 13 reviewed fixes from aioue ([f4b42a4](https://github.com/jidr-dev/jidr/commit/f4b42a44290a9ece11580040bc8f28705cdf721d))
* **mcp:** keep a stopped device from falling back to a phone ([e310dbb](https://github.com/jidr-dev/jidr/commit/e310dbb7e176ecd70957ad228a6ca33b7f18e1b2))
* **mcp:** never allow physical.shell through an agent-owned device's name ([a141053](https://github.com/jidr-dev/jidr/commit/a14105349111337752bce104120666d2ef89761c))
* **mcp:** never allow physical.shell through an agent-owned device's name ([8709bb8](https://github.com/jidr-dev/jidr/commit/8709bb861fe8880fcffc3584c2b2318d76e2c43d))
* **mcp:** read the screen size once per swipe ([7c05579](https://github.com/jidr-dev/jidr/commit/7c05579dc4f885799459b6b95896b1bb817d6985))
* **mcp:** read the screen size once per swipe ([b24c09f](https://github.com/jidr-dev/jidr/commit/b24c09f0085e51c5ccbd5c81f6d08dc236da1718))
* **ui:** apply the footprint limit in the app's cost model ([1431338](https://github.com/jidr-dev/jidr/commit/1431338f2b1bdc76c8824e60a92febe67b925804))
* **ui:** stop the phone and simulator screens while the window is hidden ([2941f5a](https://github.com/jidr-dev/jidr/commit/2941f5a8fa46567215780b7727481d414d95a438))
* **widgets:** launch an activity with a $ in its name ([a9fc0fe](https://github.com/jidr-dev/jidr/commit/a9fc0fe87775c62f3d59ed78545debcacb5deb02))

## [0.12.0](https://github.com/jidr-dev/jidr/compare/v0.11.0...v0.12.0) (2026-12-23)


### Features

* **backend:** host GPU on Windows desktops ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([da6a4c6](https://github.com/jidr-dev/jidr/commit/da6a4c6583f21e436353d713a1cec505d517c51b))
* **backend:** screen frames and live input for a running emulator ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([172ca67](https://github.com/jidr-dev/jidr/commit/172ca6760788562c070496d628bf7f636f40d3fd))
* **cli:** add screenshot, gps and root module install ([#168](https://github.com/jidr-dev/jidr/issues/168)) ([50de3f0](https://github.com/jidr-dev/jidr/commit/50de3f01a52dbf4ce4955308689319824a927d68))
* **cli:** device list --all-hosts and host completion ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([0221cf1](https://github.com/jidr-dev/jidr/commit/0221cf17105299c383a00f2fac57a90476d95e9d))
* **client:** connect to a host through ssh ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([2f9e104](https://github.com/jidr-dev/jidr/commit/2f9e1044cf200d6464ca7ad62b163ab606db4dfe))
* **client:** hosts.json and host/device names ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([1d0ab91](https://github.com/jidr-dev/jidr/commit/1d0ab918baca749d4a459593dcfab30781302778))
* **client:** jidr:// hosts over TLS ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([de5eeed](https://github.com/jidr-dev/jidr/commit/de5eeed98b922d2de0c30672a8d6c5928ce3e03b))
* **client:** mirror a local folder into a remote sync ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([31db74e](https://github.com/jidr-dev/jidr/commit/31db74e79cc1eec18ec2bb300a02c58fe52dd8ae))
* **client:** open streams to a local or remote daemon ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([dfeff84](https://github.com/jidr-dev/jidr/commit/dfeff845074300f360a76926236953e35055e4ad))
* **client:** placement across hosts and reserved host names ([#136](https://github.com/jidr-dev/jidr/issues/136), D58) ([8ceaced](https://github.com/jidr-dev/jidr/commit/8ceaceddad8068152214f47cc35510b0421d0b3c))
* **client:** reconnect remote connections with backoff ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([8fecf87](https://github.com/jidr-dev/jidr/commit/8fecf87415552c0ca893e9afbc3ca3880211dac4))
* **client:** screen streams and a screen probe example ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([d82da59](https://github.com/jidr-dev/jidr/commit/d82da59c597b7e38790d0c8d4bbf95d88b3803aa))
* **client:** upload and download command files on remote hosts ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([63dafd0](https://github.com/jidr-dev/jidr/commit/63dafd0fbdb6b526b891b1948e451638ee37c79d))
* **cli:** install, push, pull and capture on remote hosts ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([e80938a](https://github.com/jidr-dev/jidr/commit/e80938a40676933cbb8ef70b6af074a32b01eed6))
* **cli:** interactive phone shells on remote hosts ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([2f3a7d1](https://github.com/jidr-dev/jidr/commit/2f3a7d1c234f42887bfb9dd0037829c4d2503fd2))
* **cli:** jidr daemon dial and jidr daemon --server ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([b7e6d7e](https://github.com/jidr-dev/jidr/commit/b7e6d7e047d2916ec66117de17589c5c22af128e))
* **cli:** jidr device shell ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([77417d7](https://github.com/jidr-dev/jidr/commit/77417d7c9ea3fcd3d9e23ddd451bf078ed85ee4f))
* **cli:** jidr remote adb ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([e6ef1e9](https://github.com/jidr-dev/jidr/commit/e6ef1e957491f82e0134c8beeda91275ab62770a))
* **cli:** jidr remote and --host ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([2b08d6a](https://github.com/jidr-dev/jidr/commit/2b08d6adf47a54a23aeea7104bcd372a6bc42f96))
* **cli:** jidr server install and uninstall ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([bb4f355](https://github.com/jidr-dev/jidr/commit/bb4f3555049d5df9e5e4227b4e792fdf78a25c63))
* **cli:** jidr server listen, pair and clients, and remote add --pair ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([1ff0a08](https://github.com/jidr-dev/jidr/commit/1ff0a08ff5cc0133169480bbc97ded25b2b86084))
* **cli:** jidr server status ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([34bf1ba](https://github.com/jidr-dev/jidr/commit/34bf1ba9758ce3b3c78d038da908a8c758f8f1be))
* **cli:** jidr sync on remote hosts ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([3a470e4](https://github.com/jidr-dev/jidr/commit/3a470e489def073053ac0fa1831a64584b96976f))
* **core:** declare path params on commands ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([207c1f6](https://github.com/jidr-dev/jidr/commit/207c1f63dfac29c230ec97f2fc56c11b82a9383e))
* **core:** screen stream types for stream.open ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([de43eab](https://github.com/jidr-dev/jidr/commit/de43eab2f9ab9b7afe029bdabfadd23bb6d1b602))
* **core:** stream frames for stream.open ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([7e88795](https://github.com/jidr-dev/jidr/commit/7e887955af34db047b77a3e2716b6f5f96beaba9))
* **daemon:** accept remote connections over TLS ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([e97d160](https://github.com/jidr-dev/jidr/commit/e97d16070ac9fc87eacad5b8afa8510a4d19c423))
* **daemon:** base.list reports each base's expected cost ([#136](https://github.com/jidr-dev/jidr/issues/136), D58) ([94ae0c8](https://github.com/jidr-dev/jidr/commit/94ae0c850c74e1b286ac719496f1c0ce0fe6e9ac))
* **daemon:** confine remote connections to the transfers folder ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([de34555](https://github.com/jidr-dev/jidr/commit/de3455596ce7646d3f97d0565fe46603371100c1))
* **daemon:** default remote outputs into the transfers folder ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([118cc10](https://github.com/jidr-dev/jidr/commit/118cc10780e09ddbb6062435b23f104ef79dc57b))
* **daemon:** keep sync staging folders out of transfer expiry and listing ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([67695b7](https://github.com/jidr-dev/jidr/commit/67695b74d88d39f6da4210e1bb7b9d4413f616dc))
* **daemon:** list and revoke paired clients ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([7ea393e](https://github.com/jidr-dev/jidr/commit/7ea393e9b047e017d52229e026bb19cb899c4134))
* **daemon:** mark dial connections remote and match them by protocol ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([8807568](https://github.com/jidr-dev/jidr/commit/8807568265634cafa118186f0ffde7bce2f6aea0))
* **daemon:** one-time pairing with server.pair and pair ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([d75955d](https://github.com/jidr-dev/jidr/commit/d75955d9c2fe152b8f471f8fbee453d2c5b0bedd))
* **daemon:** re-bind leases to a new connection after a reconnect ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([aaf883f](https://github.com/jidr-dev/jidr/commit/aaf883f8b1d3985774da2fa140c028a14eb5c8c3))
* **daemon:** remote syncs into a staging folder ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([d643d72](https://github.com/jidr-dev/jidr/commit/d643d721508d5ec9aa77509e9131956f17d76e95))
* **daemon:** remote_paths and transfers_max_mb settings ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([8acf807](https://github.com/jidr-dev/jidr/commit/8acf8074f956344423a66eb85e03a59a7a8025e7))
* **daemon:** screen streams for iOS simulators ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([6983e58](https://github.com/jidr-dev/jidr/commit/6983e58e34598250be87c465ac2f9ae805a33c66))
* **daemon:** screen streams for USB phones ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([801501b](https://github.com/jidr-dev/jidr/commit/801501b20996705fb28a5a808525e7305f212d0f))
* **daemon:** server.listen ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([4112050](https://github.com/jidr-dev/jidr/commit/411205031017b46d4202758d46acd330b429eb30))
* **daemon:** shell pipes for emulators and phones ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([cbb38b7](https://github.com/jidr-dev/jidr/commit/cbb38b7d22e8f79a5b8a03dfed1187ad8967296a))
* **daemon:** stream.open kind screen for emulators, as JPEG ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([cbc4561](https://github.com/jidr-dev/jidr/commit/cbc4561f87dfee0c10904f71f61b994daf89d37c))
* **daemon:** stream.open with adb pipes ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([c8bb368](https://github.com/jidr-dev/jidr/commit/c8bb3683b7dc9a9cbb539e0e86ac8e9ab1897f00))
* **daemon:** touch, key, wheel and text input on emulator screen streams ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([1fefa9d](https://github.com/jidr-dev/jidr/commit/1fefa9d2d87c93f475bcbd63614195b4cd7e6615))
* **daemon:** transfer.put into a sync's staging folder ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([7e8c331](https://github.com/jidr-dev/jidr/commit/7e8c331e11975fa69f1eff983308c2bda389b479))
* **daemon:** transfers folder and transfer commands ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([b220818](https://github.com/jidr-dev/jidr/commit/b2208186ad6851bd90be4c9d42343d3cfef13c59))
* **daemon:** watch-only screen streams don't keep a device awake ([#203](https://github.com/jidr-dev/jidr/issues/203)) ([fb20dfa](https://github.com/jidr-dev/jidr/commit/fb20dfa5f0955c74020c8dce9c2dc68d83a95c28))
* **gui:** Windows executable, icon and version info ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([902b86c](https://github.com/jidr-dev/jidr/commit/902b86cc54f9abb8aa4a23a6439e11826b1ef516))
* live device screens over stream.open ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([b4383fc](https://github.com/jidr-dev/jidr/commit/b4383fcaa7f3d76133bbdbe7f7b61bca228fd044))
* MCP, server install and the guide for remote hosts ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([f8c9927](https://github.com/jidr-dev/jidr/commit/f8c99275d415f9e5277f8c5284a1902878fdf79b))
* **mcp:** agents across hosts ([#136](https://github.com/jidr-dev/jidr/issues/136), D58) ([9364e9d](https://github.com/jidr-dev/jidr/commit/9364e9d117ac92f45eb68c6a3cc76caf4929157f))
* **mcp:** host in command_run, command_list and jobs ([#136](https://github.com/jidr-dev/jidr/issues/136), D58) ([f5bc61b](https://github.com/jidr-dev/jidr/commit/f5bc61b45ea6cc067a1c0b85eb59b96b2afaf7a8))
* **mcp:** hosts_list and host "any" placement ([#136](https://github.com/jidr-dev/jidr/issues/136), D58) ([d35d27d](https://github.com/jidr-dev/jidr/commit/d35d27d7704fad487ec54d7dd2b11f6ba03f0cdd))
* **mcp:** lease devices on a chosen host ([#136](https://github.com/jidr-dev/jidr/issues/136), D58) ([46ab57c](https://github.com/jidr-dev/jidr/commit/46ab57c3eb83766400ebb6504533e496066287ac))
* **mcp:** one jidr mcp serves every saved host ([#136](https://github.com/jidr-dev/jidr/issues/136), D58) ([dd2860f](https://github.com/jidr-dev/jidr/commit/dd2860f444589d2c8669aca4b9d93718e6308fc4))
* **mcp:** renew leases after a reconnect ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([32103d2](https://github.com/jidr-dev/jidr/commit/32103d2599cf081a6494670ec97e8a0cbc5afcc4))
* **mcp:** serve a remote host with jidr mcp --host ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([a3b7ef1](https://github.com/jidr-dev/jidr/commit/a3b7ef12e3368f1da147dfead5079c109d9c3755))
* **packaging:** per-user Windows MSI ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([6f4be32](https://github.com/jidr-dev/jidr/commit/6f4be3221c65912dfda161d7852810ab069bab48))
* remote hosts over TLS with one-time pairing ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([69cd799](https://github.com/jidr-dev/jidr/commit/69cd799003a21ab1ba5e2525dac6ca4643a6de75))
* remote hosts, client and CLI ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([120bdc9](https://github.com/jidr-dev/jidr/commit/120bdc9671fc60d136edd92ed67c5b39b703b7da))
* remote hosts, server side ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([2d2775f](https://github.com/jidr-dev/jidr/commit/2d2775f5e8f1e82a176f6426d21f99888cc82aaa))
* remote pipes, jidr remote adb and remote shells ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([8431ef3](https://github.com/jidr-dev/jidr/commit/8431ef306aeb3843d17865f61f6e65956e957055))
* screenshot, gps and root module commands, a live preview, regression tests ([#168](https://github.com/jidr-dev/jidr/issues/168), [#176](https://github.com/jidr-dev/jidr/issues/176), [#203](https://github.com/jidr-dev/jidr/issues/203)) ([bc1638c](https://github.com/jidr-dev/jidr/commit/bc1638c7641d16389fbfddf1bfdec820cca7d1ae))
* synced folders on remote hosts ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([eb11337](https://github.com/jidr-dev/jidr/commit/eb11337146dc5a7645b6f32a2314af6f1f3ae324))
* **tls:** keys, pins and pairing tokens in a new jidr-tls crate ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([4d9a637](https://github.com/jidr-dev/jidr/commit/4d9a6375af1857ba6e841a23b6b4b91f3eff7a58))
* **ui:** a live preview in the Library's phone picture ([#203](https://github.com/jidr-dev/jidr/issues/203)) ([5d234db](https://github.com/jidr-dev/jidr/commit/5d234db34d2323bf3848918881388ad140572cce))
* **ui:** a sidebar section per host with its state and budget ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([7530c2a](https://github.com/jidr-dev/jidr/commit/7530c2a4cd62ff6b9f4ccc4fb6176cbcd4623ebb))
* **ui:** drive remote devices through their host ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([6008a63](https://github.com/jidr-dev/jidr/commit/6008a63d4662486039335b7abcd2b8ca8026057c))
* **ui:** remote hosts in the desktop app ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([ceb959d](https://github.com/jidr-dev/jidr/commit/ceb959d79fb54493f08dd7eafaa13212bba245b1))
* **ui:** Settings › Hosts to add, test and remove remote hosts ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([9dbf6a2](https://github.com/jidr-dev/jidr/commit/9dbf6a2c48422576d9222e81a21b934d1715adf0))
* **ui:** type a path on Windows ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([01635bc](https://github.com/jidr-dev/jidr/commit/01635bc65df03395bb9f37ea47eb475e61f107dc))
* **ui:** Windows desktop glue ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([c49ed2e](https://github.com/jidr-dev/jidr/commit/c49ed2e835523d7da808f4fba8d59a2ccd304b38))
* **widgets:** game controllers on Windows ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([c4a21c3](https://github.com/jidr-dev/jidr/commit/c4a21c334463f260a5037a92f1818b38e76fcf82))
* Windows CI and preview zip ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([f7bc50b](https://github.com/jidr-dev/jidr/commit/f7bc50bd8c00cd6f7e17f26e472a96602ef907e2))
* Windows desktop app ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([31ee7f9](https://github.com/jidr-dev/jidr/commit/31ee7f971476bcbc83c2bc9dddd93fa5c1600ae8))
* **xtask:** release zip for Windows ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([93f7a49](https://github.com/jidr-dev/jidr/commit/93f7a497196c4b2ec238f357e96c77529c2d742e))


### Bug Fixes

* **adb:** retry a UI dump while no window has an accessibility root ([e3812a2](https://github.com/jidr-dev/jidr/commit/e3812a23b168539af9d08d0041e1e494a6eb89e4))
* **backend:** keep an emulator's pid across a daemon restart on Windows ([#184](https://github.com/jidr-dev/jidr/issues/184)) ([ae1fb38](https://github.com/jidr-dev/jidr/commit/ae1fb388298c048701b23c1596826696cd52bde4))
* **backend:** record the emulator tree before asking it to shut down ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([95c7625](https://github.com/jidr-dev/jidr/commit/95c762580ce2baa821bb66fe2739a19b4d54fd42))
* **backend:** save the quick-boot snapshot over gRPC when stopping on Windows ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([29ef08d](https://github.com/jidr-dev/jidr/commit/29ef08d0688819035efd0e6e41c9d49584697e0f))
* **backend:** say a Windows emulator may have been killed in its crash report ([#188](https://github.com/jidr-dev/jidr/issues/188)) ([e983b4b](https://github.com/jidr-dev/jidr/commit/e983b4b9aaae54a3be4845016fdf888cd4746378))
* **backend:** turn off file-backed quick boot on Windows ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([60e63be](https://github.com/jidr-dev/jidr/commit/60e63be518b76680bee03955914f83c05a87b7c8))
* **backend:** wait for the whole emulator process tree when stopping ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([b689387](https://github.com/jidr-dev/jidr/commit/b689387842bb4c90feabfef5676080d6fcd333f3))
* batch of ready fixes ([#175](https://github.com/jidr-dev/jidr/issues/175), [#180](https://github.com/jidr-dev/jidr/issues/180), [#184](https://github.com/jidr-dev/jidr/issues/184), [#187](https://github.com/jidr-dev/jidr/issues/187), ui.dump, flaky tests) ([689774c](https://github.com/jidr-dev/jidr/commit/689774c4ab5062de9369d15e71010ab0b38e6046))
* **cli:** 8 MB main stack for jidr.exe on Windows ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([6c85dcc](https://github.com/jidr-dev/jidr/commit/6c85dccb91ff418cffdfbb43df594ed7ee948ec0))
* **cli:** drop needless borrows in jidr remote that clippy denies ([2a2b02e](https://github.com/jidr-dev/jidr/commit/2a2b02e334f61062cca8eda17927ffe3229d10a8))
* **client:** box the remote origin and wait for the reply before closing in a stream test ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([a2761d8](https://github.com/jidr-dev/jidr/commit/a2761d8fc3526ebb06c8a2c2b8324c883875e1d7))
* **client:** review findings ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([4f25832](https://github.com/jidr-dev/jidr/commit/4f258328e7a0fee0e7dd1cf3e3e1b314ad2db71a))
* **client:** review findings ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([51b4e6b](https://github.com/jidr-dev/jidr/commit/51b4e6b35dea5596f712f14a1b4faec22c7f956d))
* **client:** review findings for remote syncs ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([cd37bfb](https://github.com/jidr-dev/jidr/commit/cd37bfb75a942e6d63f28a5a36ec1ba307ed2df9))
* **client:** test that connect_host dials a jidr:// host after merging main ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([85d9af5](https://github.com/jidr-dev/jidr/commit/85d9af501825a7623b509d10cc2e11265fe0ffbf))
* **client:** watch only the folders a sync keeps ([#181](https://github.com/jidr-dev/jidr/issues/181)) ([020bab4](https://github.com/jidr-dev/jidr/commit/020bab417ffdddfe8d15a80b3f9c0c3dc653a353))
* **client:** zip a folder's links relative and refuse ones that leave it ([#188](https://github.com/jidr-dev/jidr/issues/188)) ([fb9d153](https://github.com/jidr-dev/jidr/commit/fb9d1530088e8efbabd8034c2d163fb2dad60f7f))
* **cli:** find jidr, not jidr.exe, when pinning the service ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([a3601f9](https://github.com/jidr-dev/jidr/commit/a3601f9500a7b8a0b0cd7c7babc68afaf7629e36))
* **cli:** forward the daemon's last frames after a write fails in dial ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([5a943fb](https://github.com/jidr-dev/jidr/commit/5a943fba72aa98f46eac25bbb4e1a55bd23a8607))
* **cli:** forward the daemon's last frames after a write fails in dial ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([31929fc](https://github.com/jidr-dev/jidr/commit/31929fc022baf1cd954810e4fc081763b58d1c94))
* **cli:** ignore program overrides from the SSH environment in dial ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([8879191](https://github.com/jidr-dev/jidr/commit/8879191d2be28fe9e27004653c3b08bb2f29052b))
* **cli:** keep backslashes in jidr shell on Windows ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([6cd9684](https://github.com/jidr-dev/jidr/commit/6cd9684ba8322e86470947ca3d2313a8a7bb5c52))
* **cli:** let jidr shell exit on Windows after it used a host ([#188](https://github.com/jidr-dev/jidr/issues/188)) ([ab680c6](https://github.com/jidr-dev/jidr/commit/ab680c6e706eff98200bd0448d7b6b4f44194924))
* **cli:** prefer the adb on PATH in `remote adb` and name it ([863a175](https://github.com/jidr-dev/jidr/commit/863a17520e342db736f05c3f76283e4142981797)), closes [#187](https://github.com/jidr-dev/jidr/issues/187)
* **cli:** protect the same local-data folder jidr-sdk looks in on uninstall ([#188](https://github.com/jidr-dev/jidr/issues/188)) ([a427332](https://github.com/jidr-dev/jidr/commit/a427332e99ed7830ddfdb06bc3e61a81fcda1330))
* **cli:** recordings and audio inject outlive a dropped ssh connection ([02dc427](https://github.com/jidr-dev/jidr/commit/02dc4273bc8b183b7deb95a05812d1583159e44a))
* **cli:** recordings and audio inject outlive a dropped ssh connection ([b244e43](https://github.com/jidr-dev/jidr/commit/b244e436fc487021cf82e83dc0a1da1956966209)), closes [#170](https://github.com/jidr-dev/jidr/issues/170)
* **cli:** review findings ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([833a7a0](https://github.com/jidr-dev/jidr/commit/833a7a0470dfa7d404a26f4bdca17af6196657b2))
* **cli:** review findings ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([8835076](https://github.com/jidr-dev/jidr/commit/8835076eb6be735cb1991c5d5618ba820f6e4f40))
* **cli:** review findings ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([ba09934](https://github.com/jidr-dev/jidr/commit/ba099342fb3222e8cf03d7d764f254f59ceb1994))
* **cli:** server install says how to put jidr on the ssh PATH ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([ce881de](https://github.com/jidr-dev/jidr/commit/ce881de826576c4748c85fe662d2a3560ee9ee5e))
* **cli:** show ordinary Windows paths instead of `\\?\C:\…` ([a2c6fed](https://github.com/jidr-dev/jidr/commit/a2c6fedcdf81a2fc7da75905979f8b2c2dd583af)), closes [#175](https://github.com/jidr-dev/jidr/issues/175)
* **cli:** signal the process group portably in the remote sync test and declare transfer.put's path ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([7bfac1d](https://github.com/jidr-dev/jidr/commit/7bfac1d37608959b0cf44612ca0787f9b5478397))
* **cli:** start a detached daemon when launchctl kickstart fails in dial ([#186](https://github.com/jidr-dev/jidr/issues/186), D53) ([4dfd3d8](https://github.com/jidr-dev/jidr/commit/4dfd3d8cda95f57c4e0a0f32b7b772ab598ab3bc))
* **cli:** start a detached daemon when launchctl kickstart fails in dial ([#186](https://github.com/jidr-dev/jidr/issues/186), D53) ([76addb7](https://github.com/jidr-dev/jidr/commit/76addb7591b30786093b569881727e5e2d24bb46))
* **cli:** uninstall never removes the Windows Android SDK folder ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([06ce3e2](https://github.com/jidr-dev/jidr/commit/06ce3e26f62b57a426d216d05d8099aaeccf5e7e))
* **daemon:** answer busy for an open transfer file and take its path in any case ([#188](https://github.com/jidr-dev/jidr/issues/188)) ([7aa4963](https://github.com/jidr-dev/jidr/commit/7aa4963f114a528dfbbabcbb70e5cba353515293))
* **daemon:** consume the pairing token on already_paired ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([9f3f608](https://github.com/jidr-dev/jidr/commit/9f3f608c1bb7d6991b006fdda11ece1b89a83e0e))
* **daemon:** group a remote sync's staging deletes in the audit log ([ca7fdc5](https://github.com/jidr-dev/jidr/commit/ca7fdc52667c9132d0f5ceb64f5d6047e8b9008d))
* **daemon:** group a remote sync's staging deletes in the audit log ([f788881](https://github.com/jidr-dev/jidr/commit/f78888146ee886846d1b7fde974e05539e753549)), closes [#182](https://github.com/jidr-dev/jidr/issues/182)
* **daemon:** keep a shared upload until every connection using it is done ([#169](https://github.com/jidr-dev/jidr/issues/169)) ([a3d06dc](https://github.com/jidr-dev/jidr/commit/a3d06dce796cbb705d2a21c948247b60d74f0205))
* **daemon:** only the same client may replace a remote sync ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([e931e2f](https://github.com/jidr-dev/jidr/commit/e931e2fdd6e807c08e458e42901d435c2756cbde))
* **daemon:** review findings ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([739a9d2](https://github.com/jidr-dev/jidr/commit/739a9d29502e221312a98d74022ba5893cdb43fc))
* **daemon:** review findings ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([b0de3de](https://github.com/jidr-dev/jidr/commit/b0de3de1f444900c302f803a417c5603e504fe3a))
* **daemon:** review findings ([#163](https://github.com/jidr-dev/jidr/issues/163), D57) ([e03ad43](https://github.com/jidr-dev/jidr/commit/e03ad431766e9e52e347291fc03fcc97d2b2a1cf))
* **daemon:** review findings for remote syncs ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([98b86d0](https://github.com/jidr-dev/jidr/commit/98b86d029b6b132d055e16e15ba02aa534f478e9))
* **daemon:** review findings for screen streams ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([a9a2102](https://github.com/jidr-dev/jidr/commit/a9a21026266d7fa76082052dfc36be53cb92aa3e))
* **daemon:** rotate through the emulator in the screen test and fix clippy ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([3266ca9](https://github.com/jidr-dev/jidr/commit/3266ca980257c04e86dd311b56adbc7b3312d663))
* gamepad thread leak, stale Xcode path, fake tool build race ([c80723d](https://github.com/jidr-dev/jidr/commit/c80723df602386ae6eff6d322b2ea0790e5d8883))
* **gui:** show and log start-up failures and panics on Windows ([#185](https://github.com/jidr-dev/jidr/issues/185)) ([09e88f9](https://github.com/jidr-dev/jidr/commit/09e88f93f136b150cf8cf72014b9e1fe48ed8f1a))
* **gui:** show and log start-up failures and panics on Windows ([#185](https://github.com/jidr-dev/jidr/issues/185)) ([db2a157](https://github.com/jidr-dev/jidr/commit/db2a1574149523b7f6bce343475f1026048fc80a))
* **mcp:** forget a host's known commands when it is re-pointed or reconnects ([#171](https://github.com/jidr-dev/jidr/issues/171)) ([1b9dc72](https://github.com/jidr-dev/jidr/commit/1b9dc72c71fab051efc6f959a91293f64b50084f))
* **mcp:** prune and correct the per-host job, lease and command maps ([a8c947e](https://github.com/jidr-dev/jidr/commit/a8c947e6045c2ac4cb79c52338a42e16e65ec29c))
* **mcp:** prune ended jobs and expired TTL leases from the host maps ([#172](https://github.com/jidr-dev/jidr/issues/172)) ([c3ba184](https://github.com/jidr-dev/jidr/commit/c3ba18488566406268cd35c2125a71c0a582d598))
* **mcp:** record leases and fetch outputs of jobs that outlive command_run ([#183](https://github.com/jidr-dev/jidr/issues/183)) ([3fe6eac](https://github.com/jidr-dev/jidr/commit/3fe6eac30e62c0abb355715122b8f41751c7d18a))
* **mcp:** review findings ([#136](https://github.com/jidr-dev/jidr/issues/136), D53) ([bcb9966](https://github.com/jidr-dev/jidr/commit/bcb9966dcf9a763f070c7e243fc18ea40366e4b4))
* **mcp:** review findings ([#136](https://github.com/jidr-dev/jidr/issues/136), D58) ([b6f5ac5](https://github.com/jidr-dev/jidr/commit/b6f5ac5d6fe633001f0b3a93605370175fc7fb34))
* **packaging:** index the MSI smoke test's product list as an array ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([5342245](https://github.com/jidr-dev/jidr/commit/53422454cbdb5bda1ed77ccca11a442666bf288e))
* **packaging:** review findings ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([b4ea91f](https://github.com/jidr-dev/jidr/commit/b4ea91f5f8834657c9e0493ef564501d8bcac821))
* remote sync ownership, pairing-token reuse, dial env overrides, daemon_stale tests ([#136](https://github.com/jidr-dev/jidr/issues/136), [#163](https://github.com/jidr-dev/jidr/issues/163)) ([3ade973](https://github.com/jidr-dev/jidr/commit/3ade973155319b129085033903fb552d24be5ba3))
* review findings for the Windows preview ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([8a9ca24](https://github.com/jidr-dev/jidr/commit/8a9ca2465fafa510b4b9412283bccce1e9b37a6d))
* **sdk:** rewrite Windows paths when cloning an AVD ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([95da483](https://github.com/jidr-dev/jidr/commit/95da48335eee34aeaa2c740eabba1633b860fa5d))
* **sdk:** see a running emulator's AVD lock on Windows ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([2b5aa62](https://github.com/jidr-dev/jidr/commit/2b5aa62df9e91c36cf0215b04d538637e11994b8))
* shared remote uploads and inotify watches on ignored folders ([#169](https://github.com/jidr-dev/jidr/issues/169), [#181](https://github.com/jidr-dev/jidr/issues/181)) ([e5337b1](https://github.com/jidr-dev/jidr/commit/e5337b1dc70b715cd84eba306027aad1047711a2))
* **simctl:** find simctl again when Xcode moves under the daemon ([#179](https://github.com/jidr-dev/jidr/issues/179)) ([eaa5ccb](https://github.com/jidr-dev/jidr/commit/eaa5ccb9ecd24021215f29a6ad4f3e85bf1226ec))
* **testkit:** build the fake tool behind a file lock and rename it into place ([#173](https://github.com/jidr-dev/jidr/issues/173)) ([b55895c](https://github.com/jidr-dev/jidr/commit/b55895c12920b398af0790e41241974cfd56cfd8))
* **ui:** align the Hosts tab's description and error with its title ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([2d2f060](https://github.com/jidr-dev/jidr/commit/2d2f060d3cf5360404e76ef4cced1ce072a9c0d3))
* **ui:** Hosts tab alignment and the hosts and Settings goldens ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([7709b5b](https://github.com/jidr-dev/jidr/commit/7709b5bac2fc465b15aeae9befd2834142891d4f))
* **ui:** keep the Windows adb terminal open and show a command that can be pasted ([#188](https://github.com/jidr-dev/jidr/issues/188)) ([b1db4fb](https://github.com/jidr-dev/jidr/commit/b1db4fb56c5ca23ccfc448fdc381f7904c76db5f))
* **ui:** review findings ([#140](https://github.com/jidr-dev/jidr/issues/140), D53) ([5b3d0dd](https://github.com/jidr-dev/jidr/commit/5b3d0ddc8fb4f21d02d7517a59e1e4cf8f2e7e67))
* **ui:** review findings ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([f7eda7b](https://github.com/jidr-dev/jidr/commit/f7eda7ba6f468c53fa3c4560a9bee30ab2715d63))
* **ui:** snapshot sheet focus, GPS field focus, remote uptime pill ([#174](https://github.com/jidr-dev/jidr/issues/174), [#164](https://github.com/jidr-dev/jidr/issues/164), [#140](https://github.com/jidr-dev/jidr/issues/140)) ([#197](https://github.com/jidr-dev/jidr/issues/197)) ([be8145d](https://github.com/jidr-dev/jidr/commit/be8145dd9cc30a17fbe19eb36578d4e2264c148b))
* **ui:** tooltips on every icon-only button ([#205](https://github.com/jidr-dev/jidr/issues/205)) ([2f63639](https://github.com/jidr-dev/jidr/commit/2f6363964f1d73639b4f371cbb941c9e5365ecff))
* **ui:** tooltips on every icon-only button ([#205](https://github.com/jidr-dev/jidr/issues/205)) ([7c61841](https://github.com/jidr-dev/jidr/commit/7c618414d673b9723cb81eef58ad96194312c0cf))
* **widgets:** read game controllers through one process-wide gilrs ([#178](https://github.com/jidr-dev/jidr/issues/178)) ([04bfe3a](https://github.com/jidr-dev/jidr/commit/04bfe3a041ba0f020d710cf81f670c046c00c6ab))
* **widgets:** start a new controller reader right after a failed start ([af7e107](https://github.com/jidr-dev/jidr/commit/af7e107c740a07c3fa153190796c9d07a0a457ce))
* Windows polish from the Windows reviews ([#188](https://github.com/jidr-dev/jidr/issues/188)) ([eafd527](https://github.com/jidr-dev/jidr/commit/eafd527cf9d8312c0c41417e61f6bff4361d34ff))
* **xtask:** compile the release task on Windows ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([8d0099a](https://github.com/jidr-dev/jidr/commit/8d0099a4e3e51adadbe5d3d01b96e510b7c101c5))


### Performance Improvements

* **client:** keep three upload chunks in flight to a remote host ([#180](https://github.com/jidr-dev/jidr/issues/180), D53) ([368067f](https://github.com/jidr-dev/jidr/commit/368067f24b14e4851b60b26314aa601ddcc0ff26))

## [0.11.0](https://github.com/jidr-dev/jidr/compare/v0.10.0...v0.11.0) (2026-12-05)


### Features

* **backend:** emulator discovery on Windows ([b35e9ee](https://github.com/jidr-dev/jidr/commit/b35e9ee30f9fce168f1e14a90cf68fcbf82739b7))
* **backend:** has_clients on Windows ([6783d12](https://github.com/jidr-dev/jidr/commit/6783d128b531cb61df9ab678f77d4e74f2951759))
* **backend:** read discovery files from %LOCALAPPDATA%\Temp too ([30412de](https://github.com/jidr-dev/jidr/commit/30412de96a1cdbab9429e817b1e530e2dbc0313c))
* **backend:** stop the emulator on Windows ([68f40dd](https://github.com/jidr-dev/jidr/commit/68f40dd70fce83ce6e0a93c82ae2d7a0f7bb853a))
* **client,daemon:** named-pipe transport on Windows ([#50](https://github.com/jidr-dev/jidr/issues/50), D54) ([712e316](https://github.com/jidr-dev/jidr/commit/712e3167b74fa9c007135f3f2aab81b46c8ba748))
* **cli:** jidr doctor ([b0f22e7](https://github.com/jidr-dev/jidr/commit/b0f22e76abd69d23664038053dca305faf20f4c6))
* **cli:** jidr finger touch, remove and scenario ([e26bd7a](https://github.com/jidr-dev/jidr/commit/e26bd7aad1cd9a588067420a93d584c2788db726))
* **cli:** uninstall and Claude Desktop config on Windows ([fe30eec](https://github.com/jidr-dev/jidr/commit/fe30eece827fcec1fa53c76efeea2b423554a9d2))
* **core:** hide console windows for child processes on Windows ([85b7dba](https://github.com/jidr-dev/jidr/commit/85b7dba2c30f47cf719f6446966513b2bacc1a75))
* **core:** Windows folders, the daemon Endpoint and Windows-safe capture names ([#50](https://github.com/jidr-dev/jidr/issues/50)) ([98e495e](https://github.com/jidr-dev/jidr/commit/98e495e74925fd83de482f7986052d304ef32f1e))
* fingerprint scenarios without a HAL override (D52, [#22](https://github.com/jidr-dev/jidr/issues/22)) ([d5e382f](https://github.com/jidr-dev/jidr/commit/d5e382f65decff8592282a34568e79328ea7bd99))
* **sdk:** check WHPX on Windows and say how to turn it on ([e65ce4c](https://github.com/jidr-dev/jidr/commit/e65ce4c4a9de51835ac81d7a6f8fe5251341ecf6))
* **sdk:** find the SDK's tools and Android Studio's SDK on Windows ([e89c35a](https://github.com/jidr-dev/jidr/commit/e89c35ae1f9887950bf36a9fb760eba892f381e7))
* **sdk:** process control on Windows with sysinfo ([2b01a4a](https://github.com/jidr-dev/jidr/commit/2b01a4a6cc8a07537f6874a0986434c5ed971024))
* **sdk:** the process tree on Windows takes in every descendant ([6543547](https://github.com/jidr-dev/jidr/commit/65435472576e94a9b34ec6a1dd579dc1892e0ae9))
* **site:** pitch Jidr to iOS and Android developers and add a slim simulators section ([c14f52f](https://github.com/jidr-dev/jidr/commit/c14f52fb85bf7473eb8859a8b0f1a4fd12758ee1))
* the Jidr desktop app on Linux x86_64 ([#50](https://github.com/jidr-dev/jidr/issues/50), D55) ([ff864f3](https://github.com/jidr-dev/jidr/commit/ff864f3b39d31dc7ade5d3acc27ff47400fae40c))
* **ui:** file pickers, clipboard, links and a terminal on Linux ([4c13c24](https://github.com/jidr-dev/jidr/commit/4c13c24cda3084aa12352ab8c4e0caf0ee210f2b))
* **ui:** fingerprint scenario buttons in the player's fingerprint panel ([4364d15](https://github.com/jidr-dev/jidr/commit/4364d157ef7227dba8adfac5676ac5e42e3be517))
* **ui:** native title bars, Ctrl shortcut labels and no Simulators off macOS ([447812d](https://github.com/jidr-dev/jidr/commit/447812d6673046d373e15b293f3c76666fd1915a))
* **widgets:** emulator input, UI dump and inline screenshots through the daemon ([e75496e](https://github.com/jidr-dev/jidr/commit/e75496e27e7e6192e3093f0dd3d4125c5d2d228b))
* **widgets:** emulator input, UI dump and inline screenshots through the daemon ([b4b151b](https://github.com/jidr-dev/jidr/commit/b4b151b5985c47a7eda291b67a53a59284d3183e))
* **widgets:** fingerprint.scenario through Android's biometric test session ([#22](https://github.com/jidr-dev/jidr/issues/22)) ([fa0b7a5](https://github.com/jidr-dev/jidr/commit/fa0b7a56564433bda0766ee4817279d597f58298))
* **widgets:** read game controllers on Linux ([2f5f73f](https://github.com/jidr-dev/jidr/commit/2f5f73f0c1a9e8648a15bab44902b2ea0af94c47))
* **widgets:** record the screen to WebM off macOS ([cf7c94a](https://github.com/jidr-dev/jidr/commit/cf7c94a2ba9a1ab00118eb799abbd465259dd1f7))
* Windows named-pipe transport and folders ([#50](https://github.com/jidr-dev/jidr/issues/50) W2+W3, D54) ([53a9ba0](https://github.com/jidr-dev/jidr/commit/53a9ba007d208276c59f34ccc48a4a828d5b5f59))
* Windows process control, SDK, backend and CLI (W4–W6, [#50](https://github.com/jidr-dev/jidr/issues/50)) ([75ee1ad](https://github.com/jidr-dev/jidr/commit/75ee1adf2bcc87911e97a99c6d3c2b7531622dcb))
* **xtask:** ship the Linux desktop app as a tarball, AppImage and .deb ([877e9fd](https://github.com/jidr-dev/jidr/commit/877e9fd4f6afb446c65c2db3d9757832d1349d51))


### Bug Fixes

* **backend:** stop using the deprecated swiftshader_indirect GPU mode ([99fc561](https://github.com/jidr-dev/jidr/commit/99fc5619e1bb3c8ea61ca6ad366f3836f1f1428e))
* **packaging:** run the AppImage smoke check with an absolute dist path ([07e8e27](https://github.com/jidr-dev/jidr/commit/07e8e27eb01477ce7d7beee9e1f7ba8ff83ac2f0))

## [0.10.0](https://github.com/jidr-dev/jidr/compare/v0.9.0...v0.10.0) (2026-12-02)


### Features

* **cli,mcp:** jidr sim slim|unslim, --slim on create, clone and lease; simulator_lease slims by default ([#128](https://github.com/jidr-dev/jidr/issues/128)) ([c27e3f8](https://github.com/jidr-dev/jidr/commit/c27e3f8d47a74c7688fe30b46a9119a902a156d6))
* **daemon:** simulator.slim and unslim, slim on create, clone and lease, measured simulator footprints in the RAM budget ([#128](https://github.com/jidr-dev/jidr/issues/128)) ([beb1098](https://github.com/jidr-dev/jidr/commit/beb10988b23156c423092f9621d641fbd74e85ce))
* **simctl:** slim allowlist, launchctl helpers and footprint measuring (D51) ([0b3dc71](https://github.com/jidr-dev/jidr/commit/0b3dc7196ad1c2379690bcad8ae661fa2401d711))
* slim iOS simulators and count their measured RAM ([#128](https://github.com/jidr-dev/jidr/issues/128)) ([b729a42](https://github.com/jidr-dev/jidr/commit/b729a42d2467cee391d486435f20e1ad122977ac))
* **ui:** slim badge and Slim / Unslim action for simulators, translated ([#128](https://github.com/jidr-dev/jidr/issues/128)) ([280570b](https://github.com/jidr-dev/jidr/commit/280570ba92609bd9ce3f57a9a604f1c1c55c92c5))


### Bug Fixes

* **daemon:** restart the simulator runner when its connection closes ([3150d92](https://github.com/jidr-dev/jidr/commit/3150d92c9ebcebf40fc2545e3e971f671cdc9fac))
* **daemon:** restart the simulator runner when its connection closes ([948a5b2](https://github.com/jidr-dev/jidr/commit/948a5b2627322a84e5e248234b0a1f7f36dffd6d))

## [0.9.0](https://github.com/jidr-dev/jidr/compare/v0.8.3...v0.9.0) (2026-12-02)


### Features

* **sdk:** support Android 17 and minor API versions ([#123](https://github.com/jidr-dev/jidr/issues/123)) ([7a283cb](https://github.com/jidr-dev/jidr/commit/7a283cb7abd3d3f4e521e9401422a356bfa01ebd))

## [0.8.3](https://github.com/jidr-dev/jidr/compare/v0.8.2...v0.8.3) (2026-12-01)


### Bug Fixes

* **ui:** ask for the license before the New Device sheet downloads an image ([#120](https://github.com/jidr-dev/jidr/issues/120)) ([8a1054f](https://github.com/jidr-dev/jidr/commit/8a1054f557c092b309c85d851e48e243744000c1))
* **ui:** ask for the license before the New Device sheet downloads an image ([#120](https://github.com/jidr-dev/jidr/issues/120)) ([ba5d1cb](https://github.com/jidr-dev/jidr/commit/ba5d1cbdb5dff9621893031aa54c159526e54bfe))

## [0.8.2](https://github.com/jidr-dev/jidr/compare/v0.8.1...v0.8.2) (2026-11-30)


### Bug Fixes

* **ui:** ask for every license the setup install needs ([#120](https://github.com/jidr-dev/jidr/issues/120)) ([53edbc3](https://github.com/jidr-dev/jidr/commit/53edbc3c2f624b18d21e6c1ca30ab8560d906b82))
* **ui:** ask for every license the setup install needs ([#120](https://github.com/jidr-dev/jidr/issues/120)) ([c7c2049](https://github.com/jidr-dev/jidr/commit/c7c2049ccbafb7e55644911ceb153bfb24d11425))

## [0.8.1](https://github.com/jidr-dev/jidr/compare/v0.8.0...v0.8.1) (2026-11-17)


### Bug Fixes

* **daemon:** four iOS simulator fixes from the first run on a real simulator ([7614f59](https://github.com/jidr-dev/jidr/commit/7614f59ff281fe5ba4fb4ca982d90c0d36c1d023))
* iOS simulator fixes from the first real run ([a828b4f](https://github.com/jidr-dev/jidr/commit/a828b4f7f337d63a2a6219330cd2969db8ef7add))
* **release:** retry stapling the notarized DMG ([2e262f4](https://github.com/jidr-dev/jidr/commit/2e262f4a1aff38b7eca54376c65140c7187e909c))
* **release:** retry stapling the notarized DMG ([2143514](https://github.com/jidr-dev/jidr/commit/214351427afcc5c7baafad6a18fa0813afa2dcd2))

## [0.8.0](https://github.com/jidr-dev/jidr/compare/v0.7.0...v0.8.0) (2026-11-16)


### Features

* **cli:** jidr sim for iOS simulators ([432f1a3](https://github.com/jidr-dev/jidr/commit/432f1a377ebb199cd2cb081ef6b008eb50e8c430))
* **daemon:** simulator input through the XCTest runner ([c2bec00](https://github.com/jidr-dev/jidr/commit/c2bec00ca511dc9de0898a4c1e91a401d32ecb1a))
* **daemon:** simulator.* commands for iOS simulators over simctl ([7b739be](https://github.com/jidr-dev/jidr/commit/7b739be1009afbd46af911f0b6c27da8983b8723))
* device audio in screen recordings ([#28](https://github.com/jidr-dev/jidr/issues/28)) ([13e3b79](https://github.com/jidr-dev/jidr/commit/13e3b79d84378829728e5ce1ac6a8ff253bdd806))
* **gui:** a Simulators group with a preview and Open in Simulator ([d7c68c3](https://github.com/jidr-dev/jidr/commit/d7c68c3a936d2b245b05268830f86c53e6c32aa8))
* iOS simulators (D50): simulator.*, per-session leases, input, app preview ([96ea376](https://github.com/jidr-dev/jidr/commit/96ea3760c7887b6147f971003777202e7de7df0d))
* **mcp:** simulator_lease, simulator_release and device tools on simulators ([fced401](https://github.com/jidr-dev/jidr/commit/fced401596ca0ea8b39be2d7f7f5cdace3eeedcd))
* **sim-runner:** an XCTest input runner for iOS Simulators ([bc263d8](https://github.com/jidr-dev/jidr/commit/bc263d8af2a66cb639ccd46823bd9c0acfc935c9))
* **site:** an install and download box on every blog post ([3f5f6e5](https://github.com/jidr-dev/jidr/commit/3f5f6e5857c7fe55022202c6069681652e4dc477))
* **site:** install and download box on blog posts ([1b34d4f](https://github.com/jidr-dev/jidr/commit/1b34d4f7d949daac2eaa77a5fb04d86319d15142))


### Bug Fixes

* **mcp:** list simulator_lease and simulator_release in the MCP bundle manifest ([4a55512](https://github.com/jidr-dev/jidr/commit/4a55512e26e9b0c69a6aaad3fce4f1ab91885bda))

## [0.7.0](https://github.com/jidr-dev/jidr/compare/v0.6.0...v0.7.0) (2026-11-15)


### Features

* **adb:** push several sources in one call, quote device shell args ([130f260](https://github.com/jidr-dev/jidr/commit/130f26000641a47d46852d59ffb51680749bd139))
* **cli:** jidr gamepad list | connect | disconnect ([364308c](https://github.com/jidr-dev/jidr/commit/364308cab26cb34a6ee11aa03511d4b17d7d2453))
* **cli:** jidr sync start|stop|list ([484e400](https://github.com/jidr-dev/jidr/commit/484e4006702ce714e0f0a5fe05fc3bd5875da722))
* **daemon:** keep a host folder synced to a device (file.sync.*) ([0256608](https://github.com/jidr-dev/jidr/commit/02566084302ae3dabd97c1f96d6f3e49ed4c5957))
* game controller passthrough ([#23](https://github.com/jidr-dev/jidr/issues/23)) ([0e7ddbf](https://github.com/jidr-dev/jidr/commit/0e7ddbf435dce93ecc05af5a8529a21b952b935b))
* **release:** headless Linux x86_64 build of jidr ([45a77da](https://github.com/jidr-dev/jidr/commit/45a77dab59e74364935948228d2548d1f93f9230))
* **site:** cookieless PostHog analytics ([5d0f9a6](https://github.com/jidr-dev/jidr/commit/5d0f9a671a694a5a162bd2ec76875144663e1adb))
* synced folders (one-way, Mac → device) ([694724c](https://github.com/jidr-dev/jidr/commit/694724c4240b0761b257a1cba3b81e99aebcbff6))
* **ui:** game controller toggle in the widgets panel ([04c65de](https://github.com/jidr-dev/jidr/commit/04c65de318d3a32ceceafafcc57e0d81e3e4a332))
* **ui:** sync a folder from the widget panel ([6d10979](https://github.com/jidr-dev/jidr/commit/6d109799cd0dab5dfc241b8ff02d72a54e25ec4f))
* **widgets:** forward a game controller to the device ([#23](https://github.com/jidr-dev/jidr/issues/23)) ([a9d63d9](https://github.com/jidr-dev/jidr/commit/a9d63d971a08590e54ebe2ab3eb64470b62a2f02))

## [0.6.0](https://github.com/jidr-dev/jidr/compare/v0.5.0...v0.6.0) (2026-11-15)


### Features

* **cli:** jidr flash runs file.flash ([130283b](https://github.com/jidr-dev/jidr/commit/130283bd8e35d376ae16e757a600849b6b488678))
* **cli:** jidr identity &lt;device&gt; [--android-id id] ([b91bd0a](https://github.com/jidr-dev/jidr/commit/b91bd0ad3bae21c2da1614ced351071bc405a0e8))
* **cli:** jidr phone for physical phones ([1409278](https://github.com/jidr-dev/jidr/commit/14092781294647998df69d2eec3ffdb79a28e646))
* **daemon:** physical phones over adb (physical.*) ([59ec354](https://github.com/jidr-dev/jidr/commit/59ec354720e6d12896063058f3ca15bee17496b9))
* flashable zips — ADR-0004, file.flash and jidr flash ([#72](https://github.com/jidr-dev/jidr/issues/72)) ([1841c2d](https://github.com/jidr-dev/jidr/commit/1841c2d06418b0b458c698b61917fe8ba1c97481))
* **gui:** Arabic, Spanish, Simplified Chinese and Brazilian Portuguese app UI ([ae8d803](https://github.com/jidr-dev/jidr/commit/ae8d8033d202015b467c485de4489df2032f9365))
* **gui:** Arabic, Spanish, Simplified Chinese and Brazilian Portuguese catalogs ([dd7b8ce](https://github.com/jidr-dev/jidr/commit/dd7b8cec44b67929924c48787c413b2ee239f223))
* **gui:** translate the app and add a language setting ([a0da88b](https://github.com/jidr-dev/jidr/commit/a0da88be1bc9e1bbd612416eeaeb9796a352d16f))
* **helper:** give every installed app a new Android ID ([85c51c3](https://github.com/jidr-dev/jidr/commit/85c51c3ee8a64039d94c3f0e9b6acdab2cb6b1a9))
* Identifiers: change the Android ID as apps read it (IMEI read only) ([7696c8b](https://github.com/jidr-dev/jidr/commit/7696c8b55b6254cdd3aae959160bd6d9e1b9327c))
* **mcp:** agent tools take a USB phone's serial ([5186465](https://github.com/jidr-dev/jidr/commit/5186465223ef614be753a87dee6b61286aab5b4a))
* **network:** bad DNS and packet loss kept across cold boots ([20f36cf](https://github.com/jidr-dev/jidr/commit/20f36cfc6dd6555a35456f46a48d838485c8f437))
* **network:** bad DNS and packet loss kept across cold boots ([4707440](https://github.com/jidr-dev/jidr/commit/470744084133106e4a9dfa5d4126542b9f4f5e05)), closes [#17](https://github.com/jidr-dev/jidr/issues/17)
* **root:** detect zip types and add file.flash (ADR-0004) ([366b761](https://github.com/jidr-dev/jidr/commit/366b761d73793d97fec53aca13d4d13c8b10af47))
* **ui:** Identifiers section in the widgets panel ([63c8c14](https://github.com/jidr-dev/jidr/commit/63c8c1440a5a1c02b6b6e31d691a817b5cb4d41d))
* **ui:** Phones group, phone details and live screen ([d79367b](https://github.com/jidr-dev/jidr/commit/d79367be36050decf0ac8ef327c2112cdeb51e40))
* **ui:** send dropped zips through file.flash ([75ea6ec](https://github.com/jidr-dev/jidr/commit/75ea6ec16b62da19bc623d82e124fc12b97f0996))
* USB phones next to the emulators (physical.*, jidr phone, MCP, Phones group) ([3b0dbe2](https://github.com/jidr-dev/jidr/commit/3b0dbe2cef1e44e0bef3658a7ba957bb9b431ea4))
* **widgets:** identity.get and identity.set (Identifiers) ([59ae727](https://github.com/jidr-dev/jidr/commit/59ae7279e04f315be8a78280cced58af8192603e))


### Bug Fixes

* **network:** bad DNS is unsupported on API 30, and never retried at boot ([64b5f78](https://github.com/jidr-dev/jidr/commit/64b5f784e2767587cb87ce9fdf7bca66b904ced4))
* **network:** say when there's no network, and clear interfaces that lost their route ([e376d97](https://github.com/jidr-dev/jidr/commit/e376d97785dd45b295ef8b370c6e58ee742f938b))
* **ui:** translate the Identifiers section ([50ec69c](https://github.com/jidr-dev/jidr/commit/50ec69c06895147a196befa3a3d91194b01a1374))
* **ui:** translate the Phones strings [#103](https://github.com/jidr-dev/jidr/issues/103) added ([3fff16b](https://github.com/jidr-dev/jidr/commit/3fff16bb7ee1e4279cdf31a19d54ece5dc9f4efd))
* **widgets:** wait for the restarted framework, not the old boot's flag ([a0391ea](https://github.com/jidr-dev/jidr/commit/a0391eaaa5baf8703578bfb2c504045515184968))

## [0.5.0](https://github.com/AbdurahmanAlmehdi/jidr/compare/v0.4.0...v0.5.0) (2026-11-13)


### Features

* **gui:** show multi-device budget, hibernation, bases and the agent pool ([ed45dd2](https://github.com/AbdurahmanAlmehdi/jidr/commit/ed45dd245684702788b832a60c1c285fb12bc0a2))
* **gui:** show multi-device budget, hibernation, bases and the agent pool ([52c3afe](https://github.com/AbdurahmanAlmehdi/jidr/commit/52c3afe604d70f6a3de5fefd9a6dc3dbadb19eff))
* **helper:** accept ADR-0003 (D44); report kernels without netem as unsupported ([5b515ef](https://github.com/AbdurahmanAlmehdi/jidr/commit/5b515efec1fea88a19503bd1d0fd49eb0798a6dd))
* **helper:** add jidr-helper and `cargo xtask helper` (ADR-0003) ([6f3f9a0](https://github.com/AbdurahmanAlmehdi/jidr/commit/6f3f9a0364d6db770b4d41ceeb1c58e2fbc90d73))
* packet loss through the on-device helper, and `jidr root helper` ([0a0aba9](https://github.com/AbdurahmanAlmehdi/jidr/commit/0a0aba92743a9210943068889f07974f3991e1c8))
* rooted on-device helper (ADR-0003, D44) with packet loss as the first command ([69cdbb7](https://github.com/AbdurahmanAlmehdi/jidr/commit/69cdbb7e85d06238e2b8df188f8717601b6f62ee))
* **root:** Magisk-rooted bases for agent pool clones (D42, 13f) ([d516544](https://github.com/AbdurahmanAlmehdi/jidr/commit/d516544d59c36c1aa35a3b1d4f4462f9da66c739))
* **root:** Magisk-rooted bases for agent pool clones (D42, 13f) ([22b10e2](https://github.com/AbdurahmanAlmehdi/jidr/commit/22b10e2b3234dbcf33d07b1a520b50a28e0936a7)), closes [#68](https://github.com/AbdurahmanAlmehdi/jidr/issues/68)


### Bug Fixes

* **root:** shut Android down before the setup's cold boots ([94b7303](https://github.com/AbdurahmanAlmehdi/jidr/commit/94b730367e9a9bd2eb9d07d6608e723254253bc0))
* **root:** shut Android down before the setup's cold boots ([73b855d](https://github.com/AbdurahmanAlmehdi/jidr/commit/73b855d47172d759ec3e5a0da9af967306e690e0)), closes [#78](https://github.com/AbdurahmanAlmehdi/jidr/issues/78)

## [0.4.0](https://github.com/AbdurahmanAlmehdi/jidr/compare/v0.3.1...v0.4.0) (2026-11-05)


### Features

* **backend:** -writable-system launch option ([f4fc850](https://github.com/AbdurahmanAlmehdi/jidr/commit/f4fc85005b3fb2452a15cc460c1c516aea38c837))
* **backend:** parse WAV/PCM clips and stream them to injectAudio ([#70](https://github.com/AbdurahmanAlmehdi/jidr/issues/70)) ([822cbcd](https://github.com/AbdurahmanAlmehdi/jidr/commit/822cbcd180a2d0144fa3335e560e29ef243d4c8c))
* **cli:** add `jidr root auto-grant <device> on|off` ([d0115e1](https://github.com/AbdurahmanAlmehdi/jidr/commit/d0115e1c7640197418fdab5ef03a42c8208074ac))
* **cli:** add `jidr root auto-grant <device> true|false` ([63d85b8](https://github.com/AbdurahmanAlmehdi/jidr/commit/63d85b805e45a816992926be13b3e8523f2552a4))
* **cli:** add jidr shell, an interactive shell and script runner ([56695a6](https://github.com/AbdurahmanAlmehdi/jidr/commit/56695a69ce78b9e81f83340d7a10e9e06d96b943))
* **cli:** add jidr shell, an interactive shell and script runner ([8fb44f5](https://github.com/AbdurahmanAlmehdi/jidr/commit/8fb44f5cbbb39ef4e30d40d4328bd1d25380b097)), closes [#73](https://github.com/AbdurahmanAlmehdi/jidr/issues/73)
* **cli:** jidr audio inject and jidr audio stop ([#70](https://github.com/AbdurahmanAlmehdi/jidr/issues/70)) ([108fcbe](https://github.com/AbdurahmanAlmehdi/jidr/commit/108fcbe07f25ee3d07eb90d2d92b13a795c30083))
* **cli:** jidr root writable-system &lt;device&gt; on|off ([1c650a2](https://github.com/AbdurahmanAlmehdi/jidr/commit/1c650a278c0fa8b41d4be62109a26837ca16cac3))
* **gui:** fullscreen player ([c61cf4a](https://github.com/AbdurahmanAlmehdi/jidr/commit/c61cf4aecb8d2bb4056670bdedb9ac3a2309cb11))
* **gui:** fullscreen player ([4e5ae6b](https://github.com/AbdurahmanAlmehdi/jidr/commit/4e5ae6b39dd740e8c96659e8924e2f359f307e74)), closes [#71](https://github.com/AbdurahmanAlmehdi/jidr/issues/71)
* inject an audio file as the device's microphone ([49cb114](https://github.com/AbdurahmanAlmehdi/jidr/commit/49cb114454f9d70d14acd27578db63282ac26d3e))
* **root:** writable /system for adb-root devices ([50609f6](https://github.com/AbdurahmanAlmehdi/jidr/commit/50609f6355f4f4763a68d6c3521a4d515ae62c4e))
* **root:** writable /system for adb-root devices ([d5fada0](https://github.com/AbdurahmanAlmehdi/jidr/commit/d5fada0d518618cc672d1cdd817f2ec63955cd41)), closes [#25](https://github.com/AbdurahmanAlmehdi/jidr/issues/25)
* **root:** writable /system needs API 31 or later ([5ae8181](https://github.com/AbdurahmanAlmehdi/jidr/commit/5ae81819207d4e1c08bab987349dacc18dacfad4)), closes [#25](https://github.com/AbdurahmanAlmehdi/jidr/issues/25)
* **skills:** add the jidr-root skill ([25490fa](https://github.com/AbdurahmanAlmehdi/jidr/commit/25490fa1ad9cd15b467e17a2e570163ab1a5258b))
* **skills:** add the jidr-root skill ([c1c1781](https://github.com/AbdurahmanAlmehdi/jidr/commit/c1c17819c29b24a6a1710f1c75b7646c7dbef299)), closes [#69](https://github.com/AbdurahmanAlmehdi/jidr/issues/69)
* **widgets:** audio.inject and audio.stop ([#70](https://github.com/AbdurahmanAlmehdi/jidr/issues/70)) ([08f5ab0](https://github.com/AbdurahmanAlmehdi/jidr/commit/08f5ab0d4a6b473b943f6f5f35f35cb0ff50071e))


### Bug Fixes

* **backend:** retry an audio injection the emulator refuses as busy ([6b66c84](https://github.com/AbdurahmanAlmehdi/jidr/commit/6b66c847ce23d1f7b775d3bc93a9e64e22cef27b)), closes [#70](https://github.com/AbdurahmanAlmehdi/jidr/issues/70)
* **backend:** use as_chunks for fixed-size WAV samples ([#70](https://github.com/AbdurahmanAlmehdi/jidr/issues/70)) ([8239f51](https://github.com/AbdurahmanAlmehdi/jidr/commit/8239f51013ec951f6a2985bde7cc80a97b2e3c90))
* **daemon:** flush guest storage before a graceful stop ([b9f4904](https://github.com/AbdurahmanAlmehdi/jidr/commit/b9f4904d893f6c5db49f27847f5d5fcdb6baec27))
* **daemon:** flush guest storage before a graceful stop ([2efe537](https://github.com/AbdurahmanAlmehdi/jidr/commit/2efe5372371b4a81fc4e29e9fbc86f4451f4bc63)), closes [#79](https://github.com/AbdurahmanAlmehdi/jidr/issues/79)
* **root:** reboot once when adb remount leaves /system read-only ([ef870ac](https://github.com/AbdurahmanAlmehdi/jidr/commit/ef870ac1fde4ebecbf9623475c94a17359f650a8)), closes [#25](https://github.com/AbdurahmanAlmehdi/jidr/issues/25)
* **ui:** fire ⌘ shortcuts on macOS ([728475e](https://github.com/AbdurahmanAlmehdi/jidr/commit/728475ece48a40e120806ca03546e4fa3a8f2876))
* **ui:** fire ⌘ shortcuts on macOS ([b2c4a88](https://github.com/AbdurahmanAlmehdi/jidr/commit/b2c4a88d08d041c2dd36ae08101709be33dc693f))

## [0.3.1](https://github.com/AbdurahmanAlmehdi/jidr/compare/v0.3.0...v0.3.1) (2026-11-03)


### Bug Fixes

* **release:** retry hdiutil create when the image is busy ([f6f0be4](https://github.com/AbdurahmanAlmehdi/jidr/commit/f6f0be4fb82e0f0f969fc320347a843c64bd7b38))
* **release:** retry hdiutil create when the image is busy ([3277063](https://github.com/AbdurahmanAlmehdi/jidr/commit/3277063a8c96b7a4ee392cae5ed8d657c65a086b))

## [0.3.0](https://github.com/AbdurahmanAlmehdi/jidr/compare/v0.2.0...v0.3.0) (2026-11-03)


### Features

* **daemon:** bases, pool leases and a reaper for agents (Phase 13d, D42) ([c780dc5](https://github.com/AbdurahmanAlmehdi/jidr/commit/c780dc5355797bbf8d2ee51913d307ed612a9dbb))
* **daemon:** hibernate, auto-hibernate and a working quick-boot save (Phase 13c, D42) ([a186692](https://github.com/AbdurahmanAlmehdi/jidr/commit/a18669279bf4cc6c3205e2d2eec28a548575cf03))
* **daemon:** host RAM budget, lean profile and host.budget (Phase 13a, D42) ([b06e0a6](https://github.com/AbdurahmanAlmehdi/jidr/commit/b06e0a6123da5317f248db6493f2d382580b45dc))
* many devices on one machine (D42, Phases 13a–13d) ([48a8289](https://github.com/AbdurahmanAlmehdi/jidr/commit/48a8289d64a28674fc1f34d4ae20082f32cba7ab))
* **root:** trust CA certificates as system certs on Full-root devices ([68c79b8](https://github.com/AbdurahmanAlmehdi/jidr/commit/68c79b8a01d1c3ece68e351508c606dd6e023427))
* **root:** trust CA certificates as system certs on Full-root devices ([0bf3c20](https://github.com/AbdurahmanAlmehdi/jidr/commit/0bf3c20b4887c1fe634f8937dbfdbd6e94b19450))
* **sdk:** snapshot-keeping copy-on-write clones (Phase 13b, D42) ([3fe675d](https://github.com/AbdurahmanAlmehdi/jidr/commit/3fe675da6ce7cf71da6fbd78700296f836721899))
* **site:** take the download's version, size and checksum from GitHub ([3f5f8d3](https://github.com/AbdurahmanAlmehdi/jidr/commit/3f5f8d3cb1356ca9455807447fbcc542e93f9862))
* **site:** take the download's version, size and checksum from GitHub ([e287b93](https://github.com/AbdurahmanAlmehdi/jidr/commit/e287b9304b828ec634625d16882b21b4b757ae70))
* **skills:** jidr and jidr-app-testing agent skills with xtask skills-check (D43) ([cec4fcb](https://github.com/AbdurahmanAlmehdi/jidr/commit/cec4fcb6b69f0e05744ff27c759d46552399b351))
* **skills:** jidr and jidr-app-testing agent skills with xtask skills-check (D43) ([db26b30](https://github.com/AbdurahmanAlmehdi/jidr/commit/db26b30a3baaa7fca215bdacac8c5134aa71188f))
* **widgets:** set and clear a device's HTTP proxy ([8b44aab](https://github.com/AbdurahmanAlmehdi/jidr/commit/8b44aab0e957d6629e4c06c7569ea3bbebf41d94))
* **widgets:** set and clear a device's HTTP proxy ([340e11d](https://github.com/AbdurahmanAlmehdi/jidr/commit/340e11d9778c5f572c61cc678201c3010a3d54de))


### Bug Fixes

* CI and test failures after the merge batch ([ebb571d](https://github.com/AbdurahmanAlmehdi/jidr/commit/ebb571df793c07fc2ae972cd3759236ebaa5d734))
* **daemon:** save quick-boot state when stopping a resumed run ([4566dde](https://github.com/AbdurahmanAlmehdi/jidr/commit/4566ddecbd33251a1b80a6cb166720696e3d8bdb))
* Full-root su hang recovery, Magisk version text, new-device auto start ([ba9cb20](https://github.com/AbdurahmanAlmehdi/jidr/commit/ba9cb20dfc764cb20b98ae7d475dac422d993daa))
* **packaging:** keep the template placeholders out of the cask's comment ([0a1a9f6](https://github.com/AbdurahmanAlmehdi/jidr/commit/0a1a9f66758b3f7d3a475369c67b5aa5b8c35330))
* **root:** recover a shell su that hangs right after the Full-root grant ([ff1beeb](https://github.com/AbdurahmanAlmehdi/jidr/commit/ff1beeb9160581424c2f71a58ca6e92bee6bcbf9))
* **root:** report the Magisk version without magisk -v's variant suffix ([a69eb44](https://github.com/AbdurahmanAlmehdi/jidr/commit/a69eb4474d929f30fca9b1a19843f1dd0b8de039))
* **root:** take one Zygote pid when pidof prints several ([a344019](https://github.com/AbdurahmanAlmehdi/jidr/commit/a3440198b1d10e5f8b551168bafc5283ca62b5ea))
* **site:** run the site tests on Node 22 ([e4b0892](https://github.com/AbdurahmanAlmehdi/jidr/commit/e4b08925970dbcfc4e066aa8b53570615e1d6171))
* **ui:** map player touches through the display rotation ([b29b53a](https://github.com/AbdurahmanAlmehdi/jidr/commit/b29b53a3dd69565258e629a4b5d23f178d4bd823))
* **ui:** map player touches through the display rotation ([2b01155](https://github.com/AbdurahmanAlmehdi/jidr/commit/2b01155dbabf3028864852729834b66d93628fc5)), closes [#51](https://github.com/AbdurahmanAlmehdi/jidr/issues/51)
* **ui:** start a new Full-root device's setup when the device list arrives ([edcde01](https://github.com/AbdurahmanAlmehdi/jidr/commit/edcde01fae1fb77dc168b6af8d51b9d1aa107e2a))

## [0.2.0](https://github.com/AbdurahmanAlmehdi/jidr/compare/v0.1.0...v0.2.0) (2026-10-18)


### Features

* **site:** blog with two technical guides ([7264e14](https://github.com/AbdurahmanAlmehdi/jidr/commit/7264e1464fcb3f4b632f0c11bb9f5f8397426600))
* **site:** show the brew install and upgrade lines now the cask is in the tap ([3a30c65](https://github.com/AbdurahmanAlmehdi/jidr/commit/3a30c652052c8a192ba313898d445a87f7a62a14))
* **site:** switch jidr.ly to the launch page for v0.1.0 ([094c642](https://github.com/AbdurahmanAlmehdi/jidr/commit/094c642b5c61b338b2a98d10b1b073b8a42ed6ed))
* **site:** switch jidr.ly to the launch page for v0.1.0 ([3fcc5ad](https://github.com/AbdurahmanAlmehdi/jidr/commit/3fcc5ad4ba4ff58779ebb8adf8e07965cdf57a11))
* **ui:** Check for updates compares with the latest GitHub release ([45ee1d6](https://github.com/AbdurahmanAlmehdi/jidr/commit/45ee1d6d63b20673d1c4e83b0695b536e57c5311))
* **ui:** Check for updates compares with the latest GitHub release ([f907b68](https://github.com/AbdurahmanAlmehdi/jidr/commit/f907b685204da59e3ca8c1ebd13480a32d3aa646)), closes [#44](https://github.com/AbdurahmanAlmehdi/jidr/issues/44)

## 0.1.0 (2026-10-18)


### Features

* **backend:** AOSP emulator launch, boot wait and graceful stop (Phase 3b) ([80e15e7](https://github.com/AbdurahmanAlmehdi/jidr/commit/80e15e722962da2149ae69a676d314af2758a27c))
* **backend:** camera options in LaunchOptions and Device.launch (R7, D36) ([732662f](https://github.com/AbdurahmanAlmehdi/jidr/commit/732662f8c40c8de688f64ce6e54b416ad7c84020))
* **backend:** crash detection, re-adopt, double-launch refusal, console client (Phase 3c) ([9c1dfaa](https://github.com/AbdurahmanAlmehdi/jidr/commit/9c1dfaa3203245edb8cce08f0e2de0996b0dccd3))
* build-prop spoofing for Full-root devices (Phase 9f) ([eef1509](https://github.com/AbdurahmanAlmehdi/jidr/commit/eef1509c28987e954f2b611140efb54f47925db7))
* **cli,sdk:** download cache, uninstall --purge and device log bundles (Phase 5b) ([683c2c5](https://github.com/AbdurahmanAlmehdi/jidr/commit/683c2c5ebd83461a94c150f9d6f9941b64e5d33b))
* **cli:** jidr command line over the daemon protocol (Phase 5a) ([b8abad3](https://github.com/AbdurahmanAlmehdi/jidr/commit/b8abad3a59730a41d953daeb664572471fe5c6b2))
* **cli:** register the root provider ([83e4ea3](https://github.com/AbdurahmanAlmehdi/jidr/commit/83e4ea355d579c13b9743bf2c8b2b24e3c761bda))
* **cpio:** ramdisk cpio reader/writer with gzip, lz4-legacy and xz (Phase 9b) ([452a1fa](https://github.com/AbdurahmanAlmehdi/jidr/commit/452a1faedae63fe88f216ac973019a846eb89561))
* daemon settings, byte progress, pristine ramdisk hash, full command reference (B4, B5, G14, G16) ([ca9df9e](https://github.com/AbdurahmanAlmehdi/jidr/commit/ca9df9e53d48bcc905567a83c74683cc49ca8d26))
* daemon settings, byte progress, pristine ramdisk hash, full command reference (B4, B5, G14, G16) ([9203b99](https://github.com/AbdurahmanAlmehdi/jidr/commit/9203b998997f568652f9eed9e6f4d3da1ed5424d))
* **daemon,client:** jobs, events, idle exit and the jidr-client library (Phase 4b) ([e4b1d08](https://github.com/AbdurahmanAlmehdi/jidr/commit/e4b1d0816d3ffbd2701f7fd7a7227970b3b431ab))
* **daemon:** freeze control protocol v0.1 with generated docs and fuzzing (Phase 4c) ([e7f591d](https://github.com/AbdurahmanAlmehdi/jidr/commit/e7f591de20bd4fcc50874ef22206f56ac7a464f5))
* **daemon:** JSON-RPC daemon core, provider contract and device commands (Phase 4a) ([d56990c](https://github.com/AbdurahmanAlmehdi/jidr/commit/d56990c6cbf345643a1e69917fc243180802f663))
* **jidr:** register the widgets provider in jidr daemon (G6) ([83cb597](https://github.com/AbdurahmanAlmehdi/jidr/commit/83cb597bf993c6be5a5c06b1e27da1f9be6f1c90))
* **jidr:** register the widgets provider in jidr daemon (G6) ([d21876f](https://github.com/AbdurahmanAlmehdi/jidr/commit/d21876f8062e5c9b4e087b73636d2a166aa05a31))
* **mcp:** jidr mcp server with generic and typed device tools (Phase 6) ([1a1e20f](https://github.com/AbdurahmanAlmehdi/jidr/commit/1a1e20f627d72201ac1ce2c6855a2a1dcc51124c))
* **proto,adb:** emulator gRPC bindings with vendored fallback and adb wrapper (Phase 3a) ([485ed78](https://github.com/AbdurahmanAlmehdi/jidr/commit/485ed780c6834184102dcbdcf2774a7c7c58663e))
* **release:** Homebrew cask and MCP bundle with every release ([dc6af6d](https://github.com/AbdurahmanAlmehdi/jidr/commit/dc6af6d4c2e275f050d112899874f54fbb494ecf))
* **release:** publish the Homebrew cask and an MCP bundle with every release ([521e05d](https://github.com/AbdurahmanAlmehdi/jidr/commit/521e05debca849667a77a9dfd3f97737057750f9))
* **release:** unsigned macOS app bundle, DMG, checksum and forbidden-content scan (Phase 12a) ([e13a935](https://github.com/AbdurahmanAlmehdi/jidr/commit/e13a935cde2bd8cef0024173409286abc8556ced))
* **root:** adb root mode with live switching, boot hook and verification (Phase 9c) ([285543f](https://github.com/AbdurahmanAlmehdi/jidr/commit/285543fe7093f39e4b4b481076687afe1ed1b34a))
* **root:** device.props.get/set — build-prop spoofing through the Magisk ramdisk (9f) ([c7d3da6](https://github.com/AbdurahmanAlmehdi/jidr/commit/c7d3da673319977a00cdc660c65dc8327f6ab9a5))
* **root:** Magisk mode (Phase 9d) ([cc9d1e9](https://github.com/AbdurahmanAlmehdi/jidr/commit/cc9d1e904324a1794db039fcaea152e83d665457))
* **root:** root.auto_grant for D22 auto-grant all (G15) ([418b583](https://github.com/AbdurahmanAlmehdi/jidr/commit/418b583a95582268c9a96432d94f9fae11ce6878))
* **root:** root.auto_grant for D22 auto-grant all (G15) ([3834178](https://github.com/AbdurahmanAlmehdi/jidr/commit/3834178c4c93034be9f96f8e9ff2fea7dd0700c6))
* **sdk:** core model, error codes, native SDK installer and AVD lifecycle (Phase 2) ([93d494c](https://github.com/AbdurahmanAlmehdi/jidr/commit/93d494c67f5743ac81f2d6fb885be505712a1af2))
* **site:** coming-soon landing page for jidr.ly (Phase 11a) ([92f1185](https://github.com/AbdurahmanAlmehdi/jidr/commit/92f11850fc6f5dc00e9c883665c0454442c21b94))
* **site:** go live as the coming-soon page with links that work ([991f78e](https://github.com/AbdurahmanAlmehdi/jidr/commit/991f78e41a71f1f140409269ecb2aada03637cf1))
* **site:** launch page with download, agents, CI and docs, plus Arabic RTL (Phase 11b) ([f0858e9](https://github.com/AbdurahmanAlmehdi/jidr/commit/f0858e91c5f9a32c78f826d86c013a9cc6e32324))
* **site:** rebuild the coming-soon page to the Workbench design (Phase 11a, D41) ([8a318ea](https://github.com/AbdurahmanAlmehdi/jidr/commit/8a318ea0c609421dcfe495a94e7f3430b4e73e62))
* **site:** use the brand kit for favicon, header symbol and social card (Phase 11a, D39) ([816e53f](https://github.com/AbdurahmanAlmehdi/jidr/commit/816e53f4b0a2a5b7e1fcf10c77f46116f828a804))
* **spike:** display + input spike passes, ADR-0001 frame transport (Phase 1) ([a09c8a2](https://github.com/AbdurahmanAlmehdi/jidr/commit/a09c8a20dd46482c18dc74dfd1a99fe55e939af9))
* **ui,widgets:** player window with direct gRPC frames, input, drag-drop and logcat (Phase 7c) ([463bda3](https://github.com/AbdurahmanAlmehdi/jidr/commit/463bda3d4577703215666bdb441e7687cef71130))
* **ui:** Build identity form for Full-root devices; docs for 9f ([4ca2a9b](https://github.com/AbdurahmanAlmehdi/jidr/commit/4ca2a9b7c0ea01ec1da5029af314f7fe9752f34a))
* **ui:** first-run setup, create/edit sheet, settings and command palette (Phase 7b) ([c877981](https://github.com/AbdurahmanAlmehdi/jidr/commit/c877981cbaa49dc9eaa7b80892bcaca90ff27e18))
* **ui:** root UX for Phase 9e (src/root) ([e1f8597](https://github.com/AbdurahmanAlmehdi/jidr/commit/e1f8597bd9bbd0e40f3c419a75691c3c69503d00))
* **ui:** root UX slots for Phase 9e (gap B8) ([a70ee36](https://github.com/AbdurahmanAlmehdi/jidr/commit/a70ee36a981e0618db7ee3e21f97b21da264a7db))
* **ui:** Workbench shell, generated theme, daemon bridge and snapshot harness (Phase 7a) ([a9de977](https://github.com/AbdurahmanAlmehdi/jidr/commit/a9de9773104292d4182a419e0ff7c78702c5c78f))
* **widgets,ui:** battery, sensors, network, phone, controls, dev tools, clipboard, fingerprint and camera widgets (Phase 8a) ([d9daeb4](https://github.com/AbdurahmanAlmehdi/jidr/commit/d9daeb47ce1f511f79e422af2e9e78ea83abdf32))
* **widgets,ui:** GPS fix and GPX/KML route replay with an OSM map panel (Phase 8b) ([05fabf5](https://github.com/AbdurahmanAlmehdi/jidr/commit/05fabf5d38e46835b24662a275610d3f37d4d917))
* **widgets,ui:** PNG screenshots and MP4/H.264 recording via VideoToolbox (Phase 10a) ([3fd4314](https://github.com/AbdurahmanAlmehdi/jidr/commit/3fd43140ccb7fcc5ef47e37b50c2a72bc80d37ec))
* **widgets,ui:** snapshot manager with root-mode tags and cross-mode refusal (Phase 10b) ([d702a26](https://github.com/AbdurahmanAlmehdi/jidr/commit/d702a26ca9c835a23ccd10f100e386f159d70812))


### Bug Fixes

* **backend:** launch the emulator with -sysdir for the device's image ([2c5e54b](https://github.com/AbdurahmanAlmehdi/jidr/commit/2c5e54b4ed2522d312699effc3df7793e09a5335))
* **backend:** launch the emulator with -sysdir for the device's image ([f70a090](https://github.com/AbdurahmanAlmehdi/jidr/commit/f70a0905fd6e36580a95e4cc280a0cd1af853cb2))
* **client:** never spawn the GUI as the daemon from Jidr.app ([7c5c8d3](https://github.com/AbdurahmanAlmehdi/jidr/commit/7c5c8d3fffbeacc493a84019c86669751c629cbb))
* **client:** never spawn the GUI as the daemon from Jidr.app ([fb93687](https://github.com/AbdurahmanAlmehdi/jidr/commit/fb93687e5f71a1506b77b70945432e25ee362949))
* **design:** Arabic landing type sizes in tokens.json (G13) ([f6d1462](https://github.com/AbdurahmanAlmehdi/jidr/commit/f6d14622c72c3bb1e04151341cd79086dbc2a2f1))
* **root:** back up the stock init so Magisk devices boot ([820df53](https://github.com/AbdurahmanAlmehdi/jidr/commit/820df53cf25692296665115e88e3d92e26f087fe))
* **root:** never leak the e2e emulator on failure, panic or a killed test run ([757f087](https://github.com/AbdurahmanAlmehdi/jidr/commit/757f087933489c9eae1e201744cd9d627bcb6c73))
* **root:** one guarded adbd switch for adb and Magisk modes; kick hung transports ([e610d7b](https://github.com/AbdurahmanAlmehdi/jidr/commit/e610d7b3b100cea1e10c31f36d1dba62ff25a5f3))
* **root:** wait and retry once when adb root hits a closed transport ([4fdea93](https://github.com/AbdurahmanAlmehdi/jidr/commit/4fdea937a4a130e3127de3aeeb04b5e34ed2067b))
* **root:** wait for adb after a cold boot or an adbd restart ([9a25719](https://github.com/AbdurahmanAlmehdi/jidr/commit/9a2571962231b4dc4043b902d44a6fa0baf2bf88))
* **root:** wait for adb after a cold boot or an adbd restart ([143c510](https://github.com/AbdurahmanAlmehdi/jidr/commit/143c5101284f2c5029d97be1be0923af4a4c4798))
* **scripts:** accept an absolute CARGO_TARGET_DIR in the e2e scripts ([8fc9680](https://github.com/AbdurahmanAlmehdi/jidr/commit/8fc96802c8acf1a16a9b58adcab544e51ce24a79))
* **site:** take the Arabic landing type sizes from jidr.css until tokens.json has them (G13) ([4d284af](https://github.com/AbdurahmanAlmehdi/jidr/commit/4d284af36b224f4254c00180257ca9994003873a))
* **ui:** room for the Play Store card's three-line note ([5395e6a](https://github.com/AbdurahmanAlmehdi/jidr/commit/5395e6a6c5b5686f2b7894ce5ee31820582afca2))
* **ui:** show the auto-grant toggle as disabled without root.auto_grant ([7dff8ae](https://github.com/AbdurahmanAlmehdi/jidr/commit/7dff8aec4fd1885fb1041faa6424139f37dd5b2f))
* **widgets,ui:** snapshot path traversal, AppleScript injection, stuck recordings, per-device record state ([64e78ab](https://github.com/AbdurahmanAlmehdi/jidr/commit/64e78abbb985f2c36a9915dcdf9e62399750b4aa))
* **widgets:** app.launch starts the launcher activity with am start -W and confirms it ([3564e70](https://github.com/AbdurahmanAlmehdi/jidr/commit/3564e70481d55ac9d85512c70fb4ba3a425199c7))
* **widgets:** build on Linux and keep snapshot tags when the emulator renames folders ([c0c1832](https://github.com/AbdurahmanAlmehdi/jidr/commit/c0c1832b38824014700a17001aa7159f4db57e71))
* **widgets:** network.set checks the radio took gsm data; retry mobile waits ([b3d14ab](https://github.com/AbdurahmanAlmehdi/jidr/commit/b3d14abd5ff3cb9b784bbb4436dafc3c1b90a66f))
* **widgets:** network.set checks the radio took gsm data; retry mobile waits ([c993da8](https://github.com/AbdurahmanAlmehdi/jidr/commit/c993da871fb767d3f2eeee2408a998c6c713f43c))
* **widgets:** snapshot.load waits until the device answers adb again ([1074699](https://github.com/AbdurahmanAlmehdi/jidr/commit/10746993cba4235867fedbe8aad8b555ace0b1a3))
* **widgets:** switch mobile data at the emulated radio; wait for voice service before calling ([a5c7dc7](https://github.com/AbdurahmanAlmehdi/jidr/commit/a5c7dc702eecef1276738c363bd79e7bb771213b))
