# Native OX Mobile

The first [issue #89](https://github.com/oxstack/ox/issues/89) build is a
native GPUI client for the OX session host. The same Rust application
runs on iPhone and Android. Desktop and mobile use the same `Store`,
host protocol, remote replica transport, and paired HTTP/WebSocket
client. Mobile owns its touch layout and platform credential storage.
The phone subscribes to existing host sessions and starts conversations
on the host without shipping the host service or PTY implementation.

## Try a live conversation

1. On your desktop or host, enable Remote access and connect both devices
   to the same Tailscale network. Open a pairing window or copy a fresh
   pairing link in **Settings → Remote access**.
2. On the phone, enter the host address for a pairing window, paste the
   invitation link, or enter the host address and pairing code. Accept a
   pending request on the host if you used a window.
3. Pick a project and runtime route. Open a conversation or start a new
   one, and verify that the streamed transcript is also visible on desktop.
4. Steer a running turn, stop it, and answer a host approval or question.
   Try reconnecting after the phone goes offline. The same Rust store
   carries unconfirmed drafts over a reconnect without resending them.
5. Open **Actions** in a conversation to rename, fork or archive the
   session. The host decides which of them the session offers; a button it
   would refuse stays visible with the reason. A fork opens as the new
   conversation, an archive returns every client to its session list, and a
   message draft is still in the composer when the sheet closes.
6. Open **Permissions** to change the open session's mode, or the mode the
   next conversation starts in where the host offers it. The list is the
   runtime's own modes, modes above an inherited worker ceiling are omitted,
   and **Apply** sends one host request. This picker changes a mode only; it
   does not add or revoke a standing YOLO grant for workers.

**Input test** opens the multiline composer and long-list fixture without a
host. It is available on the pairing screen and in host settings. On iPhone,
the conversation and input test use a UIKit editor. Tap the transcript to
dismiss the keyboard. In a conversation, Return inserts a line break and
Command-Return submits from a hardware keyboard.
[Verification.txt](Verification.txt) records the original Linux and vphone checks.

## Run on Android

Use Rust 1.100.0, JDK 21, Android platform and build tools 36, NDK
29.0.14206865, and platform-tools. For a Linux x86_64 emulator, run
from the OX checkout root:

```sh
rustup target add x86_64-linux-android
export ANDROID_HOME=/absolute/path/to/android-sdk
export JAVA_HOME=/absolute/path/to/jdk
desktop/ox-mobile/build-android.sh x86_64-linux-android
"$ANDROID_HOME/platform-tools/adb" install -r \
  desktop/ox-mobile/target/x86_64-linux-android/OXMobile-debug.apk
"$ANDROID_HOME/platform-tools/adb" shell am start \
  -n dev.ox.mobile/dev.gpui.mobile.GpuiInputActivity
```

For an ARM64 device use `aarch64-linux-android` in the target paths and
arguments. This is a debug APK for testing the native flow.

The Android 15 x86_64 emulator smoke test covered app launch, touch
scrolling, emoji rendering, and multiline typing with the software
keyboard. The composer stayed above the system bars and the keyboard
reopened on tap after dismissal. Live host testing on a phone is pending.

## Run in vphone-linux

The original `OXGPUIProbe-vphone.ipa` contains the input fixture.
To build the current client on Linux, use Rust 1.100.0, Clang 21 with
`llvm-ar`, Python 3, an iPhoneOS SDK, and xtool's Darwin linker. For the
standard SDK installation use `xtool sdk install /path/to/Xcode.xip --slim`.
Set `SDKROOT` to the resulting `iPhoneOS*.sdk` directory and
`OX_SPIKE_DARWIN_LINKER` to the installed toolset's `bin/ld64.lld`. The
Linux spike used the iPhoneOS 27.1 SDK and xtool's v1.1.0 Darwin toolset.

Run from the OX checkout root.

```sh
rustup target add aarch64-apple-ios
export SDKROOT=/absolute/path/to/iPhoneOS27.1.sdk
export OX_SPIKE_DARWIN_LINKER=/absolute/path/to/toolset/bin/ld64.lld
desktop/ox-mobile/build.sh aarch64-apple-ios

probe_app="$PWD/desktop/ox-mobile/target/aarch64-apple-ios/OXGPUIProbe.app"
ipa="$PWD/desktop/ox-mobile/target/OXGPUIProbe-vphone.ipa"
stage="$(mktemp -d)"
mkdir "$stage/Payload"
cp -R "$probe_app" "$stage/Payload/"
(cd "$stage" && zip -q -r "$ipa" Payload)
```

Start a [vphone-linux](https://github.com/YahiaAngelo/vphone-linux) guest
with its default vsock transport. Then install and launch the IPA with the
guest's installer. Use the guest's CID if it differs from `3`. The guest
handles signing.

```sh
python3 /path/to/vphone-linux/tools/install-ipa.py /path/to/OXGPUIProbe-vphone.ipa \
  --launch com.example.ox.gpui-probe --cid 3
```

## Run in Xcode's iOS Simulator

On an Apple Silicon Mac with Xcode and a booted simulator, run from the OX
checkout root.

```sh
rustup target add aarch64-apple-ios-sim
desktop/ox-mobile/build.sh aarch64-apple-ios-sim
xcrun simctl install booted desktop/ox-mobile/target/aarch64-apple-ios-sim/OXGPUIProbe.app
xcrun simctl launch booted com.example.ox.gpui-probe
```

For an Intel Mac substitute `x86_64-apple-ios` in all three target paths
and arguments. For a real iPhone build, use `aarch64-apple-ios`, then sign
and provision the app for the device. GitHub Actions builds the unsigned
app on macOS. Device installation still needs verification.

## Report what works

Record the device or guest model, iOS and toolchain versions, and the
pass/fail result for each check. Start with text input, the first decision
in issue #89.

- Tap the multiline composer. Type, dismiss and reopen the keyboard,
  and rotate with a draft present. Check the caret and composer visibility.
- Try autocorrect, dictation, selection handles, replacement, paste, a
  composed emoji, and a multistage IME if available. Check that characters
  arrive exactly once. The pinned mobile backend currently disables autocorrect.
- Try a hardware keyboard's arrows, Shift-selection, Cmd+C/V, Backspace,
  Return, and modified Return.
- Scroll and fling the list, stop momentum with a tap, and try long press.
  Check safe areas, rotation, dark mode, VoiceOver, and large Dynamic Type.

Repeat the live conversation checklist with the same session open on desktop.
Terminal access, push, background approvals, and the rest of the phone web
app settings are outside this first remote-session build.

## Internal TestFlight setup

The internal beta's `Info.plist` declares its export documentation exemption
for standard TLS and device signatures. Review Apple's export documentation
requirements before using this build configuration for App Store distribution
in France.

The CI build uses the registered bundle ID `dev.ox.mobile`. The standalone
simulator build and prebuilt emulator IPA use `com.example.ox.gpui-probe`.

CI builds the unsigned iPhone app and runs simulator and Android emulator
checks on pull requests that touch the mobile app or its shared code.
The TestFlight upload runs on `main` through the `apple-release` environment.
Re-run the failed job from the main workflow if signing or upload fails.
The signing environment uses these values with the existing App Store Connect key.

| Secret | Value |
| --- | --- |
| `APPLE_IOS_DISTRIBUTION_P12_BASE64` | Base64 iOS Distribution or Apple Distribution identity exported with its private key |
| `APPLE_IOS_DISTRIBUTION_P12_PASSWORD` | Password used for the export |
| `APPLE_IOS_APP_STORE_PROFILE_BASE64` | Base64 App Store Connect provisioning profile for `dev.ox.mobile` using that identity |

The existing `APPLE_API_KEY_P8`, `APPLE_API_KEY_ID`, and
`APPLE_API_ISSUER_ID` need upload access to OX Mobile. After Apple processes
the build, select it in an internal TestFlight group and add your
App Store Connect user as a tester.

- [Register an App ID](https://developer.apple.com/help/account/identifiers/register-an-app-id/)
- [Add an app record](https://developer.apple.com/help/app-store-connect/create-an-app-record/add-a-new-app/)
- [Upload a build](https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds/)
- [Add internal TestFlight testers](https://developer.apple.com/help/app-store-connect/test-a-beta-version/add-internal-testers/)
