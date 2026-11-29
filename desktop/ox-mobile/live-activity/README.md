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
scripts/check-app-binary.sh   test-only nm check for the opt-in app binary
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

The C functions may be called from any thread and in rapid succession, so the
shim does not create one Task per call. Each call copies its phase (and start
time) into an `OXSessionLiveActivityRequest` before it returns, then submits it
to the single `OXSessionLiveActivityDispatcher` in
`Sources/OXSessionLiveActivity/`. The dispatcher keeps one latest request
pending and applies requests one at a time on the main actor, awaiting the
existing `OXSessionLiveActivityBridge` before taking the next.

That gives a simple ordering contract:

- A request submitted before `ox_live_activity_end` either ran before the end
  or was replaced by it. It can never run after the end, even when an
  ActivityKit await suspends the main actor.
- A request submitted after the end is newer and runs after it: that is an
  explicit new activity, not a stale update.
- Start and update are absolute states. If several are pending, only the last
  one is applied, so the phase the caller requested last is the phase shown.
  At most one request is in flight and one is pending, which bounds a fast UI
  without blocking it.

The opt-in `OX_LIVE_ACTIVITY=1` simulator build does that: it compiles
`OXSessionActivity`, `OXSessionLiveActivity` and the C shim into static
libraries, then links them into `OXGPUIProbe` with the Swift driver. The
widget reuses the same `OXSessionActivity` module. The standard Linux and Apple
builds link none of them, and no Objective-C source includes the header or
calls the shim yet. This slice adds the code and its symbols, not a runtime
call site.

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

These 28 tests check the generic payload fixture, the stored properties of the
model, the empty attributes, the app-local bridge policy, the two-minute stale
date, the widget's `ActivityConfiguration` and stale presentation, both plists,
the xtool extension wiring, the C header, the shim's ordering and coalescing
contract and the generated extension plist. Six of them check the opt-in
linkage and its symbol checker: four inspect the `build.sh` wiring, and two run
the checker on tiny C binaries. They are contract checks, not a Swift compile
or a device test. The dispatcher's runtime ordering is covered by
`Tests/OXSessionLiveActivityTests`, which needs a Swift toolchain.

## iPhone build checks

ActivityKit and WidgetKit expose their APIs as Swift modules. The main app's
Linux build compiles UIKit and Rust with Clang and xtool's Darwin linker. The
prototype needs a Swift toolchain and a Darwin Swift SDK for its widget.
On Xcode 27, the Apple Swift compiler type-checked the app bridge and widget
against the iPhone SDK. [Verification](VERIFICATION.md)

## What release integration needs

1. **A Swift build target.** The opt-in simulator path now compiles these
   sources and produces `OXLiveActivityWidget.appex` under `PlugIns/`. A
   production (device or TestFlight) build still needs the same Swift/Xcode or
   xtool step. The default `build.sh` and the release paths remain unchanged.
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
The simulator app bundles the widget and links the app-side bridge and C shim
into `OXGPUIProbe`. The standard app binary contains neither.

A test-only check reads the symbols of both binaries with `nm`; build the
standard simulator app first, then the opt-in one:

```sh
desktop/ox-mobile/build.sh aarch64-apple-ios-sim
OX_LIVE_ACTIVITY=1 desktop/ox-mobile/build.sh aarch64-apple-ios-sim
desktop/ox-mobile/live-activity/scripts/check-app-binary.sh \
  desktop/ox-mobile/target/aarch64-apple-ios-sim/live-activity/OXGPUIProbe.app/OXGPUIProbe \
  desktop/ox-mobile/target/aarch64-apple-ios-sim/OXGPUIProbe.app/OXGPUIProbe
```

The fixture remains the way to start an activity and exercise its transitions;
the app binary links the bridge but no host code calls it yet.
