# OX documentation

For a first install, start with the [quickstart](../README.md#install-and-first-run). For help matching the installed CLI, run `ox help`. Use `ox doctor` for providers and relay profiles, and `ox host doctor` for the session host, paired devices and remote access by host key.

## Find a guide and its implementation

| Task | Guide | Source or check |
| --- | --- | --- |
| Install, update or switch channels | [Install options](configuration.md#install-options) · [macOS DMG](../app/README.md#install-on-macos) | [Installer](../install.sh) · [Updater](../src/update.rs) |
| Launch a terminal client, choose a provider or diagnose billing | [Relay CLI](relay.md) · [Providers and aliases](configuration.md#add-a-provider) · [Sessions and sign-in](configuration.md#sessions-and-sign-in) | [CLI dispatch](../src/main.rs) · [Built-in help](../src/help.rs) |
| Check a model API or share a gateway with Codex Desktop, Claude Desktop or T3 Code | [Compatibility matrix](compatibility.md) · [Shared gateway](shared-gateway.md) | [Protocol adapters](../src/adapters) · [Shared gateway tests](../tests/shared_gateway.rs) |
| Use OpenCode | [Terminal examples](../README.md#terminal-only) · [Hosted route](design/desktop/opencode-host-runtime.md) | [Standalone launcher](../src/opencode.rs) · [Hosted controller](../app/ox-host/src/opencode) |
| Verify a local web app from an agent | [Browser commands and preview](browser.md) | [Browser CLI](../src/browser.rs) · [Verification fixture](../tests/fixtures/browser_verification.py) |
| Open a project, steer a session or use the composer | [Desktop guide](../app/README.md) · [Keyboard shortcuts](desktop/keys.md) | [Workbench](../app/ox-desktop/src/views/workbench.rs) · [Shortcut definitions](../app/ox-desk-core/src/keys.rs) |
| Understand iPhone data use and remove a pairing | [OX Mobile privacy policy for iOS](ios-privacy-policy.md) | [iOS credential storage](../app/ox-mobile/src/credentials.rs) · [Notification worker](../mobile-push-worker/src/worker.js) |
| Pair and use the phone | [Headless host pairing](../README.md#pair-a-headless-host) · [Native iPhone and Android guide](../app/ox-mobile/README.md) · [Migrating from the browser app](../app/README.md#migrating-from-the-browser-app) | [Host pairing](../app/ox-host/src/pairing.rs) · [PWA retirement](mobile-parity.md#retirement-rollout) · [Native client](../app/ox-mobile/src) |
| Manage workers, their permissions and placement | [Worker tools](configuration.md#subscription-main-session-with-api-workers) · [Choose a host](configuration.md#choose-a-worker-host) · [Project rules](configuration.md#set-worker-rules-for-a-project) | [MCP tools](../src/workers.rs) · [Host permissions](../app/ox-host/src/workers.rs) |
| Get an Antigravity review in the current thread | [One-turn design review](configuration.md#ask-antigravity-for-a-design-review) · [Fixture command](verification.md#antigravity-review-tool) | [Headless review implementation](../src/workers/antigravity.rs) |
| Continue a conversation in a new runtime, route or model | [Handoff guide](configuration.md#continue-a-session-in-another-runtime-route-or-model) · [Antigravity account and ACP](configuration.md#antigravity) | [Host handoff fixture](../app/tests/host_handoff_session.py) · [ACP fixture](../app/tests/host_antigravity_session.py) |
| Start each session in its own Git worktree and clean them up | [Worktrees](configuration.md#start-each-session-in-its-own-worktree) | [Worktree engine](../app/ox-worktree/src/lib.rs) · [Host requests](../app/ox-host/src/worktrees.rs) · [CLI](../src/worktree_cli.rs) |
| Schedule agent instructions and inspect runs | [Routines](routines.md) | [Host scheduler](../app/ox-host/src/engine/routines.rs) · [CLI](../src/routine_cli.rs) |
| Save or recall project preferences | [Memory guide](configuration.md#remember-project-preferences) | [Memory CLI](../src/memory_cli.rs) · [Storage and search](../app/ox-memory/src) |
| Inspect host lifecycle, session recovery or remote access | [Host protocol and recovery](design/desktop/host-notes.md) | [Wire types and version negotiation](../app/ox-desk-core/src/host_protocol.rs) · [Host daemon](../app/ox-host/src) |
| Operate the Iroh relay for remote access | [Relay setup and upgrades](../iroh-relay/README.md) · [Choose a relay](configuration.md#choose-the-iroh-relay) | [Relay provisioning](../iroh-relay/setup.sh) · [Systemd service](../iroh-relay/iroh-relay.service) |
| Set up native phone notifications | [Host push setting](mobile-push-relay-host.md) · [Hosted APNs worker](../mobile-push-worker/README.md) · [Self-operated APNs/FCM relay](../mobile-push-relay/README.md) | [Worker](../mobile-push-worker/src/worker.js) · [Self-operated relay setup](../mobile-push-relay/RUNNING.md) · [Container deployment](../mobile-push-relay/CONTAINER.md) |

## Work on OX

- Follow the [repository instructions](../AGENTS.md) for reviews and CI. For security reports and trust boundaries, use the [security policy](../SECURITY.md) and [threat model](threat-model.md).
- To reproduce a result, use the [verification guide](verification.md), the [Codex fixtures](../tests/fixtures/stock_codex/README.md) or the [Claude Code fixtures](../tests/fixtures/stock_claude/README.md). Desktop has its own [build instructions](../app/README.md#build-from-source) and [performance measurements](design/desktop/gate-report.md).
- For UI work on Desktop or Mobile, follow the [OX Arcade design system](design-system.md) (button grammar, 4-group Settings placement, and headless-host mobile parity), the [mobile primitives guide](../app/ox-mobile/DESIGN.md), and the [native vs. browser parity checklist](mobile-parity.md). Put [before and after screenshots](verification.md#screenshots-for-ui-changes) of each changed screen in the pull request. The opt-in iPhone Live Activity has a [build guide](../app/ox-mobile/live-activity/README.md) and [verification record](../app/ox-mobile/live-activity/VERIFICATION.md).
- For a release, use the [release checklist](design/desktop/release-checklist.md), [workflow](../.github/workflows/ci.yml) and [asset manifest script](../app/ci/release-assets.sh). Tag-specific notes live in [releases](releases). Check [published releases](https://github.com/oxstack/ox/releases) for downloads and [delivery status](verification.md#checking-delivery) for the latest confirmed dev or TestFlight commit.
- [Design reviews, plans and worklogs](design) record decisions and observations at the revisions they name. For present behavior, start with the task guide above and follow its implementation.
