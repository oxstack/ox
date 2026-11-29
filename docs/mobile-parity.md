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

The status column includes changes merged through `dbeff22`. The gates
below track device verification and release evidence.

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
| P1 | Pair a host by QR, invitation link, 12-character code, or a five-minute pairing window. `index.html` `#pair`, `pair-camera.js`, `settings.js` `remote()`. | native · 1 | `partial` - the pair screen accepts a host address, an invitation link, or a code. iPhone and Android scan invitation QR codes (#101, #124). An unreachable host shows Tailscale and host-start guidance (#160). Android has opt-in native accessible pairing controls (#142). |
| P2 | Pair a headless host: `ox host pair` prints a QR, an invitation URL and a code; `pending`/`approve` accept from the terminal. `desktop/ox-host/src/pairing.rs`. | native · 1 | `partial` - paste the invitation or scan the printed QR code on iPhone or Android (#101, #124). `ox host pair --window` needs no code. The operator can review and approve headless pairing requests at the host CLI. |
| P3 | Sign in to ChatGPT/Codex, Claude Code and Antigravity on the host. `settings.js` `accounts()`. | native · 1 | `present` - **Host settings** offers reviewed ChatGPT device-code sign-in (#110), Claude Code sign-in (#120), and Antigravity sign-in (#188). Antigravity opens the complete OAuth URL reported by the host. The host reports ChatGPT and Claude account status. |
| P4 | Add a provider endpoint, static models and capability overrides. `settings.js` `providers()`. | native · 1 | `partial` - **Host settings → Providers** lists the host's registry with safe, projected fields and adds one custom endpoint with one static model through the signed typed `Edit`. It accepts no key value, imports no raw document, never contacts an endpoint, and leaves discovery off. The host also accepts typed edits to a static model’s display name and context window (#211). Removing, presets, further capability overrides, connection testing and discovery stay in the browser. |
| P5 | Add, rotate and remove API keys, and see whether one is configured. `settings.js` `credentials()`. | native · 1 | `partial` - **Provider API keys** shows which supported provider keys are configured and accepts a new value in a masked native prompt (#104). The phone can remove a saved host key after confirmation (#158). Environment-provided credentials are managed on the host. |
| P6 | Set the Brave Search key. `settings.js` `search()`. | native · 1 | `present` - **Host settings → Brave Search** shows whether the key is configured and sets or rotates it through a masked prompt (#155). |
| P7 | Choose a project, browse host folders, create a project, then pick a runtime route. `index.html` `#create` and `#folder-picker`, `app.js` `browseFolder()`, `project_picker.rs`. | native · 1 | `present` - the Projects screen lists the projects the host reports and browses host folders through the signed `browse_folders` settings request, with parent navigation and paging (`mobile.rs` `projects_screen`, `folders_screen`; `remote.rs` `folders`). Choosing a folder opens it through `choose_project`, which makes the folder a reachable project after the host's directory and route checks and adds it to the phone's project list; the route screen then starts the subscription. There is no separate project-name form. |
| P8 | Start a new conversation on a route. `index.html` `#create`. | native · 1 | `present` - New conversation in `sessions_screen`, then the shared composer. |
| P9 | Install the client: Home Screen install today, TestFlight/App Store for native. `index.html` `#pair-install`, `settings.js` `phone()`, `.github/workflows/mobile.yml`. | native · 1 | `partial`. Apple accepted signed iPhone builds through `250f646`. Processing, internal tester access, and device installation still need verification. See G1. |

### 2. Daily sessions

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P10 | See live sessions across projects, search, filter and sort. `app.js` `catalog()`, `#find-sessions`, `#catalog-view`, `#filters`. | native · 2 | `present`. Live Sessions searches titles or projects and opens each selected session on its exact route (#157). It can show All, Running, or Needs approval and sort by Recent or Title (#193). |
| P11 | Resume a thread and render the transcript: Markdown, code, grouped tool calls, file-change summaries, older pages. `app.js` `conversation()`, `transcript()`, `older`. | native · 2 | `partial` - Markdown agent replies, grouped tools, planning, commands and older pages are rendered (`mobile.rs` `message_row`, `message`). A file change keeps its path summary and each file's existing patch expands in place (`file_change_message`, `file_change.rs`). |
| P12 | Send a prompt, steer a running turn, stop it. `app.js` composer and `#stop`. | native · 2 | `present` - Send/Steer and Stop dispatch through the shared `Store` (`conversation()`, `submit()`). |
| P13 | Answer approvals and questions, including secret questions and option lists. `app.js` `askCard()`, `showAsks()`. | native · 2 | `present` - the first ask for the open thread is rendered with decisions, question fields and choices (`approval()`, `question_fields`). There is no cross-session needs bar. |
| P14 | Keep a draft over a reconnect and an app restart. `app.js` draft records in local storage, `restoreHostDrafts()`. | native · 2 | `present` - unsent drafts are recovered on reconnect and saved in app-private storage for the current pairing, including after an app relaunch (#127). |
| P15 | Composer extras: slash-command suggestions, `@` file mentions, image attachments, model picker, Enter behaviour. `index.html` composer, `composer-tools.js`, `app.js` `commandSuggestions()`. | native · 2 | `partial`. The iPhone uses the UIKit editor from #100. Android keeps its editor visible above the keyboard on API 36 (#150). Typing `/` offers suggestions for the current conversation (#125). Typing `@` offers project-file matches for the selected conversation (#189). Compatible model selection uses the paired host’s model and route inventory (#204). Image attachments and Enter preferences remain open. |
| P16 | Session settings: permission mode including YOLO, model, native command, token usage and account limits. `index.html` `#session-settings`, `controls.js`. | native · 2 | `partial` - the new-conversation and session permission pickers show the runtime modes the paired host allows (#130). **Usage** shows the open conversation’s available token, context and account-limit data (#190). The model picker selects available options through the host for the current conversation (#204). |
| P17 | Thread actions: rename, fork, archive, find in transcript, expand details. `index.html` `#thread-actions`, `app.js`. | native · 2 | `partial` - **Actions** in a conversation shows the host’s rename, fork and archive options with any reason the host cannot perform them (#115). **Find in conversation** searches the loaded transcript and can request earlier pages (#208). Expanded details remain open. |
| P18 | Review changed files and the selected turn's diff. `app.js` `#review-pane`, `#review-content`, `fileChanges()`. | native · 2 | `partial` - a file edit's signed-transcript patch expands in place with a bounded monospace page and added/removed colours. If the item carries no patch, the same turn's projected patch is used. A file edit also opens a read-only turn review that lists the selected turn's changed files and opens one bounded patch at a time from the same projection. Copy patch page copies the visible patch page and preserves split fragments (#197). Individual line selection remains open. |
| P19 | Session alerts with per-event preferences and tap-through to the thread: approvals, questions, finished turns, goals, failures. `settings.js` `notificationPreferences()`, `app.js` `registerNotifications()`, `sw.js` `push` and `notificationclick`. | native · 2 | `partial`. The iPhone has approval alert enrollment controls (#143). Tapping an approval alert reconnects to the paired host and resolves the opaque reference to a live request (#147). The opt-in Android Firebase build registers an installation token and receives approval notices (#149). Android preserves the opaque approval reference from Firebase launch intents (#156). The opt-in build manages approval-alert enrollment for the active paired host (#194). From an Android notification tap, the app reconnects to the active paired host and opens the approval after a fresh signed lookup (#206). Physical-device delivery remains open. See N1–N2 and G6. |
| P20 | This phone's appearance and input: theme, text size, Enter key, motion. `settings.js` `behaviorForm(true)`. | native · 2 | `partial` - **Appearance** offers System, Light and Dark, and **Text size** offers three steps. Both are available before pairing and in Host settings, apply at once and are saved on this phone. Appearance reaches the GPUI screens, the system bars and the iPhone composer; System follows the phone, re-read as soon as the phone reports a change and again when OX Mobile becomes active. The iPhone composer keeps system Dynamic Type. Enter behavior and motion settings are pending. |

### 3. Terminal

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P21 | Host terminal, project terminal and session terminal, with a key bar, masked password input and per-device access. `index.html` `#operator-panel`, `operator.js`, `settings.js` device cards. | native · 3 | `partial` - **Host terminal** opens a reviewed shell on the paired host when the phone has terminal access (#117). Input is masked when the host terminal disables echo. On iPhone, Host settings can require Face ID or passcode before opening a terminal (#119). An idle Codex or Claude conversation offers a reviewed terminal for its exact session (#200). |
| P22 | Grant or revoke terminal access for one paired device. `ox host terminal <device> on / off`; browser shows the grant in Remote access. | native · 4 | `absent`; `host-only` fallback exists in the CLI (`desktop/ox-host/src/main.rs` usage). |

### 4. Host care

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P23 | Paired-device list, pending pairing requests, accept/decline, revoke, open a pairing window, host mode policy. `settings.js` `remote()`, `hostModePolicy()`. | native · 4 | `partial` - **Paired devices** lists devices, identifies this phone, revokes another device, and accepts or declines pending pairing requests (#103). Opening a pairing window and editing the host mode policy remain available from the host. |
| P24 | Host updates: Automatic, Download only, Manual; Stable or Dev. `settings.js` `hostUpdates()`, `remote_settings.rs` `HostUpdate`. | native · 4 | `present`. #121 lists the host's update status and installed version. On an installation managed by the OX installer, select a mode and release channel, or schedule and cancel an update. |
| P25 | Host status and diagnosis. Browser shows remote-access state; `ox host doctor` is CLI/desktop only. | native · 4 | `partial` - **Host settings → Host connection** checks reachability over the paired link and shows the host name, build, protocol version, and worker count when reported. Detailed checks remain `host-only` in `ox host doctor`. |
| P26 | Host name, placement labels, registered projects and starting mode policy. CLI `name`, `labels`, `project`, `policy`; browser exposes mode policy and worker links. | native · 4 | `partial` - **Host details** edits the host display name and placement labels through the signed profile setting (#174). Projects can be registered through folder selection (P7). Starting-mode policy remains available through the browser or CLI. |
| P27 | Running processes, end one session, end all idle sessions. `index.html` `#running`, `app.js` `drawRunning()`, `endProcesses()`. | native · 4 | `partial` - the host's process list is drawn (`running.rs` `screen`). **End** ends one idle session and **End N idle sessions** ends every idle session the list showed, with the count on the control and transcript history kept. A tap freezes the displayed sessions, re-reads the host, and sends the signed `Action::EndSession` only for sessions still listed as one idle conversation; the host decides each end and nothing is forced. The app redraws the host's list read after the ends, or asks again, and reports a partial success or a broken link truthfully. A running turn, the warm draft process, an OpenCode route and a Codex row serving several sessions offer no end. |

### 5. Multiple hosts, workers, moves and memory

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P28 | Open another host from the host list, with each host keeping its own device pairing. Browser `#open-hosts`, `settings.js` `hosts()`; adding a host from a phone remains a desktop/CLI step in the browser flow. | native · 5 | `partial` - versioned pairing storage preserves separate host records during migration and recovery (#165). Opening and adding multiple hosts from the app remain open. |
| P29 | Copy selected provider keys or the Brave key to another paired host. `settings.js` `keyDestinations()`, `reviewTransfer()`, `ox-host-web/src/key_transfer.rs`. | native · 5 | `partial` - review the eligible destination and selected records in **Host settings** (#172). Sending keys and device authentication for the transfer remain open. |
| P30 | Start a worker: placement host, hardware needs, task, runtime, model, mode and permission; read worker results. `index.html` `#worker-sheet`, `#worker-results`, `app.js` worker handlers. | native · 5 | `partial` - an open mobile conversation shows the linked workers reported for its route and session (#168). A worker on the same paired host and project route can open its conversation (#207). Worker launch and remote worker results remain open. |
| P31 | Continue in another runtime or model with a handoff request. `index.html` `#handoff-form`, `app.js` `handoffRoutes()`. | native · 5 | `present` - **Continue in…** offers supported runtime routes and waits for the paired host to confirm the requested handoff (#169). |
| P32 | Move a session to another host after the current turn. `index.html` `#move-dialog`, `move-controls.js`. | native · 5 | `partial` - **Move destinations** shows the paired host’s linked destinations and route and grant eligibility (#179). While a turn is running, **Schedule move to …** requests a move after the turn, then shows the signed progress for that operation (#185). For an idle conversation, **Move to …** queues the reviewed destination immediately (#209). Cancel, status refresh, retries and receipt links remain open. |
| P33 | OX Memory: recent activity, manage project memory, and worker-link memory grants. `index.html` `#memory-activity`, `settings.js` `memory()`, `workerLinks()`. | native · 5 | `partial` - an open conversation shows recent memory activity from the paired host’s session projection (#167). **OX Memory** lists the current project’s stored entries (#173). A private project note can be saved from the project page (#205). Editing existing entries and worker-link grants remain open. |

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
| N1 | Approval and question push from a self-hosted host through an OX relay, tap-through to the right host and request, including a cold launch and a resolved or offline request. | `partial`. The OCI relay (#145) supplies APNs and FCM transport and ordered enrollment. The signed host sender (#161) emits an opaque approval reference, which the paired host checks against a live request (#133). The iPhone has enrollment controls (#143) and cold-start tap routing (#147). The opt-in Android Firebase adapter receives approval notices (#149) and captures the opaque reference from a notification launch intent (#156). The opt-in build manages the active host’s enrollment (#194). A signed lookup on the active Android pairing routes that captured reference to the exact live approval (#206). End-to-end delivery on signed physical devices remains open. | G6, G1, G2 |
| N2 | Notification actions that authenticate and approve or deny the exact pending request, from a locked phone. | `absent`. | G6 |
| N3 | Live view of running sessions on the lock screen (Live Activity on iPhone). | `partial`. The opt-in `OX_LIVE_ACTIVITY=1` simulator build has an explicit per-conversation, app-local preview driven by the replica's active turn and matching pending ask. Xcode CI builds and checks an unsigned arm64 iPhone archive containing the app and widget (#192). TestFlight delivery, push and physical-device behavior remain open. | G7 |
| N4 | Face ID or device passcode before terminal access and before copying keys to a host, as a setting. | `partial`. iPhone Host settings can require Face ID or passcode before terminal access (#119). Authentication for key transfer remains open. | G7 |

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
| G1 TestFlight processing and tester access | Apple accepted the [first signed upload](https://github.com/oxstack/ox/actions/runs/46200610122/job/141157286537) and [signed builds at `b230dd2`](https://github.com/oxstack/ox/actions/runs/46251627729/job/141316856954) and [`250f646`](https://github.com/oxstack/ox/actions/runs/46263120047/job/141349976319). The [rolling desktop prerelease](https://github.com/oxstack/ox/releases/tag/dev) also published at `705f7ff`. TestFlight processing, tester availability, and device installation remain open. |
| G2 A signed app that can receive push | The signing job can require `aps-environment=production` in the profile and signed app. The entitlement check and native registration on a physical iPhone remain open. |
| G3 Camera QR scanning | iPhone QR (#101) linked with xtool on Linux and passed the iOS 27 simulator launch check. The Android camera implementation (#124) scanned a synthetic invitation in the Android 15 emulator and returned to the pairing form. Physical camera permission, rotation, and live pairing remain open. |
| G4 A real iPhone: install, live host, end-to-end headless setup | `desktop/ox-mobile/Verification.txt` records device checks as pending and no working device installation. CI checks launch on the iOS 27 Simulator and an Android emulator. The iOS check now verifies Keychain access. [Simulator check for #113](https://github.com/oxstack/ox/actions/runs/46212337403/job/141188662187) |
| G5 A real Android device: keyboard, camera, notifications, distribution | CI builds and launches the Android APK. Main can publish an unsigned Android arm64 release artifact (#201). The Android API 36 emulator exercised keyboard typing and dismissal, and a fixture-signed ARM64 release passed signature and 16 KiB alignment checks. Distribution and keyboard, camera, and notifications on a physical Android device remain open. |
| G6 Approval push and tap-through | The [relay on main passed tests and the non-root OCI runtime check](https://github.com/oxstack/ox/actions/runs/46228148582). The signed host sender and both native enrollment controls have merged. Android notification taps can open the exact paired approval after a fresh signed lookup (#206). Verify relay deployment, production APNs and FCM credentials, delivery, and cold-start tap-through on devices. Include expired and resolved approvals and an offline host. |
| G7 Live Activity and biometric gate | The opt-in Live Activity preview follows the selected conversation and passed [iOS 27 simulator verification](https://github.com/oxstack/ox/actions/runs/46238610742). The [unsigned arm64 iPhone archive](https://github.com/oxstack/ox/actions/runs/46256378866/job/141325812265) contains the device widget. Verify signed installation, session status, and Face ID or passcode on a physical iPhone. |
| G8 Accessibility and input on both platforms | The UIKit editor passed simulator launch and input-layout checks for #100. The 320 × 640 API 36 emulator exercised the onscreen keyboard, appearance changes and the largest app text size. VoiceOver, TalkBack, iPhone Dynamic Type, dictation, selection, and hardware keyboard behavior remain open. |
| G9 A phone-only setup | ChatGPT and Claude Code sign-in, one custom provider with a static model, provider API-key entry, and paired-device management are available in the app. Run the end-to-end setup from a physical phone against a headless host. |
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
