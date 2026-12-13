#!/usr/bin/env bash
set -euo pipefail

app="${1:?Provide the simulator app bundle}"
artifacts="${2:?Provide an absolute directory for launch logs}"
mkdir -p "$artifacts"
bundle="$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$app/Info.plist")"
# LC_MAIN must request half the iPhone's 1008 KiB main-thread stack (see
# build.sh), so every screen below passes with a 2x margin. OX_IOS_SIM_STACK
# overrides the expected size together with the build.
stack_size=$((${OX_IOS_SIM_STACK:-0x80000}))
xcrun otool -l "$app/OXGPUIProbe" > "$artifacts/load-commands.txt"
if ! awk -v want="$stack_size" '$1 == "stacksize" && $2 == want { found = 1 } END { exit !found }' "$artifacts/load-commands.txt"; then
  echo "The simulator executable must use a $((stack_size / 1024)) KiB main-thread stack." >&2
  exit 1
fi
printf 'Simulator main-thread stack: %d KiB\n' "$((stack_size / 1024))"
# Crash reports of the simulator app land in the Mac's own report directory.
reports="$HOME/Library/Logs/DiagnosticReports"
mkdir -p "$reports"
started_at="$artifacts/.started"
touch "$started_at"
# Give each check a fresh, unpaired phone. The runner's default device set
# can contain stale iPhone/Watch pairs that abort simctl before app launch.
device_set="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/ox-ios-device-set.XXXXXX")"
simctl=(xcrun simctl --set "$device_set")
device=
cleanup() {
  if [[ -n "$device" ]]; then
    # CoreSimulator can stop answering after the final launch marker (#688).
    # Bound the two best-effort operations separately so delete still runs
    # after a stuck shutdown. Keep the launch check's original exit status.
    python3 - "${simctl[@]}" "$device" <<'PY' || true
import subprocess
import sys

*simctl, device = sys.argv[1:]
for action in ("shutdown", "delete"):
    try:
        subprocess.run([*simctl, action, device], timeout=30, check=True)
    except (OSError, subprocess.SubprocessError) as error:
        print(f"::warning::iOS simulator cleanup ({action}): {error}", flush=True)
PY
  fi
}
trap cleanup EXIT
config="$("${simctl[@]}" list runtimes -j | python3 -c '
import json
import sys

runtimes = json.load(sys.stdin)["runtimes"]
for runtime in reversed(runtimes):
    if not runtime["isAvailable"] or not runtime["version"].startswith("27."):
        continue
    if not runtime["identifier"].startswith("com.apple.CoreSimulator.SimRuntime.iOS-"):
        continue
    phones = [
        device["identifier"] for device in runtime["supportedDeviceTypes"]
        if device["identifier"].startswith("com.apple.CoreSimulator.SimDeviceType.iPhone-")
    ]
    if phones:
        # Prefer the conventional single-screen phone used by the launch check.
        preferred = "com.apple.CoreSimulator.SimDeviceType.iPhone-18-Pro"
        print(preferred if preferred in phones else phones[0], runtime["identifier"])
        sys.exit(0)
sys.exit("An iOS 27 runtime with a supported iPhone is required.")
')"
read -r type runtime <<< "$config"
printf 'iOS simulator device type: %s (%s)\n' "$type" "$runtime"
device="$("${simctl[@]}" create "OX Mobile CI" "$type" "$runtime")"
"${simctl[@]}" boot "$device"
"${simctl[@]}" bootstatus "$device" -b
"${simctl[@]}" install "$device" "$app"
launch_ready() {
  local mode="$1" marker="$2" stderr="$3"
  grep -Fq "$marker" "$stderr" &&
    { [[ "$mode" != sessions-scroll ]] || grep -Fq 'OX Mobile multiline composer aligned with Photos and Files' "$stderr"; } &&
    { [[ "$mode" != launch ]] || grep -Fq 'OX Mobile Keychain lookup succeeded' "$stderr"; }
}

capture_screenshot() {
  local mode="$1"
  # CoreSimulator can hang taking a screenshot even after the app recorded
  # its success marker. Keep the capture bounded so the other screens still run.
  python3 - "$mode" "${simctl[@]}" io "$device" screenshot --display=1 "$artifacts/$mode.png" <<'PY'
from pathlib import Path
import subprocess
import sys

mode, *command = sys.argv[1:]
for attempt in range(1, 3):
    try:
        subprocess.run(command, check=True, timeout=45)
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
        Path(command[-1]).unlink(missing_ok=True)
        print(f"::warning::iOS screenshot for {mode}, attempt {attempt}: {error}", flush=True)
    else:
        break
PY
}

check_launch() {
  local mode="$1" marker="$2"
  shift 2
  local stdout="$artifacts/$mode-stdout.log" stderr="$artifacts/$mode-stderr.log"
  local launch pid
  touch "$stdout" "$stderr"
  launch="$("${simctl[@]}" launch --terminate-running-process --stdout="$stdout" \
    --stderr="$stderr" "$device" "$bundle" "$@")"
  printf '%s\n' "$launch"
  pid="${launch##* }"
  if [[ ! "$pid" =~ ^[0-9]+$ ]]; then
    echo 'The simulator did not return an app process ID.' >&2
    exit 1
  fi

  for _attempt in {1..30}; do
    if ! kill -0 "$pid" 2>/dev/null || launch_ready "$mode" "$marker" "$stderr"; then
      break
    fi
    sleep 1
  done
  sleep 3
  capture_screenshot "$mode"
  if ! kill -0 "$pid" 2>/dev/null || ! launch_ready "$mode" "$marker" "$stderr"; then
    cat "$stderr" >&2
    echo "::error::OX Mobile did not complete the $mode launch check." >&2
    failed+=("$mode")
    collect_crash_reports "$mode"
  fi
}

# Keep checking the other screens after a failure, so one run shows every
# screen that does not fit the stack.
failed=()
collect_crash_reports() {
  local mode="$1" report _attempt
  # ReportCrash can take several seconds to write the report.
  for _attempt in {1..20}; do
    find "$reports" -maxdepth 1 -name 'OXGPUIProbe*' -newer "$started_at" 2>/dev/null | grep . >/dev/null && break
    sleep 1
  done
  while IFS= read -r report; do
    mkdir -p "$artifacts/crash-reports/$mode"
    mv "$report" "$artifacts/crash-reports/$mode/"
    printf 'Saved crash report %s\n' "$artifacts/crash-reports/$mode/${report##*/}" >&2
  done < <(find "$reports" -maxdepth 1 -name 'OXGPUIProbe*' -newer "$started_at" 2>/dev/null)
}

check_launch launch 'OX Mobile scene active'
check_launch input-test 'OX Mobile native input test laid out' --input-test
check_launch terminal-grid 'OX Mobile painted the terminal grid' --terminal-grid-test
check_launch sigpipe 'OX Mobile survived a write to a closed socket' --sigpipe-test
for layout in home saved-home empty-home activity all-hosts home-scene host-workers; do
  check_launch "alignment-$layout" 'OX Mobile list rows align with the viewport' "--alignment=$layout"
done
check_launch alignment-hosts-reorder 'OX Mobile host order editor laid out' --alignment=hosts-reorder
check_launch sessions-scroll 'OX Mobile virtual Sessions and transcript rendered and scrolled' --sessions-scroll-test
check_launch transcript-reader 'OX Mobile native transcript exposes ordered accessibility labels' --transcript-reader-test
check_launch find-navigation 'OX Mobile verified Find, Changes & plan and Project Hub navigation' --find-navigation-test
check_launch settings 'OX Mobile Settings opened and drew after a tap' --settings-test
check_launch approval-notice 'OX Mobile approval notice presented' --approval-notice-test
check_launch gallery-projects-dark 'OX Mobile arcade gallery laid out: projects' --arcade-gallery=projects
check_launch gallery-conversation-dark 'OX Mobile arcade gallery laid out: conversation' --arcade-gallery=conversation
check_launch gallery-permissions-light 'OX Mobile arcade gallery laid out: permissions' --arcade-gallery=permissions --arcade-light
check_launch gallery-large-text 'OX Mobile arcade gallery laid out: conversation' --arcade-gallery=conversation --arcade-text=largest
check_launch stack-stress 'OX Mobile stack stress drew' --stack-stress
if ((${#failed[@]})); then
  echo "OX Mobile failed these launch checks: ${failed[*]}" >&2
  exit 1
fi
echo 'OX Mobile reached pairing, checked Keychain, laid out the native editor, opened Settings, presented the approval notice, verified OX Arcade gallery screens, and drew a 1,000-level tree within the stack margin.'

# These checks also support ordinary local app builds without the CI feature.
if [[ -n "${3:-}" ]]; then
  # Stop the previous launch-check app (`stack-stress`) before starting the
  # disposable host so it does not compete for CPU/I/O during host startup.
  "${simctl[@]}" terminate "$device" "$bundle" >/dev/null 2>&1 || true
  python3 -m unittest discover -s "$(dirname "$0")/tests" -p test_preview_png.py
  if ! python3 "$(dirname "$0")/tests/fixtures/paired_terminal.py" "$3" "$artifacts/paired-terminal" \
    --device "$device" --device-set "$device_set" --bundle "$bundle"; then
    collect_crash_reports paired-terminal
    exit 1
  fi
fi
