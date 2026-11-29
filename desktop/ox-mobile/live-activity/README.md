# OX Live Activity prototype (experimental)

This is a narrow, app-local iPhone Live Activity for one running OX session.
It is an opt-in prototype: nothing here is built by `desktop/ox-mobile/build.sh`,
`build-testflight.sh`, the mobile workflow or production signing.

The lock-screen and Dynamic Island views show only:

- `running`
- `needs_approval`
- `ended`
- an optional elapsed timer

They never show a prompt, transcript item, thread title, host name or
identifier, command, approval identifier, pairing key or token. Updates come
from the app through ActivityKit. This prototype requests no push token, has no
widget URL, no action button and no remote payload.

## Layout

```text
Package.swift                 SwiftPM package: app, extension, shared model
xtool.yml                     app + WidgetKit extension for the fixture build
Sources/OXSessionActivity/    reusable ActivityAttributes and generic state
Sources/OXSessionLiveActivity/ app-side start/update/end bridge
Sources/OXLiveActivityWidget/ native lock-screen and Dynamic Island views
Sources/OXLiveActivityPrototype/ fixture app and C bridge for App.m
Support/                      app and extension Info.plist, C header
Tests/                        Swift model tests (need a Swift toolchain)
fixtures/                      platform-neutral state fixture
tests/                        contract tests that run on Linux
scripts/check.sh              runs the platform-neutral checks
scripts/build-fixture.sh      opt-in xtool build, fails without Swift
```

## The reusable model

`Sources/OXSessionActivity/OXSessionActivityAttributes.swift` is the one
ActivityKit attribute type:

```swift
public struct OXSessionActivityAttributes: ActivityAttributes {
    public typealias ContentState = OXSessionActivitySnapshot
}
```

The attributes are empty. All changing data is the content state:

```swift
public struct OXSessionActivitySnapshot: Codable, Hashable, Sendable {
    public var phase: OXSessionActivityPhase
    public var startedAt: Date?
}
```

The widget extension and the app both import this module, so there is one
definition of what an activity may contain. The activity identifier ActivityKit
generates is never put in the state, displayed or persisted by this prototype.

## App bridge

`OXSessionLiveActivityBridge` is the only ActivityKit entry point:

- `start(startedAt:)` starts `running`, or updates an activity the app adopted
  after a restart.
- `update(phase:startedAt:)` changes phase and the optional timer anchor.
- `end()` ends every activity of this type.

It calls `Activity.request(attributes:content:pushType: nil)` and
`activity.update(...)`. It never reads `pushToken`, never starts an
`Activity.pushType`, and has no action or URL handling.

The existing OX Mobile host is Objective-C and Rust.
`Sources/OXLiveActivityPrototype/OXLiveActivityCShim.swift` exports the same
start/update/end operations as C functions declared in
`Support/OXLiveActivityBridge.h`. They are fire-and-forget; the Swift bridge
returns the outcome for callers that can await it. A non-positive
`startedAtEpoch` means the elapsed time is unknown. Compile the shim into the
app target, not the widget extension.

## Opt-in fixture

The fixture app has no host connection. It can start, update and end the
activity, or run the full cycle automatically:

```sh
cd desktop/ox-mobile/live-activity
XTOOL=/path/to/xtool ./scripts/build-fixture.sh
```

`build-fixture.sh` needs a Swift toolchain, xtool and a Darwin SDK. Launch the
installed app with `-OXLiveActivityFixture` or set
`OX_LIVE_ACTIVITY_FIXTURE=1` to run `running -> needs_approval -> ended`
without a host. The in-app buttons exercise the same bridge.

## Platform-neutral checks

```sh
desktop/ox-mobile/live-activity/scripts/check.sh
```

These 11 tests check the generic payload fixture, the stored properties of the
model, the empty attributes, the app-local bridge policy, the widget's
`ActivityConfiguration`, both plists, the xtool extension wiring and the C
header. They are contract checks, not a Swift compile or a device test.

## What this host cannot build

The Linux SDK used by the current unbundled build has `ActivityKit.framework`
and `WidgetKit.framework`, but both are Swift modules:

- `ActivityKit.framework/Headers/ActivityKit.h` is empty.
- `WidgetKit.framework/Headers/WidgetKit.h` exposes only `WGWidgetDefines.h`;
  `ActivityConfiguration`, `ActivityViewContext` and `DynamicIsland` are only
  in the `.swiftinterface`.
- `ActivityAttributes`, `Activity.request`, `ActivityContent` and
  `ActivityAuthorizationInfo` are only in the ActivityKit `.swiftinterface`.
- This host has `clang` 23.1.3 and xtool 1.24.0, but no `swift`, `swiftc`,
  `xcrun` or `xcodebuild`. `clang -x swift` reports
  `language not recognized: 'swift'`.

`build.sh` still compiles the ObjC UIKit host and the Rust library with Clang
and xtool's `ld64.lld`. That path cannot compile Swift or a WidgetKit
extension. See [VERIFICATION.md](VERIFICATION.md) for the exact commands and
the checks that did run.

## What release integration needs

1. **A Swift build target.** Add these sources to the iPhone app build and
   produce `OXLiveActivityWidget.appex` under `PlugIns/`. That means a real
   Swift/Xcode or xtool build step, or changing `build.sh` on Darwin. This
   prototype does not change either build script.
2. **Bundle metadata.** The app needs `NSSupportsLiveActivities`; the
   extension needs `NSExtensionPointIdentifier =
   com.apple.widgetkit-extension` and a bundle identifier prefixed by the app
   identifier. The fixture files show both.
3. **Signing.** The extension is a separate App ID and needs its own
   provisioning profile, signed with the same identity as the app. TestFlight
   and App Store profiles must include it. Do not change production signing
   until the extension builds and runs on a device.
4. **Real app state.** Map the existing OX session state to
   `OXSessionActivityPhase`, compute `startedAt` locally, then call `start`,
   `update` or `end` only when the generic state changes. Do not pass prompts,
   titles, host data, commands or tokens across this boundary.
5. **Device verification.** Check the lock screen and expanded, compact and
   minimal Dynamic Island presentations; activities disabled in Settings; a
   restart that adopts the existing activity; multiple activities; the ended
   dismissal; dark mode and large text. A simulator or TestFlight run is still
   needed after the code compiles.

## Known limits

- The Swift sources and Swift tests have not been compiled or run on this
  Linux host.
- One activity at a time is assumed. The bridge updates the first activity of
  this type and ends any others.
- There is no push-to-start, no remote update, no action and no tap-through.
  Those need a new security review before they are added.
- The C shim does not report the asynchronous outcome to Objective-C.
- The ended state stays on screen for ten seconds before the system dismisses
  it.
- The UI is a compact English-only status view with fixed colors and symbols.

Apple references:

- [Displaying live data with Live Activities](https://developer.apple.com/documentation/activitykit/displaying-live-data-with-live-activities)
- [`ActivityAttributes`](https://developer.apple.com/documentation/activitykit/activityattributes)
- [`ActivityConfiguration`](https://developer.apple.com/documentation/widgetkit/activityconfiguration)
- [`NSSupportsLiveActivities`](https://developer.apple.com/documentation/bundleresources/information-property-list/nssupportsliveactivities)
