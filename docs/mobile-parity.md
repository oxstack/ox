# OX Mobile parity and PWA retirement

This checklist answers item 5 of [#95](https://github.com/oxstack/ox/issues/95):
for each capability the browser phone client provides today, either the native
client owns it and has a place in the headless-first order, or there is a
specific reason it stays elsewhere.

## Where the rows come from

Issue #95 reviews the handoff plan “OX Mobile to PWA retirement”
(2026-11-28, `spike/ios-gpui-89` at `1c3e0c2`). This checklist uses the
review decisions and the capabilities in the repository. The original
table was unavailable in the spike branch, issue threads and prerequisite
PRs. Map its rows here if the handoff becomes available.

- The browser phone client lives in `desktop/ox-host-web/assets`.
- The native client and its shared transport are wired through
  `desktop/ox-mobile`.

The status column reflects the shipped native client from #97 and production
evidence through #112. Update it as features land and record device
verification in the gates below.

### Status words

| Word | Meaning |
| --- | --- |
| `present` | The native client has a code path for the capability. No claim that it works on a phone. |
| `partial` | Some of the capability exists natively; the named part does not. |
| `absent` | No native path was found. |
| `desktop-only` | Belongs to the desktop window and is not needed on a phone. |
| `host-only` | Belongs to the host or its CLI, with the reason given. |
| `retired` | A browser-install detail that disappears with the PWA and needs no replacement. |

Tier numbers are the order from #95: 1 getting started without a desktop,
2 daily sessions, 3 terminal, 4 host care, 5 multiple hosts, workers, moves and
memory, 6 advanced configuration.

## The table

### 1. Getting started without a desktop

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P1 | Pair a host by QR, invitation link, 12-character code, or a five-minute pairing window. `index.html` `#pair`, `pair-camera.js`, `settings.js` `remote()`. | native · 1 | `partial` - the pair screen accepts a host address, an invitation link or a code (`mobile.rs` pair form, `remote.rs::pair`). There is no camera or QR scanner, and `Info.plist` has no `NSCameraUsageDescription`. |
| P2 | Pair a headless host: `ox host pair` prints a QR, an invitation URL and a code; `pending`/`approve` accept from the terminal. `desktop/ox-host/src/pairing.rs`. | native · 1 | `partial` - the invitation can be pasted into the native pair form, and `ox host pair --window` needs no code. Scanning the printed QR is not possible. The CLI remains the headless fallback for `pending` and `approve`. |
| P3 | Sign in to ChatGPT/Codex, Claude Code and Antigravity on the host. `settings.js` `accounts()`. | native · 1 | `present` - Settings offers all three reviewed host sign-ins (`mobile.rs` `settings_screen`, `signin.rs`). Antigravity opens only the complete OAuth line the host captured. ChatGPT and Claude account status comes from the host's settings snapshot; Antigravity shows no account status because the host exposes none. |
| P4 | Add a provider endpoint, static models and capability overrides. `settings.js` `providers()`. | native · 1 | `partial` - **Host settings → Providers** lists the host's registry with safe, projected fields and adds one custom endpoint with one static model through the signed typed `Edit`. It accepts no key value, imports no raw document, never contacts an endpoint, and leaves discovery off. Editing, removing, presets, capability overrides beyond the model context window, connection testing and discovery stay in the browser. |
| P5 | Add, rotate and remove API keys, and see whether one is configured. `settings.js` `credentials()`. | native · 1 | `absent`. |
| P6 | Set the Brave Search key. `settings.js` `search()`. | native · 1 | `absent`. |
| P7 | Choose a project, browse host folders, create a project, then pick a runtime route. `index.html` `#create` and `#folder-picker`, `app.js` `browseFolder()`, `project_picker.rs`. | native · 1 | `partial` - projects and routes are listed (`mobile.rs` `projects_screen`, `routes_screen`). The phone cannot browse or add a project, and cannot start in a project the host has not registered. |
| P8 | Start a new conversation on a route. `index.html` `#create`. | native · 1 | `present` - New conversation in `sessions_screen`, then the shared composer. |
| P9 | Install the client: Home Screen install today, TestFlight/App Store for native. `index.html` `#pair-install`, `settings.js` `phone()`, `.github/workflows/mobile.yml`. | native · 1 | `partial` - the signed TestFlight upload from `main` succeeded. App Store Connect processing, internal tester access, and device installation still need verification. See G1. |

### 2. Daily sessions

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P10 | See live sessions across projects, search, filter and sort. `app.js` `catalog()`, `#find-sessions`, `#catalog-view`, `#filters`. | native · 2 | `absent` - native lists threads only inside one chosen project and route (`sessions_screen`), with no cross-project catalog, search or filters. |
| P11 | Resume a thread and render the transcript: Markdown, code, grouped tool calls, file-change summaries, older pages. `app.js` `conversation()`, `transcript()`, `older`. | native · 2 | `partial` - Markdown agent replies, grouped tools, planning, commands and older pages are rendered (`mobile.rs` `message_row`, `message`). A file change keeps its path summary and each file's existing patch expands in place (`file_change_message`, `file_change.rs`). |
| P12 | Send a prompt, steer a running turn, stop it. `app.js` composer and `#stop`. | native · 2 | `present` - Send/Steer and Stop dispatch through the shared `Store` (`conversation()`, `submit()`). |
| P13 | Answer approvals and questions, including secret questions and option lists. `app.js` `askCard()`, `showAsks()`. | native · 2 | `present` - the first ask for the open thread is rendered with decisions, question fields and choices (`approval()`, `question_fields`). There is no cross-session needs bar. |
| P14 | Keep a draft over a reconnect and an app restart. `app.js` draft records in local storage, `restoreHostDrafts()`. | native · 2 | `partial` - drafts live in the shared `Store` and are recovered on reconnect (`connect_scope` calls `recover_from`). They are not written to disk, so they do not survive an app relaunch. |
| P15 | Composer extras: slash-command suggestions, `@` file mentions, image attachments, model picker, Enter behaviour. `index.html` composer, `composer-tools.js`, `app.js` `commandSuggestions()`. | native · 2 | `partial` - a multiline textarea sends text and the shared store parses slash commands. There is no suggestion list, file mention, image attachment or model picker. |
| P16 | Session settings: permission mode including YOLO, model, native command, token usage and account limits. `index.html` `#session-settings`, `controls.js`. | native · 2 | `absent` - session settings and usage are pending in the native conversation. |
| P17 | Thread actions: rename, fork, archive, find in transcript, expand details. `index.html` `#thread-actions`, `app.js`. | native · 2 | `absent`. |
| P18 | Review changed files and the selected turn's diff. `app.js` `#review-pane`, `#review-content`, `fileChanges()`. | native · 2 | `partial` - a file edit's signed-transcript patch expands in place with a bounded monospace page and added/removed colours. If the item carries no patch, the same turn's projected patch is used. A file edit also opens a read-only turn review that lists the selected turn's changed files and opens one bounded patch at a time from the same projection. There is no line selection or copy. |
| P19 | Session alerts with per-event preferences and tap-through to the thread: approvals, questions, finished turns, goals, failures. `settings.js` `notificationPreferences()`, `app.js` `registerNotifications()`, `sw.js` `push` and `notificationclick`. | native · 2 | `partial` - see N1-N2 below and gate G6. Browser Web Push remains available in the phone web app. |
| P20 | This phone's appearance and input: theme, text size, Enter key, motion. `settings.js` `behaviorForm(true)`. | native · 2 | `partial` - **Appearance** offers System, Light and Dark, and **Text size** offers three steps. Both are available before pairing and in Host settings, apply at once and are saved on this phone. Appearance reaches the GPUI screens, the system bars and the iPhone composer; System follows the phone, re-read as soon as the phone reports a change and again when OX Mobile becomes active. The iPhone composer keeps system Dynamic Type. Enter behavior and motion settings are pending. |

### 3. Terminal

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P21 | Host terminal, project terminal and session terminal, with a key bar, masked password input and per-device access. `index.html` `#operator-panel`, `operator.js`, `settings.js` device cards. | native · 3 | `absent` - `/terminal` currently answers "Run this command on the host terminal." (`mobile.rs` `submit()`). The shell process must remain on the host; the native screen would be a client for it. |
| P22 | Grant or revoke terminal access for one paired device. `ox host terminal <device> on / off`; browser shows the grant in Remote access. | native · 4 | `absent`; `host-only` fallback exists in the CLI (`desktop/ox-host/src/main.rs` usage). |

### 4. Host care

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P23 | Paired-device list, pending pairing requests, accept/decline, revoke, open a pairing window, host mode policy. `settings.js` `remote()`, `hostModePolicy()`. | native · 4 | `absent` - native can remove its own pairing (`forget()`). Host device management is pending. CLI fallback: `ox host devices`, `pending`, `approve`, `deny`, `revoke`, `policy`. |
| P24 | Host updates: Automatic, Download only, Manual; Stable or Dev. `settings.js` `hostUpdates()`, `remote_settings.rs` `HostUpdate`. | native · 4 | `absent`; CLI fallback: `ox host update`. |
| P25 | Host status and diagnosis. Browser shows remote-access state; `ox host doctor` is CLI/desktop only. | native · 4 | `partial` - **Host settings → Host connection** checks reachability over the paired link and shows the host name, build, protocol version, and worker count when reported. Detailed checks remain `host-only` in `ox host doctor`. |
| P26 | Host name, placement labels, registered projects and starting mode policy. CLI `name`, `labels`, `project`, `policy`; browser exposes mode policy and worker links. | native · 4 | `absent`; CLI fallback exists. Project registration is needed by P7 before a phone-only user can start. |
| P27 | Running processes, end one session, end all idle sessions. `index.html` `#running`, `app.js` `drawRunning()`, `endProcesses()`. | native · 4 | `partial` - the host's process list is drawn (`running.rs` `screen`). **End** ends one idle session and **End N idle sessions** ends every idle session the list showed, with the count on the control and transcript history kept. A tap freezes the displayed sessions, re-reads the host, and sends the signed `Action::EndSession` only for sessions still listed as one idle conversation; the host decides each end and nothing is forced. The app redraws the host's list read after the ends, or asks again, and reports a partial success or a broken link truthfully. A running turn, the warm draft process, an OpenCode route and a Codex row serving several sessions offer no end. |

### 5. Multiple hosts, workers, moves and memory

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P28 | Open another host from the host list, with each host keeping its own device pairing. Browser `#open-hosts`, `settings.js` `hosts()`; adding a host from a phone remains a desktop/CLI step in the browser flow. | native · 5 | `absent` for host switching. The versioned credential store can hold several paired hosts and the phone opens its active pairing. |
| P29 | Copy selected provider keys or the Brave key to another paired host. `settings.js` `keyDestinations()`, `reviewTransfer()`, `ox-host-web/src/key_transfer.rs`. | native · 5 | `absent`. |
| P30 | Start a worker: placement host, hardware needs, task, runtime, model, mode and permission; read worker results. `index.html` `#worker-sheet`, `#worker-results`, `app.js` worker handlers. | native · 5 | `absent`. |
| P31 | Continue in another runtime or model with a handoff request. `index.html` `#handoff-form`, `app.js` `handoffRoutes()`. | native · 5 | `absent`. |
| P32 | Move a session to another host after the current turn. `index.html` `#move-dialog`, `move-controls.js`. | native · 5 | `partial` - **Move destinations** in a conversation reads the same authenticated `Client::WorkerHosts` inventory as `move-controls.js` and applies the same host, grant and exact-route checks (`move_destinations.rs`, `destination_review.rs`). While a turn runs, one deliberate **Schedule move to …** writes the same typed `move_session` action the browser sends (`after_turn: true`, a fresh operation id); the screen shows the host's signed progress only when it names that operation, and an earlier move's progress or a refusal is not shown as this move. A late inventory reply is dropped when the conversation or connection changes. There is no immediate move, no cancel, check-status or retry action, no receipt link and no grant change. |
| P33 | OX Memory: recent activity, manage project memory, and worker-link memory grants. `index.html` `#memory-activity`, `settings.js` `memory()`, `workerLinks()`. | native · 5 | `absent`. |

### 6. Advanced configuration

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P34 | Edit providers and static models, star and reorder models, edit the legacy Codex provider. `settings.js` `providers()`, `favorites()`, `legacy()`. | native · 6 | `absent`. |
| P35 | Edit the advanced configuration documents (`codeox.toml`, registry, favourites) as text. `settings.js` `advanced()`. | native · 6 | `absent`. |
| P36 | Desktop appearance, text size and weather. `settings.js` `behaviorForm(false)`, `ox-host-web/src/weather.rs`. | `desktop-only` | Belongs to the desktop window. A headless host has no window to configure. |
| P37 | Home Screen install prompt, web manifest and service-worker shell cache. `index.html` `#pair-install`, `manifest.json`, `sw.js`. | `retired` | The native app installs as an app and keeps its device key in the iOS keychain or Android app-private storage (`credentials.rs`). No web-shell replacement is needed. |

## What the browser cannot do, and the native client must

Issue #95 requires these native capabilities before PWA retirement.

| # | Capability | Native today | Gate |
| --- | --- | --- | --- |
| N1 | Approval and question push from a self-hosted host through an OX relay, tap-through to the right host and request, including a cold launch and a resolved or offline request. | `partial`. `mobile-push-relay` already provides APNs and FCM transports, durable SQLite registrations, and leased dispatch. The host has a signed relay client. Native enrollment, production deployment, and verified tap-through are pending. | G6, G1, G2 |
| N2 | Notification actions that authenticate and approve or deny the exact pending request, from a locked phone. | `absent`. | G6 |
| N3 | Live view of running sessions on the lock screen (Live Activity on iPhone). | `partial`. The opt-in `OX_LIVE_ACTIVITY=1` simulator build has an explicit per-conversation, app-local preview driven by the replica's active turn and matching pending ask. It is not in the TestFlight build, has no push, and has not run on a device. | G7 |
| N4 | Face ID or device passcode before terminal access and before copying keys to a host, as a setting. | `absent`. | G7 |

## Stays elsewhere, with the reason

| Capability | Where it stays | Reason |
| --- | --- | --- |
| Start, stop, install, uninstall, restart and diagnose the host; authorize Tailscale Serve. | Host CLI and OS service (`ox host install`, `status`, `doctor`, `restart`, `stop`, `uninstall`). | These configure a login service or need an interactive administrator authorization. The phone can trigger and explain them, but cannot be the only way to bootstrap or repair a host that is down. |
| The shell process and the stock client's own `/terminal` menu. | Host PTY and stock CLI. | The phone shows the host's terminal; it must not run a local shell or ship `ox-pty`. |
| Desktop window workspace: resizable panes, command palette, menu bar, window restoration, multi-window. | OX Desktop. | The phone has its own touch layout and a single conversation view. |
| Desktop appearance, weather and window preferences. | OX Desktop. | A headless host has no desktop window. |
| PWA install prompt, manifest cache and service-worker shell. | Removed with the PWA. | The native app is the installed client. |

## Production gates that are not verified

Every row marked `present` or `partial` above is a code reading. These gates
need a real run before this document can call anything complete.

| Gate | Why it is unverified |
| --- | --- |
| G1 TestFlight processing and tester access | The [first signed upload from `main`](https://github.com/oxstack/ox/actions/runs/46200610122/job/141157286537) succeeded for OX Mobile 0.1.0 (661.1). App Store Connect processing, internal tester availability, and installation remain to be verified. |
| G2 A signed app that can receive push | The signing job supports `OX_IOS_REQUIRE_PRODUCTION_APNS=1` and verifies `aps-environment=production` in the profile and signed app. Enable that path for the pilot, verify the resulting signed build, and confirm native registration on a physical iPhone. |
| G3 Camera QR scanning | `Info.plist` has no `NSCameraUsageDescription`, and the native app has no camera code. The browser scanner (`pair-camera.js`) does not carry over. |
| G4 A real iPhone: install, live host, end-to-end headless setup | `desktop/ox-mobile/Verification.txt` records device checks as pending and no working device installation. CI checks launch on the iOS 27 Simulator and an Android emulator. |
| G5 A real Android device: keyboard, camera, notifications, distribution | CI builds a debug APK for the x86_64 emulator and checks that the app launches. There is no Android release signing or distribution path, and no physical-device run. |
| G6 Approval push and tap-through | Verify production relay deployment and APNs/FCM credentials, native registration, delivery to physical devices, and cold-start tap-through. The iOS release pipeline can require and verify the production APNs entitlement, but an APNs-enabled pilot build still needs verification. |
| G7 Live Activity and biometric gate | The opt-in simulator build has the app-local session preview; it has not run on a device, is not in TestFlight, and there is no biometric gate. |
| G8 Accessibility and input on both platforms | VoiceOver, TalkBack, Dynamic Type, hardware keyboard, dictation, selection and autocorrect are untested. The pinned mobile backend disables autocorrect, which is why #95 keeps the native editor question open. |
| G9 A phone-only setup | The native client has no sign-in, API-key or device-management screens, and its provider screen only adds one endpoint and one static model. A user with only a headless host and a phone cannot yet finish setup from the phone. |
| G10 PWA retirement | Each tier still has open native capabilities or device verification. The browser client stays available while G1–G9 are open. |

## Retirement checklist

Do not remove the browser client until all of these are true and recorded
with the run that proved them:

- [ ] Every `native` row is `present` and device-verified on a
      real iPhone and a real Android device.
- [ ] G1-G9 are closed, including a signed push build and a
      notification tap that opens the exact pending request from a cold start.
- [ ] A headless host can be paired, signed in and configured with the phone
      as the only client.
- [ ] VoiceOver and TalkBack can reach the transcript, composer, approvals and
      settings, with large Dynamic Type and the software keyboard open.
- [ ] The replacement for every browser-only affordance is in place: QR
      camera, install flow, notification preferences and terminal grants.
- [ ] The PWA routes, assets, manifest, service worker and install prompt are
      removed together, with the browser tests updated or deleted for the
      reason written down.
