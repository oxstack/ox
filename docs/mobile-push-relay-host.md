# Approval relay host configuration

Native enrollment uses an optional file, `mobile-push-relay.json`, in the
existing OX host state directory. This document describes the file format.
The enrollment and delivery paths are introduced separately. `ox host status` prints the state
directory, usually `$XDG_STATE_HOME/ox/host` on Linux, falling back to
`~/.local/state/ox/host` when `XDG_STATE_HOME` is unset. On macOS the fallback
is `~/Library/Application Support/ox/host`.

The file must be a regular file owned by your user with no group or other
permissions. It must not be a symlink and must be at most 4096 bytes. For a
self-operated relay ([`mobile-push-relay`](../mobile-push-relay/README.md)) it
has exactly two string fields:

```json
{
  "origin": "https://relay.example",
  "credential": "<43-character base64url value>"
}
```

- `origin` is a canonical HTTPS origin: no path, query, fragment, userinfo or
  trailing slash.
- `credential` is the relay's 32-byte bearer value, written as 43 base64url
  characters.

For the stateless push worker
([`mobile-push-worker`](../mobile-push-worker/README.md)) it has the origin
alone:

```json
{
  "origin": "https://push.example"
}
```

The worker keeps no registration and gives a host no credential. With this
form the host settles an enrollment or a revocation in its own state file
without a request, and sends the phone's provider, routing token and pairing
hint with each alert to `POST /v2/push`, in place of the installation id. The
rest of this document applies to both forms unless it names the relay's
registration.

Create the file with mode `0600`, for example:

```sh
chmod 600 "$STATE_DIR/mobile-push-relay.json"
```

The host does not read either value from the environment. It does not follow a
symlink, refuses a FIFO without blocking, and reads no more than 4096 bytes. A
missing file produces no configuration. The loader returns a fixed diagnostic
for a malformed or unsafe file and keeps the file contents private.

## Native push enrollment state

The enrollment store keeps `mobile-push-enrollment.json` in the same state directory. It
holds one enrollment per already-paired device: the relay installation id, the
push provider, the routing token while the registration is live, an operation
generation and any pending registration or revocation. The file is mode `0600`
in the private state directory and at most 256 KiB.

New enrollments default to 32 entries so a relay outage cannot fill the state
file with pending work and prevent existing devices from rotating or revoking.
Set `OX_HOST_PUSH_MAX_ENROLLMENTS` in the host process environment and restart
to change that limit. Set it to `0` to disable the count limit. The file-size
bound still applies. Lowering the count keeps existing enrollments readable
and revocable.

A registration or rotation is pending, and no delivery is enabled, until the
relay confirms it. A local revocation takes effect immediately, removes the
routing token and keeps a tombstone until the relay confirms the revocation;
that confirmation removes the tombstone and frees its slot, so a later
enrollment gets a fresh installation id. A confirmation must match both the
installation id and the generation, and the delivery integration uses one operation
at a time per installation.

The file contains provider routing tokens. Protect the state directory and its
backups as credentials. Diagnostics never include a token or the file path.

## Approval and question alerts

While `mobile-push-relay.json` is present, the host's notification watcher runs
even when the browser has no push subscription. Each new live approval or
question ask is turned into one alert per durable, active enrollment whose
device is still a live paired phone. The alert carries only the relay
installation id, an opaque reference derived from the exact ask token and a
short expiry (two minutes, or the relay client's shorter bound). A title,
prompt, path, thread name, bearer credential or provider routing token never
reaches the enqueue request.

Each alert follows the phone's own notification preferences, the same ones
Web Push uses: the master switch and the approval and question choices. A
phone that turned approvals off gets no approval alert.

With the stateless worker the host also sends a finished or failed session,
and a reached goal in place of the finished alert for a phone that asked for
goal alerts. The body names the kind (`question`, `finished`, `goal_reached`,
`failed`; an approval leaves it out) and the worker shows its own fixed words
for it. The reference of a session event is a digest of the thread and the
feed position, used only to tell alerts apart, and the alert lives up to ten
minutes. A relay with a credential has copy for approvals only and is sent
asks only.

The host reads the enrollment again immediately before each enqueue, so a
rotation, local revocation or removed pairing in between stops that send. The
reference is deterministic, so a repeated `(installation, reference)` is the
relay's existing delivery rather than a second alert. There are no retries: an
error, a full bounded queue or an answered ask drops that alert. A reconnect
cancels the asks it can no longer trust and does not replay a snapshot.

When the relay file is removed or its origin or credential changes, an open
notification feed stops enqueueing with its previous configuration. Restart
the host after changing the relay file. When moving to a different relay,
disable enrollment while the old relay is available, then opt in again after
the restart so the new relay can register the phone.

The host sends the optional `registrationVersion` with the durable generation
it read immediately before the enqueue. A relay that understands it checks the
ordered host generation atomically and refuses an alert for a rotated or
revoked binding; an older relay ignores the extra field. The relay still
checks the registration generation and the event expiry at dispatch, and a
revocation invalidates that registration's queued deliveries. The remaining
window is a local revocation committed after the host's final read but before
the relay receives its revocation: the short expiry bounds how long that one
alert can be dispatched.

## Paired-phone settings

A paired phone uses the existing signed settings request to read or change its
own native push enrollment. The caller is the authenticated paired device; the
request carries no device id, and an expired, removed, desktop or worker-host
pairing is refused. The existing requests keep their one-field reply:

```json
{"status": "not_configured"}
```

| Request | Effect |
| --- | --- |
| `{"action":"native_push_status"}` | Read the current state. |
| `{"action":"native_push_status","routing_hint_version":1}` | Read the current state and this phone's opaque routing hint when its enrollment is enabled. |
| `{"action":"native_push_enable","provider":"apns","routing_token":"..."}` | Record this phone's opt-in. `provider` is `apns` or `fcm`; the token is the provider routing token. |
| `{"action":"native_push_disable"}` | Make this phone ineligible at once and revoke it at the relay. |

`status` is one of:

- `not_configured` — no usable relay configuration, or the host cannot read
  its enrollment state. The rest of the settings service is unaffected.
- `disabled` — no enrollment, or a local revocation is still waiting for the
  relay.
- `pending` — a first registration or a rotation is waiting for the relay.
- `enabled` — the relay confirmed the current provider and routing token.

A reply never contains a routing token, an installation id, a generation or a
diagnostic. Relay work happens in the background; a timeout is not success and
only the relay's answer for the exact operation generation settles the record.
A local revocation is written before the relay is told, so delivery stops even
when the relay cannot be reached.

An enabled version-1 status reply adds the string field `routing_hint`.
Other statuses omit it. Hosts that lack version-1 support reject the extended
request. The client can retry the original status request to read enrollment
state from such hosts.

The version-1 hint is unpadded base64url of SHA-256 over the UTF-8 bytes of
`ox.push_pairing_hint.v1`, one zero byte, and the ASCII bytes of the installation
ID as written on the host-to-relay wire. The ID text is hashed directly. For
the installation ID `AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA`, the hint is
`AotRyyBJqaA9SJpj5QmKEth9c6Q0fAgK1whvlSmTBmQ`. The hint survives a confirmed
provider token rotation and changes when a completed revocation is followed
by a new enrollment. The phone can use it as an enrollment selector. Approval
lookup and decisions still use the authenticated pairing and the live ask.
