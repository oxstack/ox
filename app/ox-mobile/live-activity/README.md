# OX Live Activity prototype (experimental)

This is a narrow, app-local iPhone Live Activity for one running OX session.
Set `OX_LIVE_ACTIVITY=1` for an opt-in simulator or arm64 device build on a Darwin host with Xcode. The default package omits the widget. The internal TestFlight pilot can package and sign it through the [mobile workflow](../../../.github/workflows/mobile.yml).

In the opt-in simulator build, an open conversation has one explicit **Show
lock-screen status** control. It tracks only that conversation, is never saved,
and starts nothing by itself. See [App preview control](#app-preview-control).

The lock-screen and Dynamic Island views show only:

- `running`
- `needs_approval`
- `ended`
- an optional elapsed timer
- `Status unavailable` with a clock symbol when the last update is stale

They never show a prompt, transcript item, thread title, host name or
identifier, command, approval identifier, pairing key or token. Updates come
from the app through ActivityKit. The default app-local path requests no push
token. The opt-in, generation-scoped path below requests one per activity only
when the caller supplies it; there is no push-to-start, widget URL, action
button or remote payload.

## Layout

```text
Package.swift                 SwiftPM package: app, extension, shared model
xtool.yml                     app + WidgetKit extension for the fixture build
Sources/OXSessionActivity/    reusable ActivityAttributes and generic state
Sources/OXSessionLiveActivity/ bridge, token store and generation gate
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
    public let startedAt: Date?
}
```

The attributes can carry the locally anchored elapsed timer start. The
changing phase and any updated timer date live in the content state:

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
The local path never reads `pushToken`. `remoteShow(generation:phase:startedAt:)`
is the only token-enabled entry point, described below. Neither path performs
push-to-start, and there is no action or URL handling.

### Remote update tokens

The paired host can keep an already started activity current while iOS suspends
OX Mobile. It confirms the exact active turn before sending `running` or
`needs_approval` through OX’s built-in APNs relay. Quiet confirmed turns are
renewed at a low rate and a turn’s completion ends its activity. If the host
or relay cannot confirm a phase, the display becomes stale. The remote update
carries no conversation address or approval authority. Physical-device
verification remains open.

`remoteShow` starts or reuses an app-started activity that requests
`pushType: .token`, so the host can later send at most remote updates to that
activity. The C caller owns the turn identity:

- `generation` is a nonzero local identity for one exact turn. A repeated
  generation updates the same activity and keeps its one token listener. A new
  generation immediately ends the previous activity and drops its token before
  requesting a fresh one. Generation 0 keeps the local-only behavior.
- If the token-enabled request throws, the bridge requests the same content with
  `pushType: nil` and the token query reports 0. Showing the activity never
  fails just because a token is unavailable.
- After an activity ends or is dismissed, its generation is closed. A later
  show or refresh for that same generation does nothing; only a newer
  generation, or the local path, may start an activity again.
- The bridge listens only to the activity's own `pushToken` and
  `pushTokenUpdates`, one task per activity. It clears the token at the public
  `end`, at a generation replacement, and when the activity ends or is
  dismissed, so a token cannot outlive its turn.

The token never enters the activity state, the widget or a URL. It leaves only
through `ox_live_activity_copy_push_token(generation, buffer, capacity)`, which
copies the lower-case hex bytes with no NUL and returns the count, or 0 when the
token is not available for that generation or the buffer is too short. The
copied length is always between 64 and 200 hex characters.

The existing OX Mobile host is Objective-C and Rust.
`Sources/OXLiveActivityPrototype/OXLiveActivityCShim.swift` exports the same
start/update/end operations, plus `ox_live_activity_remote_show` and the
`ox_live_activity_copy_push_token` query, as C functions declared in
`Support/OXLiveActivityBridge.h`. The show/update/end calls are fire-and-forget;
the Swift bridge returns the outcome for callers that can await it. A
non-positive `startedAtEpoch` means the elapsed time is unknown. Compile the
shim into the app target, not the widget extension.

The show/update/end C functions may be called from any thread and in rapid
succession, so the shim does not create one Task per call. Each call copies its
phase (and start time, and generation) into an `OXSessionLiveActivityRequest`
before it returns, then submits it to the single
`OXSessionLiveActivityDispatcher` in `Sources/OXSessionLiveActivity/`. The
dispatcher keeps one latest request pending and applies requests one at a time
on the main actor, awaiting the existing `OXSessionLiveActivityBridge` before
taking the next. The token query is the exception: it reads the thread-safe
token store for the generation it was asked about, so it never waits on, or
races, the in-flight ActivityKit work.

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
libraries, then links them into `OXGPUIProbe` with the Swift driver. The same
build passes the Rust `live-activity` Cargo feature, so
`src/live_activity.rs` is the one runtime call site. It starts, updates and
ends the activity from the replica's authoritative active turn and matching
pending ask, and passes only a phase name and a locally computed start time.
The widget reuses the same `OXSessionActivity` module. The standard Linux and
Apple builds compile neither the feature nor a call to the shim; the default
simulator archive contains no reference to those symbols.

## App preview control

`app/ox-mobile/src/mobile.rs` shows one control in an open conversation
when the build enables `live-activity`. Tapping **Show lock-screen status**
creates one in-memory track for that host, project, route and thread. Tapping
it again, leaving the conversation, pairing another host or changing the scope
ends the activity and clears the opt-in. The choice is never persisted and no
path enables it automatically.

The phase comes only from the replica:

- `needs_approval` when a pending ask belongs to the open thread;
- `running` while that thread's transcript has an authoritative active turn;
- ended when the replica confirms neither and the transcript is loaded.

A local send, a local draft or a "sending" flag never starts the activity. The
C bridge receives only `running`/`needs_approval` and a start timestamp; the
host, project, route, thread, turn and request identifiers stay in the Rust
process.

Fresh host updates can renew a confirmed phase once per minute. While the app
is active and showing an activity, a quiet conversation also gets a signed
read of its current phase. This read uses the host’s existing session state
and returns only the phase and an optional turn for the elapsed timer. After
two minutes without confirmation, the widget shows `Status unavailable`. Leaving the conversation,
switching host or scope, or a confirmed idle thread ends the activity.

Turning Live Activities off for OX Mobile in iOS Settings adds nothing and
shows no error. This slice does not read ActivityKit availability, so the
control describes only what it tracks and does not promise that the system
will show it.

## Opt-in fixture

The fixture app has no host connection. It can start, update and end the
activity, or run the full cycle automatically:

```sh
cd app/ox-mobile/live-activity
XTOOL=/path/to/xtool ./scripts/build-fixture.sh
```

`build-fixture.sh` needs a Swift toolchain, xtool and a Darwin SDK. Launch the
installed app with `-OXLiveActivityFixture` or set
`OX_LIVE_ACTIVITY_FIXTURE=1` to run `running -> needs_approval -> ended`
without a host. The in-app buttons exercise the same bridge.

## Platform-neutral checks

```sh
app/ox-mobile/live-activity/scripts/check.sh
```

These platform-neutral tests check the generic payload fixture, the stored
properties of the model, the empty attributes, the app-local and token-enabled
bridge policy, the two-minute stale date, the widget's `ActivityConfiguration`
and stale presentation, both plists, the xtool extension wiring, the C header
with its generation-scoped functions, the shim's ordering and coalescing
contract, the token store's 64..200 hex cap and the closed-generation gate, and
the generated extension plist. They also check that the Rust call site is
behind the opt-in Cargo feature, that the build enables it only in the
`OX_LIVE_ACTIVITY=1` branch, that the local call passes only a phase and a
start time, and that the preview reads the replica's active turn and matching
ask rather than a local send. The generated plists are
checked exactly for the simulator and the device platform, from synthetic app
metadata, so the derived identifier and versions, the WidgetKit extension point
and `NSSupportsLiveActivities` are fixed for both packages. They are contract
checks, not a Swift compile or a device test. The Rust preview's pure state
machine has unit tests in `app/ox-mobile/src/live_activity.rs`, run by
`cargo test`; the dispatcher's runtime ordering is covered by
`Tests/OXSessionLiveActivityTests`, which needs a Swift toolchain.

## iPhone build checks

ActivityKit and WidgetKit expose their APIs as Swift modules. The main app's
Linux build compiles UIKit and Rust with Clang and xtool's Darwin linker. The
prototype needs a Swift toolchain and a Darwin Swift SDK for its widget.
On Xcode 27, the Apple Swift compiler type-checked the app bridge and widget
against the iPhone SDK. [Verification](VERIFICATION.md)

## TestFlight and device verification

The opted-in build embeds `OXLiveActivityWidget.appex` under `PlugIns/`. The protected signing job checks the selected package, signs the extension with its own provisioning profile and signs the containing app with the same distribution identity. See [internal TestFlight setup](../README.md#internal-testflight-setup) for the repository variable, bundle identifiers and required profiles.

On a signed device, check lock-screen and Dynamic Island presentations, disabled activities, restart, stale state, dismissal, dark mode and large text. The [mobile verification gates](../../../docs/mobile-parity.md#production-verification) record simulator and unsigned device-package evidence and identify the outstanding physical-device checks.

## Known limits

- One activity at a time is assumed. The bridge updates the first activity of
  this type and ends any others.
- This slice only collects an app-started activity's token and hands it to the
  C caller over one generation-scoped query. It starts no push-to-start
  activity, sends no push, and has no action or tap-through. Those need a new
  security review before they are added.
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
OX_LIVE_ACTIVITY=1 app/ox-mobile/build.sh aarch64-apple-ios-sim
```

The app and its ad-hoc signed extension are under
`target/aarch64-apple-ios-sim/live-activity/OXGPUIProbe.app` relative to
`app/ox-mobile`. If set, `CARGO_TARGET_DIR` replaces `target`. The
separate output leaves the standard simulator and TestFlight bundles available.
The simulator app bundles the widget and links the app-side bridge and C shim
into `OXGPUIProbe`. The standard app binary contains neither.

A test-only check reads the symbols of both binaries with `nm`; build the
standard simulator app first, then the opt-in one:

```sh
app/ox-mobile/build.sh aarch64-apple-ios-sim
OX_LIVE_ACTIVITY=1 app/ox-mobile/build.sh aarch64-apple-ios-sim
app/ox-mobile/live-activity/scripts/check-app-binary.sh \
  app/ox-mobile/target/aarch64-apple-ios-sim/live-activity/OXGPUIProbe.app/OXGPUIProbe \
  app/ox-mobile/target/aarch64-apple-ios-sim/OXGPUIProbe.app/OXGPUIProbe
```

In this build, open a conversation and tap **Show lock-screen status** to start
the app-side preview. The standalone fixture still runs the full
`running -> needs_approval -> ended` cycle without a host. The app binary's
only runtime path into the shim is the preview control; the standard binary
links neither the shim nor the Rust feature and has no control.

## Build the unsigned arm64 device package

The same opt-in path also builds the extension for the iPhone arm64 device:

```sh
OX_LIVE_ACTIVITY=1 app/ox-mobile/build.sh aarch64-apple-ios
```

It uses the selected SDK (`xcrun --sdk iphoneos`) and the device triple without
the simulator suffix (`arm64-apple-ios17.0`) for every Swift compile and link,
and writes `target/aarch64-apple-ios/live-activity/OXGPUIProbe.app` relative to
`app/ox-mobile` (or under `CARGO_TARGET_DIR`). The Swift modules and static
libraries live in that target's own `live-activity/modules`, so a device build
never reuses a simulator archive, and the standard device bundle
`target/aarch64-apple-ios/OXGPUIProbe.app` that `build-testflight.sh` archives
is untouched.

This package is unsigned. The device path embeds no entitlements and runs no
`codesign`: ad hoc signing stays with the simulator bundle alone. The app and
extension plists declare `CFBundleSupportedPlatforms = ["iPhoneOS"]`, keep the
app-derived identifier and versions, the WidgetKit extension point and
`NSSupportsLiveActivities`. It is a package for inspecting and verifying the
built binaries, not an installable or TestFlight build: production signing
still needs an identity and a profile for both App IDs.

For the arm64 package check and physical-device status, see [G7 in the mobile verification record](../../../docs/mobile-parity.md#production-verification).
