# Native OX Mobile

The first [issue #89](https://github.com/oxstack/ox/issues/89) build is a
native GPUI client for the OX session host. The same Rust application
runs on iPhone and Android. Desktop and mobile use the same `Store`,
host protocol, remote replica transport, and paired HTTP/WebSocket
client. Mobile owns its touch layout and platform credential storage.
The phone subscribes to existing host sessions and starts conversations
on the host without shipping the host service or PTY implementation.

UI changes follow the OX Arcade design system in [DESIGN.md](DESIGN.md)
(`src/arcade.rs`). Use the shared `arcade::*` primitives, semantic tones,
and Apple HIG / Reduce Motion rules on every screen and native surface.

For pairing and first use, go to [Try a live conversation](#try-a-live-conversation). For a build, choose [Android](#run-on-android), [iOS Simulator](#run-in-xcodes-ios-simulator) or [internal TestFlight](#internal-testflight-setup).

Read the [iOS privacy policy](../../docs/ios-privacy-policy.md) for how pairing, conversations and optional notifications use your data.

## Approval push bridge

`src/push` and `PushBridge.m` are the private iOS adapter for approval
alerts. The app installs the UserNotifications delegate at launch, but
requests no authorization and no APNs token until a Rust caller calls
`push::request_authorization` or `push::register_for_remote_notifications`, respectively. `push::read_authorization_status` reads the existing decision. The caller drains typed
authorization, registration, token-rotation and tap events with
`push::drain_events`, or just approval taps with `push::drain_taps`.

A tap carries the relay's opaque `ox.approval_ref` and may include an opaque
`ox.pairing_hint`. Approval decisions remain in the signed paired session.
The app follows a hinted tap when exactly one saved pairing matches and
the same host confirms its enabled enrollment through signed status. A tap
for another paired host opens the verified live approval temporarily and
keeps the phone's startup host choice. For older alerts with no hint, the
current credential must be the phone's sole saved pairing. Open the alert's
host in **Paired hosts** to review pending approvals if a tap cannot be
matched.
Both the queue and the duplicate-response memory are bounded. A newer
request makes an earlier callback stale, so a late denial cannot turn a newer
grant into an opt-out, and a status read cannot cancel the prompt that was
started after it. The bridge adds no APNs entitlement, so the unsigned
simulator launch check runs without one.

The relay may mark an approval alert with the fixed `OX_APPROVAL_ACTIONS`
category. iOS brings OX Mobile to the foreground for **Allow once** or **Deny**
and asks the user to unlock if needed. The app checks the canonical approval
reference and pairing hint, reads the same phone's signed opt-in from the
host, and verifies the exact request against the live conversation. It sends
the selected decision only when the host supplies the current allow-once and
deny indices for that request. Otherwise it opens the request for review when
available. Question and session alerts use the ordinary open action.

While OX is open on an iPhone, a request from another conversation shows as a
banner with sound. The one on screen does not, and a finished or failed
session goes to Notification Center only. OX removes a request's alert once
the request is gone from the open session, and all of a host's request alerts
when its list arrives with nothing waiting. This happens while OX is running:
an alert answered elsewhere stays until OX is next opened. There is no badge.

Codex can ask a question while it continues working. The conversation pins its
choices and a custom answer field above the composer. Send an answer to steer
the running turn, or start a follow-up if the turn has finished. Dismiss
closes the form. The **Questions** alert preference covers these questions as
well as requests that pause the agent.

On iPhone, open **Host settings → Notifications** on a paired host. Until the
phone has said yes or no for a pairing, the home screen offers to turn alerts
on. The card also chooses which kinds arrive (approvals, questions, finished,
goal reached, failed), and can turn the host's push service on when it is off.
**Turn on** asks for iOS notification permission and enrolls with that host.
The setting shows **On** after the host confirms enrollment. If permission is
off, **Open iOS Settings** takes you to the app's system settings. **Turn off**
saves your choice on the phone and updates the current host. Use **Check
again** after reconnecting if an update could not reach the host. Once alerts
are on, **Allow and Deny buttons** lets this phone show **Allow once** and **Deny**
on eligible approval alerts. It is off by default. The switch appears when the
paired host supports it and sends through the built-in OX relay. This first
release does not verify approval-action delivery for a self-operated relay or
a relay with a host credential, so the switch stays hidden there.

## Home and projects

The bottom bar has three tabs, **Home**, **Hosts** and **Settings**.

Open **Hosts** to choose a machine. With two or more paired hosts, choose
**All hosts** there to see waiting threads first, then live and recent work
grouped by host. Tap a host heading to see its projects and activity. Opening
the combined view keeps your current machine as the destination for new work.

The bar above the tabs names the destination. Tap **New thread** for the
usual harness, the arrow beside it to choose a different harness or provider,
or **New project** to create a project. The keyboard temporarily hides the
bar during search. **More** in the title bar holds **Routines**, **Refresh**
and **Paste link** when available.

Tap a thread to open it, or a worker count to expand the family.
Waiting workers appear in **NEEDS YOU** with the name of their lead.
For a worker launched from another machine, find the host running it and
tap **other workers** beside its name. Tap the worker title to open its
transcript. Expanding the count leaves the current host selected.

From the lead conversation, tap **Workers** beside the tools button or
inside **Tools** on smaller screens. Its count includes running jobs and
workers waiting for you. **Active** groups them by machine. **History**
keeps earlier jobs, including failures. When all work is done, open
**Tools → Worker history**. Tap a row with a chevron to open its transcript.
For a linked worker, the lead host must report its destination and the phone
needs a pairing with the machine running the worker. If the lead only has
a summary, try **other workers** on that machine.

To put your most-used host first, go to **Hosts** and tap **Reorder**.
Use **Up** and **Down**, then tap **Done**. Each move saves immediately on
this phone. New hosts follow the ones you ordered, sorted by name.

Tap the **OX** mark three times in three seconds to reveal a local-time
sky and a star hunt. Tap the little ox for Pocket Arcade or **Hide** to
tuck the scene away. Five quick taps on **OX** open the cabinet directly.
A game waits for your first move. Slide on the board to play, or swipe in
Snake. An unfinished run is kept until you close OX.

On a host that stores projects, Home lists the projects defined on that host,
not every folder it has seen. A project is a name, an optional GitHub
repository (`owner/repo` or a URL; the host saves its normalised form) and
one or more host folders. Pinned projects come first, newest pin first, then
the rest by name. Each row shows the most urgent state of every session in
the project's folders (**NEEDS YOU**, **LIVE**). Tap the project to open
its hub or **+** beside it to start a thread using its usual folder or worktree.

- **New thread** asks the host for a new scratch folder and opens a new
  conversation there with one tap: on the host's default route for new
  threads, else on the route this phone used last. Without either, or when
  the host's default is no longer offered, the route screen asks.
  The arrow next to **New thread** always asks first. The host must offer
  `scratch_threads`. Both use the same harness-first route selector as
  **Choose a route**, with the host's default marked **DEFAULT** and a
  **Use as default for new threads** toggle that also saves the route you
  pick as the host's default.
- In a conversation, the **Model** button (`<Runtime> · <Model>`) is the way
  to change route: its screen changes the model in place and offers
  **Switch harness or route**. A draft has no Model button yet; its header
  button shows the harness and provider and opens the route selector, and
  the draft moves to the chosen route in the same folder, keeping what was
  typed. A started conversation without model choices shows the same header
  button, which opens **Switch harness or route** directly. **Continue in…**
  carries a started conversation over to a new session on another route.
- **Settings → New threads** (on a host that offers `new_thread_route`)
  shows the host's default and changes it, or sets **No default (ask / last
  used)**. Every phone and desktop paired with the host shares it.
- **New project** takes a name, an optional repository and folders picked
  in the host's folder browser. **Browse** on that screen opens any folder
  for a one-off session without making a project, and the browser's **Make
  project here** creates one from the folder it shows.
- **RECENT · UNASSIGNED** lists recent threads in folders no project owns,
  newest first, from the live list and the host's session history. Tap one
  to open it, **Make project from this folder** to create a project named
  after its folder, or **Add folder to project…** to add its folder to an
  existing project.
- **Project settings** (on a project's route screen, or its folder list)
  renames it, sets or clears the repository, adds and removes folders (not
  the last one), pins it and deletes it. Deleting removes only the
  definition; folders, files and sessions stay on the host. On a host that
  offers `project_worker_rules` it also edits the project's worker rules:
  placement, where results are kept and for how long, the default route and
  time limit, the opt-in guardrails (allowed routes, most permissive mode,
  workers per session, who answers approvals) and the project YOLO grant.
  Every field can be left not set, and fields the phone does not know are
  saved back unchanged.

If the host cannot read its projects file, Home shows the host's sentence in
a red banner. Worker launches and project edits are refused until it is fixed,
and the host's refusal shows in the error banner. On a host that offers
`projects_repair`, **Repair projects file** asks the host to keep a backup copy
of the current file and recover every project and rule it can. Home then lists
every note the host returns, including where the copy is and what was
dropped, until you tap **Dismiss**.

**Activity** shows sessions across projects, with pinned projects at the top.
**All** lists live sessions and the host's earlier threads. **Running** and
**Needs you** list live sessions only. A session in a project's folder is labelled with the project's name.

On a host without `projects`, Home lists the host's folders as before, with
**Browse** to open any other folder.

### Putting the keyboard away

On every screen, a tap outside the text field (on the background or on
scrolled content) or a finger drag that scrolls content puts the keyboard
away. A button still does what it says, and the keyboard stays. While a field
has the keyboard, a **Done** bar sits right above it. On iPhone the message
composer is a native text view with its own **Done** bar. Putting the keyboard
away keeps what was typed and never sends it. Android's Back and the
keyboard's own action key put it away too. With the keyboard closed, Back
closes the open sheet or game first and then returns to the screen before.
At Home it leaves the app. The pairing form and the API key
prompt on Android are system dialogs and keep the system's behaviour.

## Try a live conversation

1. On your desktop, open **Settings → Remote access**, turn on **Remote
   access by host key** and choose **Pair a device**. On a headless host, run
   `ox host pair` and scan the QR code it prints. The phone then reaches the
   host by its key from any network. The connection is encrypted end to end,
   goes directly when the networks allow, and otherwise passes through a
   relay that cannot read it.
2. On the phone, scan the QR code, or copy the invitation and tap **Paste
   invitation**. For a pairing
   window (`ox host pair --window`), enter the host's `iroh://` address
   instead, then accept the pending request on the host.
   **Paired hosts** shows each host's name, set with `ox host name`, with the
   start of its address below it. A host paired through Tailscale shows
   "This pairing used Tailscale, which OX no longer uses" and a **Remove**
   button: pair it again, then remove the old row.
3. On **Home**, tap **New thread** to start a conversation in a fresh scratch
   folder. OX uses the host default when available, then the phone’s last route, or asks you to choose. The arrow next to **New thread** opens the route picker directly. Open a conversation or start a new one, and verify
   that the streamed transcript is also visible on desktop.
   While a reply streams and the header has room, its status shows an estimated
   output rate in tokens per second. It returns to the current status when
   generation pauses.
4. Steer a running turn, stop it, and answer a host approval or question.
   If the connection drops, the app reopens the session, and keeps trying for as long as one of the session's screens is in front: at once, then after 1, 3 and 10 seconds, then every 30 seconds. Returning to the app starts over. After two failed attempts a muted **OFFLINE** card names the host, says when it was last heard from, and lists messages it has not confirmed. **Reconnect** tries at once. Home and Activity reopen their live list the same way. A host that has removed this phone is not asked again; the card offers **Pair again**. Runtime errors and sign-in prompts stay visible. Unconfirmed drafts come back to the composer and are never resent by OX. Typed answers and a chosen attachment stay through a reconnect.
   Text typed in a conversation composer is also kept in app-private
   storage across a relaunch. It is scoped to the current pairing, project,
   runtime route and thread, restored only as a draft, and cleared when the
   host is forgotten. A message is recorded there as sent before it
   leaves the phone. If the app closes before the host confirms it, the text
   returns to the composer with a notice, unless the conversation already
   shows it. Attachments are not written to that file. The writes are best effort: if private
   storage refuses a write, sending still works, but a relaunch can restore
   text the host already received.
   The file also records which host draft restores were already put in a
   composer, so a relaunch does not apply the same restore again over text the
   user edited or deliberately cleared. A newer host recovery still applies.
5. Open **Actions** in a conversation to rename, fork or archive the
   session. The host decides which of them the session offers; a button it
   would refuse stays visible with the reason. A fork opens as the new
   conversation, an archive returns every client to its session list, and a
   message draft is still in the composer when the sheet closes.
6. Open **Settings → Host updates**. The card shows the installed version and
   the host's own state message. Change the update mode and release channel,
   and schedule or cancel an update; the host keeps the update itself. An
   installation `install.sh` did not create shows its status and guidance with
   no controls.
6. Open **Settings → Running processes** to see the host's live sessions.
   **End** ends one idle session and its idle workers; **End N idle sessions**
   ends every idle session the list offered in one tap, with the count on the
   control. Transcript history is kept. A tap freezes the sessions shown, asks
   the host for a fresh list, and ends only those still idle, so a session that
   started work is left alone and the host still decides every end. The screen
   then shows the host's own list, and says so when only some ended or the link
   broke. A running turn, the warm draft process, an OpenCode route and a Codex
   process serving several sessions offer no end.

OX Mobile upgrades its saved pairing on launch. Returning to an older build
requires pairing again. If the saved record is unreadable, **Reset pairing
data** clears it from this phone so you can pair again.

**Input test** opens the multiline composer and long-list fixture without a
host. It is available on the pairing screen and in host settings. On iPhone,
the conversation and input test use a UIKit editor. Tap the transcript to
dismiss the keyboard. By default, Return inserts a line break and
Command-Return submits from a hardware keyboard.

**Hardware Enter key** on the pairing screen and in Host settings can use
Enter to send a conversation message. Tap **Send** when you use the onscreen
keyboard. The setting is saved on this phone.

**Settings → Paired devices** lists this host's pairings by most recent use and
marks the entry for the phone in your hand **This device**. Each entry shows
its last use and, when available, its pairing date, platform, OX version and
push alert status. Use **Rename** to distinguish phones with the same name,
**Revoke** to disconnect another device, or **Remove** to clear a dropped
Tailscale entry. You can also approve or decline devices waiting to pair.

New phones use the device name or model made available by iOS or Android.
For example, an iPhone that exposes its generic name starts as **iPhone · iOS**.

[Verification.txt](Verification.txt) records the original Linux and vphone checks.

**Appearance** on the pairing screen and in Host settings offers System, Light
and Dark. The choice applies at once to the GPUI screens, the system bars and
the iPhone composer, and is stored on this phone. System follows the phone's
own setting: a change made while OX Mobile is on screen is picked up at once,
and one made while it was in the background when OX Mobile becomes active
again. **Text size** applies to the iPhone composer too: **Default** follows
the iPhone's own text size there, and **Larger** and **Largest** are fixed.

Type `/` in the composer to see the commands available for the current
conversation. Tap a suggestion to put it in the draft, then tap **Send**.
Type `@` to list files the host found in the open project and tap one to
insert its path. On iPhone the list follows the UIKit caret through the
whole draft, so a mention in the middle of a message works the same as on
Android; the token is replaced in place and the text after it is kept. A tap
only changes the draft; it never sends, reads the file or acts on another
conversation.

On iPhone, open the attachment menu and choose **Photos** for a screenshot or **Files** for a PDF or another file. You can also copy an image and paste it into the message box on iPhone and Android. You can send up to ten attachments totaling 24 MiB. On a compatible host, Files accepts any file type. Image-capable sessions receive supported images directly. For other files the host saves a copy under `uploads/` in its private state directory and includes its path in your message, so the agent can open the same file in a later turn. The host operator can remove these copies when they are no longer needed.

## Sign in to ChatGPT from the phone

**Settings → ChatGPT** opens the host's stock
`ox login chatgpt --device-auth` terminal: the phone shows the reviewed
command and folder, starts nothing until you tap Run, then shows the printed
device page and one-time code. After a tap it opens only
`https://auth.openai.com/codex/device` in the system browser. The app keeps
the terminal output in memory only while the process runs, discards it when
the process exits, and then reads the host's saved account again. The result
is that account: a command that fails, or ends without saving one, says so.

The phone may suspend OX while the browser is in front. The host keeps the
sign-in for the same device for ten minutes after the connection drops, and OX
attaches to it again when you return, with the page and the code field as they
were. Leaving the screen ends it at once. A host from before this ends the
sign-in with the connection; OX then says so and offers **Try again**.

The device needs terminal access: allow it in **OX Desktop → Settings →
Remote access**, or on a headless host run `ox host devices` and then
`ox host terminal <device> on`. Device-code sign-in also has to be enabled in
the ChatGPT account's security settings or workspace permissions. A general
terminal is a later change.

**Settings → Claude** does the same for the host's stock
`ox login claude`: review the command, tap Run, then open only the official
Claude sign-in page the terminal printed. The phone accepts the same page as
the browser operator. It uses HTTPS with a `/oauth/` path on `claude.ai`,
`platform.claude.com` or `console.anthropic.com`, or the stock endpoint
`https://claude.com/cai/oauth/authorize`. When Claude Code asks for a
code, paste it into the masked field; it is cleared when sent, when you go
back and when the sign-in restarts. The terminal output, sign-in page and
pasted code stay in memory only while the process runs and are discarded when
it exits.

**Settings → Antigravity** runs the host's `agy acp --login`.
After the host captures the complete Google sign-in link, tap to open it in
your browser. Paste the authorization code into the masked field. The app
clears the code when you send it, leave the screen, or restart sign-in.
Antigravity uses the Google account signed in on the host.

## Providers on the host

**Host settings → Providers** reads the host's provider registry through the
same signed, allowlisted settings request as OX Desktop and the web settings
page. It lists each provider's safe projected name, endpoint, protocol, key
environment variable and static models; a value the host marks private stays on
the host and is not shown.

The form adds one custom endpoint and one static model through the typed,
revision-checked `Edit` request. Required fields are the provider ID, API
endpoint and upstream model ID. The endpoint must be HTTPS, or HTTP on a
loopback host. The key environment variable is a name such as
`OPENROUTER_API_KEY`, never the key value: the phone does not accept, store or
show a key value. A duplicate provider ID, a validation error from the host and
a registry that changed on the host are reported before the list is reloaded.
Adding a provider keeps model discovery off, so OX uses only the static model
listed. **Edit provider** shows the current API destination before saving
a change. A saved key stays scoped to its previous endpoint. A key from
the host environment may be sent to the new endpoint. Use **Test connection**
to contact the saved endpoint explicitly.

Under **Advanced settings**, set a maximum output token limit or adjust the
adapter options for a saved Chat Completions or Anthropic Messages provider.
Choose **Provider default** to clear a choice, or leave a text field blank to
clear its override. Open a saved static model to set its reasoning levels
in order or restore the provider default. These edits use the same signed
revision check. The host can retain fields that the phone cannot safely edit.

## Session permissions

**Permissions** changes the open session’s mode or sets the next conversation’s
mode when the host offers it. The picker uses the modes the host offers for the
session and respects inherited worker limits and the host’s starting policy.

## Live Activity prototype (experimental, opt-in)

[`live-activity/`](live-activity/) is a private WidgetKit/ActivityKit
prototype for a generic lock-screen and Dynamic Island status view. The default
build and TestFlight package omit the prototype. On a Darwin
simulator, `OX_LIVE_ACTIVITY=1 app/ox-mobile/build.sh aarch64-apple-ios-sim`
builds an app bundle with the extension in a separate output directory and
links the app-side ActivityKit bridge and its C shim into the app binary. That
build also enables the Rust `live-activity` Cargo feature, which adds one
explicit **Show lock-screen status** control to an open conversation. The
control tracks only that conversation from the replica's active turn and
matching pending ask, is never saved, and starts nothing by itself. The
standard app binary and Android build contain none of those symbols or control.
On the same Darwin host, `aarch64-apple-ios` instead of
`aarch64-apple-ios-sim` writes an unsigned arm64 device package in its own
output directory. Installing it requires a signed build. See the internal
TestFlight setup below for the release opt-in.
See its [README](live-activity/README.md) and
[verification notes](live-activity/VERIFICATION.md).

## API keys

Provider and Brave Search keys are entered in a native password field. iOS uses
a secure UIKit alert with an ASCII keyboard and disables autocorrection, spell checking, and
AutoFill. Android uses a password dialog and asks the keyboard to skip
suggestions and personalized learning. **Save key** sends the value to the
selected host in a signed settings request. **Cancel** clears the field. A row
with a saved key has **Remove saved key** for the displayed name and scope.
The signed request checks the key revision. Any environment key for that
destination stays on the host.
The phone does not keep saved keys or ask the host to return them.
On iPhone, the masked prompt stays open while you switch to a password manager.

## Run on Android

Use Rust 1.100.0, JDK 21, Android platform and build tools 36, NDK
29.0.14206865, and platform-tools. For a Linux x86_64 emulator, run
from the OX checkout root:

```sh
rustup target add x86_64-linux-android
export ANDROID_HOME=/absolute/path/to/android-sdk
export JAVA_HOME=/absolute/path/to/jdk
app/ox-mobile/build-android.sh x86_64-linux-android
"$ANDROID_HOME/platform-tools/adb" install -r \
  app/ox-mobile/target/x86_64-linux-android/OXMobile-debug.apk
"$ANDROID_HOME/platform-tools/adb" shell am start \
  -n dev.ox.mobile/dev.gpui.mobile.GpuiInputActivity
```

For an ARM64 device use `aarch64-linux-android` in the target paths and
arguments. This is a debug APK for testing the native flow.

The Android 15 x86_64 emulator smoke test runs
[`check-android-relaunch.sh`](check-android-relaunch.sh): it launches the app,
presses ordinary Back at the unpaired root, and requires the first process to
end before relaunching as a different, resumed process with no app crash. The
smoke test also covered app launch, touch scrolling, emoji rendering, and
multiline typing with the software keyboard. The composer stayed above the
system bars and the keyboard reopened on tap after dismissal. Live host
testing on a phone is pending.

### Build and sign an Android APK for direct distribution

The mobile CI run on `main` provides `mobile-android-arm64-unsigned`. Its
version code is the CI run number times 1,000 plus the attempt number. Use the
APK from the exact run you intend to release.

Main builds the standard APK by default. To select the FCM build, set the
repository variable `OX_ANDROID_RELEASE_VARIANT` to `fcm` and set
`OX_ANDROID_FCM_CLIENT_CONFIG_JSON` to the contents of the Firebase Android
app's `google-services.json` for `dev.ox.mobile`. This is public client
configuration embedded in the APK. The relay keeps its provider credentials,
and the release signing credentials stay in the signing environment. A failed
FCM build fails the Android release for that run. Set the variant to
`standard` or clear it to select the standard APK again.

Build the release APK without access to the signing key. Set the version code
to an integer greater than the previous release's code when building locally.

```sh
OX_ANDROID_VERSION_CODE=42 OX_ANDROID_VERSION_NAME=0.1.0 \
  app/ox-mobile/build-android.sh aarch64-linux-android --unsigned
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
app/ox-mobile/sign-android-apk.sh \
  app/ox-mobile/target/aarch64-linux-android/OXMobile-unsigned.apk OXMobile.apk
```

The signer verifies that the APK is non-debuggable, checks 16 KiB alignment,
and publishes the signed file only after its certificate matches. This path
produces an APK for direct distribution. [Android APK signing](https://developer.android.com/tools/apksigner)

For CI signing, configure an `android-release` environment restricted to
`main`. Set its `OX_ANDROID_SIGNING_KEYSTORE_BASE64` and
`OX_ANDROID_SIGNING_STORE_PASSWORD` secrets, and add the optional
`OX_ANDROID_SIGNING_KEY_PASSWORD` secret if the key uses a separate password.
Set `OX_ANDROID_SIGNING_ALIAS` and `OX_ANDROID_SIGNING_CERT_SHA256` as
environment variables. Then set the repository variable
`OX_ANDROID_SIGN_RELEASE` to `1`. The signing job downloads the single unsigned
artifact by the producer's artifact ID in the same run and publishes
`mobile-android-arm64-signed` after checking the release certificate and
alignment. Keep the signing key for future updates.

### Build an Android App Bundle for a Google Play internal test

The Gradle pilot project can also produce an unsigned ARM64 App Bundle (`.aab`)
for Google Play internal testing. It reuses `build-android.sh` for the release
Rust library and the same staging and Gradle project as the APKs, and runs
Gradle's `bundleRelease` task. Sign the bundle with the Play upload key
before uploading it. Google Play App Signing signs the APKs it serves to
testers. [Play App Signing](https://developer.android.com/studio/publish/app-signing)

Build the standard bundle, which keeps Firebase out of the plugin, dependency,
manifest overlay and Java source set:

```sh
OX_ANDROID_VERSION_CODE=42 OX_ANDROID_VERSION_NAME=0.1.0 \
  app/ox-mobile/build-android-fcm.sh --bundle
```

That writes
`app/ox-mobile/target/aarch64-linux-android/OXMobile-unsigned.aab`.

To build the Firebase bundle, pass the same validated app configuration as the
Firebase APK. The file must stay outside the checkout:

```sh
OX_ANDROID_VERSION_CODE=42 OX_ANDROID_VERSION_NAME=0.1.0 \
OX_FIREBASE_GOOGLE_SERVICES_JSON=/absolute/path/outside/checkout/google-services.json \
  app/ox-mobile/build-android-fcm.sh --bundle
```

That writes
`app/ox-mobile/target/aarch64-linux-android/OXMobile-fcm-unsigned.aab`.
`--bundle` implies `--unsigned`, defaults to `aarch64-linux-android` and refuses
another target. Both bundles keep package `dev.ox.mobile`, minSdk 28, targetSdk
36 and the version code and name from the environment.

Before moving the bundle, the script checks that it has `BundleConfig.pb`, the
base manifest and dex, the emoji assets, only `arm64-v8a` native libraries
including the Rust library, and no `META-INF` signing entries. Package, minSdk,
targetSdk and the version come from the existing Gradle sources and the version
variables. The standard bundle excludes the Firebase plugin, dependency,
manifest overlay and Java source set; the FCM bundle includes them.

For an independent manifest and structure check, point `OX_BUNDLETOOL_JAR` at
a bundletool jar you already have. The script then runs `bundletool dump
manifest` to enforce the package, version and SDK range plus the Firebase or
non-Firebase manifest, and `bundletool validate`. Without that variable, run
`bundletool validate --bundle=<path>` yourself before uploading. Play also
validates the bundle on upload. The existing APK debug, release and
`--validate-config` paths are unchanged.

Upload the signed bundle to the Play Console internal testing track. To test
locally, use bundletool to generate installable APKs.
[Play internal testing](https://support.google.com/googleplay/android-developer/answer/9845334)

### Deliver the bundle to the Google Play internal track from `main`

`main` signs the unsigned ARM64 bundle and publishes it to the `internal`
track. The same job confirms the result before CI records it as delivered.

The bundle and desktop release use the same visible version. Main CI records
that version and the Play version code in the commit status
`delivery/release-version` before building. The Play code is the original
main push's CI run number times 1,000 plus one. Every retry of that SHA uses
the recorded pair, including recovery after a lost commit response. The APK
continues to use its run and attempt number. The Play publisher checks every
track before uploading and refuses to replace a newer build.

Signing uses the release keystore from the APK path. The upload is the Play
upload key; Google Play App Signing signs the APKs served to testers. The build
job holds no key, and the signing job neither creates nor moves one. Both live
in the `android-release` environment, restricted to `main`.

| Name | Kind | Value |
| --- | --- | --- |
| `OX_ANDROID_SIGNING_KEYSTORE_BASE64` | secret | existing release keystore, base64 encoded |
| `OX_ANDROID_SIGNING_STORE_PASSWORD` | secret | existing store password |
| `OX_ANDROID_SIGNING_KEY_PASSWORD` | secret | existing key password, if separate |
| `OX_ANDROID_SIGNING_ALIAS` | variable | existing release key alias |
| `OX_ANDROID_SIGNING_CERT_SHA256` | variable | existing 64-hex certificate fingerprint |
| `GOOGLE_PLAY_SERVICE_ACCOUNT_JSON` | secret | JSON key for a Google Cloud service account invited to the Play Console app with release access |

The service account is a publishing credential, not a signing key. Create it in
Google Cloud, enable the Google Play Android Developer API, invite its address
in **Play Console → Users and permissions**, and store its JSON key only in
`android-release`. Do not generate a second Android signing key or move the
existing one: the same fingerprint must remain the app's upload certificate.
Set the repository variable `OX_ANDROID_PLAY_RELEASE` to `1` when those values
are in place. Until it is set, `main` builds the Android artifacts when their
inputs change but uploads nothing to Play. Pushes, manual runs and nightly recovery all honor the verified Android
marker and pending receipts. Before the first marker exists, changes to Android inputs since Play delivery
landed stay due across later pushes until a receipt or verified delivery covers them.

The job uploads, commits, and then opens a fresh edit to read the `internal`
track. It succeeds only when the exact version code and version name are on
that track. The Android delivery position advances only after that check.
Until then, the `ox-android-submission` artifact records the commit, version code, version
name and upload time, so a retry verifies the same bundle instead of uploading
it twice. An hourly recheck confirms a pending upload; a code that is still
absent after 30 minutes is marked rejected so the next `main` run can submit a
replacement. A code from a newer build on the track is never replaced.

### Promote the newest build to testers each night

At 02:23 UTC, `android-testers.yml` puts the newest completed release on the
`internal` track onto the tester track, the closed test that the
[ox-mobile testers group](https://groups.google.com/g/ox-mobile/) joins. Nothing
is uploaded or rebuilt: the tester track's release becomes that version code.
It never replaces a build with an older one, and does nothing when the testers
already have the newest. Play reviews each closed-test release before testers
receive it.

It runs on `main` in `android-release` when `OX_ANDROID_PLAY_RELEASE` is `1`
and the repository variable `OX_ANDROID_PLAY_TESTER_TRACK` names the tester
track (`alpha` for Play's default closed test, or the name of a custom closed
track). Run it by hand with **dry run** to list the app's tracks. Once the
closed track is configured, a dry run also shows what it would promote:

```sh
gh workflow run android-testers.yml -f dry_run=true
```

To check one recorded build by hand, with the service account on this machine
and outside the checkout:

```sh
app/ox-mobile/play_bundle.py --service-account /secure/play.json \
  --version-code 1933001 --version-name 0.1.1-dev.1933 verify
```

## Opt-in Android Firebase pilot

The normal Android build above stays config-free. A separately configured
pilot can additionally package the official Firebase Messaging SDK for a
Firebase Android app with package `dev.ox.mobile`. The project JSON is never
part of the checkout or git; pass it by absolute path from outside the repo:

```sh
export OX_FIREBASE_GOOGLE_SERVICES_JSON=/absolute/path/outside/checkout/google-services.json
app/ox-mobile/build-android-fcm.sh x86_64-linux-android
```

The script first rebuilds the normal APK with `build-android.sh`, so the
no-config path still has to work, then assembles
`app/ox-mobile/target/x86_64-linux-android/OXMobile-fcm-debug.apk`. It
keeps package `dev.ox.mobile`, the camera and QR activities, minSdk 28,
targetSdk 36, the keyboard inset adapter,
`extractNativeLibs`, the 16 KiB zip/ELF alignment and the emoji assets. Only
the selected ABI is packaged.

To build the unsigned ARM64 Firebase release, pass the same version variables
as the standard APK:

```sh
OX_ANDROID_VERSION_CODE=42 OX_ANDROID_VERSION_NAME=0.1.0 \
  app/ox-mobile/build-android-fcm.sh aarch64-linux-android --unsigned
```

This writes `app/ox-mobile/target/aarch64-linux-android/OXMobile-fcm-unsigned.apk`
with the release Rust library and the same Firebase manifest as the debug
pilot. Pass that APK to `sign-android-apk.sh` on the separate signing machine.
The Firebase client JSON is bundled as app configuration. Keep the release
keystore on the signing machine and the Firebase service account on the relay.
Use one increasing Android version-code sequence for both variants because
they share the same package name. Delivery also needs a relay configured for
the Firebase project registered to this app.

The pilot is an isolated Gradle project in `android/fcm-pilot`. It pins
Android Gradle Plugin 8.13.2, `google-services` 4.4.4 and
`com.google.firebase:firebase-messaging:26.0.2`. That published AAR exposes
`FirebaseMessaging.register()`/`unregister()` and
`FirebaseMessagingService.onRegistered(String)`; the 24.1.2 and 25.0.0
artifacts expose only `getToken()`/`onNewToken()`. Caches live under
`app/ox-mobile/target/`, not `/tmp`. A relative
`OX_ANDROID_FCM_CACHE` or `OX_ANDROID_FCM_GRADLE_USER_HOME` is created and
resolved to one absolute directory before Gradle, `TMPDIR` or
`GRADLE_OPTS` see it, the way `build-android.sh` resolves `CARGO_TARGET_DIR`.

Gradle itself is not pinned to a version number. An installed `gradle` is
probed first: it is used when a configure pass over the whole
`:app:assembleDebug` or `:app:assembleRelease` task graph succeeds. Otherwise the script reads
`https://services.gradle.org/versions/all`, Gradle's own release metadata, and
takes the newest official stable release of each minor line (`9.5`, `8.14`,
...) that Gradle reports as built at least 24 hours earlier. Every managed run
reads that small metadata file, so an earlier choice never hides a newer
release indefinitely.

Two more gates apply before a new archive is downloaded. The download URL must
be the official gradle.org HTTPS distribution whose file name names that exact
release, and the HTTP `Last-Modified` of the final response after the official
redirects must also be at least 24 hours old. Gradle's published `.sha256`
next to the archive then decides whether it is unpacked: it must match both the
archive and the metadata's checksum. The unpacked release is probed with the
same full task graph. A release that cannot configure the pinned Android Gradle
Plugin is reported with its probe log, and the newest release of the next older
line is used instead. When the pinned AGP is not in the recognized table, at
most `OX_ANDROID_FCM_GRADLE_LINES` lines are tried in one run (six by default);
a recognized range is already bounded. The plugin is never upgraded to chase
Gradle.

That is the compatibility rule: the newest Gradle that can configure Android
Gradle Plugin 8.13.2, not the newest Gradle that exists. One candidate per
minor line is enough because a patch release of a line keeps its API surface;
a line whose newest stable patch cannot configure the plugin is treated as
incompatible as a whole. The pinned AGP's published compatibility table gives
its minimum Gradle (`8.13` for AGP 8.13), and Gradle's upgrade guide records
that Gradle 9.6 removed an internal API Android Gradle Plugin 8.x uses and
names Gradle 9.5 as the last line for it, so lines outside that range are not
downloaded first. The dry-run probe still decides, and an unrecognized AGP
falls back to probing the newest releases.

A verified download stays cached under `target/fcm/gradle`, next to a
`.ox-verified` digest inside the unpacked tree, so later and offline runs
reuse it. The release a probe accepted is recorded under a digest of the
plugin and pilot build files: it skips the probe only while it is still one of
the currently eligible releases for those same files. Nothing records a
rejection, so a transient network or cache problem never becomes a lasting
blacklist. When the metadata cannot be read, the accepted release and then the
verified distributions already in the cache are tried. A checksum
disagreement stops the build instead of falling back, and a corrupted archive
never removes a verified installation: only a verified unpack replaces this
version's directory, and the previous one is kept beside it until the
replacement is in place. `check-android-fcm.sh` exercises the selection rules
against local metadata fixtures (release candidates, milestones, nightlies,
broken releases, missing build times, foreign or multi-line URLs, the pinned
AGP's range, the minimum age, the `Last-Modified` age gate, missing or
malformed checksums and relative cache roots), so the rules are covered
without a network or Gradle.

The pilot also contains the optional Rust/Java adapter. It is compiled only
with the `android-fcm` Cargo feature, which `build-android-fcm.sh` enables
for both Firebase variants. The normal APK and emulator
check keep the existing manifest, Java host and permission set; none of the
Firebase Java classes are on their source path.

Registration is explicit. `android_fcm::register(operation)` and
`android_fcm::unregister(operation)` are the only callers of
`FirebaseMessaging.register()`/`unregister()`, and every call carries a
process-wide monotonic operation id from `android_fcm::next_operation()`.
An explicit registration first completes `FirebaseMessaging.register()` and
then reads `FirebaseInstallations.getId()` under the same operation, so the
installation id Rust receives belongs to that exact request. The pilot
manifest keeps `firebase_messaging_auto_init_enabled` off and enables
`firebase_messaging_installation_id_enabled`, which the pinned 26.0.2
installation-ID API requires. The service subclass still receives
`onRegistered(String)`, but the SDK does not tag it with an operation: it is
forwarded only as `RegistrationHint`, an app-level diagnostic or refresh
hint that can never enroll the phone. That value is a Firebase installation
ID, not the legacy registration token. No legacy-token API is present, the
identifier is bounded and redacted from `Debug`, and neither side logs it.

Rust receives typed events (`Registered`, `Unregistered`,
`RegistrationFailed`, `NotificationPermission`, `RegistrationHint`,
`ApprovalRef`, `SessionAlert`) through a bounded inbox, matching the GPUI
activity/JNI style used by the QR bridge. Every completion that can change enrollment carries
the operation id of the explicit request that produced it, so a late result
from before an opt-out or a second opt-in is rejected even when the pairing
and generation match. `android_fcm::events()` is the single subscription; a
future settings screen consumes it with `recv_async` or `try_recv`, which
read the inbox directly. Publishing only signals a one-slot wake channel, so
a slow receiver cannot strand the newest event, and subscribing again
replaces the previous subscription: the old one reports disconnected and
events still buffered go to the replacement.
`android_fcm::notification_permission()` reads the Android 13+ state and
`android_fcm::request_notification_permission(operation)` asks Java to show
the system prompt under the same operation. Java keeps one ticket-bound
request in flight, reports its result through a native callback and reports
`Unknown` on a bounded timeout or Activity destruction, so no worker waits on
a prompt that may never answer. The prompt runs in a small pilot-only
transparent Activity because the shared GPUI host does not forward
`onRequestPermissionsResult`.

The Firebase pilot keeps the GPUI launcher component as an alias. A tap
with the FCM click action `dev.ox.mobile.action.APPROVAL` reaches the same
activity as the launcher. Android can deliver a new intent to the running
activity, which checks the same reference and pairing fields as at startup.
The pilot keeps a bounded 16-entry set of recently seen tap envelopes. The
app applies the same saved-pairing and signed status checks used on iOS.

In a launch intent, a session alert is a `session_ref` with a known `kind`
(`finished`, `failed` or `goal_reached`) and its exact `pairing_hint`; it
cannot also carry `approval_ref`, and a session without that hint is refused
rather than falling back to legacy unpaired routing. Only that valid explicit
launch reaches the shared signed follow-tap session branch.

The Firebase service can display a review notification from a data-only
message with exactly `ox_format: ox_approval_review_v1`,
`approval_ref` and `pairing_hint`. Both routing values must be canonical.
The notification uses fixed text and expires with the FCM message. Tapping
it opens the same signed review. The relay selects the notification format
using the paired phone's enrollment and the alert kind.

A data-only approval with `ox_format: ox_approval_actions_v1` can show
**Allow once** and **Deny** on an Android 12 or later device with a secure
screen lock. Android requires unlock before delivering either immutable
action to a private activity. The app reads the opt-in again through the
signed pairing and uses the decision indices from the exact live request.
The body of the notification opens review. Older Android releases also show
the review notification when they receive this format. The relay verifies
that the enrolled client supports actions before selecting the format.

### Opt-in approval alerts in Android Settings

The pilot adds a **Notifications** card to Settings. It reads the
paired host's signed `native_push_status` action and enables **Turn on** only
when the host reports `disabled`, `pending` or `enabled`; a host without the
action or without `mobile-push-relay.json` never gets a working toggle. The
card is compiled only with the `android-fcm` Cargo feature, so the normal APK
has no such control and no Firebase class on its source path.

On Android 12 or later, once alerts are active, **Allow and Deny buttons**
opts this host pairing into lock-screen actions. The host confirms the mode
through the Firebase relay before sending buttons. Turning it off keeps ordinary tap-through alerts. A button from an older
notification opens review if the pairing no longer has confirmed button delivery.

Turning on is the only path that asks Android 13+ for
`POST_NOTIFICATIONS`. Registration starts only after the opt-in and an allowed
permission: `android_fcm::register(operation)` completes the Firebase
registration Task, reads the installation id under the same operation, and the
phone sends it to its own paired host with `native_push_enable` and
`provider: "fcm"`. The relay's FCM adapter targets Firebase installation IDs
(`targetField: 'fid'`), so no legacy registration token is used. Turning off
writes the local opt-out first, asks the host to revoke with
`native_push_disable` and unregisters Firebase under its own operation; the
host stops delivery as soon as it records the revocation. A failed host
revocation is retried a bounded number of times, and the saved opt-out makes
the next status check revoke again.

Once the phone is enrolled, **Session alerts** enables finished, failed and
goal alerts when the host confirms that its relay can deliver them. This
choice is off by default and belongs to the current pairing. If delivery
support is lost after an opt-in, the switch shows **Paused** and still lets
the phone turn these alerts off through its paired host.

The local preference is one bounded, owner-only record keyed by the exact
credential identity plus a lifecycle generation. A record from another pairing
is ignored, every asynchronous host reply and platform callback must match the
current pairing and generation, and removing the pairing clears the record and
invalidates pending work before the device is revoked. Permission, register
and unregister completions additionally carry the monotonic operation id of
the request that started them, so a completion that arrives after an opt-out
and a new opt-in cannot attach to the newer request. A new registration waits
for an in-flight unregistration so a late unregister cannot delete the new
installation. The record contains no routing token, notification text, thread,
prompt or approval reference. The settings event pump drains only control
events; a notification tap stays queued for its own handler and is never
consumed as a side effect of refreshing enrollment.

This slice is local and offline-tested only. It is not verified against a real
Firebase project or a physical Android device, the host API it calls is the
merged enrollment contract, and the relay must have an FCM adapter configured
before `enabled` can be confirmed.

The pilot's debug manifest disables automatic Messaging registration, so
launching it does not register with Firebase. The Settings opt-in above is the
only caller of `register()`: it does so explicitly after the user allows
notifications. No Firebase network request runs during the build or the checks.

`app/ox-mobile/check-android-fcm.sh` runs without network or the SDK. It
rejects checked-in project JSON, service-account keys and signing keys, checks
the pinned versions, verifies the explicit adapter activation and the
unchanged no-config build, and verifies with synthetic fixtures that the guard
accepts only a `dev.ox.mobile` app configuration outside the checkout. Gradle
resolves the pinned artifacts from `google()` and `mavenCentral()` on first
use. `tests/android_fcm_events.rs` exercises the typed parsers, deduplication
and bounded queues on the host without loading Firebase.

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
app/ox-mobile/build.sh aarch64-apple-ios

probe_app="$PWD/app/ox-mobile/target/aarch64-apple-ios/OXGPUIProbe.app"
ipa="$PWD/app/ox-mobile/target/OXGPUIProbe-vphone.ipa"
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
app/ox-mobile/build.sh aarch64-apple-ios-sim
xcrun simctl install booted app/ox-mobile/target/aarch64-apple-ios-sim/OXGPUIProbe.app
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
  arrive exactly once. Autocorrect works in the iPhone message box. The pinned
  mobile backend turns it off in the other fields and clears its document after
  each word, so capitalization cannot be enabled there either.
- Copy in another app and paste into the message box, a settings field and a
  terminal. Copy from each and from a selected answer, then paste in another app.
- Try a hardware keyboard's arrows, Shift-selection, Cmd+C/V, Backspace,
  Return, and modified Return.
- Scroll and fling the list, stop momentum with a tap, and try long press.
  Check safe areas, rotation, dark mode, VoiceOver, and large Dynamic Type.

Repeat the live conversation checklist with the same session open on desktop.
For terminal and notification checks, use [Open a terminal](#open-a-terminal) and the [push setup](#approval-push-bridge).

## Internal TestFlight setup

The internal beta's `Info.plist` declares its export documentation exemption
for standard TLS and device signatures. Review Apple's export documentation
requirements before using this build configuration for App Store distribution
in France.

The CI build uses the registered bundle ID `dev.ox.mobile`. The standalone
simulator build and prebuilt emulator IPA use `com.example.ox.gpui-probe`.

CI builds the unsigned iPhone app and runs simulator and Android emulator
checks on pull requests that touch the mobile app or its shared code.
Code candidates in the merge queue run the unsigned mobile checks. On `main`,
the `apple-release` environment submits outstanding iOS changes to TestFlight,
including changes to shared host/phone code.
Re-run the failed job from the main workflow if signing or upload fails.
The signing environment uses these values with the existing App Store Connect key.

| Secret | Value |
| --- | --- |
| `APPLE_IOS_DISTRIBUTION_P12_BASE64` | Base64 iOS Distribution or Apple Distribution identity exported with its private key |
| `APPLE_IOS_DISTRIBUTION_P12_PASSWORD` | Password used for the export |
| `APPLE_IOS_APP_STORE_PROFILE_BASE64` | Base64 App Store Connect provisioning profile for `dev.ox.mobile` using that identity |

The existing `APPLE_API_KEY_P8`, `APPLE_API_KEY_ID`, and
`APPLE_API_ISSUER_ID` need upload access to OX Mobile. After an accepted upload,
the release job checks the processing state of that exact build and records it
in the run summary. If processing is pending, the hourly workflow checks the same
upload again. To check it immediately, run **Check existing TestFlight build**
on `main` with that build number. See [Checking delivery](../../docs/verification.md#checking-delivery)
for tag updates and rejection handling. Once Apple reports `VALID`, select the
build in an internal TestFlight group and add your App Store Connect user as
a tester. [App Store Connect build states](https://developer.apple.com/documentation/appstoreconnectapi/get-v1-builds)

### External TestFlight groups

Set the repository or `apple-release` environment variable
`TESTFLIGHT_EXTERNAL_GROUPS` to the exact names of external beta groups,
separated by commas, for example `External-GitHub-dev`. Leave it unset or empty
for internal testing only. Names cannot contain commas.

Once Apple reports `VALID` and What to Test is set, the release job runs
`distribute-testflight.py`. It finds each group by exact name among the app's
beta groups and refuses an internal group, a missing name or a duplicate name.
It adds the build to each group it is not in yet, then submits the build for
Beta App Review when its `externalBuildState` is `READY_FOR_BETA_SUBMISSION`
and no submission exists. Testers get an approved build only when its
automatic notification (`autoNotifyEnabled`) is on, or after someone presses
**Notify Testers**. The script turns automatic notification on before
approval. For a build that was already approved with it off, the script
notifies testers once and then turns the setting on, so a later run does not
notify them again. Every step reads first, so a repeated run only reports.
The run summary records each group's result, the review submission and the
external state, such as `WAITING_FOR_BETA_REVIEW`, `IN_BETA_REVIEW`,
`BETA_APPROVED`, `IN_BETA_TESTING` or `BETA_REJECTED`.

External review does not affect delivery. The TestFlight delivery position
still advances on `VALID`, as it does for internal testers. A rejection or a
failed distribution adds a warning or an error to the run, and the job stays
green. Each hour, **Check delivery age** repeats the distribution for the build it
verifies or the delivered build, so a build that finished processing late or
hit a temporary failure is still submitted. It also reports the current
review state. **Check existing TestFlight build** runs the same reads with
`--dry-run` and lists the writes it would make, without making them. With its
`distribute` input it makes them, which also gives an earlier build to the groups.

External testing needs these App Store Connect settings:

- The App Store Connect API key needs the App Manager or Admin role to add builds
  to groups and submit them for review.
- Complete the app's Test Information once in App Store Connect: beta app
  description, feedback email, and review contact. Without it, Apple returns
  HTTP 409 for the submission, and the run reports that status.
- Export compliance: `build-testflight.sh` writes
  `ITSAppUsesNonExemptEncryption=false` to `Info.plist`, so each build answers
  the question when it is uploaded. If Apple reports `MISSING_EXPORT_COMPLIANCE`,
  the script makes no changes. It reports whether the build gave no answer or
  declared encryption that needs an approved declaration.

[Add external testers](https://developer.apple.com/help/app-store-connect/test-a-beta-version/invite-external-testers/) ·
[Add builds to a beta group](https://developer.apple.com/documentation/appstoreconnectapi/post-v1-betagroups-_id_-relationships-builds) ·
[Submit for Beta App Review](https://developer.apple.com/documentation/appstoreconnectapi/post-v1-betaappreviewsubmissions) ·
[External beta states](https://developer.apple.com/documentation/appstoreconnectapi/externalbetastate)

For the internal Live Activity pilot, register the extension App ID
`dev.ox.mobile.LiveActivityWidget` and create an App Store Connect provisioning profile
using the same team and distribution certificate as the app. Store the
base64-encoded extension profile as `APPLE_IOS_LIVE_ACTIVITY_PROFILE_BASE64`
in the `apple-release` environment. Then set the repository variable
`OX_IOS_TESTFLIGHT_LIVE_ACTIVITY` to `1`. Signing checks that the archive carries
the selected package and that the app and extension profiles both match.
Set the variable to `0` to return to the standard TestFlight package.
[Apple's provisioning profile instructions](https://developer.apple.com/help/account/provisioning-profiles/create-an-app-store-provisioning-profile/)

For the approval push pilot, enable Push Notifications for `dev.ox.mobile`
in Apple Developer and regenerate its App Store Connect provisioning profile.
Replace `APPLE_IOS_APP_STORE_PROFILE_BASE64` and set the `apple-release`
environment variable `OX_IOS_REQUIRE_PRODUCTION_APNS` to `1`. The release job
requires `aps-environment=production` in both the profile and the signed app
before uploading. With the variable unset or set to `0`, the beta signs without
the APNs entitlement. [Apple's APS environment documentation](https://developer.apple.com/documentation/bundleresources/entitlements/aps-environment)

For App Attest vouching at the OX relay gate, enable App Attest for
`dev.ox.mobile` in Apple Developer and regenerate its App Store Connect
provisioning profile, then replace `APPLE_IOS_APP_STORE_PROFILE_BASE64`.
Signing adds `com.apple.developer.devicecheck.appattest-environment=production`
when the profile allows it, and logs the profile's and the signed app's state.
Set the `apple-release` environment variable `OX_IOS_REQUIRE_APP_ATTEST` to `1`
to make signing fail without it. TestFlight builds use Apple's production
environment either way. `AppAttest.m` and `src/relay_vouch.rs` are the client;
[App Attest vouching](../../docs/configuration.md#the-iphone-vouches-with-app-attest).

- [Register an App ID](https://developer.apple.com/help/account/identifiers/register-an-app-id/)
- [Add an app record](https://developer.apple.com/help/app-store-connect/create-an-app-record/add-a-new-app/)
- [Upload a build](https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds/)
- [Add internal TestFlight testers](https://developer.apple.com/help/app-store-connect/test-a-beta-version/add-internal-testers/)

## Open a terminal

Tap **Host terminal** to start the host’s configured shell or resume a
running terminal. **Project terminal** opens it in the project. The list of
running terminals names each by its title, kind and directory. The terminal
fills the screen; the header shows the connection state, the directory and a
**⋯** menu with the actions below. **Back** closes an open menu, the actions
of a spelling fix, Find or the key panel, then detaches. **Close terminal** ends the process.

Tap the screen to open the keyboard. Scrolling back leaves it open, and
**Live** returns to the prompt. When a program reads the mouse, the tap is also
a click for it.

One scrolling key row sits above the keyboard, or at the bottom while it is
hidden: esc, up, down, sticky ctrl, tab, left, right, ^C, slash, shift-tab,
sticky alt, more shell symbols, paste, return and backspace. Hold an arrow or
backspace to repeat it. Three keys stay at its end:

- **Aa** switches between the compose line and direct typing.
- **•••** swaps the keyboard for a key panel with control keys, home/end/page
  keys, more symbols and F1–F12; **ABC** brings the keyboard back.
- The keyboard key shows or hides the system keyboard.

The compose line is a text field with autocorrect and an editable draft. Send
pastes the draft and presses Enter; **Insert draft** in the menu pastes it
without Enter. Return and, on iPhone, Backspace in an empty compose line go to
the program, and the key row always does. Direct typing is the default, because
agent menus, slash commands and @-files answer each key as it arrives. OX
remembers the last choice for agent sessions and for shells separately. A
swiped or dictated word goes to Claude Code and Codex as one paste, so Return
right after it submits the prompt. Shells, OpenCode and Antigravity get its
letters as keys. On
Android the compose line corrects the word being typed and adds no capitals.

**Settings → Workspace → Terminal → Spelling in agent terminals** is **Off** by
default. **Suggest** adds a place for one fix to the key row while you type
straight into Claude Code, Codex or OpenCode. When you finish a word that the
phone's own spell checker would change, the fix waits there until you finish the
next word. Tap it to change the word, and tap **undo** to put yours back. Touch
and hold it for **Ignore this word** and **Turn off**. OX offers no fix for a
command, a file, a word with a digit, symbol or later capital, or a word that is
also elsewhere on the screen. Nor does it offer one before your first Return in
a terminal you just opened, because the prompt may already hold text. The host
checks that the word is still at the cursor before it changes it. If not,
**Prompt changed, nothing sent.** appears. Words are checked on the phone. The
place is hidden in shells, in Antigravity, while the compose line is open, and on
hosts that cannot replace a word.

A connected keyboard’s arrows, Escape, Tab, page keys and Control keys work in
the terminal, on iPhone also while the on-screen keyboard is hidden.

Touch and hold terminal text and drag to extend the selection. **Copy**,
**Select all** and **Paste** appear beside it. The menu has **Find in
terminal**, which searches the host’s scrollback upwards from the newest output
and ignores case until you type a capital letter. When the shell emits prompt
marks, use **Prompt up** and **Prompt down**, or select part of a command’s
output and tap **Copy command output**. A program can copy too; the terminal
shows **Copied** for a moment when it does. **New shell here** opens another
terminal in the working directory reported by the current shell.

Pinch to zoom, or use the menu. The text size, font, compose line and the
question before pasting lines that may run are also in **Settings → Workspace**.
The app pastes them without asking by default.

When the connection drops, for example while the phone sleeps, OX opens it
again as soon as the app is in front. It tries once and then offers
**Reconnect**. With device protection on it always waits for your tap.

In a conversation, **Tools → Terminal in this conversation** opens a shell below the transcript in the agent's directory, and **Terminal** on a suggested shell command puts that command at its prompt. [Details](../README.md#open-a-terminal-in-the-conversation)

Enter `/terminal` in an idle conversation to continue it in the stock client.
Review the command and working directory, then tap **Run** to hand off the
session.

The paired device needs terminal access. Enable it with
`ox host terminal <device> on` or pair with `ox host pair --terminal`.
The Ghostty terminal adjusts to the phone's available space, including when
the keyboard opens. Swipe to view scrollback. Typing returns to the live
screen. The first upgrade from the earlier terminal protocol requires updating the host and phone once. Later versions negotiate their common terminal capabilities.

On iPhone, set a device passcode in iOS Settings and enable **Require Face ID
or passcode for terminal** in OX.
On Android, set a screen lock in Android Settings and enable **Require
device lock for terminal** in OX. Phone protection verifies the device owner
before each open or reconnect and before changing the setting. The host still
checks the phone's terminal grant.

### Paired terminal simulator smoke

The unsigned mobile CI jobs build a simulator-only app with
`OX_PAIRED_TERMINAL_SMOKE=1` and launch a disposable host. The production
pairing and operator clients open a real PTY. The test checks indexed colors,
grid cells and cursor placement at two checkpoints, submits input through
the native text path, and verifies the process exit. Both launch scripts
preserve screenshots and logs as artifacts.

For a manual check, run `python3 app/ox-mobile/tests/fixtures/terminal_smoke.py`
inside a paired terminal on the host. The script requires a viewport of at
least 10 columns and 6 rows. Check the colors and cursor at `READY`, type
`ox7` and Return, then type `q` after `INPUT OK`. A zero exit means the
program received both input steps through the PTY.

## Send selected keys to another host

Run `ox host pair` on the destination and copy its full invitation link. On the phone,
open **Settings → Send API keys** on the source host and tap
**Pair from clipboard**. The source host pairs with the destination.
You can also choose a destination it already knows.

Choose the destination, review the available key names and scopes, and tap
**Send selected keys**.
The originals stay on this host. People with access to the destination’s
key store can use the copies.

On iPhone, transfer requires Face ID or your device passcode by default. Use
**Require Face ID or passcode to send API keys** under **Settings → Device
unlock** to change this preference after verifying the device owner. On Android, enable
**Require device lock to send API keys** to verify the device owner before
sending selected keys.

## Link a worker host

On the receiving host, run `ox host pair --worker-host` and copy the invitation.
In the source host's mobile settings,
open **Worker links** and tap **Pair from clipboard**. The linked host then
appears under **Outgoing links**. Access follows the receiving host's grants
and mode policy.

To let the source host's agents run commands on the receiving host instead of, or as well as, starting workers, make the invitation with `ox host pair --commands`, or with **Run commands** on for an **Another OX host** code under **Paired devices**. On the receiving host, **Worker links** shows **Allow commands** for each incoming link. Turning it off ends that link's open shells. [Let a linked host run commands](../../docs/configuration.md#let-a-linked-host-run-commands)

Use **Remove link** to disconnect that outgoing link. If the receiving host
was unavailable, revoke the incoming grant on that host when it is reachable.

## Parity and retirement

[docs/mobile-parity.md](../../docs/mobile-parity.md) maps every phone-web
capability to a native screen and its place in the headless-first order, or
to a specific reason it stays on the host or desktop. It also lists the
production gates that are still unverified.
