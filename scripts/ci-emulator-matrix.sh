#!/usr/bin/env bash
# Picks the emulator tests a CI run does, and prints them as JSON for the
# matrices in .github/workflows/ci.yml: apis=…, shards=…, windows_shards=….
#
#   ALL_APIS=true   every Android version; else the oldest and the newest. Each
#                   version costs about 50 minutes of runner time, and GitHub
#                   runs 20 jobs at once for the whole organization.
#   APPS_ONLY=true  the change is only in crates nothing else depends on
#                   (apps/, jidr-ui, jidr-mcp), so only their tests can tell a
#                   difference. xtask's tests check that this stays true.
set -euo pipefail

# Every emulator test boots its own device, so the tests are split over jobs
# balanced by measured run times (8 to 10 minutes of tests each on API 37.0, the
# slowest; January 2027). With two versions that is 12 jobs, which leaves room
# for the Windows ones. One line each: name | test binaries. `rest` gets every
# binary the others don't name, so a new one always runs; name it here when
# `rest` gets slow.
#
# `clones` has the tests that copy devices, and gets a copy-on-write disk for
# them. The others stay on the runner's own disk, which is a little faster for
# everything else.
SHARDS='
clones            | pool_emulator magisk_base_emulator avd_emulator
root              | props_emulator magisk_emulator launch_emulator budget_emulator
modules, system   | module_emulator writable_emulator gamepad_emulator audio_emulator
helper, adb       | identity_emulator helper_emulator adb_emulator hibernate_emulator proxy_emulator streams_emulator
cacert, mcp, media | cacert_emulator agent_tasks media_emulator resilience_emulator snapshot_emulator
'
APPS='apps | remote_emulator player_emulator agent_tasks'

# About 12 minutes of tests or less each: a test takes 3 to 8 minutes under
# WHPX. docs/parity.md lists the ones left out.
WINDOWS_SHARDS='
daemon            | budget_emulator hibernate_emulator resilience_emulator
pool, snapshot    | pool_emulator snapshot_emulator
root              | props_emulator magisk_emulator
root, base        | adb_emulator magisk_base_emulator
lifecycle         | launch_emulator avd_emulator
ui                | player_emulator
'
WINDOWS_APPS='ui | player_emulator'

# `name | a b` lines as [{"name": …, "filter": "binary(~a) | binary(~b)"}].
# `~` (contains) because nextest's binary ids start with the crate.
to_json() {
  jq -Rnc '[inputs | select(test("\\S")) | split("|")
    | { name: (.[0] | sub("^\\s+"; "") | sub("\\s+$"; "")),
        filter: (.[1] | [splits("\\s+") | select(. != "") | "binary(~\(.))"] | join(" | ")) }]'
}

if [ "${ALL_APIS:-true}" = true ]; then
  apis='["30","33","35","37.0"]'
else
  apis='["30","37.0"]'
fi

if [ "${APPS_ONLY:-false}" = true ]; then
  shards=$(to_json <<<"$APPS")
  windows=$(to_json <<<"$WINDOWS_APPS")
else
  shards=$(to_json <<<"$SHARDS" | jq -c '. + [{
    name: "rest",
    filter: "(binary(~_emulator) | binary(~agent_tasks)) - (\(map(.filter) | join(" | ")))" }]')
  windows=$(to_json <<<"$WINDOWS_SHARDS")
fi

printf 'apis=%s\nshards=%s\nwindows_shards=%s\n' "$apis" "$shards" "$windows"
