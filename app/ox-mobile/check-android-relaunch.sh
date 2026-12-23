#!/usr/bin/env bash
# The GPUI Android platform belongs to one Activity's native thread. When that
# Activity ends, the process must exit so a later launcher intent starts a new
# platform instead of inheriting the spent one. Exercise that path the way a
# user does: launch, press ordinary Back at the unpaired root, and launch
# again. Never force-stop the package, which would hide the regression.
set -euo pipefail

apk="${1:?Provide the Android debug APK}"
artifacts="${2:?Provide a directory for relaunch diagnostics}"
mkdir -p "$artifacts"

package=dev.ox.mobile
component="$package/dev.gpui.mobile.GpuiInputActivity"
adb="${ADB:-adb}"
launch_timeout=45

package_pid() {
  timeout 5 "$adb" shell pidof "$package" 2>/dev/null | tr -d '\r' || true
}

dumpsys_activities() {
  timeout 5 "$adb" shell dumpsys activity activities 2>/dev/null || true
}

# The fields of the top ActivityRecord, from its "topResumedActivity=" line
# until the blank line that ends that task.
top_record() {
  awk '
    /topResumedActivity=/ && !seen_top { in_top = 1; seen_top = 1 }
    in_top { print }
    in_top && /^[[:space:]]*$/ { in_top = 0 }
  '
}

top_resumed_is_app() {
  local record
  record="$(dumpsys_activities | top_record)"
  [[ "$record" == *"$package"* ]]
}

app_ready() {
  local pids activities record focus
  pids="$(package_pid)"
  [[ -n "$pids" ]] || return 1
  activities="$(dumpsys_activities)"
  record="$(top_record <<< "$activities")"
  focus="$(awk '/mCurrentFocus=/ { print }' <<< "$activities")"
  [[ "$focus" == *" $component}"* ]] || return 1
  [[ "$record" == *"$package"* ]] \
    && grep -q 'state=RESUMED' <<< "$record" \
    && grep -q 'reportedDrawn=true' <<< "$record" \
    && grep -q 'mVisible=true' <<< "$record"
}

wait_for() {
  local description="$1" seconds="$2"
  shift 2
  local deadline=$((SECONDS + seconds))
  while (( SECONDS < deadline )); do
    if "$@"; then
      printf 'OK: %s.\n' "$description"
      return 0
    fi
    sleep 1
  done
  return 1
}

launch_app() {
  timeout "$launch_timeout" "$adb" shell am start -W \
    -a android.intent.action.MAIN -c android.intent.category.LAUNCHER \
    -n "$component" 2>&1
}

diagnose() {
  echo "::error::$*" >&2
  {
    echo "at=$(date -u +%FT%TZ)"
    echo "pid=$(package_pid)"
    dumpsys_activities
  } > "$artifacts/failure-activities.txt" 2>&1 || true
  timeout 20 "$adb" logcat -d -t 1000 > "$artifacts/failure-logcat.txt" 2>/dev/null || true
  timeout 20 "$adb" logcat -b crash -d > "$artifacts/failure-crash.txt" 2>/dev/null || true
  exit 1
}

timeout 60 "$adb" install -r --no-incremental "$apk" > "$artifacts/install.txt" 2>&1 \
  || diagnose "Installing the Android debug APK failed."
timeout 20 "$adb" logcat -c > /dev/null 2>&1 || true
timeout 20 "$adb" logcat -b crash -c > /dev/null 2>&1 || true

if ! first_launch="$(launch_app)"; then
  printf '%s\n' "$first_launch" > "$artifacts/first-launch.txt"
  diagnose "The first Android launch command failed."
fi
printf '%s\n' "$first_launch" > "$artifacts/first-launch.txt"
[[ "$first_launch" == *"Status: ok"* ]] \
  || diagnose "The first Android launch did not report Status: ok."
wait_for "the first launch to be resumed, drawn and focused" 30 app_ready \
  || diagnose "OX Mobile never became a visible resumed Activity."
dumpsys_activities > "$artifacts/first-activities.txt"

old_pid="$(package_pid)"
[[ -n "$old_pid" ]] || diagnose "The first launch has no package process."
printf 'First launch PID %s.\n' "$old_pid"

timeout 20 "$adb" shell input keyevent KEYCODE_BACK > "$artifacts/back.txt" 2>&1 \
  || diagnose "Pressing Back failed."

old_process_gone() {
  local pids
  pids="$(package_pid)"
  [[ " $pids " != *" $old_pid "* ]]
}

wait_for "the first process to end after Back" 30 old_process_gone \
  || diagnose "Back did not end the first OX Mobile process; the spent Activity may be reused."
top_resumed_is_app && diagnose "The first Activity is still resumed after Back."

activity_loop_ended() {
  timeout 15 "$adb" logcat -d -s ox-mobile:I 2>/dev/null \
    | grep -F 'OX Mobile Android activity loop ended; releasing the process' > /dev/null
}

wait_for "the Activity loop exit marker" 20 activity_loop_ended \
  || diagnose "The first process ended without the Activity loop exit marker."
dumpsys_activities > "$artifacts/after-back-activities.txt"

if ! second_launch="$(launch_app)"; then
  printf '%s\n' "$second_launch" > "$artifacts/second-launch.txt"
  diagnose "The second Android launch command failed."
fi
printf '%s\n' "$second_launch" > "$artifacts/second-launch.txt"
[[ "$second_launch" == *"Status: ok"* ]] \
  || diagnose "The second Android launch did not report Status: ok."
wait_for "the second launch to be resumed, drawn and focused" 30 app_ready \
  || diagnose "The relaunched OX Mobile never became a visible resumed Activity."
dumpsys_activities > "$artifacts/second-activities.txt"

new_pid="$(package_pid)"
[[ -n "$new_pid" ]] || diagnose "The relaunch has no package process."
[[ "$new_pid" != "$old_pid" ]] \
  || diagnose "The relaunch reused the process that Back ended."

timeout 20 "$adb" logcat -d > "$artifacts/logcat.txt" 2>&1 \
  || diagnose "Collecting Android logs failed."
timeout 20 "$adb" logcat -b crash -d > "$artifacts/crash.txt" 2>&1 \
  || diagnose "Collecting the Android crash buffer failed."
if grep -Eq 'dev\.ox\.mobile|libox_mobile' "$artifacts/crash.txt"; then
  diagnose "OX Mobile logged a crash during the relaunch regression."
fi
if grep -Eq \
    'ox-mobile: PANIC|FATAL EXCEPTION.*dev\.ox\.mobile|Process: dev\.ox\.mobile|Fatal signal.*libox_mobile|duplicate init_platform|must construct App|destroyed mutex' \
    "$artifacts/logcat.txt"; then
  diagnose "OX Mobile logged a relevant failure during the relaunch regression."
fi

{
  echo "first_pid=$old_pid"
  echo "second_pid=$new_pid"
  echo "lifecycle_marker=present"
  echo "crash=absent"
} > "$artifacts/relaunch.txt"
printf 'OX Mobile ended PID %s with Back and relaunched as resumed PID %s with no crash.\n' \
  "$old_pid" "$new_pid"

# Screenshots of the pairing screen for UI review; nothing below reads them.
capture() {
  timeout 15 "$adb" exec-out screencap -p > "$artifacts/$1.png" \
    || { rm -f "$artifacts/$1.png"; echo "::warning::Android screenshot $1 failed."; }
}
rotate() {
  timeout 10 "$adb" shell settings put system user_rotation "$1" \
    || echo "::warning::Rotating the Android emulator failed."
  sleep 3
}
timeout 10 "$adb" shell settings put system accelerometer_rotation 0 || true
# Android reports the window drawn before the first GPUI frame is on screen.
sleep 3
capture pair-portrait
rotate 1
capture pair-landscape
rotate 0

# TalkBack and UiAutomator read the same tree. Each dump connects as a client
# and leaves again, so the second one also covers a field that was empty for the
# previous client, and the text arrives as a hardware keyboard would send it.
tree="$artifacts/accessibility.xml"
exposes() {
  timeout 30 "$adb" shell uiautomator dump /data/local/tmp/ox-tree.xml > /dev/null 2>&1 || return 1
  timeout 10 "$adb" exec-out cat /data/local/tmp/ox-tree.xml > "$tree" || return 1
  grep -Fq "$1" "$tree"
}
wait_for "the pairing form to reach accessibility clients" 60 exposes 'content-desc="Pair with host"' \
  || diagnose "Android accessibility clients cannot see OX Mobile's controls."
read -r field_x field_y < <(python3 - "$tree" <<'PY'
import re, sys, xml.etree.ElementTree as ET
nodes = {node.get("content-desc"): node for node in ET.parse(sys.argv[1]).iter("node")}
field = nodes["Host address or link"]
# A screen reader must not speak the pairing code, and must say a switch is one.
assert nodes["Pairing code"].get("password") == "true", "the pairing code is not a password field"
assert nodes["Reduce motion"].get("checkable") == "true", "Reduce motion is not a switch"
left, top, right, bottom = map(int, re.findall(r"\d+", field.get("bounds")))
print((left + right) // 2, (top + bottom) // 2)
PY
) || diagnose "The pairing fields or the Reduce motion switch are not exposed as they should be."
timeout 20 "$adb" shell input tap "$field_x" "$field_y"
sleep 1
timeout 20 "$adb" shell input text ox-fixture
wait_for "typed text to reach accessibility clients" 60 exposes 'text="ox-fixture"' \
  || diagnose "Text typed in the host field did not reach accessibility clients."
[[ "$(package_pid)" == "$new_pid" ]] \
  || diagnose "OX Mobile restarted while an accessibility client read it."

# On a nested screen Back stays in the app; at the root after it, it leaves.
timeout 20 "$adb" logcat -c > /dev/null 2>&1 || true
timeout "$launch_timeout" "$adb" shell am start -S -W -n "$component" \
  --ez ox-nested-back-test true > "$artifacts/nested-back-launch.txt" 2>&1 \
  || diagnose "The nested Back fixture did not launch."
logged() {
  timeout 15 "$adb" logcat -d -s ox-mobile:I 2>/dev/null | grep -F "$1" > /dev/null
}
wait_for "the nested screen to open" 30 logged 'OX Mobile opened a nested screen' \
  || diagnose "The nested Back fixture did not open its screen."
wait_for "the nested screen to be resumed, drawn and focused" 30 app_ready \
  || diagnose "The nested Back fixture never became a visible resumed Activity."
old_pid="$(package_pid)"
timeout 20 "$adb" shell input keyevent KEYCODE_BACK > "$artifacts/nested-back.txt" 2>&1 \
  || diagnose "Pressing Back on the nested screen failed."
wait_for "Back to return inside the app" 15 logged 'OX Mobile went back inside the app' \
  || diagnose "Back on a nested screen did not reach OX Mobile."
if old_process_gone || ! top_resumed_is_app; then
  diagnose "Back on a nested screen left OX Mobile."
fi
sleep 1
timeout 20 "$adb" shell input keyevent KEYCODE_BACK >> "$artifacts/nested-back.txt" 2>&1 \
  || diagnose "Pressing Back at the root failed."
wait_for "the process to end after Back at the root" 30 old_process_gone \
  || diagnose "Back at the root after a nested screen did not leave OX Mobile."

timeout "$launch_timeout" "$adb" shell am start -S -W -n "$component" \
  --ez ox-clipboard-test true > "$artifacts/clipboard-launch.txt" 2>&1 \
  || diagnose "The clipboard check did not launch."
clipboard_matched() {
  timeout 15 "$adb" logcat -d -s ox-mobile:I 2>/dev/null \
    | grep -F 'OX Mobile clipboard round trip matched' > /dev/null
}
wait_for "OX and the system clipboard to agree" 30 clipboard_matched \
  || diagnose "OX Mobile did not copy to and paste from the Android clipboard."

# Use a separate debug launch after the ordinary Back/relaunch assertions.
timeout "$launch_timeout" "$adb" shell am start -S -W -n "$component" \
  --ez ox-terminal-grid-test true > "$artifacts/terminal-grid-launch.txt" 2>&1 \
  || diagnose "The terminal grid fixture did not launch."
grid_painted() {
  timeout 15 "$adb" logcat -d -s ox-mobile:I 2>/dev/null \
    | grep -F 'OX Mobile painted the terminal grid' > /dev/null
}
wait_for "the terminal grid to paint" 30 grid_painted \
  || diagnose "The Android emulator did not paint the terminal grid."
timeout 15 "$adb" exec-out screencap -p > "$artifacts/terminal-grid.png" \
  || diagnose "Capturing the terminal grid failed."

# These checks also support ordinary local app builds without the CI feature.
if [[ -n "${3:-}" ]]; then
  ADB="$adb" python3 "$(dirname "$0")/tests/fixtures/paired_terminal.py" \
    "$3" "$artifacts/paired-terminal"
fi
