import assert from 'node:assert/strict';
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  rmSync,
  statSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import { Worker } from 'node:worker_threads';
import { InvalidInputError, StoreError } from '../src/errors.js';
import { DeliveryState, EnqueueStatus, Provider, RelayStore } from '../src/store/relay-store.js';
import { SCHEMA_VERSION } from '../src/store/schema.js';
import { SqliteRelayStore } from '../src/store/sqlite-store.js';
import { NOW } from './helpers.js';

const HOST_A = 'host-alpha';
const HOST_B = 'host-bravo';
const INSTALL_A = 'install-alpha';
const INSTALL_B = 'install-bravo';
const TOKEN_A = `apns-${'a'.repeat(59)}`;
const TOKEN_B = `apns-${'b'.repeat(59)}`;
const STORE_URL = new URL('../src/store/sqlite-store.js', import.meta.url).href;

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

/**
 * Worker code for the simultaneous-initialization regression. Every worker
 * loads the store module first, meets the others at an Atomics barrier, and
 * only then constructs a store on the same fresh file. `Atomics` is a global,
 * so worker code uses it directly.
 */
const INITIALIZE_WORKER = `
import('node:worker_threads').then(async ({ workerData, parentPort }) => {
  const barrier = new Int32Array(workerData.barrier);
  const { SqliteRelayStore } = await import(workerData.storeUrl);
  Atomics.add(barrier, 0, 1);
  Atomics.notify(barrier, 0, workerData.count);
  while (Atomics.load(barrier, 0) < workerData.count) {
    Atomics.wait(barrier, 0, Atomics.load(barrier, 0), 5_000);
  }
  try {
    const store = new SqliteRelayStore({ path: workerData.path });
    await store.registerInstallation({
      hostId: workerData.hostId,
      installationId: workerData.installationId,
      provider: 'apns',
      routingToken: workerData.routingToken,
    });
    await store.close();
    parentPort.postMessage({ status: 'ok' });
  } catch (error) {
    parentPort.postMessage({
      status: 'error',
      name: error && error.name,
      code: error && error.code,
      message: error && error.message,
    });
  }
  parentPort.close();
});
`;

function initializeConcurrently(data) {
  return new Promise((resolve, reject) => {
    const worker = new Worker(INITIALIZE_WORKER, { eval: true, workerData: data });
    worker.once('message', (message) => {
      worker.terminate().catch(() => {});
      resolve(message);
    });
    worker.once('error', reject);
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

test('revocation removes the routing token from the logical row', async (t) => {
  const { open, path } = workspace(t);
  const store = open();
  await register(store);

  const db = new DatabaseSync(path);
  try {
    const read = () =>
      db.prepare('SELECT state, routing_token FROM registrations').get();
    assert.equal(read().state, 'active');
    assert.equal(read().routing_token, TOKEN_A);

    // A failure after the token update rolls it back with the invalidation:
    // removing the token is part of the same transaction, not a second write.
    await enqueue(store, eventRef('revoke-transaction'));
    db.exec(
      `CREATE TRIGGER fail_invalidation BEFORE UPDATE ON deliveries
       BEGIN SELECT RAISE(ABORT, 'injected'); END`,
    );
    await assert.rejects(
      store.revokeInstallation({ hostId: HOST_A, installationId: INSTALL_A }),
      (error) => error instanceof StoreError && error.code === 'storage' &&
        error.message === 'relay store failed: storage' && error.cause === undefined,
    );
    db.exec('DROP TRIGGER fail_invalidation');
    assert.equal(read().state, 'active');
    assert.equal(read().routing_token, TOKEN_A);

    const revoked = await store.revokeInstallation({
      hostId: HOST_A,
      installationId: INSTALL_A,
    });
    assert.equal(revoked.status, 'revoked');
    assert.equal(revoked.invalidatedDeliveries, 1);
    assert.equal(read().state, 'revoked');
    assert.equal(read().routing_token, null);

    // Revocation is idempotent and cannot bring the old token back.
    assert.equal(
      (
        await store.revokeInstallation({
          hostId: HOST_A,
          installationId: INSTALL_A,
        })
      ).status,
      'revoked',
    );
    assert.equal(read().state, 'revoked');
    assert.equal(read().routing_token, null);

    // Only a fresh registration for the same binding stores a token again.
    await register(store, { routingToken: TOKEN_B });
    assert.equal(read().state, 'active');
    assert.equal(read().routing_token, TOKEN_B);
  } finally {
    db.close();
  }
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

test('simultaneous initialization of one fresh database creates one schema', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'ox-relay-init-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  const workers = 6;
  const rounds = 4;
  for (let round = 0; round < rounds; round += 1) {
    const path = join(dir, `relay-${round}.sqlite`);
    const barrier = new SharedArrayBuffer(8);
    const results = await Promise.all(
      Array.from({ length: workers }, (_, index) =>
        initializeConcurrently({
          barrier,
          count: workers,
          path,
          storeUrl: STORE_URL,
          hostId: `host-${round}-${index}`,
          installationId: `install-${round}-${index}`,
          routingToken: TOKEN_A,
        }),
      ),
    );

    for (const result of results) {
      assert.equal(result.status, 'ok', `round ${round}: ${JSON.stringify(result)}`);
    }

    const db = new DatabaseSync(path);
    try {
      assert.equal(
        db.prepare('PRAGMA user_version').get().user_version,
        SCHEMA_VERSION,
      );
      assert.equal(
        db.prepare('SELECT count(*) AS count FROM registrations').get().count,
        workers,
      );
    } finally {
      db.close();
    }
  }
});

test('the store writes only inside its private writable directory', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'ox-relay-boundary-'));
  const stateDir = join(dir, 'state');
  mkdirSync(stateDir, { mode: 0o700 });
  const readOnlyDir = join(dir, 'read-only');
  mkdirSync(readOnlyDir, { mode: 0o500 });
  t.after(() => {
    chmodSync(readOnlyDir, 0o700);
    rmSync(dir, { recursive: true, force: true });
  });

  const path = join(stateDir, 'relay.sqlite');
  const store = new SqliteRelayStore({ path, now: () => NOW });
  try {
    assert.equal((statSync(stateDir).mode & 0o777).toString(8), '700');
    await store.registerInstallation({
      hostId: HOST_A,
      installationId: INSTALL_A,
      provider: Provider.APNS,
      routingToken: TOKEN_A,
    });
  } finally {
    await store.close();
  }

  // The database and its SQLite sidecar files are the only entries the store
  // creates, and all of them stay in the directory the operator gave it.
  assert.deepEqual(readdirSync(dir).sort(), ['read-only', 'state']);
  const entries = readdirSync(stateDir).sort();
  assert.ok(entries.includes('relay.sqlite'));
  for (const entry of entries) {
    assert.ok(entry.startsWith('relay.sqlite'), entry);
  }

  // A path outside an existing writable directory fails cleanly, names no
  // path and creates no missing parent. That is the container boundary.
  const outside = join(dir, 'missing', 'relay.sqlite');
  assert.throws(
    () => new SqliteRelayStore({ path: outside }),
    (error) =>
      error instanceof StoreError &&
      error.code === 'open' &&
      !error.message.includes(dir),
  );
  assert.equal(existsSync(join(dir, 'missing')), false);

  // A directory the relay user cannot write fails at open, before a delivery
  // or a registration can be half-written. Root ignores the mode bits.
  if (process.platform !== 'win32' && process.getuid?.() !== 0) {
    assert.throws(
      () => new SqliteRelayStore({ path: join(readOnlyDir, 'relay.sqlite') }),
      (error) =>
        error instanceof StoreError &&
        error.code === 'open' &&
        !error.message.includes(readOnlyDir),
    );
    assert.deepEqual(readdirSync(readOnlyDir), []);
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
  await enqueue(store, eventRef('terminal-expiry'), { expiresAt: NOW + 500 });
  const [terminal] = await store.claimDeliveries();
  clock.advance(501);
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

test('completion rejects a lease that expired before the report', async (t) => {
  const { open, clock } = workspace(t, { maxAttempts: 3, leaseMs: 1_000 });
  const store = open();
  await register(store);
  await enqueue(store, eventRef('expired-lease-complete'), {
    expiresAt: NOW + 60_000,
  });

  const [lease] = await store.claimDeliveries();
  assert.equal(lease.attempt, 1);

  // No claim or sweep runs in between: the old lease id must still be refused
  // on its own, because the lease deadline passed.
  clock.advance(1_001);
  assert.deepEqual(await store.completeDelivery({ leaseId: lease.leaseId }), {
    status: 'stale_lease',
  });
  assert.deepEqual(await store.failDelivery({ leaseId: lease.leaseId }), {
    status: 'stale_lease',
  });

  const [reclaimed] = await store.claimDeliveries();
  assert.equal(reclaimed.deliveryId, lease.deliveryId);
  assert.equal(reclaimed.attempt, 2);
  assert.deepEqual(await store.completeDelivery({ leaseId: reclaimed.leaseId }), {
    status: 'delivered',
  });
});

test('failure rejects a lease that expired before the report', async (t) => {
  const { open, clock } = workspace(t, { maxAttempts: 3, leaseMs: 1_000 });
  const store = open();
  await register(store);
  await enqueue(store, eventRef('expired-lease-failure'), {
    expiresAt: NOW + 60_000,
  });

  const [lease] = await store.claimDeliveries();
  clock.advance(1_001);
  assert.deepEqual(await store.failDelivery({ leaseId: lease.leaseId }), {
    status: 'stale_lease',
  });

  const [reclaimed] = await store.claimDeliveries();
  assert.equal(reclaimed.deliveryId, lease.deliveryId);
  assert.equal(reclaimed.attempt, 2);
  assert.deepEqual(
    await store.failDelivery({ leaseId: reclaimed.leaseId, retryable: false }),
    { status: 'failed' },
  );
});

test('completion expires a live lease whose event deadline passed', async (t) => {
  const { open, clock } = workspace(t, { leaseMs: 60_000 });
  const store = open();
  await register(store);
  await enqueue(store, eventRef('expired-event-complete'), {
    expiresAt: NOW + 1_000,
  });

  const [lease] = await store.claimDeliveries();
  clock.advance(1_001);

  // The lease is still live, so the event expiry is the reason to refuse it.
  assert.deepEqual(await store.completeDelivery({ leaseId: lease.leaseId }), {
    status: 'expired',
  });
  assert.deepEqual(await store.failDelivery({ leaseId: lease.leaseId }), {
    status: 'stale_lease',
  });
  assert.deepEqual(await store.claimDeliveries(), []);
  assert.deepEqual(await store.expireDeliveries(), { expired: 0, failed: 0 });

  const duplicate = await enqueue(store, eventRef('expired-event-complete'));
  assert.equal(duplicate.status, EnqueueStatus.DUPLICATE);
  assert.equal(duplicate.delivery.state, DeliveryState.EXPIRED);
});

test('a lease and generation are validated again before dispatch', async (t) => {
  const { open, clock } = workspace(t, { leaseMs: 1_000 });
  const store = open();
  await register(store);
  await enqueue(store, eventRef('validated-lease'), { expiresAt: NOW + 60_000 });

  const [lease] = await store.claimDeliveries();
  assert.deepEqual(await store.validateLease({ leaseId: lease.leaseId }), {
    status: 'valid',
  });

  // A rotation invalidates the claim before a sender can use its token.
  await register(store, { routingToken: TOKEN_B });
  assert.deepEqual(await store.validateLease({ leaseId: lease.leaseId }), {
    status: 'stale_lease',
  });
  assert.deepEqual(await store.completeDelivery({ leaseId: lease.leaseId }), {
    status: 'stale_lease',
  });

  // The same check covers an expired lease and an expired event.
  clock.set(NOW);
  await enqueue(store, eventRef('validated-expiry'), { expiresAt: NOW + 60_000 });
  const [expiringLease] = await store.claimDeliveries();
  assert.deepEqual(await store.validateLease({ leaseId: expiringLease.leaseId }), {
    status: 'valid',
  });
  clock.advance(1_001);
  assert.deepEqual(await store.validateLease({ leaseId: expiringLease.leaseId }), {
    status: 'stale_lease',
  });

  assert.deepEqual(await store.validateLease({ leaseId: 'unknown-lease' }), {
    status: 'stale_lease',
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
  await assert.rejects(
    store.validateLease({ leaseId: 'bad\nlease' }),
    (error) => error instanceof InvalidInputError && error.field === 'leaseId',
  );
  await assert.rejects(
    store.validateLease({ leaseId: 'valid-lease-id', routingToken: TOKEN_A }),
    (error) => error instanceof InvalidInputError && error.field === 'field',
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
