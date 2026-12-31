# OX Mobile parity and PWA retirement

This checklist answers item 5 of [#95](https://github.com/oxstack/ox/issues/95):
for each capability the browser phone client provides today, either the native
client owns it and has a place in the headless-first order, or there is a
specific reason it stays elsewhere.

## Fleet, Evidence and routine steps

In the Desktop workbench header or the phone's conversation tools, open
**Run on…**. Select at least two host, route and model combinations. Enter
a prompt and choose **Fan out** or **Explore alternatives**.
Each worker starts from the same Git checkpoint, including eligible dirty
and untracked files. Checkpoint exclusions and paired checkout policy apply.
Inspect a candidate, send steering text, cancel it or open its local session.
Linked sessions remain accessible through the paired host.

Compare changed files, additions, deletions and evidence. **Apply winner**
saves a rewind checkpoint first. Cherry-picking limits the change to the
selected paths. If the checkout has changed since launch, the host reports a
conflict. Inspect the current work before deciding whether to rewind.
After an interrupted run, inspect workers before launching replacements.

**Evidence** separates host command exits from assistant claims. Project
actions, routine gates and supported command execution events contribute
facts. A changed Git tree marks older evidence stale on refresh. Claims
without a matching command remain unverified. Evidence is advisory and
never gates sends, pushes or application of a candidate. Commands and claims
first seen in history are stale. Outside a Git checkout the host compares
file metadata. By default the host keeps 512 facts per workspace and per
board, and 256 claims per board. Adjust `OX_EVIDENCE_MAX_FACTS` and
`OX_EVIDENCE_MAX_CLAIMS` on the host, or use 0 for unlimited retention.

Use `ox routine create` or `ox routine edit` with JSON or TOML on stdin.
For example, append these tables to a TOML routine definition.

```toml
[[steps]]
name = "build"
instructions = "Build the application and report the result."

[[steps]]
name = "review"
after = ["build"]
instructions = "Review the build result and identify remaining work."
```

The host runs steps sequentially in dependency order. Each step receives
the outputs of its declared dependencies. Names must be unique and cycles
are rejected. A step may override the primary route and access, select a
worker host or placement, and declare a gate command under the routine's
verified gate authority. Desktop and Mobile show the pipeline in Routines.

Hosts advertise `fleet`, `evidence_board` and `multi_stage_routines`
independently. Check for each capability before sending new requests.
Host defaults are 8 nodes per run (`OX_FLEET_MAX_NODES`), 64 retained runs
(`OX_FLEET_RUNS_MAX`) and 128 evidence records (`OX_EVIDENCE_BOARDS_MAX`).
Set the corresponding variable to 0 for unlimited capacity.

## Where the rows come from

Issue #95 reviews the handoff plan “OX Mobile to PWA retirement”
(2026-11-28, `spike/ios-gpui-89` at `1c3e0c2`). This checklist uses the
review decisions and the capabilities in the repository. The original
table was unavailable in the spike branch, issue threads and prerequisite
PRs. Map its rows here if the handoff becomes available.

- The browser phone client lived in `app/ox-host-web/assets` until the
  retirement removed the unserved files. Only the previous worker is preserved,
  as the offline upgrade test fixture.
- The native client and its shared transport are wired through
  `app/ox-mobile`.

The gates below track device verification and release evidence.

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

## Guided review and side chat

Open **Changes & plan**, select a turn, uncommitted changes, branch, worker
result or checkpoint, then choose **Guide me**. Desktop shows the tour above
the patch. Mobile opens a sheet. **Prev** and **Next** move between steps.
**Jump to hunk** opens the file at the relevant patch. When the host reports a
different snapshot, **Stale** means the explanation describes an earlier
version. **Refresh tour** asks the selected model for a new tour.

Choose **Ask in side chat** on a message, hunk or guide step. Desktop also
offers **Side chat** in the session tools. The thread model is the default.
Selecting another route sends the anchor, recent parent context and side
conversation to that account. The parent transcript stays unchanged.
**Bring answer back** adds a removable source chip to the draft. Review it
before sending. **Clear** removes the side history and keeps the anchor.
**Close** discards the side chat. Neither action removes chips already added.

The owning host advertises `review_guide` and `side_chat` independently.
Both use protocol 13 with the existing minimum of 12. Codex and Claude use
isolated tool-free turns. Codex needs an explicit model, a saved start model
or an API alias. OpenCode uses a temporary profile with every tool denied.
Oxa sends a text-only request to its configured API alias. Antigravity runs
in strict print mode with a separate server. These turns have no OX worker
gateway. A target route must support the parent’s sensitivity level. A harness may retain its own
account activity. OX keeps results in private `review-guides-v1.json` and
`side-chats-v1.json` files outside the conversation catalog.

The following host environment variables accept `0` for unlimited. Existing
Git viewer and transport bounds still apply.

| Variable | Default | Purpose |
| --- | ---: | --- |
| `OX_REVIEW_GUIDE_DIFF_BYTES` | 131072 | Patch input to the model |
| `OX_REVIEW_GUIDE_STEPS` | 32 | Steps per tour |
| `OX_REVIEW_GUIDE_PARSE_ATTEMPTS` | 16 | Candidate JSON starts |
| `OX_REVIEW_GUIDE_OUTPUT_BYTES` | 524288 | Guide parser input |
| `OX_REVIEW_OUTPUT_BYTES` | 524288 | Native result size |
| `OX_SIDE_CHAT_CONTEXT_BYTES` | 16384 | Recent parent excerpt |
| `OX_SIDE_CHAT_ANCHOR_BYTES` | 16384 | Selected excerpt |
| `OX_SIDE_CHAT_MESSAGE_BYTES` | 32768 | Bytes per question or reply |
| `OX_SIDE_CHAT_MESSAGES` | 40 | Messages per conversation |
| `OX_SIDE_CHAT_SESSIONS` | 64 | Retained side chats |
| `OX_REVIEW_GUIDE_SESSIONS` | 64 | Retained guides |
| `OX_REVIEW_TIMEOUT_SECS` | 180 | Inference time per guide or question |

## Checkpoints and the mobile outbox

In Desktop or Mobile turn review, open **Checkpoint** to inspect the working
tree against the files before a completed turn. Use **Older** or **Newer** to
select another available turn. **Fork into worktree** creates a branch under
`ox/` in a separate checkout under `.worktrees/`. **Conversation only**
continues in a new thread in the existing checkout. **Conversation + restore
files** also restores the changed paths after saving a safety checkpoint.
The original conversation, Git branch and staging area stay in place.
Select **Pre-rewind safety** in the source thread to inspect the saved files
or choose **Restore files** to recover them without forking the conversation.
OX reports the safety ref and attempts to roll back a partial file restore.

Shared restore can overwrite another session's edits. If the host reports
another live session in that checkout, confirm the individual restore or
enable **Settings → Workspace → Allow rewind in shared checkouts** on the
client. This preference defaults to off.

The owning host advertises `turn_checkpoints` for sessions with saved turns.
Git repositories need a committed HEAD and an open project at the repository
root. Snapshots respect Git ignores and skip linked worktrees. A protected
path, changed symlink, unsupported file type or Git timeout can leave a turn
without a checkpoint. By default the host captures up to 8 MiB per dirty file
and 32 MiB total. Set `OX_CHECKPOINT_MAX_FILE_BYTES` and
`OX_CHECKPOINT_MAX_TOTAL_BYTES` in the host environment before starting OX
to change these budgets for turn snapshots, inspection and pre-rewind safety
copies. Set either to `0` to disable that limit. Larger captures can consume
more disk space in the Git object store.

The host keeps
32 entries per session including safety copies, using hidden Git refs under
`refs/ox/checkpoints/` and a separate `turn-checkpoints-v1.json` per session.
Codex can fork at the turn boundary or roll back a fork when its protocol
supports that operation. Worktree launches and clients without a native
boundary operation use the session handoff history before the chosen turn.
This includes Claude Code when only whole-session fork is available,
Antigravity, OpenCode and Oxa. The handoff starts a new agent turn and can
consume usage.

Mobile saves submissions and queued follow-ups with their context chips and
attachments in app-private pairing storage before dispatch. A separate
versioned outbox references binary files by SHA-256, so a previous release
can rewrite its eight unconfirmed sends without changing pending messages.
Attachments can total 24 MiB per message. If storage fails, offline sends
stay in the composer. Online sends still go through with a warning that
recovery may be unavailable. Editing a draft leaves queued follow-ups intact. With
`outbox_dedupe` on the connection and owner, a reconnect in the same host
epoch can replay a pending send using its original request ID. The host
checks the action receipt before dispatch. **Cancel retry** stops a pending
offline retry. It cannot retract a message already delivered. If the host
epoch changes or the owner lacks deduplication, check the thread and queue
for the message first. **Delivery uncertain** offers a manual retry or
**Dismiss** to keep the draft editable. If the host rejects a replay after
you change the draft, the outbox shows the error and keeps the original
follow-up, context and attachments. Use **Retry queue** when a turn is running
or **Dismiss** to remove the saved follow-up.

## Execution planner, Mission Control, memory freshness and portable tasks

Before sending a prompt on Desktop or Mobile, choose **Plan run…** to open the
optional **Execution Planner** (`execution_planner` capability on protocol 13,
minimum 12). The host builds a read-only `ExecutionPlan` uniting currently
available routes (keeping any unavailable historical session route solely as
the billing-comparison baseline), remaining subscription quota windows, paired
host hardware and load, and `ox-memory` `RoutingPolicy` rules into selectable
presets (**Current subscription**, **Fast API**, **Economical**, **Parallel
fleet**, and **Local private**). Direct **Send** never waits on or requires the
planner. Any preset that changes billing or provider from the active route
displays a **Billing change** badge, is never pre-selected silently, and
updates the composer target route only after an explicit selection and **Apply
plan** (never auto-sending). Selecting a remote **Parallel fleet** preset on an
active thread opens **Continue elsewhere…** preflight; selecting it on an
unstarted draft keeps the draft saved and surfaces an actionable status banner
with a 1-tap **Switch to \<host\>** (or **Open Hosts**) action. **Local
private** recommends only routes whose resolved provider endpoint is verified
as a local loopback or Unix-socket endpoint and that satisfy the `LocalOnly`
sensitivity ceiling (never cloud subscription accounts, remote HTTPS endpoints,
or Google Antigravity).

On OX Mobile Home, toggle **Mission Control** (or **Settings → WORKSPACE →
Mission Control on Home**, saved locally on the device) for a decision-first
overview header (`N working · M need you · K ready for review`) built on OX's
shared lead-and-worker session-family tree across live and saved sessions. Lead
cards preserve lead identity and offer expandable worker disclosures for nested
OX workers, native subagents, and automated reviews, while unresolved or
linked-host workers group separately under **Other workers**. Actionable
**Needs you** cards cover approvals, typed pending questions, quota-reset
auto-resume, and active host terminals (with waiting workers directly reachable
when their lead is collapsed and nested when their waiting lead is expanded);
**Ready for review** cards display projected turn diff stats, screenshot pills,
and 1-tap **Open session** and **Turn review** actions that preserve the
requested Turn Review destination across conversation loading and paired-host
navigation; and **Working** cards keep leads live whenever any subordinate
worker is running. When multiple sessions or workers are active across hosts,
the opt-in iPhone Live Activity delivers additive optional fleet counts
(`working_count`, `needs_you_count`, `ready_count`, `headline`) through both
the registered paired-host activity path and local updates whenever aggregate
fleet counts change, while remaining backward compatible with single-session
snapshots.

Saved `ox-memory` entries support optional evidence provenance (`source_run`,
`verified_at`, `verified_host`, `applies_to_capability`, `stale_reason`,
`stale_since`), replicated across `memory_sync` and preserved across same-host
rolling upgrades (`LocalOnly` entries, tombstones, provenance, and unknown
fields included) as well as same-ID edits from older peers (using explicit
`cleared_provenance` tombstones rather than field omission). Entries are
flagged **Stale** when their required host capability is missing on the host or
when optional `OX_MEMORY_STALE_DAYS` is set to a positive day limit (`0` by
default, leaving age-based expiry off unless configured). Stale cards on
Desktop and Mobile (`memory_freshness`) offer **Reverify**, **Update**,
**Keep**, and **Forget**, with inline capability validation on Mobile memory
forms and automatic Portable Task preflight invalidation after lifecycle
mutations.

From a Desktop thread header/menu or Mobile conversation **Tools**, choose
**Continue elsewhere…** (`portable_task`) to inspect a versioned
`PortableTaskBundle` (`portable-task-v1.json` sidecar, capped at 8 MiB by
default via `OX_MAX_PORTABLE_SIDECAR_BYTES`, or `0` for unlimited): objective
and handoff excerpt, composer context chips and transferable native-thread
queued prompts, bounded `O_NOFOLLOW` working-tree snapshot with explicit Git
`head_commit` OID and checkpoint reference, linked worker and verification
summaries, and sensitivity-filtered `ox-memory` notes (`LocalOnly` entries are
withheld from cross-host and exported bundles). Preflight readiness is bound
strictly to `(thread, destination_host, route)` and verifies established
session-move eligibility (`supports_session_moves`, project grant, and exact
compatible route), capability-aware queue transfer (blocking queued follow-ups
that are in flight, carry attachments, or target a legacy peer without
`portable_task_v1`), independent `may_sync_memory` link permissions (permitting
the session move without memories and surfacing the omission in preflight and
receipts when memory sharing is off), and probed host capabilities (reporting
missing capability evidence as unverified rather than inferred from OS) before
enabling **Continue on \<host\>** or destination export. Capable peers
negotiate `portable_task_v1` (and `portable_task_memory_v1` when
`may_sync_memory` is granted) on `move-reserve`, fence source queue dispatch
until commit (clearing on commit or restoring on abort), stream and verify the
portable sidecar alongside the move archive, and checkpoint idempotent memory
(using original LWW revisions and deterministic remapped IDs across distinct
target projects) and queue ingestion on activation, while older peers fall back
cleanly to the 3-file legacy session move with explicit status.

## The table

### 1. Getting started without a desktop

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P1 | Pair a host by QR, invitation link, 12-character code, or a five-minute pairing window. `index.html` `#pair`, `pair-camera.js`, `settings.js` `remote()`. | native · 1 | `partial` - the pair screen accepts a host address, an invitation link, or a code, and **Paste invitation** pairs from the clipboard. iPhone and Android scan invitation QR codes (#101, #124). An unreachable host shows connection and host-start guidance (#160). A host paired through Tailscale shows the re-pair helper and a Remove button. Android has opt-in native accessible pairing controls (#142). |
| P2 | Pair a headless host: `ox host pair` prints a QR, an invitation URL and a code; `pending`/`approve` accept from the terminal. `app/ox-host/src/pairing.rs`. | native · 1 | `partial` - paste the invitation or scan the printed QR code on iPhone or Android (#101, #124). `ox host pair --window` needs no code. The operator can review and approve headless pairing requests at the host CLI. |
| P3 | Sign in to ChatGPT/Codex, Claude Code and Antigravity on the host. `settings.js` `accounts()`. | native · 1 | `present` - **Host settings** offers reviewed ChatGPT device-code sign-in (#110), Claude Code sign-in (#120), and Antigravity sign-in (#188). Antigravity opens the complete OAuth URL reported by the host. The host reports ChatGPT and Claude account status. A host with `keep_login` keeps a sign-in for ten minutes while the phone is in the browser, and the app attaches to it again. How long iOS and Android keep the socket has not been measured on a device. |
| P4 | Add a provider endpoint, static models and capability overrides. `settings.js` `providers()`. | native · 1 | `partial`. **Host settings → Providers** adds a custom endpoint with a static model and leaves discovery off. Compatible signed host presets prefill the draft (#246). **Add static model** adds another model to a saved provider (#229). The display name and context window can be edited (#211). A saved provider’s visible endpoint can be changed through the same signed registry edit, with a warning before saving the new destination. **Test connection** contacts the saved endpoint at the displayed registry revision (#225, #292). Hosts distinguish unset input types from private and custom values (#241). Static models can choose provider default, text only, or text and images on compatible hosts (#250). A saved static model can set ordered reasoning levels or clear them to the provider default on a host that advertises the lossless projection. **Advanced settings** edits the maximum output tokens and controls for the stored Chat Completions or Anthropic Messages protocol. **Model catalog** displays the saved endpoint for review before an explicit discovery request (#278, #285), filters the reported IDs and opens the model form for the one you tap. **Add API key** on a provider opens the prompt for its key. The phone can remove one saved static model (#276) or a saved provider and its static models (#281). The combined flow passed in an Android emulator. Physical-device verification remains open. |
| P5 | Add, rotate and remove API keys, and see whether one is configured. `settings.js` `credentials()`. | native · 1 | `partial` - **Provider API keys** shows which supported provider keys are configured and accepts a new value in a masked native prompt (#104). The phone can remove a saved host key after confirmation (#158). Environment-provided credentials are managed on the host. |
| P6 | Set the Brave Search key. `settings.js` `search()`. | native · 1 | `present` - **Host settings → Brave Search** shows whether the key is configured and sets or rotates it through a masked prompt (#155). |
| P7 | Choose a project, browse host folders, create a project, then pick a runtime route. `index.html` `#create` and `#folder-picker`, `app.js` `browseFolder()`, `project_picker.rs`. | native · 1 | `present` - on a host that stores projects (`projects` capability), **Home** lists the host's defined projects, pinned first, with each project's aggregated session state, and the recent threads in folders no project owns (`mobile/projects_view.rs`, `defined_projects.rs`). **New project** takes a name, an optional repository and folders from the host folder browser; **New thread** opens a new conversation in a scratch folder the host makes (`scratch_threads`), on the host's default route for new threads (`new_thread_route`, set from **Settings → New threads** or the route picker) or the route used last, else it asks; **New thread with…** asks first, both in the shared harness-first route selector (`mobile/route_selector.rs`), which marks the host default and can save the picked route as the default; a draft's header route button moves it to another harness and provider in the same folder (`new_thread_route.rs`). On hosts advertising `project_actions`, the Project Hub exposes 1-tap repository `[actions.<name>]` tasks and an inline SHA-256 script approval sheet for `[worktrees]` `setup`/`cleanup` hooks, with the machine-wide override under **Settings → HOST & FLEET → Trust repository worktree hooks**. Project settings rename, set or clear the repository, add or remove folders, pin, delete and edit worker rules, sent as signed settings requests (`edit_project`) that ox-host-web forwards to the host's `EditProject`, with the projects revision last seen. A host without `projects` gets the earlier folder list. Folders are browsed through the signed `browse_folders` settings request. On a host that lists `create_folder`, **New folder** makes one subfolder of the folder shown through the signed `create_folder` request and opens it, so a project can start in a folder that did not exist; OX Desktop's host folder picker offers the same, and both hide it on an older host. Choosing one opens it through `choose_project` after the host's directory and route checks. |
| P8 | Start a new conversation on a route. `index.html` `#create`. | native · 1 | `present` - New conversation in `sessions_screen`, then the shared composer. |
| P9 | Install the client. `index.html` `#pair-install`, `settings.js` `phone()`, `.github/workflows/mobile.yml`. | native · 1 | `partial`. The iPhone beta is available on TestFlight. An upload-signed Android bundle is ready for Google Play internal testing. See G1 and G5. |

### 2. Daily sessions

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P10 | See live sessions across projects, search, filter and sort. `app.js` `catalog()`, `#find-sessions`, `#catalog-view`, `#filters`. | native · 2 | `present`. The **Activity** tab searches titles, projects, and (on hosts advertising `transcript_search`) full-text indexed transcripts with highlighted snippets and runtime badges, opening each selected session on its exact route (#157). It can show All, Running, or Needs you and sort by Recent or Title (#193). |
| P11 | Resume a thread and render the transcript: Markdown, code, grouped tool calls, file-change summaries, older pages. `app.js` `conversation()`, `transcript()`, `older`. | native · 2 | `present`. Resumed conversations render Markdown replies, code, planning and older pages. Consecutive tool calls collapse behind a count with running and failure indicators. Find can open a matching tool inside a group (#439). File changes retain their path summaries and expand to show the existing patch. Physical screen-reader verification remains open. |
| P12 | Send a prompt, steer a running turn, stop it. `app.js` composer and `#stop`. | native · 2 | `present` - Send/Steer and Stop dispatch through the shared `Store` (`conversation()`, `submit()`). |
| P13 | Answer approvals and questions, including secret questions and option lists. `app.js` `askCard()`, `showAsks()`. | native · 2 | `present` - the first ask for the open thread is rendered with decisions, question fields, choices with their descriptions, and masked `request_ox_secret` cards that write owner-only `0600` temporary files on the host without exposing secret values to model context (`approval()`, `question_fields`, `secret_approval_sheet()`). A file-change approval shows the changed lines when the host sent them. When the paired host lists pending conversations, Home offers a shortcut to Activity filtered to sessions that need you. |
| P14 | Keep a draft over a reconnect and an app restart. `app.js` draft records in local storage, `restoreHostDrafts()`. | native · 2 | `present`. App-private storage restores unsent drafts after reconnect and relaunch (#127). Switching hosts keeps drafts separate by pairing, credential, project, and route (#170). |
| P15 | Composer extras: slash-command suggestions, `@` file mentions, image attachments, model picker, Enter behaviour. `index.html` composer, `composer-tools.js`, `app.js` `commandSuggestions()`. | native · 2 | `present`. The iPhone uses a UIKit editor (#100), and Android keeps its editor visible above the keyboard on API 36 (#150). The iPhone attachment menu offers Photos and Files. Android uses its system document picker. Files accepts PDFs and other file types on compatible paired hosts, and PNG image previews offer a one-tap **Attach screenshot** action that stages a validated PNG chip in the active composer without auto-sending. Codex and image-capable Antigravity sessions receive screenshots as image inputs. A draft can carry up to ten attachments totaling 24 MiB. Slash-command suggestions (#125), project-file mentions (#189), compatible model selection (#204), and a stored Hardware Enter key choice (#203) are native. Physical input and picker verification remain open. |
| P16 | Session settings: permission mode including YOLO, model, native command, token usage and account limits. `index.html` `#session-settings`, `controls.js`. | native · 2 | `partial` - the new-conversation and session permission pickers show the runtime modes the paired host allows (#130). **Usage** shows the open conversation’s available token, context and account-limit data (#190). Conversations also render live `watch_ox_pr` status cards (**Investigate** / **Stop watching**), 1-tap **Resume when limit resets** quota auto-resume cards (`quota_resume`), and opt-in **Compact before cache expires** prompt-cache TTL cards controlled under **Settings → ACCOUNTS & MODELS → Prompt-cache TTL compaction**. The Model screen selects the conversation’s route model (#204), and before the first message the model the new conversation’s first turn runs on; the host remembers that choice per harness for the next new conversation ([Choose the model before the first message](configuration.md#choose-the-model-before-the-first-message)). The composer shows and runs commands supported by the current session. Commands that need the stock runtime can be entered in the session terminal when that terminal is available. In a Codex conversation, it also shows the active model’s host-advertised reasoning effort and speed in the host’s order, with the confirmed choice marked. **Session details** shows the exact session’s reported runtime, model, route, permissions, and available usage details (#282). |
| P17 | Thread actions: rename, fork, archive, find in transcript, expand details. `index.html` `#thread-actions`, `app.js`. | native · 2 | `partial` - **Actions** in a conversation shows the host’s rename, fork and archive options with any reason the host cannot perform them (#115). **Find in conversation** searches the loaded transcript and can request earlier pages (#208). **Session details** shows the active conversation’s reported settings and usage (#282). |
| P18 | Review changed files and the selected turn's diff. `app.js` `#review-pane`, `#review-content`, `fileChanges()`. | native · 2 | `present`. Conversation Tools → Changes & plan opens the latest loaded turn with edits or a plan, and on hosts advertising `git_diff_scopes` switches across `Turn`, `Uncommitted`, `Branch`, and `Workers` scopes with syntax-highlighted diffs and multi-hunk inline review notes. Mobile renders diffs in a single-column unified layout sized for phone viewports (whereas OX Desktop offers both Unified and Split side-by-side diff layouts). A signed transcript patch expands inline or opens its own turn directly. Both show bounded monospace pages and scroll long lines horizontally (#223). **Copy patch page** copies the visible page and preserves split fragments (#197). Turn review can select and copy one line (#283). Physical touch verification remains open. |
| P19 | Session alerts with per-event preferences and tap-through to the thread: approvals, questions, finished turns, goals, failures. `settings.js` `notificationPreferences()`, `app.js` `registerNotifications()`, `sw.js` `push` and `notificationclick`. | native · 2 | `partial`. iPhone and opt-in Android Firebase builds support approval alert enrollment and a signed lookup on the selected host when tapped (#143, #147, #194, #206). Alert preferences are stored per pairing (#210). The host and relay can send an optional opaque pairing hint (#231, #233). Both clients bind taps to saved pairings (#236) and can open another saved host that has approval alerts enabled after a fresh signed lookup (#239). A tap opens the exact pending approval or question when several requests share one conversation (#288). The hosted APNs worker also supports finished, failed, and goal alerts using saved device preferences. Those alerts open OX Mobile (#308). A finished, failed, or goal alert can open its conversation on iPhone when the host sends a routable reference. The phone uses the signed lookup from #317 and checks the exact route and thread before opening it. Older alerts open OX Mobile. Verify delivery and cold tap-through on physical devices. See N1–N2 and G6. |
| P20 | This phone's appearance and input: theme, text size, Enter key, motion. `settings.js` `behaviorForm(true)`. | native · 2 | `partial`. System, Light and Dark appearance and text size settings are available before pairing and in Host settings. **System** text size uses Android's current font scaling (#234). The iPhone composer uses the same choice, and UIKit Dynamic Type for **Default**. The Hardware Enter key choice sets new line or send and is saved on this phone (#203). Arcade respects iPhone Reduce Motion (#253) and Android Remove animations (#270). A **Reduce motion** choice is saved on this phone, defaults to the system setting and can only reduce motion; a reduced system setting still wins. |

### 3. Terminal

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P21 | Host terminal, project terminal and session terminal, with a key bar, masked password input and per-device access. `index.html` `#operator-panel`, `operator.js`, `settings.js` device cards. | native · 3 | `present`. **Host terminal** in Host settings opens a reviewed shell in the host home folder. **Project terminal** on Sessions opens it in the selected project (#261). Both require the phone’s existing terminal grant (#117). The terminal key bar sends Ctrl+D, Tab, Escape and arrow keys without submitting the typed command. Input is masked when the host terminal disables echo. Host settings can require Face ID or passcode on iPhone (#119) and device lock on Android (#379) before opening a terminal. An idle Codex or Claude conversation offers a reviewed terminal for its exact session (#200). Physical-device terminal checks remain open. |
| P22 | Grant or revoke terminal access for one paired device. `ox host terminal <device> on / off`; browser shows the grant in Remote access. | host-only · 4 | Paired devices shows terminal access. The host CLI changes the grant through the same-user administration socket, keeping shell grants under the host operator's control. |

### 4. Host care

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P23 | Paired-device list, pending pairing requests, accept/decline, revoke, pairing invitations and windows, host mode policy. `settings.js` `remote()`, `hostModePolicy()`. | native · 4 | `partial`. Paired devices lists devices, identifies this phone, revokes another device, and accepts or declines pending requests (#103). It opens and closes a short code-free pairing window on the current host (#214). **Host mode** exposes the same six choices as the web and verifies the displayed value before saving (#198). Paired devices can issue a one-time device invitation (#252). A code for **Another OX host** lets that host start workers, run commands, or both; **Run commands** needs this phone's terminal access. **Worker links** shows each incoming link's command grant and turns it on or off beside **Allow worker launches**. Desktop has the same two controls. The phone screens were not compiled or run when this was added; the request and grant logic they use is unit-tested. |
| P24 | Host updates: Automatic, Download only, Manual; Stable or Dev. `settings.js` `hostUpdates()`, `remote_settings.rs` `HostUpdate`. | native · 4 | `present`. #121 lists the host's update status and installed version. On an installation managed by the OX installer, select a mode and release channel, or schedule and cancel an update. |
| P25 | Host status and diagnosis. Browser shows remote-access state; `ox host doctor` is CLI/desktop only. | native · 4 | `partial` - **Host settings → Host connection** checks reachability over the paired link and shows the path in use (direct or which relay), its round trip, the host name, build, protocol version, worker count when reported, and the host's relay choice. The Hosts tab shows the same path and round trip on each host card. Detailed checks remain `host-only` in `ox host doctor`. |
| P26 | Host name, placement labels, registered projects and starting mode policy. CLI `name`, `labels`, `project`, `policy`; browser exposes mode policy and worker links. | native · 4 | `present`. Host details edits the display name and placement labels (#174). Projects are defined, edited, pinned and deleted from Home and the project screen, including the project's worker rules when the host offers `project_worker_rules` (see P7). **Agents & sessions** includes the signed, revision-checked starting mode (#198). |
| P27 | Running processes, end one session, end all idle sessions. `index.html` `#running`, `app.js` `drawRunning()`, `endProcesses()`. | native · 4 | `partial` - the host's process list is drawn (`running.rs` `screen`). **End** ends one idle session and **End N idle sessions** ends every idle session the list showed, with the count on the control and transcript history kept. A tap freezes the displayed sessions, re-reads the host, and sends the signed `Action::EndSession` only for sessions still listed as one idle conversation; the host decides each end and nothing is forced. The app redraws the host's list read after the ends, or asks again, and reports a partial success or a broken link truthfully. A running turn, the warm draft process and a Codex row serving several sessions offer no end. An OpenCode route lists each live session, and ending the last one closes the route. |

### 5. Multiple hosts, workers, moves and memory

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P28 | Open another host from the host list, with each host keeping its own device pairing. Browser `#open-hosts`, `settings.js` `hosts()`; adding a host from a phone remains a desktop/CLI step in the browser flow. | native · 5 | `present`. Paired hosts opens, adds and removes individual saved hosts (#170). The app stores independent device credentials and restores the selected host on launch. A locally invalid active credential offers recovery for its own pairing (#230). Physical tests with two paired hosts remain open. |
| P29 | Copy selected provider keys or the Brave key to another paired host. `settings.js` `keyDestinations()`, `reviewTransfer()`, `ox-host-web/src/key_transfer.rs`. | native · 5 | `present`. Pair a destination from its invitation in **Send API keys**, then review the eligible destination and selected key records. The hosts exchange the key values directly over their authenticated link (#215). The app can require Face ID or passcode on iPhone and device lock on Android before the transfer (#379). Physical-device verification remains open. |
| P30 | Start a worker: placement host, hardware needs, task, runtime, model, mode and permission; read worker results. `index.html` `#worker-sheet`, `#worker-results`, `app.js` worker handlers. | native · 5 | `partial`. A conversation shows linked workers for its exact route and session (#168) and can open a same-host worker conversation (#207). Start worker sends a reviewed local launch for the current project (#212). **Check linked hosts** reviews the current signed host and route inventory before an explicit launch with Read access (#237). Linked-only routes can launch on eligible linked hosts (#243). The launch checks the exact host and CPU, memory, GPU and OS requirements (#247, #251). The phone can open a linked worker on its already-paired destination after checking the current signed roster and exact conversation route (#245). Physical-device verification remains open. |
| P31 | Continue in another runtime or model with a handoff request. `index.html` `#handoff-form`, `app.js` `handoffRoutes()`. | native · 5 | `present` - **Continue in…** offers supported runtime routes and waits for the paired host to confirm the requested handoff (#169). |
| P32 | Move a session to another host after the current turn. `index.html` `#move-dialog`, `move-controls.js`. | native · 5 | `partial`. Move destinations reads linked destination, route and grant eligibility (#179), and **Continue elsewhere…** (`portable_task`) runs destination capability preflight over a versioned `PortableTaskBundle` (objective, context chips, queued prompts, `O_NOFOLLOW` dirty working-tree snapshot, linked workers, and sensitivity-filtered memories) or exports the bundle JSON. Move can run after the current turn (#185) or immediately when idle (#209). The app shows the signed operation state and offers Check, Cancel or Retry when available (#216). A verified receipt can open the moved conversation on an already paired destination (#226). A physical-device move remains open. |
| P33 | OX Memory: recent activity, manage project memory, and worker-link memory grants. `index.html` `#memory-activity`, `settings.js` `memory()`, `workerLinks()`. | native · 5 | `partial`. A conversation shows recent memory activity from the paired host (#167). **OX Memory** lists the project's saved entries (#173), and the project page saves a private note (#205), including optional host capability provenance (`applies_to_capability`) and stale-entry lifecycle controls (**Reverify**, **Update**, **Keep**, **Forget**). **Worker links** shows the linked hosts and their memory grants (#227). The phone reviews and changes memory-sharing permission for one link (#232). Disabling sharing stops future authorization for that link. The phone can edit a saved private project note. It checks the host version and preserves the draft for review when the host changed the note (#259, #260). |

### 6. Advanced configuration

| # | Capability, and where the browser does it | Decision | Native today |
| --- | --- | --- | --- |
| P34 | Edit providers and static models, star and reorder models, edit the legacy Codex provider. `settings.js` `providers()`, `favorites()`, `legacy()`. | native · 6 | `partial`. Providers edits the display name and context window of a saved static model (#211), its visible alias, its ordered reasoning levels, and the safe visible legacy Codex fields (#221). Clearing a custom alias restores the default provider/model alias, and clearing reasoning levels restores the provider default. Starred models supports search and reorder with a signed revision check (#217). See P4 for the remaining provider controls. |
| P35 | Edit the advanced configuration documents (`codeox.toml`, registry, favourites) as text. `settings.js` `advanced()`. | native · 6 | `present`. Host settings → Advanced configuration reads the host's sanitized documents and saves changes against the exact document and revision (#222). A conflict requires a fresh review. Live editing against a production host remains unverified. |
| P36 | Desktop appearance, text size and weather. `settings.js` `behaviorForm(false)`, `ox-host-web/src/weather.rs`. | `desktop-only` | Belongs to the desktop window. A headless host has no window to configure. |
| P37 | Home Screen install prompt, web manifest and service-worker shell cache. `index.html` `#pair-install`, `manifest.json`, `sw.js`. | `retired` | The native app installs as an app and keeps its device key in the iOS keychain or Android app-private storage (`credentials.rs`). No web-shell replacement is needed. |

## What the browser cannot do, and the native client must

Issue #95 tracks these native capabilities and their production verification.

| # | Capability | Native today | Gate |
| --- | --- | --- | --- |
| N1 | Approval and question push from a self-hosted host through an OX relay, tap-through to the right host and request, including a cold launch and a resolved or offline request. | `partial`. The OCI relay (#145) supplies APNs and FCM transport and ordered enrollment. The signed host sender (#161) emits an opaque approval reference, which the paired host checks against a live request (#133). The iPhone has enrollment controls (#143) and cold-start tap routing (#147). The opt-in Android Firebase adapter receives approval notices (#149) and captures the opaque reference from a notification launch intent (#156). The opt-in build manages the active host’s enrollment (#194). A fresh signed lookup routes taps to the exact live approval or question on an already paired host with alerts enabled (#206, #236, #239, #288). An Android API 36 fixture opened a later question from a cold intent, waited for an explicit answer, and rejected replay without a second action. End-to-end delivery on signed physical devices remains open. | G6, G1, G2 |
| N2 | Notification actions that authenticate and approve or deny the exact pending request, from a locked phone. | `partial`. The Android integration test used signed enrollment with the loopback relay and the Firebase adapter's rendered action payload. A locked notification required the emulator PIN. A wrong PIN sent no action, the correct PIN sent one exact denial, and an authenticated replay sent no second action. Physical-device delivery and verification remain open. [Paired button rehearsal](https://github.com/oxstack/ox/pull/425#issuecomment-7391891383) | G6 |
| N3 | Live view of running sessions on the lock screen (Live Activity on iPhone). | `partial`. The opt-in widget follows the selected conversation and supports additive optional fleet summary counts (`working_count`, `needs_you_count`, `ready_count`, `headline`) when multiple sessions or workers are active across hosts. The host sends phase updates for the exact opted-in turn while iOS suspends OX and ends the activity when that turn completes (#448, #449). Signed widget installation and lock-screen verification remain open. | G7 |
| N4 | Optional device-owner authentication before terminal access and before copying keys to a host. | `present`. iPhone offers Face ID or passcode for terminal access (#119) and reviewed provider-key transfer (#215). Android offers device lock for both (#379). Verify the available authentication methods on physical devices. | G7 |

## Stays elsewhere, with the reason

| Capability | Where it stays | Reason |
| --- | --- | --- |
| Bootstrap, stop, restart, purge and diagnose a host that is down. | Host CLI and OS service (`ox host install`, `status`, `doctor`, `restart`, `stop`, `uninstall --purge`). | A phone or desktop can enable or disable login startup on a running host under **Settings → HOST & FLEET** (`Background host`), while bootstrapping or repairing a host that is down or purging host state stays on the CLI. |
| The shell process and the stock client's own `/terminal` menu. | Host PTY and stock CLI. | The phone shows the host's terminal; it must not run a local shell or ship `ox-pty`. |
| Desktop window workspace: resizable panes, command palette, menu bar, window restoration, multi-window. | OX Desktop. | The phone has its own touch layout and a single conversation view. |
| Desktop appearance, weather and window preferences. | OX Desktop. | A headless host has no desktop window. |
| PWA install prompt, manifest cache and service-worker shell. | Removed with the PWA. | The native app is the installed client. |

## Production verification

The table above describes what the code provides. The gates below record test
and release evidence and the checks still open.

| Gate | Evidence and remaining checks |
| --- | --- |
| G1 TestFlight processing and tester access | App Store Connect reported `VALID` and `IN_BETA_TESTING` for signed build 2585.1 from main at `63fcc74`. The delivery record covers that source commit. On 2026-12-03, an iPhone tester reported regular use and confirmed that tapping notifications consistently opened OX Mobile. The installed build number is unverified. [TestFlight 2585.1](https://github.com/oxstack/ox/actions/runs/47412289229) · [Delivery record](https://github.com/oxstack/ox/actions/runs/47412606059) |
| G2 A signed app that can receive push | The 2585.1 signing job verified `aps-environment=production` in the provisioning profile and signed app before upload. G6 tracks opening the exact request from a locked device and a cold launch. [2585.1 signing log](https://github.com/oxstack/ox/actions/runs/47398628514/job/145314385530) |
| G3 Camera QR scanning | The iPhone scanner linked with xtool on Linux and passed the iOS simulator launch check (#101). Camera2 scanned a headless invitation in an Android 15 emulator. Pairing by host key paired the Android app to a headless host in an Android 16 emulator. See the Android headless rehearsal below. Physical camera permission, rotation and live pairing on a physical phone remain open. |
| G4 A real iPhone: install, live host, end-to-end headless setup | The iOS 27 simulator verifies launch and Keychain access. A crash report for TestFlight 1689.1 identified a stack overflow in Settings. GPUI's `stacker` feature now moves deep layout, prepaint and paint onto heap stack segments, so nesting depth no longer depends on the 1,008 KiB main-thread stack. OX Mobile guarantees each protected call 2 MiB, about 1,100 levels of Taffy layout, because Taffy lays out a whole subtree inside one call. The simulator runs every screen at 512 KiB, half the device stack, and a 1,000-level `--stack-stress` tree must draw. Without `stacker` that tree crashed at 256 KiB and at 512 KiB while every real screen passed. Retest the current pilot build on the affected iPhone. End-to-end setup from a physical iPhone against a headless host remains open. [Crash and first fix](https://github.com/oxstack/ox/pull/299) · [stacker and the 2x margin test](https://github.com/oxstack/ox/pull/339) · [Main simulator run](https://github.com/oxstack/ox/actions/runs/46467580066/job/142049971553) |
| G5 A real Android device: keyboard, camera, notifications, distribution | Android 16 emulator runs cover typing, keyboard dismissal, camera pairing, app restart and 16 KiB ARM64 packages. The standard upload-signed bundle for 2584.1 passed bundle validation and upgraded in place from 2553.1 on an Android 16 emulator. Google Play internal-track installation and push delivery on a physical Android device remain open. See the Android internal-testing evidence below. |
| G6 Approval push and tap-through | The self-operated relay passed tests and the non-root OCI runtime check. The hosted APNs pilot worker deployed from main at `224002d` and received Apple's `BadDeviceToken` response for a synthetic routing token. After #442, the branded and legacy worker origins each returned Apple's `BadDeviceToken` for a synthetic approval-actions request. A notification tap can open the exact paired approval after a fresh signed lookup (#206). On 2026-12-03, a tester reported that tapping alerts consistently opened OX Mobile during regular iPhone use. The tester's installed build number and lock state are unverified. Build 2476.1 includes opt-in iPhone notification actions (#391). Verify production enrollment, locked cold-start tap-through, and actions on a physical iPhone. Verify production enrollment, delivery, and cold-start tap-through on a physical Android device. Include expired and resolved approvals and an offline host. The hosted worker covers APNs. FCM still needs a pilot deployment and signed Android app. [OCI runtime check](https://github.com/oxstack/ox/actions/runs/46228148582) · [APNs deployment from main](https://github.com/oxstack/ox/actions/runs/47160817622/job/144447724168) |
| G7 Live Activity and biometric gate | The opt-in Live Activity preview passed simulator verification. The production APNs worker handles updates and ends for the exact opted-in turn (#448, #449). Both production origins returned Apple's `BadDeviceToken` for a synthetic update, confirming that the deployed worker reached APNs. TestFlight 2554.1 used the standard build without the widget. The `apple-release` environment needs the App Store provisioning profile for `dev.ox.mobile.LiveActivityWidget`. Verify the widget and device unlock on physical phones. [Opt-in simulator](https://github.com/oxstack/ox/actions/runs/47376831304) · [Production worker deployment](https://github.com/oxstack/ox/actions/runs/47391201085) · [TestFlight signing log](https://github.com/oxstack/ox/actions/runs/47376687163/job/145238111945) |
| G8 Accessibility and input on both platforms | Hosted iPhone launch checks cover the UIKit editor, offline approval alert, multiline composer, Photos and Files menu, and native transcript reader. Android emulator checks cover TalkBack with large text, native pairing, notifications, transcript and composer. See the accessibility evidence below. Physical VoiceOver and TalkBack speech, gestures and the full workflow remain open. |
| G9 A phone-only setup | ChatGPT and Claude Code sign-in, a custom provider with a static model, provider API-key entry and paired-device management are available in the app. The Android headless rehearsal verifies pairing, reconnect and revocation. An Android 16 emulator also browsed a folder, created and renamed a project on the published headless host, then reopened the same project after an app restart. Verify the full setup on physical devices, including sign-in and provider configuration. |
| G10 PWA retirement | Existing users were moved to the native apps manually. The maintainer approved a single cutover release. Public desktop dev.2541 includes [#400](https://github.com/oxstack/ox/pull/400). The published Linux package passed the browser migration and signed native compatibility checks when upgrading from public dev.2536. The open native checks in G1–G9 remain tracked in #95. |

### Android internal testing evidence for G5

The Firebase ARM64 release bundle built and passed the upload signer with a
synthetic app configuration and test key. In a separate Android 35 emulator
test, Back ended the paired app, and tapping the marked notification in the
shade launched a new process and opened the exact later question. The signed
loopback host recorded one answer after an explicit Send answers tap. Replaying
the answered reference caused no further host actions. Play installation and
live FCM delivery remain open.
[Paired notification rehearsal](https://github.com/oxstack/ox/pull/421#issuecomment-7391712665)

The API 36 emulator exercised keyboard typing and dismissal. The dev.1933 ARM64 artifact passed the 16 KiB alignment check, and its locally signed APK exercised TalkBack at 200% text and opened the camera scanner. The first upload-signed Play bundle for `dev.ox.mobile` (version code `1933001`) passed bundletool validation, and an APK generated from it rendered the pairing screen on Android 16. Play Console upload, physical-device installation, and Firebase delivery remain open. This first bundle leaves Firebase out. [dev.1933 ARM64 artifact](https://github.com/oxstack/ox/actions/runs/47002177883/artifacts/15670777307)

A local build from main at `f89bbf4` produced the standard Android App Bundle
for `dev.ox.mobile`, version code `2097001` and version name `0.1.0`. Two
builds produced the same unsigned bundle with SHA-256
`ddc896a0551c772b2f9d096e58c0c0c7a11139654c85ff9b238ac7cf4bb1cfdd`.
An APK generated with a fixture signing key cold-launched to the pairing screen
on Android 16 with 16 KiB pages. This bundle uses the standard build without
Firebase. Play delivery is tracked in [#389](https://github.com/oxstack/ox/pull/389).

The ARM64 Firebase test bundle built from the #434 merge candidate at
`209d55b` passed bundletool validation with a synthetic Firebase project.
An APK generated with a test signing key passed signature and 16 KiB ZIP
alignment checks. Its manifest includes the private notification action
activity. Play installation and live FCM delivery remain open.

The upload-signed ARM64 bundle from cutover commit `154aa3b` uses package
`dev.ox.mobile` and version code `2539001`. Bundletool accepted it and the
native library and generated APK passed 16 KiB alignment checks. The Android 16
emulator upgraded from `2536001` with the same package and original install
timestamp. The first run returned to the launcher once and opened pairing on
three cold starts after an emulator restart. In the timed repeat, the app stayed
in the foreground after the upgrade. The capture two seconds after Android
reported the activity started was black. The pairing screen rendered by the
five-second capture and was visible at 10, 20, and 30 seconds without restarting
the app. This standard bundle still needs Play installation and physical-device
checks. Live FCM delivery requires a Firebase-enabled build.

### Android headless rehearsal

The standard ARM64 bundle from `5c9540d` uses version code `2553001`.
Bundletool validated the upload-signed bundle. The APK made from it for
emulator testing passed 16 KiB ZIP alignment. Its native library has 16 KiB
ELF load alignment. The emulator APK used a test signing key. Google Play
will sign the APK it serves to testers.
[Matching Android CI build](https://github.com/oxstack/ox/actions/runs/47376376236/artifacts/15862926395)

The native app paired to the matching packaged Linux host in an Android 16
emulator. One run entered the address and short code from an invitation by
host key (then `ox host pair --iroh`, now `ox host pair`), restarted the app, and checked the connection from
Host settings. The phone reached the same host with the same single
registration. After revocation, the host refused the connection.

In a separate run, Camera2 scanned the QR from a fresh headless invitation.
The app opened Home, and the headless host reported one paired phone with
terminal access off. Revocation returned the roster to empty. This run used
the emulator camera image input and the public host-key transport.

The ARM64 Android 16 emulator also paired an outgoing worker link from a
second headless host's `ox host pair --worker-host` invitation. The
receiving host listed the worker grant after pairing. **Remove link** removed
the outgoing row and returned the receiving host's roster to its initial state.

### Accessibility evidence for G8

The iPhone transcript reader opens from the native composer's VoiceOver
action and reads the shared Rust snapshot. The integrated merge candidate
rendered role headers and wrapping message text in the native reader.
The UIKit editor also passed the simulator checks for multiline input,
Stop and Steer, and the Photos and Files menu.
[Transcript reader](https://github.com/oxstack/ox/pull/452) ·
[Integrated iPhone simulator run](https://github.com/oxstack/ox/actions/runs/47386747182/job/145229204838) ·
[Composer simulator check](https://github.com/oxstack/ox/actions/runs/47299079699/job/144925929529)

On a 320 × 640 Android API 36 emulator at 200% text, TalkBack reached the
native pairing field and Firebase approval notices. The conversation
prototype exposed its launcher, role-labeled messages, a multiline Message
field and Send above the keyboard. Reading made no signed host request.
Each explicit Send produced one signed action on the selected thread for
text, a photo, or both. A delayed rejection restored the draft.
[Android pairing](https://github.com/oxstack/ox/pull/297) ·
[Android approval notices](https://github.com/oxstack/ox/pull/298) ·
[Android transcript](https://github.com/oxstack/ox/pull/302) ·
[Android composer](https://github.com/oxstack/ox/pull/303)

GPUI's own controls now reach Android accessibility services. On an Android 15
emulator, `uiautomator` listed the pairing screen's buttons, switch and fields
with their labels, and marked the code field as a password. Before the
gpui-mobile update it listed unlabeled containers. The Android launch check
asserts the pair button, both fields, the password mark, the Reduce motion
switch and typed text. No one has listened to these screens with TalkBack, and
they sit beside the native conversation and pairing entries above.

**VoiceOver cannot use most of the iPhone app.** Home, Hosts, Settings,
projects, the conversation screen and its in-app **Allow** and **Deny** buttons
are drawn by GPUI. GPUI builds an accessibility tree, and the pinned
`gpui-mobile` platform passes it to Android only. On iPhone only the native
surfaces are reachable: pairing, the composer, the transcript reader, alerts and
their buttons, the key prompt and the QR scanner. The fix belongs in
`gpui-mobile`, with AccessKit's iOS adapter. No screen reader has been tried on
these screens on either phone.

On physical devices, check speech and gestures in the transcript, composer,
approvals and settings. Include iPhone Dynamic Type, dictation, text
selection and hardware keyboard use.

## Native production checklist

Record the run for each completed item in #95:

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

## Retirement rollout

Existing browser users were moved to the native apps manually. The maintainer
approved removing the browser client in one release. That release replaces the
browser shell and removes its assets, manifest, revision build hook, and legacy
Web Push. Physical-device verification and Google Play internal testing stay
open in #95. The signed HTTP
and WebSocket endpoints remain available to native apps and linked hosts,
reached by the host's key. The host still reads registries from earlier versions
and drops the retired Web Push fields the next time it saves one.

The cutover merged in [#400](https://github.com/oxstack/ox/pull/400) at
`154aa3b`. TestFlight build 2539.1 from that commit reached `IN_BETA_TESTING`.
The [signing job](https://github.com/oxstack/ox/actions/runs/47349082870/job/145120782142)
verified `aps-environment=production` in both the provisioning profile and
the signed app. The beta carries the standard app without the Live Activity widget.
The [TestFlight status check](https://github.com/oxstack/ox/actions/runs/47356621190)
confirms beta availability. Physical-device acceptance for this build remains open.
The next beta, [2541.1](https://github.com/oxstack/ox/actions/runs/47364375608),
also reached `IN_BETA_TESTING`. The
[delivery record](https://github.com/oxstack/ox/actions/runs/47364488900)
advanced to its source commit, `56a4a55`, which includes the cutoff.

Public desktop dev.2541 published from that same commit after the macOS and
Linux clean-account checks passed. The downloaded Linux x86-64 archive matched
its published checksum and GitHub asset digest. Its CLI and host both reported
dev.2541. Upgrading from public dev.2536 on the same TLS origin retired the old
OX shell cache, kept unrelated browser storage, and preserved the signed native
device grant through reconnect and self-revocation. The migration routes also
kept the tailnet guard and the `no-store` policy.
[Public desktop release run](https://github.com/oxstack/ox/actions/runs/47351451427).

The Linux x86-64 package from the
[cutover CI run](https://github.com/oxstack/ox/actions/runs/47349082870) passed
an upgrade from public dev.2536 to dev.2539 on the same TLS origin and host
state. Chromium reopened the installed shell offline before the upgrade.
After reconnecting it reached the migration page, lost only the old OX
shell cache, and kept unrelated storage. A previously paired native client
reconnected and revoked its existing device grant. The same package comparison
showed a 1,022,336-byte reduction in the host executable and a 288,190-byte
reduction in the desktop archive. In seven alternating runs per package,
median idle Linux host RSS was 16,016 KiB for dev.2536 and 15,316 KiB for
dev.2539. This measures the difference between the two complete package builds.

The cutover assets served install and pairing instructions at `/`, a
same-origin stylesheet, and the retiring worker at the old `/sw.js` URL. They
were removed when OX stopped using Tailscale: the old private browser
addresses no longer reach the host. Keep the
[signed native integration suite](../app/ox-host-web/tests/native_client.py) in
CI to verify pairings and preferences across upgrades.

The released Linux x86-64 desktop package `0.0.1-dev.2503` from
`8c34384` matched its public release checksum and was rehearsed against the
cutover host with #434 and #442 included. With the old host stopped, Chromium reopened the
installed shell offline. On reconnect, the same origin served the migration
page, cleared the old OX shell cache and preserved unrelated browser data.
The existing native device grant survived the host upgrade and was usable
for signed reconnect and self-revocation.
The migration page fit a 320 px viewport at 200% text in light and dark
appearance. Its install link kept a 48 px touch target and a visible keyboard
focus indicator. [Desktop release run](https://github.com/oxstack/ox/actions/runs/47319797856).

A loopback-only Chromium rehearsal, `pwa_cutover.py`, checked that switch
until it was removed with the cutover assets. It installed the previous
worker as a PWA, stopped the listener to prove the offline shell still
loaded, then served the candidate files at the same URLs. It checked that
only `ox-remote-shell-*` CacheStorage entries disappeared, unrelated caches and
pairing storage survived, the retirement worker unregistered, and a reopened
tab reached the migration page.

The release rehearsal also installed the real PWA from the published Linux
desktop build 0.0.1-dev.2456 (`7402096`). It stopped that host, then started the
cutover build on the same origin with the same host state. Chromium reopened
the old shell offline, reached the migration page when the host returned, and
preserved unrelated cached content and local storage. The signed native restart
check paired before that upgrade and reused and revoked the same grant afterward.
With the conversation changes from #439 included, local host fixtures also
passed photo and PDF delivery, a two-device approval race, and stale approval
rejection after a host crash.
The [iOS simulator check for #439](https://github.com/oxstack/ox/actions/runs/47294756283/job/144912043127)
also verified that a multiline draft fits while a turn is running, the
attachment menu offers Photos and Files, and the transcript scrolls.

The page links only to the TestFlight invitation confirmed in
[README](../README.md#install-and-first-run). Android copy directs the user to
the host operator's Google Play internal-testing invitation; the Android link
was validated when the cutover merged, not by this rehearsal.

The original browser assets directory is gone. Removing the static routes
also removed their asset copies and the lazily generated stylesheet from
`ox-host`. The macOS and Linux desktop packages include that executable. The
iPhone and Android apps already exclude these server assets.

The separate Web Push removal reduced the Linux x86-64 `ox-host` executable by
248,704 bytes, or 85,471 bytes when gzipped. Both release builds used the same
toolchain, migration page, and native push routing (`2e467f1` and `93428ae`).
In seven alternating runs per build, median idle proportional set size was
12,614 KiB with Web Push and 13,086 KiB after removal. The measured ranges
overlapped (12,550–12,810 KiB and 12,645–13,278 KiB). macOS package size remains
unmeasured.

The full shell and Web Push removal reduced the stripped Linux x86-64
`ox-host` by 977,152 bytes in matching Rust 1.100.0 release builds (`121815c`
and `5dc6911`). Repacking the same dev.2456 Linux desktop archive with each
host binary reduced the archive by 284,647 bytes. The native approval-action
code is present in both builds.

In seven alternating runs per build, median idle proportional set size was
12,764 KiB before removal and 12,925 KiB after removal. After loading the
respective browser routes, the medians were 13,759 KiB and 13,471 KiB. The
ranges overlapped in both phases, so the run did not establish an idle or
post-request memory reduction.
