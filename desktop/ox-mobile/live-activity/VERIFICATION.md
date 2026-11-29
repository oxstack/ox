# Live Activity verification

The prototype keeps just the generic phase and optional start time in the
Live Activity state.

- Eleven contract tests passed with `desktop/ox-mobile/live-activity/scripts/check.sh`.
  A synthetic test field named `prompt` caused the state contract test to fail.
- Five Swift model tests passed on Linux with Swift 6.4.4-dev and
  `swift test --build-system native --jobs 3`. The model tests cover encoded
  fields, phase transitions and timer behavior.
- Apple Swift 6.4 type-checked both model modules, the iPhone app bridge and
  the WidgetKit extension on the Xcode 27 runner. [iPhone SDK check](https://github.com/oxstack/ox/actions/runs/46213222842/job/141191361289)
- The Xcode 27 runner built the fixture app and WidgetKit extension for the
  iPhone simulator. The `-OXLiveActivityFixture` launch started, updated and
  ended a Live Activity. [Simulator check](https://github.com/oxstack/ox/actions/runs/46213458537)
- The Linux Swift compiler could run the model tests. Compiling against the
  extracted iPhoneOS 27.1 SDK stopped in the Darwin framework headers before
  the prototype compiled. xtool 1.24.0 also stopped before building the fixture
  with an `epoll_ctl` permission error.

Physical-device rendering, authorization and restart behavior remain open.
Production packaging requires an embedded WidgetKit extension and matching
App Store provisioning.

## Embedded extension packaging

This change adds an explicit `OX_LIVE_ACTIVITY=1` simulator build in
`desktop/ox-mobile/build.sh`. It compiles `OXSessionActivity` and
`OXLiveActivityWidget` with the same `xcrun swiftc` flags used by the tested
fixture at `e3ad147`, writes `PlugIns/OXLiveActivityWidget.appex`, derives the
extension identifier as the real app identifier plus `.LiveActivityWidget`,
copies the app's version and build, adds `NSSupportsLiveActivities` to the
built app plist, and ad-hoc signs the extension before the app.

What ran on this Linux host:

- `bash -n desktop/ox-mobile/build.sh` passed.
- `desktop/ox-mobile/live-activity/scripts/check.sh` passed 20 tests: the
  original 11 contract checks, 5 checks of the build script's opt-in guard,
  embedding path, signing order and default-build cleanup, and 4 checks that
  run `scripts/extension-info.py` against temporary app plists.
- Shellcheck was not installed on this host.

What did not run here:

- No Swift compile, `xcrun`, code signing, app embedding or simulator launch.
  This host is Linux and has no Xcode or iPhone SDK.
- The default rebuild cleanup and the extension's discovery by the system are
  unverified until they run on macOS.
- No app state calls the bridge, so this slice cannot display an activity.

Run this on the GitHub macOS `xcode-27` runner (or an equivalent Apple Silicon
Mac) from the repository root. It needs the normal simulator Rust target:

```sh
rustup toolchain install 1.100.0 --profile minimal --target aarch64-apple-ios-sim
export RUSTUP_TOOLCHAIN=1.100.0
export CARGO_TARGET_DIR="$RUNNER_TEMP/ox-ios-target"

OX_LIVE_ACTIVITY=1 desktop/ox-mobile/build.sh aarch64-apple-ios-sim
app="$CARGO_TARGET_DIR/aarch64-apple-ios-sim/OXGPUIProbe.app"
test -x "$app/PlugIns/OXLiveActivityWidget.appex/OXLiveActivityWidget"
test "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' \
  "$app/PlugIns/OXLiveActivityWidget.appex/Info.plist")" \
  = "com.example.ox.gpui-probe.LiveActivityWidget"
test "$(/usr/libexec/PlistBuddy -c 'Print :NSSupportsLiveActivities' \
  "$app/Info.plist")" = "true"
codesign --verify --strict --verbose=2 "$app/PlugIns/OXLiveActivityWidget.appex"
codesign --verify --strict --verbose=2 "$app"
bash desktop/ox-mobile/check-ios-launch.sh "$app" "$RUNNER_TEMP/ox-live-activity-launch"

# Rebuild the same output without the opt-in and prove it is the plain app.
desktop/ox-mobile/build.sh aarch64-apple-ios-sim
test ! -e "$app/PlugIns"
test "$(/usr/libexec/PlistBuddy -c 'Print :NSSupportsLiveActivities' \
  "$app/Info.plist" 2>&1)" != "true"
```
