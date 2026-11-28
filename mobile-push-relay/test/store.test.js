import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { InvalidInputError, StoreError } from '../src/errors.js';
import { DeliveryState, EnqueueStatus, Provider, RelayStore } from '../src/store/relay-store.js';
import { SqliteRelayStore } from '../src/store/sqlite-store.js';
import { NOW } from './helpers.js';

const HOST_A = 'host-alpha';
const HOST_B = 'host-bravo';
const INSTALL_A = 'install-alpha';
const INSTALL_B = 'install-bravo';
const TOKEN_A = `apns-${'a'.repeat(59)}`;
const TOKEN_B = `apns-${'b'.repeat(59)}`;

function eventRef(label) {
  return label.padEnd(24, 'A');
}

/**
 * A store file plus a mutable clock. `open()` may be called again after
 * `close()` to prove that state is on disk.
 */
function workspace(t, overrides = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'ox-relay-store-'));
  const path = join(dir, 'relay.sqlite');
  let now = NOW;
  const opened = [];

  const open = (extra = {}) => {
    const store = new SqliteRelayStore({
      path,
      now: () => now,
      maxAttempts: 3,
      leaseMs: 1_000,
      retryDelayMs: 0,
      enqueueLimit: 20,
      enqueueWindowMs: 1_000,
      ...overrides,
      ...extra,
    });
    opened.push(store);
    return store;
  };

  t.after(async () => {
    for (const store of opened) await store.close();
    rmSync(dir, { recursive: true, force: true });
  });

  return {
    path,
    open,
    clock: {
      get now() {
        return now;
      },
      advance(ms) {
        now += ms;
      },
      set(value) {
        now = value;
      },
    },
  };
}

function register(store, overrides = {}) {
  return store.registerInstallation({
    hostId: HOST_A,
    installationId: INSTALL_A,
    provider: Provider.APNS,
    routingToken: TOKEN_A,
    ...overrides,
  });
}

function enqueue(store, event, overrides = {}) {
  return store.enqueueDelivery({
    hostId: HOST_A,
    installationId: INSTALL_A,
    eventRef: event,
    expiresAt: NOW + 60_000,
    ...overrides,
  });
}

test('a new provider token starts a generation and invalidates queued work', async (t) => {
  const { open, clock } = workspace(t);
  const store = open();
  assert.ok(store instanceof RelayStore);

  const first = await register(store);
  assert.equal(first.created, true);
  assert.equal(first.rotated, false);
  assert.equal(first.registration.generation, 1);
  assert.equal(first.registration.state, 'active');
  assert.equal(first.registration.provider, 'apns');
  assert.equal(first.registration.hostId, HOST_A);
  assert.equal(first.registration.installationId, INSTALL_A);
  assert.equal(first.registration.createdAt, NOW);
  assert.equal('routingToken' in first.registration, false);

  const one = await enqueue(store, eventRef('event-one'));
  const two = await enqueue(store, eventRef('event-two'));
  assert.equal(one.status, EnqueueStatus.QUEUED);
  assert.equal(two.status, EnqueueStatus.QUEUED);

  const rotated = await register(store, { routingToken: TOKEN_B });
  assert.equal(rotated.created, false);
  assert.equal(rotated.rotated, true);
  assert.equal(rotated.registration.registrationId, first.registration.registrationId);
  assert.equal(rotated.registration.generation, 2);
  assert.equal(rotated.invalidatedDeliveries, 2);
  assert.deepEqual(await store.claimDeliveries(), []);

  const duplicate = await enqueue(store, eventRef('event-one'));
  assert.equal(duplicate.status, EnqueueStatus.DUPLICATE);
  assert.equal(duplicate.delivery.state, DeliveryState.INVALIDATED);

  const fresh = await enqueue(store, eventRef('event-three'));
  assert.equal(fresh.status, EnqueueStatus.QUEUED);
  const [lease] = await store.claimDeliveries();
  assert.equal(lease.routingToken, TOKEN_B);
  assert.equal(lease.attempt, 1);
  assert.equal(lease.eventRef, eventRef('event-three'));

  const unchanged = await register(store, { routingToken: TOKEN_B });
  assert.equal(unchanged.rotated, false);
  assert.equal(unchanged.registration.generation, 2);

  clock.advance(10);
  const later = await register(store, { routingToken: TOKEN_A });
  assert.equal(later.rotated, true);
  assert.equal(later.registration.generation, 3);
});

test('revocation uses the same host and installation binding', async (t) => {
  const { open } = workspace(t);
  const store = open();
  await register(store);
  await enqueue(store, eventRef('revoked-event'));

  const otherHost = await store.revokeInstallation({
    hostId: HOST_B,
    installationId: INSTALL_A,
  });
  assert.equal(otherHost.status, 'not_found');
  assert.equal((await store.claimDeliveries({ hostId: HOST_A })).length, 1);

  const revoked = await store.revokeInstallation({
    hostId: HOST_A,
    installationId: INSTALL_A,
  });
  assert.equal(revoked.status, 'revoked');
  assert.equal(revoked.invalidatedDeliveries, 1);
  assert.equal(revoked.registration.state, 'revoked');

  assert.equal(
    (await enqueue(store, eventRef('after-revoke'))).status,
    EnqueueStatus.REVOKED,
  );
  assert.deepEqual(await store.claimDeliveries(), []);

  const again = await store.revokeInstallation({
    hostId: HOST_A,
    installationId: INSTALL_A,
  });
  assert.equal(again.status, 'revoked');
  assert.equal(again.invalidatedDeliveries, 0);

  // A fresh registration for the same binding reactivates it as a new
  // generation; revocation is not a permanent ban on the pairing.
  const reactivated = await register(store, { routingToken: TOKEN_B });
  assert.equal(reactivated.rotated, true);
  assert.equal(reactivated.registration.state, 'active');
  assert.equal(reactivated.registration.generation, 2);
  assert.equal(
    (await enqueue(store, eventRef('after-revoke'))).status,
    EnqueueStatus.QUEUED,
  );
});

test('reopen keeps registrations, deliveries, leases and dedup state', async (t) => {
  const { open, clock } = workspace(t);
  let store = open();
  const registration = await register(store);
  const queued = await enqueue(store, eventRef('persisted-event'));
  assert.equal(queued.status, EnqueueStatus.QUEUED);
  await store.close();

  store = open();
  const duplicate = await enqueue(store, eventRef('persisted-event'));
  assert.equal(duplicate.status, EnqueueStatus.DUPLICATE);
  assert.equal(duplicate.delivery.deliveryId, queued.delivery.deliveryId);
  assert.equal(duplicate.delivery.registrationId, registration.registration.registrationId);

  const [firstLease] = await store.claimDeliveries({ limit: 1 });
  assert.equal(firstLease.attempt, 1);
  assert.equal(firstLease.deliveryId, queued.delivery.deliveryId);
  assert.equal(firstLease.routingToken, TOKEN_A);
  await store.close();

  store = open();
  clock.advance(500);
  assert.deepEqual(await store.claimDeliveries(), [], 'an unexpired lease is not reclaimed');
  clock.advance(501);
  const [reclaimed] = await store.claimDeliveries();
  assert.equal(reclaimed.deliveryId, firstLease.deliveryId);
  assert.equal(reclaimed.attempt, 2);

  assert.deepEqual(await store.completeDelivery({ leaseId: reclaimed.leaseId }), {
    status: 'delivered',
  });
  assert.deepEqual(await store.claimDeliveries(), []);
  await store.close();

  store = open();
  const delivered = await enqueue(store, eventRef('persisted-event'));
  assert.equal(delivered.status, EnqueueStatus.DUPLICATE);
  assert.equal(delivered.delivery.state, DeliveryState.DELIVERED);
});

test('two store instances cannot claim the same live lease', async (t) => {
  const { open, clock } = workspace(t);
  const workerA = open();
  const workerB = open();
  await register(workerA);
  await enqueue(workerA, eventRef('shared-file-event'));

  const [leaseA] = await workerA.claimDeliveries();
  assert.equal(leaseA.attempt, 1);
  assert.deepEqual(await workerB.claimDeliveries(), []);

  clock.advance(1_001);
  const [leaseB] = await workerB.claimDeliveries();
  assert.equal(leaseB.deliveryId, leaseA.deliveryId);
  assert.equal(leaseB.attempt, 2);
  assert.deepEqual(await workerB.completeDelivery({ leaseId: leaseB.leaseId }), {
    status: 'delivered',
  });
  assert.deepEqual(await workerA.claimDeliveries(), []);
});

test('one installation can be bound independently on two hosts', async (t) => {
  const { open } = workspace(t);
  const store = open();
  const hostA = await register(store);
  const hostB = await register(store, {
    hostId: HOST_B,
    provider: Provider.FCM,
    routingToken: TOKEN_B,
  });
  assert.notEqual(hostA.registration.registrationId, hostB.registration.registrationId);

  const event = eventRef('same-event');
  const forA = await enqueue(store, event);
  const forB = await enqueue(store, event, {
    hostId: HOST_B,
    installationId: INSTALL_A,
  });
  assert.equal(forA.status, EnqueueStatus.QUEUED);
  assert.equal(forB.status, EnqueueStatus.QUEUED);
  assert.notEqual(forA.delivery.deliveryId, forB.delivery.deliveryId);

  const other = await store.revokeInstallation({
    hostId: HOST_A,
    installationId: INSTALL_A,
  });
  assert.equal(other.invalidatedDeliveries, 1);
  assert.deepEqual(await store.claimDeliveries({ hostId: HOST_A }), []);

  const [leaseB] = await store.claimDeliveries({ hostId: HOST_B });
  assert.equal(leaseB.hostId, HOST_B);
  assert.equal(leaseB.provider, 'fcm');
  assert.equal(leaseB.routingToken, TOKEN_B);
  assert.equal(leaseB.eventRef, event);
  assert.deepEqual(await store.claimDeliveries({ hostId: HOST_A }), []);
});

test('deduplicates on host, registration and opaque event reference', async (t) => {
  const { open } = workspace(t);
  const store = open();
  await register(store);
  await register(store, { hostId: HOST_B, installationId: INSTALL_B, routingToken: TOKEN_B });

  const first = await enqueue(store, eventRef('dedup-event'));
  const second = await enqueue(store, eventRef('dedup-event'));
  assert.equal(second.status, EnqueueStatus.DUPLICATE);
  assert.equal(second.delivery.deliveryId, first.delivery.deliveryId);

  const [lease] = await store.claimDeliveries();
  await store.completeDelivery({ leaseId: lease.leaseId });
  const delivered = await enqueue(store, eventRef('dedup-event'));
  assert.equal(delivered.status, EnqueueStatus.DUPLICATE);
  assert.equal(delivered.delivery.state, DeliveryState.DELIVERED);
  assert.deepEqual(await store.claimDeliveries(), []);

  const differentEvent = await enqueue(store, eventRef('other-event'));
  assert.equal(differentEvent.status, EnqueueStatus.QUEUED);

  const otherHost = await enqueue(store, eventRef('dedup-event'), {
    hostId: HOST_B,
    installationId: INSTALL_B,
  });
  assert.equal(otherHost.status, EnqueueStatus.QUEUED);

  const unregistered = await enqueue(store, eventRef('unknown-installation'), {
    installationId: 'install-never-registered',
  });
  assert.equal(unregistered.status, EnqueueStatus.NOT_REGISTERED);
});

test('rate limits new enqueues per host in a configurable window', async (t) => {
  const { open, clock } = workspace(t, {
    enqueueLimit: 2,
    enqueueWindowMs: 1_000,
  });
  let store = open();
  await register(store);
  await register(store, { hostId: HOST_B, installationId: INSTALL_B, routingToken: TOKEN_B });

  const expired = await enqueue(store, eventRef('a-expired'), { expiresAt: NOW });
  assert.equal(expired.status, EnqueueStatus.EXPIRED, 'an expired event does not consume a slot');
  assert.equal((await enqueue(store, eventRef('a-one'))).status, EnqueueStatus.QUEUED);
  assert.equal((await enqueue(store, eventRef('a-two'))).status, EnqueueStatus.QUEUED);

  const limited = await enqueue(store, eventRef('a-three'));
  assert.equal(limited.status, EnqueueStatus.RATE_LIMITED);
  assert.equal(limited.retryAfterMs, 1_000);

  const duplicate = await enqueue(store, eventRef('a-one'));
  assert.equal(duplicate.status, EnqueueStatus.DUPLICATE, 'dedup does not consume a slot');

  const otherHost = await enqueue(store, eventRef('b-one'), {
    hostId: HOST_B,
    installationId: INSTALL_B,
  });
  assert.equal(otherHost.status, EnqueueStatus.QUEUED, 'cross-host state is independent');

  clock.advance(999);
  const almost = await enqueue(store, eventRef('a-three'));
  assert.equal(almost.status, EnqueueStatus.RATE_LIMITED);
  assert.equal(almost.retryAfterMs, 1);

  clock.advance(1);
  assert.equal((await enqueue(store, eventRef('a-three'))).status, EnqueueStatus.QUEUED);
  assert.equal((await enqueue(store, eventRef('a-four'))).status, EnqueueStatus.QUEUED);
  assert.equal((await enqueue(store, eventRef('a-five'))).status, EnqueueStatus.RATE_LIMITED);

  await store.close();
  store = open();
  const persisted = await enqueue(store, eventRef('a-five'));
  assert.equal(persisted.status, EnqueueStatus.RATE_LIMITED);
  assert.equal(
    (await enqueue(store, eventRef('b-two'), {
      hostId: HOST_B,
      installationId: INSTALL_B,
    })).status,
    EnqueueStatus.QUEUED,
  );
});

test('the schema has no column for prompts, sessions, keys or decisions', async (t) => {
  const { open, path } = workspace(t);
  const store = open();
  await store.close();

  const db = new DatabaseSync(path);
  try {
    const columns = new Set(
      db
        .prepare('PRAGMA table_info(deliveries)')
        .all()
        .map((column) => column.name),
    );
    for (const forbidden of [
      'prompt',
      'session_id',
      'private_key',
      'title',
      'body',
      'decision',
    ]) {
      assert.equal(columns.has(forbidden), false);
    }
    assert.equal(columns.has('event_ref'), true);
    assert.equal(columns.has('host_id'), true);
    assert.equal(columns.has('registration_id'), true);
  } finally {
    db.close();
  }
});

test('rejects an already expired event and expires queued and leased work', async (t) => {
  const { open, clock } = workspace(t);
  const store = open();
  await register(store);

  const past = await enqueue(store, eventRef('past-event'), { expiresAt: NOW });
  assert.equal(past.status, EnqueueStatus.EXPIRED);
  assert.deepEqual(await store.claimDeliveries(), []);

  await enqueue(store, eventRef('queued-expiry'), { expiresAt: NOW + 1_000 });
  clock.advance(1_001);
  assert.deepEqual(await store.expireDeliveries(), { expired: 1, failed: 0 });
  assert.deepEqual(await store.claimDeliveries(), []);

  clock.set(NOW);
  await enqueue(store, eventRef('leased-expiry'), { expiresAt: NOW + 1_000 });
  const [leased] = await store.claimDeliveries();
  assert.equal(leased.attempt, 1);
  clock.advance(1_001);
  assert.deepEqual(await store.expireDeliveries(), { expired: 1, failed: 0 });
  assert.deepEqual(await store.completeDelivery({ leaseId: leased.leaseId }), {
    status: 'stale_lease',
  });

  clock.set(NOW);
  await enqueue(store, eventRef('retry-expiry'), { expiresAt: NOW + 1_000 });
  const [retrying] = await store.claimDeliveries();
  assert.deepEqual(
    await store.failDelivery({ leaseId: retrying.leaseId, retryAfterMs: 1_000 }),
    { status: 'expired' },
  );

  clock.set(NOW);
  await enqueue(store, eventRef('terminal-expiry'), { expiresAt: NOW + 1_000 });
  const [terminal] = await store.claimDeliveries();
  clock.advance(1_001);
  assert.deepEqual(
    await store.failDelivery({ leaseId: terminal.leaseId, retryable: false }),
    { status: 'expired' },
  );
});

test('a lease can be reclaimed before the first worker completes', async (t) => {
  const { open, clock } = workspace(t, { maxAttempts: 2, leaseMs: 1_000 });
  const store = open();
  await register(store);
  await enqueue(store, eventRef('at-least-once'), { expiresAt: NOW + 60_000 });

  const [first] = await store.claimDeliveries();
  assert.equal(first.attempt, 1);
  clock.advance(1_001);

  const [second] = await store.claimDeliveries();
  assert.equal(second.deliveryId, first.deliveryId);
  assert.equal(second.attempt, 2);
  assert.deepEqual(await store.completeDelivery({ leaseId: first.leaseId }), {
    status: 'stale_lease',
  });
  assert.deepEqual(await store.completeDelivery({ leaseId: second.leaseId }), {
    status: 'delivered',
  });
});

test('bounded retries stop at the configured attempt count', async (t) => {
  const { open, clock } = workspace(t, { maxAttempts: 2, leaseMs: 1_000 });
  const store = open();
  await register(store);

  await enqueue(store, eventRef('bounded-retry'), { expiresAt: NOW + 60_000 });
  const [first] = await store.claimDeliveries();
  assert.deepEqual(await store.failDelivery({ leaseId: first.leaseId }), {
    status: 'queued',
    retryAt: NOW,
  });

  const [second] = await store.claimDeliveries();
  assert.equal(second.attempt, 2);
  assert.deepEqual(await store.failDelivery({ leaseId: second.leaseId }), {
    status: 'failed',
  });
  assert.deepEqual(await store.claimDeliveries(), []);

  clock.advance(60_000);
  assert.deepEqual(await store.claimDeliveries(), []);
  assert.deepEqual(await store.expireDeliveries(), { expired: 0, failed: 0 });
});

test('a non-retryable failure is terminal and releases the lease', async (t) => {
  const { open } = workspace(t);
  const store = open();
  await register(store);
  await enqueue(store, eventRef('terminal-failure'), { expiresAt: NOW + 60_000 });

  const [lease] = await store.claimDeliveries();
  assert.deepEqual(
    await store.failDelivery({ leaseId: lease.leaseId, retryable: false }),
    { status: 'failed' },
  );
  assert.deepEqual(await store.claimDeliveries(), []);
  assert.deepEqual(
    await store.failDelivery({ leaseId: lease.leaseId }),
    { status: 'stale_lease' },
  );
});

test('validates fields without echoing values or a provider token', async (t) => {
  const { open } = workspace(t);
  const store = open();

  await assert.rejects(
    register(store, { title: 'Deploy now' }),
    (error) =>
      error instanceof InvalidInputError &&
      error.field === 'field' &&
      !error.message.includes('Deploy now'),
  );
  await assert.rejects(
    register(store, { routingToken: 'secret token value' }),
    (error) =>
      error instanceof InvalidInputError &&
      error.field === 'routingToken' &&
      !error.message.includes('secret token value'),
  );
  await assert.rejects(
    register(store, { provider: 'webpush' }),
    (error) => error instanceof InvalidInputError && error.field === 'provider',
  );
  await assert.rejects(
    register(store, { hostId: 'host\nInjected' }),
    (error) =>
      error instanceof InvalidInputError &&
      error.field === 'hostId' &&
      !error.message.includes('Injected'),
  );
  await assert.rejects(
    enqueue(store, eventRef('valid-event'), { prompt: 'rm -rf /' }),
    (error) =>
      error instanceof InvalidInputError &&
      error.field === 'field' &&
      !error.message.includes('rm -rf /'),
  );
  await assert.rejects(
    enqueue(store, 'short'),
    (error) => error instanceof InvalidInputError && error.field === 'eventRef',
  );
  await assert.rejects(
    store.claimDeliveries({ limit: 0 }),
    (error) => error instanceof InvalidInputError && error.field === 'limit',
  );
  await assert.rejects(
    store.claimDeliveries({ prompt: 'not allowed' }),
    (error) => error instanceof InvalidInputError && error.field === 'field',
  );
  await assert.rejects(
    store.completeDelivery({ leaseId: 'bad\nlease' }),
    (error) => error instanceof InvalidInputError && error.field === 'leaseId',
  );
  await assert.rejects(
    store.failDelivery({ leaseId: 'lease', retryAfterMs: -1 }),
    (error) => error instanceof InvalidInputError && error.field === 'retryAfterMs',
  );

  await store.close();
  await assert.rejects(
    store.claimDeliveries(),
    (error) =>
      error instanceof StoreError &&
      error.code === 'closed' &&
      !error.message.includes(TOKEN_A),
  );
});
