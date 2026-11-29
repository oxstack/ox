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
the same link command as before. No Objective-C source includes the C header
and no runtime call site was added.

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
