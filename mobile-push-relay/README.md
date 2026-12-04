# OX Mobile push relay

The approval relay sends a fixed alert to an enrolled phone. The transport sends
iPhone alerts to APNs and Android alerts through FCM. The durable store keeps
registrations and queued events for a single-container pilot. Node 22.13 or
newer runs the local tests.

```sh
cd mobile-push-relay && npm ci && npm test
```

## Running the relay

`npm start` in this directory runs the production entry point: it reads the
trusted configuration from mounted files named by `OX_RELAY_*` variables,
opens one SQLite store, creates only the configured provider adapters, and
serves the host API until `SIGTERM` or `SIGINT`. See [RUNNING.md](RUNNING.md)
for the variable table, the host credential and service account formats, the
shutdown bounds and the fixed startup failure codes.

For the self-operated container, see [CONTAINER.md](CONTAINER.md). The image
runs as a non-root user, installs only the locked production dependencies, and
expects the state directory and credential files as explicit mounts.

```sh
npm ci
npm start
```

There are no default live credentials and no credential discovery. The
listener defaults to `127.0.0.1`; it writes plain HTTP, so a deployment names
its private interface and terminates TLS at an ingress in front of it.

## APNs transport

```js
import { ApnsPushAdapter, createApnsHttp2Transport } from './src/index.js';

const transport = createApnsHttp2Transport();
const apns = new ApnsPushAdapter({
  key: apnsPrivateKeyPem,
  keyId: apnsKeyId,
  teamId: appleTeamId,
  topic: 'dev.ox.mobile',
  transport,
});

await apns.send({ routingToken, approvalRef, expiresAt });
transport.close();
```

An alert carries the fixed text “OX needs your approval” and an opaque
approval reference. The timeout is bounded by the event expiry. The transport
reuses an HTTP/2 connection to Apple and uses an ES256 provider token.
Send results distinguish provider acceptance, invalid device registrations,
credential failures and transient errors.

Durable enrollment, event deduplication, expiry-aware retries and per-host
rate limits live in `SqliteRelayStore` below. The deployment pilot still needs
a dedicated APNs key, an app enabled for push, and a TestFlight provisioning
profile with the production APNs entitlement. Local tests use throwaway
credentials and exercise the wire format without calling Apple.

## FCM transport

```js
import { FcmPushAdapter, createFcmHttpTransport } from './src/index.js';

const fcm = new FcmPushAdapter({
  projectId: firebaseProjectId,
  accessTokenProvider: () => getGoogleAccessToken(),
  transport: createFcmHttpTransport(),
});

await fcm.send({ routingToken, approvalRef, expiresAt });
```

The caller supplies a Google OAuth access token for the Firebase Messaging
scope. The transport uses the fixed FCM HTTP v1 endpoint, refuses redirects,
and bounds the notification TTL by the event expiry. The relay pilot needs
a Firebase service account authorized for the installed app.

For Android clients registered with a Firebase Installation ID, configure
the adapter with `targetField: 'fid'` and pass the installation ID as
`routingToken`. The default `targetField: 'token'` accepts existing FCM
registration tokens. Both send a single destination in the
[FCM HTTP v1 message](https://firebase.google.com/docs/reference/fcm/rest/v1/projects.messages).

The Android alert uses the app's `dev.ox.mobile.action.APPROVAL` intent action
and carries the opaque `approval_ref` in its data. The Firebase client
handles the notification directly so the tap can carry the typed intent. The
paired host remains responsible for looking up and authorizing the request.

The FCM adapter also accepts `approvalActions: true` for an opted-in,
compatible client. It requires a canonical approval reference and pairing
hint and sends the fixed data-only format `ox_approval_actions_v1`. The
Android app supplies the notification copy and authenticates button taps.
The host-facing relay API selects this format only for eligible deliveries.

### Optional pairing hint

For a validated delivery lease with a canonical, unpadded base64url
installation ID of 32 bytes, the dispatcher derives a version-1 pairing hint.
APNs carries it as `ox.pairing_hint` and FCM carries it as
`message.data.pairing_hint`. Both keep the existing `approval_ref` and generic
alert copy. Legacy installation IDs retain the original payload. The hint
comes from the validated lease, and the host API continues to accept only its
existing request fields. The hint is stable for an enrollment and gives the
phone a local pairing selector. Approval lookup and decisions remain on the
authenticated paired path. [Derivation and shared test vector](../docs/mobile-push-relay-host.md#paired-phone-settings)

### Session alerts

`POST /v1/notifications` may carry `"kind"` set to `finished`, `failed` or
`goal_reached`. Leaving it out is the existing approval: the event keeps its
approval reference and the wire payload is unchanged. A typed kind is accepted
only for an FCM registration whose installation id is the canonical 32-byte
base64url value, so the dispatcher can derive the pairing hint the session
payload requires. Its `eventRef` must be the host's canonical `s1_`-prefixed
session reference.

The delivery stores the kind. The dispatcher passes it only to the FCM adapter,
which renders the fixed copy and data `{kind, session_ref, pairing_hint}` with
no approval reference. APNs never receives a session kind. A typed kind for an
APNs registration is `422 {"error":"kind_unavailable"}` before a delivery or
an enqueue slot is created. `GET /v1/capabilities` reports whether this
deployment can carry a session alert at all ([Capabilities](#capabilities));
the host reads it before a typed session alert and sends nothing when it is
`0`. This server slice does not change the host's enrollment or opt-in
surfaces.

## Durable event storage

`SqliteRelayStore` is the pilot storage implementation. It uses the built-in
`node:sqlite` module and one SQLite file, so registrations, queued work, leases
and rate-limit windows survive a process restart. `RelayStore` is the async
contract a Postgres deployment implements later with the same method
semantics.

```js
import { Provider, PushDispatcher, SqliteRelayStore } from './src/index.js';

const store = new SqliteRelayStore({
  path: '/var/lib/ox-push-relay/relay.sqlite',
  enqueueLimit: 60,
  enqueueWindowMs: 60_000,
});

// hostId is already authenticated by the caller and opaque to the store.
await store.registerInstallation({
  hostId,
  installationId,
  provider: Provider.APNS,
  routingToken,
});

const accepted = await store.enqueueDelivery({
  hostId,
  installationId,
  eventRef: approvalRef,
  expiresAt,
});

const dispatcher = new PushDispatcher({
  store,
  adapters: { apns, fcm }, // each is an adapter with async send(request)
});

const result = await dispatcher.dispatchBatch({ limit: 10 });

await store.close();
```

### Dispatching a batch

`dispatchBatch` claims at most `limit` due deliveries one at a time, handles
each through the adapter for its provider, and only then claims the next. A
slow provider call therefore cannot consume the lease time of a later delivery
in the same batch. It calls `validateLease` immediately before every adapter
send, so a rotation, revocation, lease expiry or event deadline that landed
after the claim stops the send.

- `delivered` calls `completeDelivery`.
- `transient` calls `failDelivery` with the provider's Retry-After when it
  sent one. The store refuses a retry that would start at or after the event
  deadline, and `maxAttempts` bounds the retries.
- `provider_auth` is retryable. APNs drops its cached provider token, so the
  next bounded attempt signs a fresh one.
- `invalid_token`, `invalid_request` and `expired` settle that delivery as a
  permanent failure. The dispatcher does not revoke the registration: the
  provider answer may be for a token that a rotation already replaced, and
  revoking then would destroy the newer registration. The phone re-registers
  when it learns its token is dead.

A throw from an adapter, a lease check or a settlement write is isolated. The
lease stays outstanding and can be reclaimed after it expires; the aggregate
result counts it as `errors`. A bad batch request is rejected before any claim
with `InvalidInputError`; a storage failure while claiming reaches the caller
as the store's sanitized `StoreError`.

The returned object has `claimed`, `sent`, `delivered`, `retried`, `failed`,
`expired`, `staleLeases`, `skipped`, `errors` and a `results` array. A result
item carries only the opaque `deliveryId`, a fixed status word and, for an
error or skip, a fixed code (`no_adapter`, `unexpected_outcome`,
`lease_check_failed`, `send_failed`, `settle_failed`). It never carries the
routing token, the event reference or a provider reason or message.

The other constructor settings are `maxAttempts` (5), `leaseMs` (30 seconds),
`retryDelayMs` (5 seconds), `maxFencesPerHost` (1024) and an injectable `now`
function. Tests move `now` forward instead of sleeping.

### What the store keeps

The schema holds the opaque host id, the opaque paired-installation id, the
provider (`apns` or `fcm`), the provider routing token while the registration
is active, a registration generation, the opaque event reference, the event
expiry, the fixed alert kind, delivery state and attempts, and one fixed-window
enqueue counter per host. The version-2 schema adds `registration_fences`, one row per
`(host_id, installation_id)` with the newest versioned operation. A fence row
holds only the operation (`register` or `revoke`), the version and the
retention timestamps. A same-version `PUT` compares its provider and routing
token against the active registration row, so neither is copied into the fence.
A revoke fence may exist without a registration row: it is the tombstone for a
versioned revoke of a missing binding. The registration row also gains an
`ordered` marker, default `0` for a migrated version-1 row, that records that
the binding has seen a versioned operation. It has no column for a prompt,
session content, pairing private key or approval decision. The version-3 schema
adds a `kind` column on deliveries, default `approval` and constrained to the
fixed approval and session values. Unknown input fields are refused, so a
caller cannot smuggle content through the store API.

The database file contains provider routing tokens. Protect it like any other
credential store, and do not put it in logs or a shared backup. Errors carry a
short code only (`open`, `schema`, `closed`); validation errors carry only a
field name, and an ordering error carries nothing at all. None includes a
token, an identifier value or a database path.

Revocation sets the registration to `revoked` and removes its routing token
from the logical row in the same transaction as the delivery invalidation. A
revoked registration stores no token, and a new registration for the same
binding is what stores one again. SQLite can still retain the old bytes in a
WAL frame, a free page or a backup taken before the revocation, so treat the
whole file and its backups as credentials until they are destroyed under the
retention policy below.

The store migrates existing versions 1 through 4 to version 5 in a single
transaction. The additive migrations introduce registration fences, the
delivery kind, the registration's action capability, and the selected
delivery format in that order. Existing state, attempts, leases, next-attempt
times, timestamps, generations and dedup keys are kept. Earlier approvals
and registrations default to tray notifications.

### Delivery semantics

Provider delivery is **at-least-once**, not exactly-once. A claim leases a
delivery for a bounded time. If the relay dies after APNs or FCM accepted the
alert but before `completeDelivery`, the lease expires and another worker
claims the same event and sends it again. The unique key
`(hostId, registrationId, eventRef)` makes enqueue idempotent, so a retried
enqueue returns the same delivery; it does not make the provider send
idempotent. The phone must treat a repeated approval reference as the same
event.

- A delivery is claimed only while its registration is active, its generation
  is current and its event expiry is still ahead. Expired queued and leased
  deliveries are settled by the claim transaction and by `expireDeliveries()`.
- `completeDelivery` and `failDelivery` check the lease deadline inside their
  write transaction. A worker whose lease ran out, even before another claim
  reclaimed it, gets `stale_lease`; a completion cannot mark it delivered and
  a failure cannot retry or settle it. A live lease whose event deadline
  passed becomes `expired` from either call.
- A sender re-checks with `validateLease` immediately before it calls APNs or
  FCM. That covers a rotation, revocation, lease expiry or event expiry that
  landed after the claim. The check narrows the window; it cannot remove
  at-least-once redelivery.
- A new provider token or provider starts a new generation. A revocation uses
  the same `(hostId, installationId)` binding. Both invalidate every queued and
  leased delivery for that registration and leave every other host's state
  untouched. An invalidated delivery stays the record for that event
  reference; sending it again requires a new event reference.
- New enqueues consume a fixed window per host. Duplicates, expired events and
  rejected registrations do not consume a slot. The window is persisted, so a
  reopen does not reset it, and it is keyed only by host, so one host cannot
  rate-limit another.
- `failDelivery` returns a retry to `queued` only while attempts remain and the
  next attempt starts before the event expiry. The dispatcher settles a
  permanent token failure for that delivery alone; it does not revoke the
  registration, because the rejected token may already be an old generation.

For Postgres, implement `RelayStore` with a real transaction around
`claimDeliveries` (`SELECT … FOR UPDATE SKIP LOCKED`), the same unique key and
the same invalidation rules, including removing the token on revocation. Its
`validateLease` joins the registration and checks the current generation. The
interface is already asynchronous, so callers do not change.

### Retention

Delivery rows are also the enqueue deduplication record: a repeated
`(hostId, registrationId, eventRef)` returns the same row even after a reopen.
Terminal rows (`delivered`, `failed`, `expired`, `invalidated`) are therefore
kept, while delivery rows and their attempt counts accumulate. The store does
not run a background purge, so the pilot operator chooses the retention.

- Keep a terminal delivery for at least the longest event lifetime plus the
  client's retry window (a day is a safe starting point). Deleting it earlier
  lets a very late duplicate enqueue create a new delivery and send the alert
  again.
- Thereafter delete terminal rows in a maintenance transaction, oldest first.
  Do not delete a revoked registration whose `ordered` marker is set: that row
  is the finality record once its revoke fence is pruned. Legacy revoked rows
  (`ordered = 0`) and their deliveries may be deleted together, and an
  `active` registration that a phone still uses must stay. `enqueue_windows`
  rows can be dropped once their window is older than `enqueueWindowMs`.
- Do not delete `registration_fences` early. The store prunes only revoke
  fences, per host, after the operation lifetime; an active register fence is
  kept indefinitely, and a known revoked binding stays final through its
  `ordered` registration row. An operator purge that ignores `retain_until`, or
  that deletes an active fence, strands that versioned binding: the store
  refuses to order a new operation against a missing version rather than risk
  a rollback. Deleting the `ordered` row as well is what would let a legacy
  request reopen a versioned binding. The bounded per-host count is the
  intended growth limit, not a reason to shorten retention.
- `VACUUM` after a large purge if the file size matters. It is a physical
  rewrite, not a substitute for the credential handling above.
- The schedule is a deployment responsibility. Run it as the same user and
  against the same file, or not at all while the relay writes. A restore must
  not resurrect a token that a later revocation removed.

### The single-container pilot

The pilot assumes one relay container with one SQLite file on a dedicated
volume. The process may be restarted or replaced; do not run two long-lived
relays against the same file. Startup is safe when several processes open a
fresh file at the same time: the journal-mode switch is retried and the schema
version is read under the schema-creation write transaction, so exactly one
schema is created. That covers a container that starts a supervisor and a
worker together.

Give the store an existing directory owned by the relay user with mode `0700`
and mount only that directory as writable. The store creates `relay.sqlite`
and SQLite's `relay.sqlite-wal` and `relay.sqlite-shm` beside it; it does not
create a missing parent. Keep the directory off shared volumes and out of
container images, and back it up only with the same access control as the
token. A read-only or absent parent fails with `StoreError` code `open`, with
no path in the message.

## Host HTTP API

`createHostApi` in `src/http/host-api.js` is the request handler the OX host
calls to register a paired phone, revoke it and enqueue an approval alert. It
is not a server: the deployment supplies the listener and the store, a
separate worker claims deliveries and calls APNs or FCM, and this package
starts no process of its own. Import it directly; it is deliberately not
re-exported from `src/index.js`.

```js
import { createServer } from 'node:http';
import { createHostApi } from './src/http/host-api.js';

const handle = createHostApi({
  store,
  // Trusted runtime configuration, one entry per OX host. Generate each value
  // with generateHostCredential() from ./src/http/host-auth.js and deliver it
  // to that host out of band.
  hosts: [
    { hostId: 'host-…', credentials: [currentCredential, previousCredential] },
  ],
  maxBodyBytes: 8 * 1024, // default; may be lowered, never above 64 KiB
  maxNotificationLifetimeMs: 10 * 60_000, // default upper bound on expiry
});

// The deployment owns the listener. Tests use an ephemeral loopback port.
createServer(handle).listen(8080, '127.0.0.1');
```

### Trust and transport

**TLS is required at the deployment ingress.** The handler writes plain HTTP
and `createHostApi` creates no socket. Terminate TLS at the ingress in front of
the relay, never expose the handler on a plaintext port, and keep the relay
reachable only by the hosts it serves. Plain HTTP is only for a loopback test.

Only an OX host holds a credential. **The OX host pairs and authenticates its
phones locally and is the only caller of this API.** It decides when a device
is registered or removed and sends those events here; the relay does not learn
how a phone proved itself to the host. **There is no phone-to-relay pairing,
device-token or approval endpoint**, and a phone never talks to this API.

Each credential is 32 random bytes in base64url (43 characters), provisioned
from trusted runtime configuration. The relay indexes SHA-256 digests of the
credentials in memory and never keeps the raw values. Several credentials may
be listed for one host so a new one can be rotated in before the old one is
retired; a credential listed for two different hosts is a configuration error
and construction fails. Missing, malformed and unknown credentials all get the
same `401`. The credential in the request is the only source of the opaque
host id: a body field named `hostId` is an unknown field and is refused.

### Endpoints

Every request to one of these endpoints needs `Authorization: Bearer
<credential>`. The registration and notification endpoints also need
`Content-Type: application/json` (`charset=utf-8` is accepted) and a bounded
JSON body. Both capability endpoints take no request body and ignore the request
content type. Any other path, and any query string, is `404` before the
credential is read.

| Method | Path | Body | Success |
| --- | --- | --- | --- |
| `PUT` | `/v1/registrations` | `{"installationId","provider","routingToken"}` plus the optional envelope and `approvalActions` | `200 {"status":"registered"}` |
| `DELETE` | `/v1/registrations` | `{"installationId"}` plus the optional envelope | `200 {"status":"revoked"}` or `{"status":"not_registered"}` |
| `POST` | `/v1/notifications` | `{"installationId","eventRef","expiresAt"}` plus optional `kind`, `registrationVersion` and `approvalActions` | `202 {"status":"queued"}` or `{"status":"duplicate"}` |
| `GET` | `/v1/capabilities` | none | `200 {"sessionAlerts":1}` or `{"sessionAlerts":0}` |
| `GET` | `/v1/capabilities/approval-actions` | none | `200 {"approvalActions":1}` or `{"approvalActions":0}` |

`provider` is `apns` or `fcm`. A deployment creates adapters only for the
providers it configured, so a registration (`PUT`) for the other
provider is refused with `422 {"error":"provider_unavailable"}` before the
store is touched. The check runs after authentication and does not apply to
revocation (`DELETE`): an installation registered while that provider was
configured can still be removed. `expiresAt` is epoch milliseconds on the relay
clock; it must be in the future and no further ahead than
`maxNotificationLifetimeMs`. A repeated `(host, installation, eventRef)` returns
`duplicate` and is the same delivery, matching the store's at-least-once
semantics. The lifetime bound keeps a queued alert from outliving the approval
it points at; a deployment that needs longer-lived approvals raises it on
purpose.

Native alerts include `registrationVersion`, the positive safe integer echoed
by the last confirmed registration. The store checks it against the active
registration in the enqueue transaction. A version mismatch returns
`409 {"error":"stale"}` without adding a delivery or consuming enqueue capacity.

### Capabilities

`GET /v1/capabilities/approval-actions` reports whether this relay supports FCM
approval actions. The fixed response is `{"approvalActions":1}` when an FCM
adapter is configured and `{"approvalActions":0}` otherwise. Older relays return
`404` for this endpoint. Both responses indicate deployment support independently
of installation opt-in and delivery readiness.

`GET /v1/capabilities` answers one fixed object describing the deployment:

```json
{"sessionAlerts":1}
```

`sessionAlerts` is `1` when the deployment built the FCM adapter, and `0`
otherwise. The value comes from the same provider set that narrows
registration (`PushDispatcher.providers()`), so an APNs-only relay answers `0`
and also refuses an FCM registration. A standalone `createHostApi` without a
`providers` option keeps its default set of both and answers `1`. It reports a
deployment fact for a host that wants to detect session alert support before
offering it; it does not inspect a host, an installation or a credential, and
every authenticated host gets the same answer. The response is
`Cache-Control: no-store` and `Content-Type: application/json; charset=utf-8`,
and carries no credential, host id, routing token or configuration detail.
Only `GET` is accepted and the path must be exact. The route needs the bearer
credential but no request body or content type.

### Ordered registration

A `PUT` or `DELETE` on `/v1/registrations` may carry two extra fields:

```json
{"version": 42, "operationExpiresAt": 1764331200000}
```

`version` is a positive safe integer; `operationExpiresAt` is epoch
milliseconds on the relay clock. They travel together: supplying one without
the other is `400 {"error":"bad_request"}`. `operationExpiresAt` must be
strictly after the relay's clock inside the registration write transaction and
no more than five minutes ahead. A request that arrives at or after its
deadline is `409 {"error":"stale"}`; a deadline more than five minutes ahead is
`400 {"error":"bad_request"}`.

The relay keeps one fence per `(host, installation)` with the newest applied
version and operation. A versioned request is applied only when:

- its version is greater than the fence's, or
- it is the exact operation already recorded at that version: same operation,
  and for a `PUT` the same `provider` and `routingToken`.

A `DELETE` is final: once a binding has a versioned revoke, every later `PUT`
for that binding is refused, whatever version it carries, and even after the
revoke fence itself is pruned. A versioned `DELETE` of a binding that does not
exist records the tombstone first and answers the same
`200 {"status":"revoked"}` as one that had a token to remove, so an older
delayed `PUT` cannot create the binding and a retry is identical.

All ordering losses share one answer, `409 {"error":"stale"}`: an older
version, a same-version request with a different operation, provider or token,
an unversioned request for a binding that has ever been versioned (not merely
one that currently has a fence), and a `PUT` on a final revoked binding. The
answer does not say which case applied. A versioned success echoes the request
version:

| Request | Success body |
| --- | --- |
| unversioned `PUT` | `{"status":"registered"}` |
| versioned `PUT` | `{"status":"registered","version":N}` |
| unversioned `DELETE` | `{"status":"revoked"}` or `{"status":"not_registered"}` |
| versioned `DELETE` | `{"status":"revoked","version":N}` |

The envelope is optional and independent per binding. A host may keep using
the unversioned form for every installation it has never fenced; once it sends
a versioned operation for one binding, every later operation for that binding
must be versioned. Use a monotonically increasing version for each operation
and a fresh `operationExpiresAt` on every retry; an exact retry that has
outlived its deadline is stale just like any other late operation.

#### Approval actions

A versioned `PUT` may add one boolean capability:

```json
{"version": 43, "operationExpiresAt": 1764331200000, "approvalActions": true}
```

`approvalActions: true` records that the installation renders the approval's
action buttons rather than the legacy alert. It is accepted only with the
ordering envelope, `"provider": "fcm"` and a canonical 32-byte base64url
`installationId`; anything else is `400 {"error":"bad_request"}`. Omitted or
`false` is the legacy alert, so a client that never sends the field keeps
registering as before. The same-version repeat must match the recorded
capability like it matches the provider and token; a different capability at
the same version is `409 {"error":"stale"}`. A different capability at a newer
version is applied and starts a generation like a token rotation, invalidating
queued and leased deliveries from the old generation, so a downgrade cannot
deliver an alert queued for the other format. The capability is never echoed in
a response.

An eligible approval `POST` can request `approvalActions: true` with the
confirmed `registrationVersion`, a canonical approval reference and a
canonical installation id. The relay selects the action format when the
matching registration recorded support. Otherwise it queues the standard
tray notification. The selected format stays with the queued delivery and
its retries. Session notifications retain their existing format.

### Fence retention and growth

The relay keeps at most `maxFencesPerHost` fences (1024 by default) for one
host.

An active register fence is never pruned by time. A host that restarts and
still holds an old token can compute a fresh `operationExpiresAt`, so pruning
the fence would let that older generation roll back a live rotation. The fence
for an active binding stays for as long as the registration row does.

A revoke fence for a known binding can be pruned five minutes after its last
accepted operation. The registration row stays `revoked` and `ordered`, with
no routing token. It continues to refuse every register for that binding and
keeps revoke retries idempotent without consuming a fence slot.

A revoke of a missing binding keeps its tombstone indefinitely. It has no
registration row to preserve finality, and an unversioned request has no
operation deadline. A fresh pairing needs a new `installationId`.

When the host's set is full, the new operation is refused with
`429 {"error":"fence_capacity"}`. If a revoke fence for a known binding will
age out, the reply carries a `Retry-After` based on the earliest such fence.
Active bindings and missing-binding tombstones keep their slots. The
per-host cap bounds retained fences, and an operator raises it deliberately.

### Body limits

A body is one flat UTF-8 JSON object with scalar values and exactly the fields
above. An array, `null`, invalid UTF-8, invalid JSON, a duplicate key, an
unknown field or a wrong value type is `400 {"error":"bad_request"}`. The
handler keeps at most `maxBodyBytes` of a request: a larger declared
`Content-Length` is refused before reading, and a streamed body is answered
with `413` and its connection closed at the first byte past the bound, without
waiting for the client to finish sending. Every response is a fixed string
under 128 bytes.

The bound is on bytes, not on time. An under-limit body that trickles in is
still a slow request, and this handler adds no timer: the deployment's server
or TLS ingress must set header and body read timeouts in front of it.

### Responses

Every response carries `Cache-Control: no-store` and
`Content-Type: application/json; charset=utf-8`. Bodies are fixed statuses and
never contain a credential, a provider token, a host id, another host's data or
a value copied from the request.

| Status | Body | Meaning |
| --- | --- | --- |
| `400` | `{"error":"bad_request"}` | malformed body, field or value |
| `400` | `{"error":"expired"}` | `expiresAt` has passed |
| `400` | `{"error":"expiry_too_far"}` | beyond `maxNotificationLifetimeMs` |
| `401` | `{"error":"unauthorized"}` | missing, malformed or unknown credential |
| `404` | `{"error":"not_found"}` | unknown path or a query string |
| `404` | `{"error":"not_registered"}` | this host has no such installation |
| `405` | `{"error":"method_not_allowed"}` | `Allow` lists the accepted methods |
| `409` | `{"error":"stale"}` | versioned ordering loss; the operation was not applied |
| `410` | `{"error":"revoked"}` | the installation was revoked |
| `413` | `{"error":"payload_too_large"}` | body over `maxBodyBytes` |
| `415` | `{"error":"unsupported_media_type"}` | not `application/json` |
| `422` | `{"error":"provider_unavailable"}` | this deployment configured no adapter for the registration's provider |
| `422` | `{"error":"kind_unavailable"}` | a session kind for an installation whose provider or identifier cannot carry it |
| `429` | `{"error":"fence_capacity"}` | host fence set full; `Retry-After` only when a revoke fence will age out |
| `429` | `{"error":"rate_limited"}` | host enqueue window full; see `Retry-After` |
| `500` | `{"error":"internal"}` | unexpected handler failure |
| `503` | `{"error":"store_unavailable"}` | the store failed or is closed |

`429` carries `Retry-After` in whole seconds, derived from the store's
`retryAfterMs`: the remainder of the enqueue window, or the earliest revoke
fence that will age out. When no fence will age out, `fence_capacity` omits
`Retry-After`. A store error is
logged nowhere and reported only as `503`; the handler never includes the
store's message, a database path or request input. The handler logs nothing at
all, so a rejected credential and the request that carried it are never written
down.

## Relay service lifecycle

`createRelayService` in `src/service.js` (also exported from `src/index.js`) is
the composition root for one relay process. It wires the host HTTP API and the
dispatcher to dependencies the deployment owns, opens one listener and runs one
dispatch loop:

```js
import { createRelayService } from './src/index.js';

const service = createRelayService({
  store, // an open RelayStore; the service never opens or closes it
  hosts: [{ hostId, credentials: [currentCredential] }],
  adapters: { apns, fcm },
});

const { address, family, port } = await service.start();
// ...
const { drained } = await service.stop();
if (drained) await store.close();
```

The listener defaults to `127.0.0.1` on an ephemeral port (`0`), so tests and a
local run cannot collide or be reached from another machine. A deployment names
its private interface and a fixed port. `start()` resolves with the bound
address; `address()` returns it while the listener is open and `null` before
start and after stop. `stop()` is idempotent, and a stopped service cannot
start again; create another one over the same store instead.

The host API accepts a registration only for a provider in the adapter set the
service built, so an APNs-only service answers an FCM registration with `422
{"error":"provider_unavailable"}` and the reverse. That set comes from the
adapters `PushDispatcher` validated. A standalone `createHostApi` without a
`providers` option keeps accepting both providers, as before; pass `providers`
to narrow it.

### Bounds and the dispatch loop

| Setting | Default | Meaning |
| --- | --- | --- |
| `headersTimeoutMs` | 5 s | the client must finish the headers |
| `requestTimeoutMs` | 10 s | the client must finish the whole request |
| `keepAliveTimeoutMs` | 5 s | an idle connection is closed |
| `batchLimit` | 1 | deliveries per `dispatchBatch` |
| `idleDelayMs` | 500 ms | wait after a claim that found nothing |
| `minBackoffMs` | 1 s | first wait after a failed batch |
| `maxBackoffMs` | 30 s | ceiling for the doubling failure wait |
| `shutdownTimeoutMs` | 15 s | grace period for requests and the active batch |

`headersTimeoutMs` must not exceed `requestTimeoutMs`. Node checks those timeouts
on an interval; the service sets it to at most one second so a short bound is
not delayed by Node's 30-second default. Every value is validated before the
service binds anything.

There is exactly one loop and it awaits each `dispatchBatch` before the next, so
batches never overlap. A batch of one delivery is the default because the
dispatcher drains a whole batch after a stop begins; one delivery keeps shutdown
bounded by one provider call. An empty store sleeps for `idleDelayMs`. A batch
that throws, or that reports delivery errors or skipped deliveries, doubles its
wait from `minBackoffMs` up to `maxBackoffMs`; a healthy batch resets it. The
loop writes no logs and contains every failure: `stats()` reports `state`,
`batches`, `workerErrors`, `deliveryErrors`, `deliverySkips`, `serverErrors` and
`inFlight`, all numbers and fixed state words, never an identifier, token or
error message.

### Stop, ownership and blocked adapters

`stop()` closes the listener, closes idle keep-alive connections, wakes the
loop, and waits at most `shutdownTimeoutMs` for the current batch. It then waits
for the listener to close, forcing remaining connections if that also runs past
the deadline. Closing those connections has a final wait of up to one second.
It returns `{ drained: true }` when the batch and all active HTTP handlers
have finished. It returns `{ drained: false }` if either remains active at
the deadline. When outstanding work settles, `stats().inFlight` turns false.

The service owns only the listener, its timers and the loop. The injected
`store` and `adapters` stay the caller's: the service never calls `store.close()`
or an adapter's `close()`. After a timed-out stop, wait for outstanding work
before closing the store, or let the process exit. An abandoned delivery
stays leased; the store reclaims it after the lease expires, and delivery is
at-least-once, so the next worker may send the same approval again. The service
itself never starts that duplicate batch.

### TLS ingress

The listener writes plain HTTP and must not be exposed. Terminate TLS at an
ingress in front of the relay, keep the relay reachable only by the OX hosts it
serves, and do not configure the ingress to log request headers or bodies: the
host credential travels in `Authorization` and a provider routing token travels
in a request body. The service starts no socket until `start()` and logs
nothing at all.

### Pilot hosting

Run one long-lived relay process on a host or in a container with a private
persistent volume for SQLite. Before accepting registrations, check outbound
TLS to `api.push.apple.com:443` with HTTP/2 and to `fcm.googleapis.com:443`
and `oauth2.googleapis.com:443` from the actual relay runtime. Then send a
test alert to an opted-in signed iPhone and Android installation using the
dedicated credentials for those builds. Test cold-start routing for a live
approval, a resolved approval, and an offline paired host. [Container setup](CONTAINER.md)

Vercel Functions provide per-instance scratch space and impose an invocation
duration limit. Hosting there would require a shared durable store and a
dispatcher that wakes within the two-minute event expiry. Hobby cron runs
at most once a day. [Vercel function storage](https://vercel.com/docs/functions/runtimes#file-system-support) · [Vercel cron limits](https://vercel.com/docs/schedules/cron-jobs/usage-and-pricing)

Vercel Hobby is for personal, non-commercial use. Its Git integration
excludes organization-owned repositories. [Hobby plan](https://vercel.com/docs/plans/hobby) · [Vercel limits](https://vercel.com/docs/limits)

- [Firebase Cloud Messaging HTTP v1](https://firebase.google.com/docs/cloud-messaging/send/v1-api)
- [Host configuration](../docs/mobile-push-relay-host.md)
- [Native approval notifications plan](https://github.com/oxstack/ox/issues/95)
- [Apple APNs token authentication](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns)
