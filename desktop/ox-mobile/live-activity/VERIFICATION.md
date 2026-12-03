# Live Activity verification

This record follows the implementation slices in order. For current packaging and device checks, see the [Live Activity guide](README.md#testflight-and-device-verification) and [mobile verification gates](../../../docs/mobile-parity.md#production-verification).

## Current app verification

On December 3, 2026, Swift 6.4.3 on Linux passed all ten model and dispatcher
tests at `57c3fbd`. Run `swift test --build-system native --jobs 3` from this
directory. The native build system runs both XCTest suites on Linux.

The [Xcode build at `3caf28c`](https://github.com/oxstack/ox/actions/runs/46238610742)
verified the opt-in simulator binary linked the Swift bridge and contained a
widget. The [device packaging check](https://github.com/oxstack/ox/actions/runs/46256378866/job/141325812265)
verified the unsigned arm64 app and widget. The Live Activity workflow now also
installs and launches the opt-in build through the iOS 27 launch checks. This
check does not validate physical lock-screen rendering or TestFlight signing.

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

The opt-in build embedded and ad-hoc signed the widget and installed and
launched the OX Mobile app on the iOS 27 simulator with the merged Keychain
check. A second build in the same target directory verified that the standard
bundle had its original plist and no extension. This exercise covered bundle
installation and launch. Session state still needs to call the ActivityKit
bridge. [Packaging check](https://github.com/oxstack/ox/actions/runs/46216790514/job/141202614279)

## App binary linkage (this slice)

`build.sh` now compiles `OXSessionActivity`, `OXSessionLiveActivity` and
`OXLiveActivityCShim.swift` into static libraries and links them into the
app binary only inside `OX_LIVE_ACTIVITY=1`. The default branch is byte-for-byte
the same link command as before. That slice added no runtime call site; the
session preview below adds the Rust one.

Checked on this Linux host:

- `bash -n desktop/ox-mobile/build.sh` and `sh -n` on the new symbol checker.
- All 23 contract tests pass. Four of them inspect the opt-in `build.sh`
  wiring and prove the default link takes no bridge inputs; two run the symbol
  checker on C binaries; the stale/bridge/widget/plist checks are unchanged.
- `scripts/check-app-binary.sh` was run against two tiny C programs, one
  defining the three shim symbols and one not. It accepted the linked pair and
  rejected the plain binary with `missing defined symbol`. That exercises the
  checker, not the Swift/Mach-O path.

Not verified here: this Linux host has no Swift toolchain, so the opt-in
Darwin simulator link was not run. The Swift driver invocation, the static
libraries' autolink needs and `nm` output for the real Mach-O binaries still
need one run on an Apple runner or Xcode host. Run the checker there against
the standard and opt-in app binaries as shown in the README.

## C shim ordering (this slice)

The shim no longer starts one unstructured Task per C call. Each of
`ox_live_activity_start`, `ox_live_activity_update` and `ox_live_activity_end`
copies its arguments synchronously, then submits an
`OXSessionLiveActivityRequest` to a single `OXSessionLiveActivityDispatcher`.
The dispatcher holds one pending request and one in-flight request and awaits
the existing `OXSessionLiveActivityBridge` before taking the next. A request
made before `end` therefore cannot run after it, even across an ActivityKit
await, and a burst of updates coalesces to the last requested phase. The C
symbols and their signatures are unchanged.

Checked on this Linux host:

- All 28 contract tests pass, including five new checks that the phase is
  copied before dispatch, that the C functions only submit to the dispatcher,
  that the dispatcher keeps one pending request and awaits each handler call,
  and that its request cases mirror start/update/end.
- `bash -n desktop/ox-mobile/build.sh` still parses. The opt-in glob
  `Sources/OXSessionLiveActivity/*.swift` picks up the new dispatcher file, so
  `build.sh` needs no change.

Not verified here: this host has no Swift toolchain, so the new
`Tests/OXSessionLiveActivityTests` ordering tests and the shim were not
compiled. Recommended checks on a host with Swift:

```sh
# Platform-neutral dispatcher ordering tests (Linux Swift or macOS).
cd desktop/ox-mobile/live-activity
swift test --build-system native --jobs 3

# Apple type-check and link of the shim against the existing bridge.
OX_LIVE_ACTIVITY=1 desktop/ox-mobile/build.sh aarch64-apple-ios-sim
```

The second command compiles `OXSessionActivity`, `OXSessionLiveActivity`
(including the dispatcher) and `OXLiveActivityCShim.swift` with the iPhone
simulator SDK and links them into the opt-in app, which exercises the
concurrency checking and the `@_cdecl` signatures on Apple Swift.

## Session preview call site (this slice)

The opt-in simulator build now passes `--features live-activity` to the Rust
`ox-mobile` build. `desktop/ox-mobile/src/live_activity.rs` is the only call
site: the conversation screen has an explicit in-memory control, the phase
comes from the replica's active turn or a matching pending ask, and only
`running`/`needs_approval` plus a start time cross the C header. Leaving the
conversation, switching host or scope, or a confirmed idle end the activity.
A lost link sends nothing, so the Swift bridge's two-minute stale window turns
the widget into its neutral state.

Checked on this Linux host:

- `cargo fmt`, `cargo test -p ox-mobile` (30 tests, 13 new preview state
  machine tests) and `cargo clippy -p ox-mobile --all-targets -- -D warnings`.
- All 32 platform-neutral contract tests pass, including four new checks for
  the opt-in Cargo feature, the `build.sh` feature branch, the generic C
  boundary and the replica-driven control.
- `cargo check -p ox-mobile --target aarch64-apple-ios --features
  live-activity` type-checked the iOS-gated module and the conversation wiring
  against the extracted iPhoneOS 27.1 SDK.

Not verified here: no Darwin simulator link, Swift compile, installation or
lock-screen render was run. The feature is enabled only for the
`OX_LIVE_ACTIVITY=1` Darwin simulator path, so that path still needs one run
on an Apple host, and the rendered transitions still need a simulator or
device check.
