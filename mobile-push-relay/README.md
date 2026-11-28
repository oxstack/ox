# OX Mobile push relay

The approval relay sends a fixed alert to an enrolled phone. The transport sends
iPhone alerts to APNs and Android alerts through FCM. The durable store keeps
registrations and queued events for a single-container pilot. Node 22.13 or
newer runs the local tests.

```sh
node --test mobile-push-relay/test/*.test.js
```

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
`retryDelayMs` (5 seconds) and an injectable `now` function. Tests move `now`
forward instead of sleeping.

### What the store keeps

The schema holds the opaque host id, the opaque paired-installation id, the
provider (`apns` or `fcm`), the provider routing token while the registration
is active, a registration generation, the opaque event reference, the event
expiry, delivery state and attempts, and one fixed-window enqueue counter per
host. It has no column for a prompt, session content, pairing private key or
approval decision. Unknown input fields are refused, so a caller cannot
smuggle content through the store API.

The database file contains provider routing tokens. Protect it like any other
credential store, and do not put it in logs or a shared backup. Errors carry a
short code only (`open`, `schema`, `closed`); validation errors carry only a
field name. Neither includes a token, an identifier value or a database path.

Revocation sets the registration to `revoked` and removes its routing token
from the logical row in the same transaction as the delivery invalidation. A
revoked registration stores no token, and a new registration for the same
binding is what stores one again. SQLite can still retain the old bytes in a
WAL frame, a free page or a backup taken before the revocation, so treat the
whole file and its backups as credentials until they are destroyed under the
retention policy below.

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
  Delete revoked registrations and their deliveries together; do not delete an
  `active` registration that a phone still uses. `enqueue_windows` rows can be
  dropped once their window is older than `enqueueWindowMs`.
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

- [Firebase Cloud Messaging HTTP v1](https://firebase.google.com/docs/cloud-messaging/send/v1-api)

- [Native approval notifications plan](https://github.com/oxstack/ox/issues/95)
- [Apple APNs token authentication](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns)
