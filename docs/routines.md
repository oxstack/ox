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
  "checkout": "folder",
  "gate_command": "test -n \"$(git status --porcelain)\"",
  "gate_timeout_seconds": 60,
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

## Gate commands and per-run worktree isolation

Set `gate_command` in Desktop, Mobile, the CLI JSON definition, or
`save_ox_routine` to run a preflight shell check before waking the model:

- OX runs `gate_command` in the target checkout with a 60-second timeout by
  default. Set `gate_timeout_seconds` (or **Gate timeout (seconds)** in Desktop
  and Mobile) to a positive integer to customize the deadline, or to `0` to
  disable the timeout so long builds or test suites run until exit or
  cancellation.
- Exit `0` starts the agent turn as normal.
- Any non-zero exit (or timeout) records a terminal `skipped_by_gate` run with
  `gate_exit_code` and a trimmed output snippet in `output`, spending zero model
  tokens.

Set `"checkout": "worktree"` (or choose **Isolated worktree per run** /
**Worktree per run** in the routine editor) when `folder` points to a folder
inside a Git repository (leaving `folder` blank uses the host scratch folder,
where per-run Git worktrees are disabled). Each run provisions a fresh isolated OX worktree
under `<repo>/.worktrees/` on its own `ox/*` branch and starts a fresh thread
there so scheduled or event-driven runs never collide with uncommitted edits in
your main checkout.

An interrupted run with a checkpoint can continue on its configured backup.
Inspect the run and resolve any outstanding tool action before running
`ox routine recover RUN_ID` or asking an agent to call
`recover_ox_routine_run`. The recovery request confirms that the checkpoint is
safe to continue from.

For routines with `[[steps]]`, the host resumes tracking a recorded local or
linked worker job after restart. If dispatch is uncertain, inspect the worker
before starting another run. The Recover command handles single-stage runs
only. A single backup checkpoint cannot reconstruct completed dependencies or
their side effects. Starting a new run executes the graph from the beginning.

Step names are limited to 128 bytes and instructions to 64 KiB. The default
limit is 32 steps. Set `OX_ROUTINE_MAX_STEPS` on the host to adjust the limit
or use 0 for unlimited steps.

Preview a schedule with `ox routine preview` and the schedule object on stdin.
Weekly schedules number Monday as 1 and Sunday as 7. Calendar times are local
to the selected IANA timezone. A repeated time fires once and a skipped local
time fires at the first valid instant.

## Run every few hours

Choose **Every X hours** in the routine editor, or set the schedule in the CLI:

```json
{
  "timezone": "UTC",
  "time": {"kind": "interval", "hours": 1},
  "skip_missed": false
}
```

The editors in OX Desktop and on the phone start a new calendar routine in the
timezone of the device it is written on, and show upcoming and past runs in that
device's local time. Change the timezone if the routine should follow another
place, such as a host that runs somewhere else.

Intervals use elapsed hours on a fixed grid starting at the Unix epoch, so
daylight saving changes leave the spacing intact. An hourly routine runs on
the hour. Saving or resuming a routine starts with the next slot. After a
sleep or restart, the owner either catches up once or skips missed slots,
according to the existing setting. Interval routines appear on clients that
support interval schedules.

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

## Receive GitHub events

On the routine's owner, bind a registered workspace to the repository and
give OX a randomly generated signing secret. Keep the secret in a private file
and pass it on standard input.

For a new webhook, generate a strong random secret into a file readable
only by your account. When migrating an existing webhook, supply its
current secret instead.

```sh
umask 077
openssl rand -hex 32 > /path/to/secret
ox routine github-webhook configure PROJECT_ID OWNER/REPO < /path/to/secret
ox routine github-webhook serve PROJECT_ID 8090
```

Point an HTTPS reverse proxy at `http://127.0.0.1:8090`, then configure the
repository webhook with its public `/github` URL, the same secret, and
`application/json`. Select the events your routines need.

OX starts the HTTP listener in a systemd user sandbox on Linux or in a
Seatbelt sandbox on macOS. A local broker forwards deliveries only for the
configured workspace. The OX host stores the secret, checks the signature
and repository, and publishes the delivery through the routine ledger. The
HTTP listener has neither the secret nor the OX management socket. OX deduplicates
redeliveries by GitHub delivery ID.

Use `serve PROJECT_ID PORT --no-sandbox` when you provide your own process
isolation. Without isolation, a compromised listener process could read
credentials accessible to its OS account. OX still verifies the signature
and workspace binding.

Keep `serve` running while GitHub needs to reach it. An unsigned POST to
`/github` should return HTTP 401. Check GitHub's recent webhook deliveries
for a successful ping before enabling a routine that acts on the events.
Use `ox routine github-webhook disable PROJECT_ID` to revoke the workspace
binding. Run `configure` again with a new secret to rotate it.

Set the routine event source to `github` and the name to `pull_request`,
`pull_request_review`, `pull_request_review_thread`, `issue_comment` for PR
comments, `check_run`, `workflow_run`, or `merge_group`. The GitHub payload
is available to the routine and its filters. For example, a routine that
wakes on failed check runs can use:

```json
{
  "source": "github",
  "name": "check_run",
  "matches": {"action": "completed", "/check_run/conclusion": "failure"}
}
```

A routine can also keep its interval schedule. GitHub sends updates when
activity occurs. The interval can check conditions that become true as time
passes, such as a PR reaching six hours without a push.

## Use an agent or linked owner

An agent can use `list_ox_routines` to discover routines in its workspace,
`get_ox_routine` for their definitions and run history, and
`preview_ox_routine_schedule` to verify a proposed calendar schedule.
`save_ox_routine`, `run_ox_routine`, `cancel_ox_routine_run`, and
`recover_ox_routine_run` require write access in the project. Because a routine
`gate_command` runs on the host outside the stock client's workspace sandbox,
creating, modifying, removing, changing `gate_timeout_seconds` on, or manually
running/recovering a routine with `gate_command` requires unsandboxed command
authority: agent and terminal MCP calls (`save_ox_routine`, `run_ox_routine`,
`recover_ox_routine_run`) require a verified YOLO session (`Level::Yolo`),
paired-device edits require terminal access on that host, and linked-host edits
require both routine access and the command grant (`may_run_commands`). OX
revalidates the authorizing grant before executing `gate_command`. The routine's
agent mode must fit within the caller's verified permissions.

On the owner, enable **Routine access** for the sending host in Worker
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
