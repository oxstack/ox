# Native OX Mobile

The first [issue #89](https://github.com/oxstack/ox/issues/89) build is a
native GPUI client for the OX session host. The same Rust application
runs on iPhone and Android. Desktop and mobile use the same `Store`,
host protocol, remote replica transport, and paired HTTP/WebSocket
client. Mobile owns its touch layout and platform credential storage.
The phone subscribes to existing host sessions and starts conversations
on the host without shipping the host service or PTY implementation.

## Approval push bridge

`src/push` and `PushBridge.m` are the private iOS adapter for approval
alerts. The app installs the UserNotifications delegate at launch, but
requests no authorization and no APNs token until a Rust caller calls
`push::request_authorization`, `push::read_authorization_status` or
`push::register_for_remote_notifications`. The caller drains typed
authorization, registration, token-rotation and tap events with
`push::drain_events`, or just approval taps with `push::drain_taps`.

A tap carries only the relay's opaque `ox.approval_ref`, validated against
`^[A-Za-z0-9_-]{16,128}$`; it opens no URL and makes no approval decision.
Both the queue and the duplicate-response memory are bounded. A newer
request makes an earlier callback stale, so a late denial cannot turn a newer
grant into an opt-out, and a status read cannot cancel the prompt that was
started after it. The bridge adds no APNs entitlement, so the unsigned
simulator launch check runs without one.

On iPhone, open **Host settings → Approval alerts** on a paired host.
**Turn on** asks for iOS notification permission and enrolls with that host.
The setting shows **On** after the host confirms enrollment. If permission is
off, **Open iOS Settings** takes you to the app's system settings. **Turn off**
saves your choice on the phone and updates the current host. Use **Check
again** after reconnecting if an update could not reach the host.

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
5. Open **Settings → Host updates**. The card shows the installed version and
   the host's own state message. Change the update mode and release channel,
   and schedule or cancel an update; the host keeps the update itself. An
   installation `install.sh` did not create shows its status and guidance with
   no controls.

**Input test** opens the multiline composer and long-list fixture without a
host. It is available on the pairing screen and in host settings. On iPhone,
the conversation and input test use a UIKit editor. Tap the transcript to
dismiss the keyboard. In a conversation, Return inserts a line break and
Command-Return submits from a hardware keyboard.
[Verification.txt](Verification.txt) records the original Linux and vphone checks.

## Sign in to ChatGPT from the phone

**Settings → Sign in with ChatGPT** opens the host's stock
`ox login chatgpt --device-auth` terminal: the phone shows the reviewed
command and folder, starts nothing until you tap Run, then shows the printed
device page and one-time code. After a tap it opens only
`https://auth.openai.com/codex/device` in the system browser. The app keeps
the terminal output in memory only while the process runs, discards it when
the process exits, and then reads the host's saved account again.

The device needs terminal access: allow it in **OX Desktop → Settings →
Remote access**, or on a headless host run `ox host devices` and then
`ox host terminal <device> on`. Device-code sign-in also has to be enabled in
the ChatGPT account's security settings or workspace permissions. A general
terminal is a later change.

**Settings → Sign in with Claude** does the same for the host's stock
`ox login claude`: review the command, tap Run, then open only the official
Claude sign-in page the terminal printed. The phone accepts the same page as
the browser operator. It uses HTTPS with a `/oauth/` path on `claude.ai`,
`platform.claude.com` or `console.anthropic.com`, or the stock endpoint
`https://claude.com/cai/oauth/authorize`. When Claude Code asks for a
code, paste it into the masked field; it is cleared when sent, when you go
back and when the sign-in restarts. The terminal output, sign-in page and
pasted code stay in memory only while the process runs and are discarded when
it exits.

**Settings → Sign in with Google** does the same with the host's stock
`agy acp --login`. Antigravity uses the Google account already signed in on
the host, so the app shows progress and no account status it cannot know.
The host captures the complete Google sign-in page before terminal wrapping;
the phone opens only that line, after a tap, and only when it is the stock
`accounts.google.com` OAuth page. It never assembles a link from terminal
screen text. When Antigravity asks for the authorization code, paste it into
the masked field; it is cleared when sent, when you go back and when the
sign-in restarts. The app does not render Antigravity's terminal output,
which can contain a pasted code or redirect URL.

## Live Activity prototype (experimental, opt-in)

[`live-activity/`](live-activity/) is a private WidgetKit/ActivityKit
prototype for a generic lock-screen and Dynamic Island status view. The default
`build.sh`, TestFlight, signing and CI paths do not build it. On a Darwin
simulator, `OX_LIVE_ACTIVITY=1 desktop/ox-mobile/build.sh aarch64-apple-ios-sim`
builds an app bundle with the extension in a separate output directory and
links the app-side ActivityKit bridge and its C shim into the app binary. The
standard app binary contains none of those symbols, and no host code calls them
yet. See its [README](live-activity/README.md) and
[verification notes](live-activity/VERIFICATION.md).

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

### Build and sign an Android APK for direct distribution

Build the release APK without access to the signing key. Set the version code
to an integer greater than the previous release's code.

```sh
OX_ANDROID_VERSION_CODE=42 OX_ANDROID_VERSION_NAME=0.1.0 \
  desktop/ox-mobile/build-android.sh aarch64-linux-android --unsigned
```

On the signing machine, set `OX_ANDROID_SIGNING_KEYSTORE`,
`OX_ANDROID_SIGNING_ALIAS`, `OX_ANDROID_SIGNING_STORE_PASSWORD`, and
`OX_ANDROID_SIGNING_CERT_SHA256` from your key storage. Set
`OX_ANDROID_SIGNING_KEY_PASSWORD` if the key uses a separate password. The
certificate fingerprint is 64 hex characters without colons. Keep the keystore
and passwords outside the source checkout and build job.
The signing machine uses an installed Android SDK Build Tools set that supports
APK signing and 16 KiB alignment.

```sh
desktop/ox-mobile/sign-android-apk.sh \
  desktop/ox-mobile/target/aarch64-linux-android/OXMobile-unsigned.apk OXMobile.apk
```

The signer verifies that the APK is non-debuggable, checks 16 KiB alignment,
and publishes the signed file only after its certificate matches. This path
produces an APK for direct distribution. [Android APK signing](https://developer.android.com/tools/apksigner)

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

For the approval push pilot, enable Push Notifications for `dev.ox.mobile`
in Apple Developer and regenerate its App Store Connect provisioning profile.
Replace `APPLE_IOS_APP_STORE_PROFILE_BASE64` and set the `apple-release`
environment variable `OX_IOS_REQUIRE_PRODUCTION_APNS` to `1`. The release job
requires `aps-environment=production` in both the profile and the signed app
before uploading. With the variable unset or set to `0`, the beta signs without
the APNs entitlement. [Apple's APS environment documentation](https://developer.apple.com/documentation/bundleresources/entitlements/aps-environment)

- [Register an App ID](https://developer.apple.com/help/account/identifiers/register-an-app-id/)
- [Add an app record](https://developer.apple.com/help/app-store-connect/create-an-app-record/add-a-new-app/)
- [Upload a build](https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds/)
- [Add internal TestFlight testers](https://developer.apple.com/help/app-store-connect/test-a-beta-version/add-internal-testers/)

## Parity and retirement

[docs/mobile-parity.md](../../docs/mobile-parity.md) maps every phone-web
capability to a native screen and its place in the headless-first order, or
to a specific reason it stays on the host or desktop. It also lists the
production gates that are still unverified.
