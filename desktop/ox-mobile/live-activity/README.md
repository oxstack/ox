# OX Live Activity prototype (experimental)

This is a narrow, app-local iPhone Live Activity for one running OX session.
It is an opt-in prototype: nothing here is built by `desktop/ox-mobile/build.sh`,
`build-testflight.sh`, the mobile workflow or production signing.

The lock-screen and Dynamic Island views show only:

- `running`
- `needs_approval`
- `ended`
- an optional elapsed timer
- `Status unavailable` with a clock symbol when the last update is stale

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
`activity.update(...)`. Every non-ended content carries a `staleDate` two
minutes after the bridge receives it. If no fresh update arrives, the widget
stops claiming the old phase and shows the neutral stale state instead.
`end()` keeps `staleDate: nil`, so the final ended state does not go stale.
It never reads `pushToken`, never starts an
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

These 17 tests check the generic payload fixture, the stored properties of the
model, the empty attributes, the app-local bridge policy, the two-minute stale
date, the widget's `ActivityConfiguration` and stale presentation, both plists,
the xtool extension wiring, the C header and the generated extension plist.
They are contract checks, not a Swift compile or a device test.

## iPhone build checks

ActivityKit and WidgetKit expose their APIs as Swift modules. The main app's
Linux build compiles UIKit and Rust with Clang and xtool's Darwin linker. The
prototype needs a Swift toolchain and a Darwin Swift SDK for its widget.
On Xcode 27, the Apple Swift compiler type-checked the app bridge and widget
against the iPhone SDK. [Verification](VERIFICATION.md)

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

## Embed the widget in a simulator build

On an Xcode host with the Rust simulator target installed, run this from the
repository root.

```sh
OX_LIVE_ACTIVITY=1 desktop/ox-mobile/build.sh aarch64-apple-ios-sim
```

The app and its ad-hoc signed extension are under
`target/aarch64-apple-ios-sim/live-activity/OXGPUIProbe.app` relative to
`desktop/ox-mobile`. If set, `CARGO_TARGET_DIR` replaces `target`. The
separate output leaves the standard simulator and TestFlight bundles available.
The simulator app bundles the widget. The fixture remains the way to start an
activity and exercise its transitions.
