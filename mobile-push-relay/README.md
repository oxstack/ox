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

## Durable event storage

`SqliteRelayStore` is the pilot storage implementation. It uses the built-in
`node:sqlite` module and one SQLite file, so registrations, queued work, leases
and rate-limit windows survive a process restart. `RelayStore` is the async
contract a Postgres deployment implements later with the same method
semantics.

```js
import { Provider, SqliteRelayStore } from './src/index.js';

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

for (const lease of await store.claimDeliveries({ limit: 10 })) {
  // lease.routingToken is the only secret a claim returns. Do not log it.
  const outcome = await apns.send({
    routingToken: lease.routingToken,
    approvalRef: lease.eventRef,
    expiresAt: lease.expiresAt,
  });
  if (outcome.status === 'delivered') {
    await store.completeDelivery({ leaseId: lease.leaseId });
  } else if (outcome.status === 'transient') {
    await store.failDelivery({
      leaseId: lease.leaseId,
      retryable: true,
      retryAfterMs: outcome.retryAfterMs,
    });
  } else {
    await store.failDelivery({ leaseId: lease.leaseId, retryable: false });
  }
}

await store.close();
```

The other constructor settings are `maxAttempts` (5), `leaseMs` (30 seconds),
`retryDelayMs` (5 seconds) and an injectable `now` function. Tests move `now`
forward instead of sleeping.

### What the store keeps

The schema holds the opaque host id, the opaque paired-installation id, the
provider (`apns` or `fcm`), the provider routing token, a registration
generation, the opaque event reference, the event expiry, delivery state and
attempts, and one fixed-window enqueue counter per host. It has no column for a
prompt, session content, pairing private key or approval decision. Unknown
input fields are refused, so a caller cannot smuggle content through the store
API.

The database file contains provider routing tokens. Protect it like any other
credential store, and do not put it in logs or a shared backup. Errors carry a
short code only (`open`, `schema`, `closed`); validation errors carry only a
field name. Neither includes a token, an identifier value or a database path.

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
  next attempt starts before the event expiry. A permanent token failure should
  revoke that installation; this storage slice does not decide provider
  outcomes on the caller's behalf.

For Postgres, implement `RelayStore` with a real transaction around
`claimDeliveries` (`SELECT … FOR UPDATE SKIP LOCKED`), the same unique key and
the same invalidation rules. The interface is already asynchronous, so callers
do not change.

- [Firebase Cloud Messaging HTTP v1](https://firebase.google.com/docs/cloud-messaging/send/v1-api)

- [Native approval notifications plan](https://github.com/oxstack/ox/issues/95)
- [Apple APNs token authentication](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns)
