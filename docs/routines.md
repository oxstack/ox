# Routines

A routine asks an OX agent to perform a saved instruction when you run it, when
a calendar schedule comes due, or when an event matches its subscription.
Choose Routines from the host or from a project in Desktop or Mobile. Start
with what the agent should do, then choose the trigger, working folder, and
agent. Each run has its own status, revision, and conversation link when a
thread has started. Answer questions and approvals in that conversation.

The owner is the OX host that stores the routine. It can run with both apps
closed. A sleeping host can catch up on its latest missed calendar occurrence
when it wakes, unless you chose to skip missed occurrences. Use an always-on
owner for schedules that need to run on time.

## Use the terminal

Run these commands from a terminal with an OX host running.

```sh
ox routine list
ox routine list --project PROJECT_ID --json
ox routine inspect ROUTINE_ID
ox routine run ROUTINE_ID --json
ox routine status ROUTINE_ID RUN_ID
ox routine cancel RUN_ID
ox routine recover RUN_ID
```

To create a routine in an existing folder, replace the example path with its
absolute path on the owner.

```sh
ox routine create --json <<'JSON'
{
  "title": "Weekly open decisions",
  "instructions": "Read the notes in this folder and collect unresolved decisions in open-questions.md.",
  "folder": "/work/team-notes",
  "primary": {
    "route": {"runtime": "codex", "billing": "subscription"},
    "access": "workspace"
  },
  "schedule": {
    "timezone": "Europe/Oslo",
    "time": {"kind": "weekly", "weekdays": [5], "hour": 9, "minute": 0}
  }
}
JSON
```

The create response returns the new ID and revision. To edit, pass the changed
definition itself to `ox routine edit` on stdin and keep its current revision.
`ox routine pause ROUTINE_ID REVISION`, `resume`, and `archive` also check that
revision. A stale edit fails and the JSON response includes the current
definition.

An interrupted run with a checkpoint can continue on its configured backup.
Inspect the run and resolve any outstanding tool action before running
`ox routine recover RUN_ID` or asking an agent to call
`recover_ox_routine_run`. The recovery request confirms that the checkpoint is
safe to continue from.

Preview a schedule with `ox routine preview` and the schedule object on stdin.
Weekly schedules number Monday as 1 and Sunday as 7. Calendar times are local
to the selected IANA timezone. A repeated time fires once and a skipped local
time fires at the first valid instant.

## Publish an event

Add an event subscription to a routine with a source and name. Optionally set
`matches` to require exact values for payload fields. Use a JSON Pointer such
as `/sample/value` to match a nested field. A producer
running on the owner can publish a matching event.

```sh
ox routine emit --json <<'JSON'
{
  "source": "workspace-monitor",
  "name": "memory-threshold",
  "id": "memory-threshold-2026-12-04T09:03:00Z",
  "payload": {"service": "indexer", "used_mib": 4096}
}
JSON
```

Use the same source and event ID when retrying publication of the same event.
If the routine belongs to a registered project, include its ID in the event's
`project` field. The payload is input for the saved instruction.

## Use an agent or linked owner

An agent can use `list_ox_routines` to discover routines in its workspace,
`get_ox_routine` for their definitions and run history, and
`preview_ox_routine_schedule` to verify a proposed calendar schedule.
`save_ox_routine`, `run_ox_routine`, `cancel_ox_routine_run`, and
`recover_ox_routine_run` require write access in the project. The routine's agent mode must fit within the caller's
verified permissions.

On the owner, enable **Routine access** for the sending host in Worker host
links, or use `ox host routine-access DEVICE on`. The sending host can then
name that owner with the CLI's `--host HOST` option or the MCP tool's `host`
argument. For agent calls, register the repository on both hosts so OX can
match the project. The owner enforces the worker link's permission ceiling.

## Continue a lead or recover a run

Choose a continuing thread to keep the agent's conversation and project memory
across triggers. A completed or failed worker can wake its lead. Other routines
can subscribe to the same event using the source `ox.worker` and name
`finished`. The input includes the worker's ID, status, parent thread and a
short result excerpt.

A backup starts automatically if the primary fails before OX submits the turn.
If a turn was already submitted and OX cannot establish its outcome, the run
shows the interruption. Review the thread and any outstanding tool action
before selecting **Resume on backup** or running `ox routine recover RUN_ID`.
This resumes a continuing routine from a previous completed checkpoint when
the destination route can receive it. The run history links to the original
attempt.

An OX API route using a local inference endpoint can run while the owner is
disconnected. The runtime, endpoint and tools all need to be available on that
machine. Test the route with external networking disabled before relying on it
for offline work.
