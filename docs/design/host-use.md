# Host use

Design for OX Mobile and Desktop, based on main at `5264cc0b`. [Try the interactive prototype](host-use.html).

**Host use** answers one question for each machine: **What may this linked host do here?** Open it from a machine’s row in **Hosts**, or from **Settings → Host & Fleet → Host use**. The phone opens a full-height sheet with **Close**. Desktop uses an inline detail pane with **Back** and Esc. Both surfaces edit the same settings on the machine that will do the work. A host paired to the app but lacking a worker link shows **Link a host** through the existing pairing flow.

## Three starting points

| Receiving machine | What appears on its host row | What Home Server can do |
| --- | --- | --- |
| Travel laptop | **By name · Workers · Home Server** | Explicitly assign supported worker jobs. The laptop stays out of automatic placement. |
| Spare PC | **Maintenance only · Automatic cleanup** | Check disk space and reclaim selected OX-owned caches on demand. No agent session or login shell is needed. |
| Private laptop | **By name · 1 project · Private results** | Run an approved simulator test on an isolated snapshot of OX iOS. Send its result directly to the originating host. |

A fourth starting point, **Standard access**, keeps ordinary worker-link behavior available. Starting points fill in visible controls and show changes before **Apply starting point**. Every control is editable afterward. Worker links without a saved Host use policy keep their current behavior. Only an operator’s choice adds restrictions or grants new powers.

## Everyday controls

The detail header reads **Travel laptop** and **Receiving work from Home Server**. A picker switches between incoming links when several hosts can assign work. For each link, a summary gives the current availability, allowed uses, and result destination. Three availability choices apply across incoming worker jobs and maintenance from this link:

- **Automatic** makes the machine eligible for Auto. Existing project rules and hardware, route and permission eligibility still apply.
- **By name** allows a direct selection by the operator or parent. A project rule naming this specific host counts. An Auto or label-based search skips it.
- **Paused** rejects new requests from this link until a chosen time or until resumed. Show **Pause for 1 hour**, **Pause until tomorrow**, and **Until I resume** on the host card. The owner evaluates the deadline and exposes an exact resume time. Resuming restores the prior placement setting. The card shows current work and links to its existing stop controls.

Under **Allowed uses**, give **Workers**, **Maintenance**, and **Full shell** separate rows. **Workers** opens project scope, permitted operations, maximum worker mode, and results. **Full shell** opens the existing command grant with the text **Runs as your account**. Keep the current receiving operator and terminal-grant requirements for editing that permission. Put session moves, memory sync and routine access in **Other link access**, with their existing semantics. A restrictive starting point disables routes into the same machine that would bypass the promised restrictions and lists those changes before applying.

Changes save inline with **Saving…**, **Saved**, or an error beside the affected control. The host’s last confirmed policy remains visible while disconnected, with a timestamp. An unacknowledged pause is shown as pending or failed with **Retry**. The app never claims a pause took effect before the receiving host acknowledges it. Reconnection refreshes the version before another edit. There is no background queue for widening grants while the owner is offline.

## What remote agents see

Add **Note for agents** per incoming link. It is optional and written by the operator, for example **Use this Mac for iOS simulator tests when I ask** or **Reclaim OX cache if the disk is low**. Show **Preview for agents** beside it. The preview uses the same data as `list_ox_hosts`, so operators can see who receives the note and what the agent can actually do. Explain that the note goes to sessions on the named linked host and can be included in their model context.

Return the note as operator-authored guidance next to structured facts: placement, available operations, eligible project IDs and display names, result destination, and a reason for any unavailable action. Keep notes out of executable permissions and routing predicates. Never include local project paths in this summary. A note can recommend a use such as simulator testing. Test-only enforcement requires an operation the host can constrain, such as an approved test action. A general worker cannot be classified reliably by its prompt.

A worker that calls `list_ox_hosts` discovers hosts from **its own** execution host and its own scope. If Home Server sends a worker to the Travel laptop, that worker sees the laptop’s outbound links and permissions. It never acquires the server’s access to the Spare PC by inheritance. For each caller, show the intersection of its locally allowed tool uses and the offered link capabilities. Recheck at dispatch so a stale discovery response cannot authorize a launch.

## Spare PC · Disk maintenance

**Maintenance → Disk space** has a read-only usage and reclaim estimate, followed by **Ask each time** or **Run automatically**. Here, automatic means the named parent may invoke the approved action without the operator answering. It does not create a schedule. The same action could later be invoked by an existing OX routine.

Start with one measurable category, **OX-managed download cache**. Include only entries identified by the updater as replaceable and unused, keeping its current and rollback artifacts under their existing retention rules. A useful second category is **Expired worker scratch** for hosts with small disks. OX creates this storage specifically for disposable build outputs. The operator chooses its retention window and which link may reclaim it. Protect active runs and keep repositories and unreturned work outside that storage. Additional categories require an owner and equivalent lifecycle checks. Exclude worktrees, repositories, home-directory caches, credentials, arbitrary paths and system files. Cleanup runs on the receiving host with no privilege elevation or shell and accepts a category ID rather than a path or command.

Show estimated reclaim before enabling automatic cleanup and the exact scope authorized. Manual confirmation covers irreversible deletion and can be turned off per link and category via **Run automatically**. Under the updater’s lock, the host rechecks eligibility at execution, skips active entries, and never follows symlinks outside managed storage. Record the requesting link, category, time, bytes actually reclaimed and any skipped entries. The parent receives aggregate results rather than storage paths. No estimate promises that space will still be available at execution.

## Private laptop · Project-only work

Select projects by registered identity using display names in the picker. The parent gets stable project IDs and labels. It never gets the receiver’s working directories from Host use or eligibility reports. A worker runs in an isolated workspace populated with the approved Git snapshot. Private inputs, ignored files, credentials, home mounts, inherited secrets, and access to the host service stay outside the workspace. Only the explicitly selected input snapshot travels. A project label is an authorization scope, not proof that the included source is safe to share with the chosen model.

Under **Workers → Allowed operations**, offer **Approved actions only** or **General workers in these projects**. The receiving operator selects named actions such as **iOS simulator tests** or **Build docs** from a receiver-owned list. An approved action runs a preconfigured entry point and validated parameters against the selected snapshot under the applicable isolation rules. The parent receives the action ID and label, and supplies neither shell text nor a receiver path. An action that executes repository code still requires the same isolation guarantees. Offer general workers separately where isolation supports them.

Use separate controls for result export and workspace isolation. **Private results** forces OX’s existing direct transport and keeps OX from publishing a branch or ref for that job. The parent sees a reviewable result under its existing worker job and can choose what to publish. Artifact metadata uses repository-relative paths. A configured project rule that normally publishes a branch must show the direct result destination before launch.

For a worker that must never publish directly, require an enforced runtime with no Git write credentials or direct outbound network, including access via local daemons. Provide model access only through a scoped connection that cannot publish Git data. Only advertise **Isolated project work** for runtime/OS combinations that satisfy this contract. Other combinations show **Isolation unavailable** and the reason, with standard link settings available as an explicit operator choice. A read-only harness mode by itself does not establish this boundary. **Full shell**, session moves, remote routines, and equivalent execution routes with broader access are mutually exclusive with this guarantee for that link.

A patch can still contain an absolute path written into its text. Keep isolated workspace paths independent of the real home path, keep those real paths out of tool metadata, and show the patch before the operator publishes. A worker that needs zero export uses **Keep results here**. This applies to OX’s result artifacts. Project input sent to a model and anything the user later copies or publishes are separate decisions.

## Host contract and rollout

- Build on incoming [worker grants](../../app/ox-host-web/src/devices.rs), the [host admin API](../../app/ox-host-web/src/admin.rs) and the existing [worker placement rules](../configuration.md#choose-a-worker-host). Store policy with the receiver’s stable link identity and a revision, independent of the legacy grant record. Apply one field patch against the last revision, or apply a starting point as one transaction. A stale app refreshes and shows conflicts instead of replacing another device’s edits. Preserve extensions in persisted records.
- Return an effective, minimal capability summary to the authenticated parent. Show the same reason in the operator’s picker and worker tools when a target is paused or an operation is disabled. Filter early but enforce on the receiver before staging inputs, starting a worker, opening a shell, running maintenance, or publishing results. An enrolled link with a privacy guarantee cannot silently use the legacy launch or publication path.
- Pause drains new work. Running jobs continue under their recorded owner and admission rules, and privacy tightening stops new result publication immediately. Previously shared data stays shared. Surface active jobs and open shells when applying a more restrictive policy. End shells if their grant is removed. For a cutover to enforced isolation, drain or explicitly stop incompatible live sessions before displaying the new guarantee as active.
- Negotiate support per operation. An updated app on an old host shows **Update host to edit Host use** with the existing controls still available. Old apps on updated hosts can retain ordinary operations that do not conflict with a saved policy. Old parents and older receiver binaries must never silently drop restrictions. Before activating a guarantee, the updater must ensure a supported fallback or suspend linked execution through a state older binaries understand. If that transition cannot be verified, the guarantee stays unavailable.
- Use the requested cleanup operation’s stable ID across reconnects. Persist the receipt before returning success. If the owner restarts with an unknown outcome, report it with a fresh usage estimate before any retry. Apply a latest-policy check before a new maintenance operation can delete data.

## Acceptance checks

1. Change a receiving host’s policy from iOS or Android with no Desktop present. Open Desktop and see the same acknowledged revision. Repeat in the other direction. Check offline state, competing edits, large text, keyboard focus and screen-reader labeling on both surfaces.
2. Confirm Auto skips a By name or paused host. Test explicit host choice, named project placement, hardware-only selection, unapproved projects and pause expiry. Confirm a legacy link and local lead use their existing defaults, including the operator’s YOLO selection.
3. Prove cleanup reclaims a known test cache, skips active and replaced entries, never leaves its managed root, and does not run twice after a lost response. Exercise crash and rollback across the actual legacy and policy-aware store/protocol versions.
4. Exercise each supported ordered parent/worker harness pair across Codex, Claude Code, OpenCode and Antigravity. Verify private links reject full shell, higher worker modes, legacy launch/result paths and unauthorized projects. Verify advertised isolated routes cannot read the receiving home or publish remotely, and review Git and result metadata for host-local paths. Document narrower supported combinations.
5. Verify old client → new host, new client → old host, and a skipped release in both directions. Verify policy edits and restart preserve ownership and routing of in-flight work.

6. Discover the fleet from a lead and then from its remote worker. Verify each sees only links available from its execution host, edited notes are reported on the next discovery, and a note cannot allow a disabled operation or broaden project scope.
