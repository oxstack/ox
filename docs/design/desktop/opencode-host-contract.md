# Hosted OpenCode contract

The hosted implementation uses the HTTP session API in stock OpenCode. The initial contract below was verified against 1.19.6. It exposes bounded history and pending approvals alongside live events. The existing OX host retains the authoritative session registry and publishes its own desktop and phone snapshots. Antigravity's transport and runtime capability boundaries in [#56](https://github.com/oxstack/ox/pull/56) provide the OX integration pattern.

## Initial contract verification

```sh
python3 desktop/tests/opencode_host_contract.py /path/to/opencode /path/to/ox
```

The fixture starts the real OpenCode server and passes an OX alias through the Rust gateway to a temporary Messages provider. It uses isolated Git repositories, local authentication, and synthetic credentials. Run a fixed CI reference alongside the upstream stable release and record the supplied version.

- **Session identity.** OpenCode's authenticated loopback server created, read, and reopened the same session after process restart. The project directory routes the request. The same authenticated client could read a known session ID using another repository directory in the same data store. An independent OpenCode store returned 404.
- **History and events.** An asynchronous prompt streamed text. After disconnect, a bounded history query recovered the missed text and identified the same part. Reconnecting with `Last-Event-ID` did not replay the old delta before the next turn. History pagination supplied a cursor for the previous page. [OpenCode session API](https://github.com/anomalyco/opencode/blob/v1.19.6/packages/opencode/src/server/routes/instance/httpapi/groups/session.ts) · [Event implementation](https://github.com/anomalyco/opencode/blob/v1.19.6/packages/opencode/src/server/routes/instance/httpapi/handlers/event.ts)
- **Approvals.** The event and pending-approval list identified the same session and native request. Allow once executed a fixture command once, reject created no output file, and stale replies returned 404 after resolution. The host can read the pending list after reconnect. [Permission API](https://github.com/anomalyco/opencode/blob/v1.19.6/packages/opencode/src/server/routes/instance/httpapi/groups/permission.ts)
- **Stop.** Aborting during provider streaming reached idle without the buffered tail. Aborting a turn with an open permission returned success and reported idle while the native approval was still present. Rejecting that exact stale approval cleared it without running the command.

## Host implementation gates

1. **Child process and scope.** Own an authenticated private loopback child for the approved runtime route. Bind the child and its OpenCode data directory to the exact host, canonical project, and billing route. Register each session ID to that scope before exposing it in OX. Verify ownership for history, prompt, cancel, and approval actions. Keep the upstream provider credential in the OX gateway. Persist only stable session ownership and configuration references.
2. **Projection and recovery.** Subscribe to the directory's event stream, then read status, pending approvals, and the newest bounded history page from the same child. Identify records by session, message, and part ID. Reconcile against history after interruption and at terminal transitions, then publish through the existing OX sequence and snapshot machinery. Preserve the user's message IDs and the host's send state when a request has an ambiguous outcome.
3. **Cancellation and permissions.** Fence the active turn and close its OX approvals when stopping. Abort upstream, reconcile the pending list, and reject only the exact native approvals left by the fenced turn. Keep writes and new turns blocked for that session until the state is reconciled. Expose confirmed decisions through the existing host policy and ask tokens. Advertise approval actions backed by the installed runtime’s permission contract.
4. **Desktop and phone.** Test starting and reopening on the same model and account, an approval answered from either client, stale replies and mid-stream Stop, reopen after an OX host restart, and two simultaneously active worktrees or routes. Keep moves and handoffs gated by the versioned host ownership contract in [#66](https://github.com/oxstack/ox/pull/66).

The stock binary also advertises ACP. In the tested 1.19.6 implementation, ACP load reads and replays complete history. ACP resume reads up to 20 messages to restore settings and emits no history replay. HTTP gives the first adapter an explicit history cursor and pending-request reads. The OX transport can be revisited after a cross-client latency comparison. [ACP load and resume implementation](https://github.com/anomalyco/opencode/blob/v1.19.6/packages/opencode/src/acp/service.ts)

## The `/api` contract of OpenCode 2

OpenCode 2 replaced the session API above. The official 2.4.4 `opencode serve` returns its web page for `/global/health`, `/path`, `/session/status`, `/permission` and `/question`, and 405 for `POST /session`. Its `/openapi.json` describes the replacement under `/api` as experimental. The adapter (`desktop/ox-host/src/opencode/api.rs`) translates that contract into the shapes above, so the route controller is the same for both. Each row was read from the real server before it was parsed.

| Need | OpenCode 2.4.4 | What differs |
| --- | --- | --- |
| Health, identity | `GET /api/info` (401 without the Basic credential; the user name is always `opencode`) | `GET /api/location` reports the project and `GET /api/config` the config sources. No operation reports the state directory, so the adapter attests the project and the launch config directory only. |
| Session | `POST /api/session` with `title` and `model`, `GET /api/session/{id}`; replies are wrapped in `data` | The model is bound when the session is created. A session ID is readable from another project directory, as in OpenCode 1. |
| Prompt | `POST /api/session/{id}/prompt` with `id` and `text` | Sending the same `id` again returns the first item and starts no second run. |
| History | `GET /api/session/{id}/message`, newest first, with `cursor` | A cursor cannot be combined with `order`. The list also holds records that are not messages, such as the end of a run, and a cursor follows the oldest record too. An assistant message does not name its prompt; the adapter binds it to the nearest older user message. Text has no part ID; the adapter derives one from the message and the ordinal that the live text events carry. |
| Status | `GET /api/session/active` lists running sessions | Delegated work runs in background child sessions (`parentID`). A turn is idle when the session and the sessions it started are idle. |
| Events | `GET /api/event`, fields in `data`, a comment heartbeat every 15 seconds | `session.text.started`, `.delta` and `.ended` carry the live text. |
| Approval | `GET /api/permission/request`, `POST /api/session/{id}/permission/{request}/reply` with `decision` | The shell tool is `shell` and a compound command is listed as its simple commands, so the adapter reads the command from the tool call. A stale reply returns 404. |
| Question | `GET /api/form`, reply with `answer` by field key, `DELETE` to dismiss | A settled form returns 409. Forms of another kind have no OX view. |
| Stop | `POST /api/session/{id}/interrupt` | The interrupt also discards the pending approval, with no reply event. The adapter interrupts the running child sessions of the turn too. |
| Shutdown | none | There is no `/global/dispose`. On SIGTERM the server stopped a running shell tool in its own process group within the fixture's two seconds. |

## Independently tested Rust adapter

The adapter lives in the host package and reuses its existing blocking HTTP transport and OX's shared bounded SSE parser. It prepares separate cache, config, data, and state directories for each canonical owner. It takes the loopback address and authentication secret from the caller that started the child. Before accepting requests, it checks the health, status and permission responses, confirms the server requires authentication, and compares the native project, config and state paths with the owner's profile.

```sh
cargo test --locked --manifest-path desktop/Cargo.toml -p ox-host --lib
```

The unit tests exercise authenticated routes against a bounded loopback fixture. They cover owner partitioning, wrong-owner rejection, prompt model binding, history cursors, scoped SSE, and the cancellation fence after an ambiguous error. The stock fixture separately verifies the wire contract and reported paths on Linux.

## Route-owned child startup

`Hosted::start` launches the OX helper from an I/O worker. The helper reuses the catalog, gateway, and launch configuration from `ox opencode`. It binds gateway inference to the exact model alias in the host's route and gives OpenCode the profile's four XDG roots. An exclusive lock ensures one owner can start that profile. The helper scopes ephemeral credentials to the local launch. OX retains the upstream keys.

The helper reports the actual loopback listener and fresh Basic password over a private inherited Unix socket. The adapter attests the project and profile and verifies the API responses it needs. Closing the control peer asks OpenCode to dispose its instances, including tracked tool processes in separate groups. The final fallback reaps the helper's private group. The route controller reconciles ownership and cancellation state across host restarts.

```sh
python3 desktop/tests/opencode_host_bootstrap.py /path/to/opencode /path/to/ox
```

The Linux fixture occupies OpenCode's default TCP port, verifies the selected profile and authentication, rejects a duplicate launch, and checks the approved Bash process for inherited provider credentials. It then closes the owner socket with an active detached tool and verifies all three processes exit. A helper or stock process killed before it can dispose its instances is a separate abrupt-failure case. The local enrollment and device rollout are covered in the [route controller design](opencode-host-runtime.md).
