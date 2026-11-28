#!/usr/bin/env bash
set -euo pipefail

app="${1:?Provide the simulator app bundle}"
artifacts="${2:?Provide an absolute directory for launch logs}"
mkdir -p "$artifacts"
bundle="$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$app/Info.plist")"
device="$(xcrun simctl list devices available -j | python3 -c '
import json
import sys

for runtime, devices in json.load(sys.stdin)["devices"].items():
    if runtime.startswith("com.apple.CoreSimulator.SimRuntime.iOS-27-"):
        for device in devices:
            if device["isAvailable"] and device["name"].startswith("iPhone"):
                print(device["udid"])
                sys.exit(0)
sys.exit("An iOS 27 iPhone simulator is required for the launch check.")
')"
xcrun simctl boot "$device"
trap 'xcrun simctl shutdown "$device"' EXIT
xcrun simctl bootstatus "$device" -b
xcrun simctl install "$device" "$app"
check_launch() {
  local mode="$1" marker="$2"
  shift 2
  local stdout="$artifacts/$mode-stdout.log" stderr="$artifacts/$mode-stderr.log"
  local launch pid
  touch "$stdout" "$stderr"
  launch="$(xcrun simctl launch --terminate-running-process --stdout="$stdout" \
    --stderr="$stderr" "$device" "$bundle" "$@")"
  printf '%s\n' "$launch"
  pid="${launch##* }"
  if [[ ! "$pid" =~ ^[0-9]+$ ]]; then
    echo 'The simulator did not return an app process ID.' >&2
    exit 1
  fi

  for _attempt in {1..30}; do
    if ! kill -0 "$pid" 2>/dev/null || grep -Fq "$marker" "$stderr"; then
      break
    fi
    sleep 1
  done
  sleep 3
  xcrun simctl io "$device" screenshot "$artifacts/$mode.png"
  if ! kill -0 "$pid" 2>/dev/null || ! grep -Fq "$marker" "$stderr"; then
    cat "$stderr" >&2
    echo "OX Mobile did not complete the $mode launch check." >&2
    exit 1
  fi
}

check_launch launch 'OX Mobile scene active'
check_launch input-test 'OX Mobile native input test laid out' --input-test
echo 'OX Mobile reached the pairing screen and laid out the native editor.'
