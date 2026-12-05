# Routines in OX

A routine saves something you could ask an OX agent to do in a normal thread and specifies when to ask it. Write the instruction in your own words, choose a project or folder if it needs one, and select an agent. When the trigger fires, OX starts an ordinary agent turn or wakes a continuing thread. The agent uses the tools, skills, files, account connections, memory and workers available to that session. A new kind of task should require only a new instruction.

For example, “Every Friday, read the notes in this folder, collect the unresolved decisions and write them to open-questions.md” is a complete routine. Changing the instruction to “draft the agenda for Monday” should work with the same scheduler, editor and dispatch path. If the equivalent interactive session would ask the user a question or need an approval, the run can wait and the user can answer from Desktop or Mobile.

## Definition and ownership

A definition contains a stable ID and revision, title, instructions, enabled state, owning host, optional project and/or working folder, triggers, primary agent route, optional backup route and a choice of fresh or continuing thread. Reuse the ordinary session configuration for runtime, model, billing and access mode. Resolve tool access and account connections through the selected agent's normal setup on its execution host.

The owner schedules work and accepts edits while Desktop and Mobile are closed. A running owner can execute while the phone is disconnected. A sleeping owner catches up when it runs again. Show owner status and last seen. A user who needs on-time execution can select an always-on host. Automatic scheduler takeover between hosts is a separate design decision.

A project can own multiple folders. Save the concrete working folder when the instruction needs one, resolve it on the execution host and surface a missing folder for repair. A host-wide routine can use an OX scratch folder. Keep the registered project ID for navigation and resolve memory's canonical project ID from the working directory.

## When OX starts a turn

All triggers produce the same run request. Its inputs are the routine revision, an occurrence ID, the time and optional event data. Only the saved instruction and session configuration determine the task.

| Trigger | Behavior |
| --- | --- |
| Run now | A person or agent can start a run from Desktop, Mobile, CLI or MCP and open the resulting thread. |
| Time | Support one-time dates and recurring daily or weekly schedules in an IANA timezone. Preview the next occurrences before saving. After a clock change or resume, recalculate due times. Run a repeated local time once and shift a missing local time to the first valid instant. Default to one catch-up for the latest missed occurrence, with a skip option. |
| Event | An authenticated producer publishes a named event with a source, stable event ID, scope and payload. Routines subscribe by source, event name and optional field matches. An OX worker completion, a repository hook and a user's own monitoring script can all use this interface. |

Provide a host-backed command such as `ox routine emit` that accepts structured event data from stdin. A local script or an integration can publish through this path. For example, a monitor can publish a memory threshold crossing with timestamps and a link to samples. The host checks the publisher's scope, matches subscriptions and records one occurrence per matching routine and source event ID. The payload reaches the agent as attributed input data. It cannot select credentials, change routes or replace the saved instruction. A user should be able to introduce an event name and attach a routine without changing OX source.

## Shared editing and discovery

Desktop, Mobile, the JSON-capable `ox routine` CLI and the agent MCP tools all read and change the same host definitions. Support create, list, inspect, edit, pause/resume, archive, run now and run status/cancellation. Use revision-checked edits and record who changed what. A run keeps the revision it started with. If a user edits a routine on their phone while an agent edits it, return the current definition so both changes can be reconciled.

Use the OX memory startup path for a short, scoped discovery hint where the runtime supports it. For example, “Use ox routine list to see routines for this project.” Fetch matching definitions on demand. Keep the combined sender and memory context within the runtime byte budget. Expose lookup and editing through MCP and the host-addressed CLI so agents can also discover routines in an ongoing session and create the first routine in an empty project. Test supported execution and discovery paths for hosted leads, workers, other runtimes and terminal agents.

Agents can update OX memory as they would in an ordinary turn. For example, a continuing lead can recall a project decision and use `save_ox_memory` with its ID to revise it. Run history, retry state and outstanding work belong in the routine's execution record. Linked hosts can look up or edit routines through the owning host's authenticated iroh connection when authorized for routine access.

## Dispatch, backup and continuing work

1. **Claim the occurrence.** Atomically persist its key, selected revision and queued run together with the scheduler or event cursor. Record a durable dispatch ID at the session-launch boundary. Recover it against the host ledger after a restart. Show the resulting thread and each attempt under the run. Keep distinct events until processed. For a busy scheduled routine, default to one pending wake for the latest occurrence.
2. **Use the ordinary session entry point.** Launch with a routine origin, a verified access mode and current project rules. The resulting task can do what an interactive turn on the same route, host and access mode can do. Edits affecting instructions or authority require access appropriate to the resulting run. Keep user questions and approvals attached to the thread. Pausing stops future dispatches. Cancelling targets a specific run.
3. **Hand off on failure.** Record the primary and backup agent, billing route, model actually used and reason for switching. A backup can take over automatically on a failed launch or resume from a confirmed checkpoint after work has begun. Stop the old attempt before another writes. Pass only context permitted on the destination route. When an interrupted tool call may already have changed something, use its available evidence or retry contract. If the result is unknowable, show the outstanding action in the run. OX can ensure a trigger is claimed once. Arbitrary external tools determine whether their effects are safe to repeat.
4. **Handle offline execution.** A local backup can continue with the files and tools available on a running host. Verify that the configured endpoint and runtime can actually run without network access. A step requiring an unreachable service can wait for connectivity and continue from its checkpoint.
5. **Support a continuing thread.** Store its lead thread ID, last checkpoint, open decisions, pending worker IDs and next wake condition. A schedule, matching event or worker reply can wake it. Queue input while the lead is busy and preserve human steering. If the runtime was reaped or the context window is full, resume or create a successor from the checkpoint and link both threads.

## What the user sees

Routines has the same overview on desktop and phone. Each row shows scope, trigger, next wake or subscribed event, and the latest outcome. Surface waiting questions and failed runs first. A project opens the same list filtered to its scope. The editor starts with “What should the agent do?” followed by trigger, workspace and agent. The detail view links to run history, output, the actual agent and any lead or worker threads. Desktop can put list and detail side by side. Mobile uses list → routine → run and supports the full editing flow. Show last refresh time when the owner is offline and confirm an edit when it reaches that host.

## Examples using the same mechanism

| User instruction | How it runs |
| --- | --- |
| Every morning, summarize my mail and draft replies using my chosen API agent. | A calendar trigger opens a turn. The agent uses the mailbox tools configured for that session and returns the summary and draft links. |
| When a PR opens here, review it and fix failing CI. | A repository event supplies the PR and head revision. The agent uses its existing repository tools, may delegate a fix in a worktree and can wake again on a check result. |
| When memory usage spikes, follow this runbook and file an issue with evidence. | A monitor emits a threshold crossing. The agent reads the specified runbook, gathers supporting samples and files the issue using its available tools. |
| Act as tech lead for this project over time. | A continuing thread wakes on its schedule and worker outcomes, reads its checkpoint, coordinates workers, reports progress and updates verified project facts in OX memory. |

## Delivery and acceptance

1. **Run arbitrary instructions on a schedule.** Deliver host storage, manual and calendar triggers, native list/detail/edit views, CLI/MCP discovery and ordinary thread dispatch. In the same project, schedule a read-only repository digest and a folder task that writes an agenda. Change the second instruction from a phone, then have an agent edit its schedule. Verify the next run uses both edits, the normal tools and the selected route with both apps closed. Repeat with a tool installed only in the test agent's profile to catch any dependency on a built-in task catalog.
2. **Wake on arbitrary events.** Add named event publication, matching and deduplication. Use a custom script to emit a previously unseen event and show that two routines can respond differently to that same event. Replay it after restart and verify one run per subscription. Exercise an OX worker completion through the same path.
3. **Support continuing leads.** Demonstrate a lead delegating work, going idle, waking on a reply and updating project memory. Exercise a failed worker, a busy lead, operator steering, thread rollover and restart across simulated days.
4. **Add fallback and linked-host access.** Exercise primary failure before launch, failure after a tool call, a local backup with the network disconnected and a switch to a route with a different memory sensitivity ceiling. Verify the UI shows actual model, billing and any outstanding work. Verify authorized agents on a linked host can find and edit the owner's definition.

## Basis for the design

The original proposal was reviewed by Claude Mythos 5.2 in read-only OX worker `1215954979922214`. That review identified constraints retained here: host restarts can interrupt workers, model aliases do not establish locality, and arbitrary tool writes can have uncertain outcomes. This revision applies the user's clarification that routines cover the ordinary agent's full range of tasks. The implementation references were checked against `3abc326f`.

| Work | Existing code to extend |
| --- | --- |
| Schedule and recover runs | Extend the host engine deadline loop and versioned durable storage. In-process action receipts cover a single runtime incarnation, so a routine needs a persisted dispatch ID. [Engine](../../app/ox-host/src/engine.rs) · [Ledger](../../app/ox-host/src/durable.rs) · [Receipts](../../app/ox-host/src/receipts.rs) |
| Share definitions and expose tools | Reuse project revision checks, client capability negotiation, authenticated caller binding and the phone edit bridge pattern. [Project registry](../../app/ox-host/src/projects.rs) · [Phone bridge](../../app/ox-host-web/src/project_edits.rs) · [Worker tools](../../src/workers.rs) |
| Advertise routines and choose agents | Budget the hint alongside the existing memory brief. Use the runtime capability and billing route checks when offering a route. [Memory context](../../app/ox-desk-core/src/memory.rs) · [Runtime support](../../app/ox-desk-core/src/runtime.rs) |
| Wake a lead and return worker outcomes | Build on the existing session messaging and worker notice delivery paths. [Session messages](../../app/ox-host/src/engine/session_messages.rs) · [Worker notices](../../app/ox-host/src/engine/notices.rs) |
