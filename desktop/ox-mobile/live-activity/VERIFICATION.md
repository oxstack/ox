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
