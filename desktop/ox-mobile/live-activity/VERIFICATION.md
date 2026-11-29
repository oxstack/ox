# Verification

Date: 2026-11-29

## Repository state

- Branch: `mobile/ios-live-activity-prototype`
- Branch base: `a72e094ea2cf0fb595e37fece1745fc198bbd1e3`
- Local `origin/main` when checked: `7d97fd6c6e07656eca760b2815dc0f7c8b264978`
- The `main` changes under `desktop/ox-mobile/` since the branch base were
  `4b57c9a` (Browse host folders from OX Mobile) and `356f8f8` (native mobile
  parity document). The first changes `Cargo.toml`, `src/mobile.rs` and
  `src/remote.rs`; the second adds a section at the end of
  `desktop/ox-mobile/README.md` and `docs/mobile-parity.md`. This prototype
  adds a new `desktop/ox-mobile/live-activity/` subtree, inserts its README
  pointer near the top, and does not touch the changed code or the parity
  document.
- No fetch, push, deployment, signing or credential access was performed by
  this work.

## Host and tools

```text
Linux n0rpan 7.2.15-arch1-1-t2 #1 SMP PREEMPT ... x86_64 GNU/Linux
clang version 23.1.3 (Target: x86_64-pc-linux-gnu)
xtool 1.24.0 (AppImage)
Python 3.14.8
iPhoneOS27.1.sdk, SDKSettings Version 27.1
ios-sdks revision 4a48e5409f8ea6ac422c44d91b86fa0f8ae010ff
```

`swift`, `swiftc`, `xcrun` and `xcodebuild` are not installed.

## What was actually run

### Platform-neutral contract tests

```text
$ desktop/ox-mobile/live-activity/scripts/check.sh
test_app_plist_enables_live_activities ... ok
test_attributes_store_nothing ... ok
test_bridge_requests_only_app_local_updates ... ok
test_c_header_exposes_start_update_and_end ... ok
test_elapsed_time_is_optional_and_not_shown_after_end ... ok
test_extension_plist_is_a_widgetkit_extension ... ok
test_fixture_covers_each_phase_once ... ok
test_fixture_has_only_generic_state ... ok
test_snapshot_stores_only_phase_and_start_time ... ok
test_widget_is_an_activity_configuration_without_actions ... ok
test_xtool_manifest_wires_the_extension ... ok

Ran 11 tests in 0.004s
OK
```

The model privacy test is not vacuous. A throwaway copy of the package in
`/tmp` with `public var prompt: String?` added to
`OXSessionActivitySnapshot` failed with:

```text
AssertionError: Items in the first set but not the second:
'prompt'
FAILED (failures=1)
```

The copy was deleted.

### Header, shell and Python syntax

```text
$ sh -n scripts/check.sh
$ bash -n scripts/build-fixture.sh
shell-syntax-ok

$ python3 -m py_compile tests/test_activity_contract.py
python-syntax-ok

$ printf '#include "OXLiveActivityBridge.h"\n...' |
    clang -x c -fsyntax-only -I Support -
c-header-ok
```

`plutil` and `shellcheck` are not installed on this host. The two plists are
parsed with Python `plistlib` by the contract tests; the scripts were checked
with `sh -n` and `bash -n`.

### Repository hygiene

```text
$ git diff --check
$ git status --short
 M desktop/ox-mobile/README.md
?? desktop/ox-mobile/live-activity/
```

No whitespace errors. The only existing file changed is
`desktop/ox-mobile/README.md`, which gains a pointer to this prototype. No
build script, workflow, signing configuration or Rust source was changed.

## The SDK gap this hit

The iPhoneOS 27.1 SDK contains both frameworks, but the APIs this prototype
needs are Swift-only:

```text
$ wc -c ActivityKit.framework/Headers/ActivityKit.h
154 ActivityKit.framework/Headers/ActivityKit.h      # empty body

$ wc -c WidgetKit.framework/Headers/WidgetKit.h
201 WidgetKit.framework/Headers/WidgetKit.h          # only WGWidgetDefines.h

$ grep -l 'public struct ActivityConfiguration' \
    WidgetKit.framework/Modules/WidgetKit.swiftmodule/arm64e-apple-ios.swiftinterface
.../WidgetKit.swiftmodule/arm64e-apple-ios.swiftinterface

$ grep -l 'public protocol ActivityAttributes' \
    ActivityKit.framework/Modules/ActivityKit.swiftmodule/arm64e-apple-ios.swiftinterface
.../ActivityKit.swiftmodule/arm64e-apple-ios.swiftinterface

$ clang -x swift -fsyntax-only /tmp/ox-la-probe.swift
clang: error: language not recognized: 'swift'
```

The current unbundled path in `build.sh` compiles `App.m` with Clang and links
the Rust static library with xtool's `ld64.lld`. Clang can compile the C bridge
header, but not Swift. xtool 1.24.0 is present, but `xtool dev build` needs a
Swift toolchain, which is absent here.

A trial `xtool dev build` in a throwaway package did not reach compilation:
under this sandbox xtool 1.24.0 stopped in NIOPosix with
`epoll_ctl(...): Operation not permitted`. That is a harness limitation, not
evidence that the package builds. It was not retried outside the sandbox.

## Not verified

- No Swift source was compiled. `swift build`, `swift test`, `xtool dev build`
  and `xcodebuild` were not run successfully.
- The checked-in Swift tests in `Tests/` were not run. The model target has no
  ActivityKit dependency (that code is behind `#if os(iOS)`), so it is intended
  for a host Swift test run; the empty-attributes test is iOS-only.
- No app was installed on a simulator or device.
- No lock-screen or Dynamic Island presentation was rendered.
- ActivityKit authorization, app restart adoption, signing, TestFlight and
  App Store provisioning were not exercised.
- No existing build script or workflow was changed, so the current OX Mobile
  product is unaffected by this prototype.

## Reproduction on a Swift-capable host

```sh
cd desktop/ox-mobile/live-activity
swift test
XTOOL=/path/to/xtool ./scripts/build-fixture.sh
```

`swift test` is intended to run the pure model tests on a host with a Swift
toolchain. The ActivityKit attribute test is skipped there by its `#if os(iOS)`
guard. The fixture app and extension still need an iOS build. None of this was
run on the Linux host above.

For the existing app, the extension has to be built and embedded as
`PlugIns/OXLiveActivityWidget.appex` and signed with its own profile. See
[README.md](README.md) for the integration steps and the data boundary.
