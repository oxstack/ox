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
import {
  FenceCapacityError,
  InvalidInputError,
  StaleOperationError,
  StoreError,
} from '../src/errors.js';
import {
  DeliveryKind,
  DeliveryState,
  EnqueueStatus,
  Provider,
  RelayStore,
} from '../src/store/relay-store.js';
import {
  MIGRATION_1_TO_2_SQL,
  MIGRATION_2_TO_3_SQL,
  SCHEMA_V1_SQL,
  SCHEMA_V4_SQL,
  SCHEMA_VERSION,
} from '../src/store/schema.js';
import {
  MAX_OPERATION_LIFETIME_MS,
  SqliteRelayStore,
} from '../src/store/sqlite-store.js';
import { NOW, PAIRING_HINT_INSTALLATION } from './helpers.js';

const HOST_A = 'host-alpha';
const HOST_B = 'host-bravo';
const INSTALL_A = 'install-alpha';
const INSTALL_B = 'install-bravo';
const TOKEN_A = `apns-${'a'.repeat(59)}`;
const TOKEN_B = `apns-${'b'.repeat(59)}`;
const FCM_TOKEN = `fcm:${'c'.repeat(40)}`;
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

function versionedRegister(store, overrides = {}) {
  return store.registerInstallation({
    hostId: HOST_A,
    installationId: INSTALL_A,
    provider: Provider.APNS,
    routingToken: TOKEN_A,
    version: 1,
    operationExpiresAt: NOW + 60_000,
    ...overrides,
  });
}

function versionedRevoke(store, overrides = {}) {
  return store.revokeInstallation({
    hostId: HOST_A,
    installationId: INSTALL_A,
    version: 2,
    operationExpiresAt: NOW + 60_000,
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
    assert.equal(columns.has('kind'), true);

    const registrationColumns = new Map(
      db
        .prepare('PRAGMA table_info(registrations)')
        .all()
        .map((column) => [column.name, column]),
    );
    const approvalActions = registrationColumns.get('approval_actions');
    assert.deepEqual(
      {
        type: approvalActions.type,
        notnull: approvalActions.notnull,
        dflt_value: approvalActions.dflt_value,
      },
      { type: 'INTEGER', notnull: 1, dflt_value: '0' },
      'a fresh database defaults every registration to the legacy alert',
    );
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

test('a versioned revoke fences off older and same-version operations', async (t) => {
  const { open } = workspace(t);
  const store = open();

  const first = await versionedRegister(store);
  assert.equal(first.created, true);
  assert.equal(first.version, 1);

  // The exact repeat is the same operation; it does not rotate, invalidate or
  // rewrite the registration row.
  const repeat = await versionedRegister(store, {
    operationExpiresAt: NOW + 30_000,
  });
  assert.equal(repeat.created, false);
  assert.equal(repeat.rotated, false);
  assert.equal(repeat.version, 1);
  assert.equal(repeat.registration.generation, first.registration.generation);
  assert.equal(repeat.registration.updatedAt, first.registration.updatedAt);

  const revoked = await versionedRevoke(store);
  assert.equal(revoked.status, 'revoked');
  assert.equal(revoked.version, 2);
  assert.equal(revoked.registration.state, 'revoked');

  for (const version of [1, 2, 3]) {
    await assert.rejects(
      versionedRegister(store, { version }),
      (error) => error instanceof StaleOperationError,
      `register at version ${version} after revoke 2`,
    );
  }
  await assert.rejects(
    versionedRevoke(store, { version: 1 }),
    (error) => error instanceof StaleOperationError,
  );

  const again = await versionedRevoke(store);
  assert.equal(again.status, 'revoked');
  assert.equal(again.version, 2);
  assert.equal(again.registration.state, 'revoked');
});

test('a same-version operation must match the recorded provider and token', async (t) => {
  const { open, path } = workspace(t);
  const store = open();
  await versionedRegister(store);

  await assert.rejects(
    versionedRegister(store, { routingToken: TOKEN_B }),
    (error) => error instanceof StaleOperationError,
  );
  await assert.rejects(
    versionedRegister(store, { provider: Provider.FCM }),
    (error) => error instanceof StaleOperationError,
  );

  // Neither rejection changed the binding: the next send uses TOKEN_A.
  await enqueue(store, eventRef('after-stale-register'));
  const [lease] = await store.claimDeliveries();
  assert.equal(lease.provider, Provider.APNS);
  assert.equal(lease.routingToken, TOKEN_A);

  const db = new DatabaseSync(path);
  try {
    const fence = db
      .prepare(
        `SELECT version, operation
         FROM registration_fences`,
      )
      .get();
    assert.equal(fence.version, 1);
    assert.equal(fence.operation, 'register');
    const fenceColumns = new Set(
      db
        .prepare('PRAGMA table_info(registration_fences)')
        .all()
        .map((column) => column.name),
    );
    // The active registration row is the provider/token witness, so the fence
    // keeps no second copy of either value.
    assert.equal(fenceColumns.has('provider'), false);
    assert.equal(fenceColumns.has('token_hash'), false);
  } finally {
    db.close();
  }
});

test('approval actions need ordering, FCM and a canonical installation id', async (t) => {
  const { open } = workspace(t);
  const store = open();
  const canonical = {
    installationId: PAIRING_HINT_INSTALLATION,
    provider: Provider.FCM,
    routingToken: FCM_TOKEN,
    approvalActions: true,
  };

  // The capability is meaningless without an operation the ordering fence can
  // compare, so an unversioned request cannot claim it.
  await assert.rejects(
    register(store, canonical),
    (error) => error instanceof InvalidInputError && error.field === 'approvalActions',
  );
  // APNs carries the legacy approval alert, and the FCM dispatcher derives its
  // pairing hint from a canonical installation id.
  await assert.rejects(
    versionedRegister(store, { ...canonical, provider: Provider.APNS }),
    (error) => error instanceof InvalidInputError && error.field === 'approvalActions',
  );
  await assert.rejects(
    versionedRegister(store, { ...canonical, installationId: INSTALL_A }),
    (error) => error instanceof InvalidInputError && error.field === 'approvalActions',
  );
  for (const approvalActions of ['true', 1, null, 0]) {
    await assert.rejects(
      versionedRegister(store, { ...canonical, approvalActions }),
      (error) =>
        error instanceof InvalidInputError && error.field === 'approvalActions',
      JSON.stringify(approvalActions),
    );
  }

  // None of the refusals created or fenced the binding, so the legacy
  // unversioned form still works and reads as no capability.
  const legacy = await register(store, { approvalActions: false });
  assert.equal(legacy.created, true);
  assert.equal(legacy.registration.approvalActions, false);

  const versioned = await versionedRegister(store, canonical);
  assert.equal(versioned.version, 1);
  assert.equal(versioned.registration.approvalActions, true);
  assert.equal(versioned.registration.provider, Provider.FCM);
});

test('an approval-actions capability is part of the same-version contract', async (t) => {
  const { open } = workspace(t);
  let store = open();
  const request = {
    hostId: HOST_A,
    installationId: PAIRING_HINT_INSTALLATION,
    provider: Provider.FCM,
    routingToken: FCM_TOKEN,
    version: 1,
    operationExpiresAt: NOW + 60_000,
    approvalActions: true,
  };

  const first = await store.registerInstallation(request);
  assert.equal(first.created, true);
  assert.equal(first.registration.approvalActions, true);

  // Omitted is false for an old client, so either way the same version with a
  // different capability is a different operation.
  const withoutCapability = { ...request };
  delete withoutCapability.approvalActions;
  await assert.rejects(
    store.registerInstallation({ ...request, approvalActions: false }),
    (error) => error instanceof StaleOperationError,
  );
  await assert.rejects(
    store.registerInstallation(withoutCapability),
    (error) => error instanceof StaleOperationError,
  );
  await store.close();

  // The capability is on disk: the exact repeat still matches after a reopen,
  // and the old-client form is still the different operation.
  store = open();
  try {
    const repeat = await store.registerInstallation(request);
    assert.equal(repeat.created, false);
    assert.equal(repeat.rotated, false);
    assert.equal(repeat.version, 1);
    assert.equal(repeat.registration.approvalActions, true);
    await assert.rejects(
      store.registerInstallation(withoutCapability),
      (error) => error instanceof StaleOperationError,
    );
  } finally {
    await store.close();
  }
});

test('a capability change starts a generation and invalidates old deliveries', async (t) => {
  const { open } = workspace(t);
  const store = open();
  const request = {
    hostId: HOST_A,
    installationId: PAIRING_HINT_INSTALLATION,
    provider: Provider.FCM,
    routingToken: FCM_TOKEN,
  };

  const first = await store.registerInstallation({
    ...request,
    version: 1,
    operationExpiresAt: NOW + 60_000,
    approvalActions: true,
  });
  assert.equal(first.registration.generation, 1);

  const queued = await store.enqueueDelivery({
    hostId: HOST_A,
    installationId: PAIRING_HINT_INSTALLATION,
    eventRef: eventRef('actions-before'),
    expiresAt: NOW + 60_000,
    registrationVersion: 1,
  });
  assert.equal(queued.status, EnqueueStatus.QUEUED);
  const [lease] = await store.claimDeliveries({ limit: 1 });
  assert.equal(lease.deliveryId, queued.delivery.deliveryId);

  // A newer register that omits the capability is the legacy alert. It is a
  // downgrade, so the queued lease from the action-capable generation must not
  // survive to deliver the other format.
  const downgrade = await store.registerInstallation({
    ...request,
    version: 2,
    operationExpiresAt: NOW + 60_000,
  });
  assert.equal(downgrade.rotated, true);
  assert.equal(downgrade.registration.generation, 2);
  assert.equal(downgrade.registration.approvalActions, false);
  assert.equal(downgrade.invalidatedDeliveries, 1);
  assert.deepEqual(
    await store.validateLease({ leaseId: lease.leaseId }),
    { status: 'stale_lease' },
  );
  assert.deepEqual(await store.claimDeliveries({ limit: 10 }), []);

  const queuedAgain = await store.enqueueDelivery({
    hostId: HOST_A,
    installationId: PAIRING_HINT_INSTALLATION,
    eventRef: eventRef('actions-after'),
    expiresAt: NOW + 60_000,
    registrationVersion: 2,
  });
  assert.equal(queuedAgain.status, EnqueueStatus.QUEUED);

  // The same change in the other direction rotates just the same.
  const upgrade = await store.registerInstallation({
    ...request,
    version: 3,
    operationExpiresAt: NOW + 60_000,
    approvalActions: true,
  });
  assert.equal(upgrade.rotated, true);
  assert.equal(upgrade.registration.generation, 3);
  assert.equal(upgrade.registration.approvalActions, true);
  assert.equal(upgrade.invalidatedDeliveries, 1);

  // A newer version with the same capability is the same binding, not a
  // synthetic rotation.
  const steady = await store.registerInstallation({
    ...request,
    version: 4,
    operationExpiresAt: NOW + 60_000,
    approvalActions: true,
  });
  assert.equal(steady.rotated, false);
  assert.equal(steady.registration.generation, 3);
  assert.equal(steady.version, 4);
});

test('an unversioned operation cannot follow a fence', async (t) => {
  const { open } = workspace(t);
  const store = open();
  await versionedRegister(store);

  await assert.rejects(
    register(store),
    (error) => error instanceof StaleOperationError,
  );
  await assert.rejects(
    store.revokeInstallation({ hostId: HOST_A, installationId: INSTALL_A }),
    (error) => error instanceof StaleOperationError,
  );

  // The fence is per binding, so another installation on the same host is
  // still registered by the existing unversioned contract.
  const other = await register(store, { installationId: INSTALL_B });
  assert.equal(other.created, true);
  assert.equal('version' in other, false);
});

test('a versioned revoke of a missing binding records a final tombstone', async (t) => {
  const { open, path } = workspace(t);
  const store = open();
  const missing = 'install-never-registered';

  const revoked = await store.revokeInstallation({
    hostId: HOST_A,
    installationId: missing,
    version: 7,
    operationExpiresAt: NOW + 60_000,
  });
  assert.equal(revoked.status, 'revoked');
  assert.equal(revoked.version, 7);
  assert.equal(revoked.invalidatedDeliveries, 0);
  assert.equal('registration' in revoked, false);

  const db = new DatabaseSync(path);
  try {
    assert.equal(
      db.prepare('SELECT COUNT(*) AS count FROM registrations').get().count,
      0,
      'a tombstone does not invent a registration',
    );
    const fence = db
      .prepare('SELECT version, operation FROM registration_fences')
      .get();
    assert.equal(fence.version, 7);
    assert.equal(fence.operation, 'revoke');
  } finally {
    db.close();
  }

  await assert.rejects(
    register(store, { installationId: missing }),
    (error) => error instanceof StaleOperationError,
  );
  for (const version of [6, 7, 8]) {
    await assert.rejects(
      versionedRegister(store, { installationId: missing, version }),
      (error) => error instanceof StaleOperationError,
    );
  }

  const again = await store.revokeInstallation({
    hostId: HOST_A,
    installationId: missing,
    version: 7,
    operationExpiresAt: NOW + 60_000,
  });
  assert.equal(again.status, 'revoked');
  assert.equal(again.version, 7);
});

test('the version envelope is all-or-nothing and expires on the store clock', async (t) => {
  const { open, clock } = workspace(t);
  const store = open();

  await assert.rejects(
    versionedRegister(store, { operationExpiresAt: undefined }),
    (error) =>
      error instanceof InvalidInputError &&
      error.field === 'operationExpiresAt',
  );
  await assert.rejects(
    versionedRegister(store, {
      version: undefined,
      operationExpiresAt: NOW + 1_000,
    }),
    (error) => error instanceof InvalidInputError && error.field === 'version',
  );
  for (const version of [0, -1, 1.5, '1']) {
    await assert.rejects(
      versionedRegister(store, { version }),
      (error) => error instanceof InvalidInputError && error.field === 'version',
    );
  }
  await assert.rejects(
    versionedRegister(store, { operationExpiresAt: NOW }),
    (error) => error instanceof StaleOperationError,
  );
  await assert.rejects(
    versionedRegister(store, {
      operationExpiresAt: NOW + MAX_OPERATION_LIFETIME_MS + 1,
    }),
    (error) =>
      error instanceof InvalidInputError &&
      error.field === 'operationExpiresAt',
  );

  const atBound = await versionedRegister(store, {
    operationExpiresAt: NOW + MAX_OPERATION_LIFETIME_MS,
  });
  assert.equal(atBound.version, 1);

  // The same envelope that was valid before is late once the store clock has
  // moved; the check runs inside the registration write transaction.
  clock.advance(MAX_OPERATION_LIFETIME_MS);
  await assert.rejects(
    versionedRevoke(store, {
      operationExpiresAt: NOW + MAX_OPERATION_LIFETIME_MS,
    }),
    (error) => error instanceof StaleOperationError,
  );
});

test('active register fences are never pruned after the operation lifetime', async (t) => {
  const { open, clock } = workspace(t, { maxFencesPerHost: 1 });
  const store = open();
  const firstExpiry = NOW + MAX_OPERATION_LIFETIME_MS;

  const first = await store.registerInstallation({
    hostId: HOST_A,
    installationId: 'install-one',
    provider: Provider.APNS,
    routingToken: TOKEN_A,
    version: 1,
    operationExpiresAt: firstExpiry,
  });
  assert.equal(first.created, true);

  const rotated = await store.registerInstallation({
    hostId: HOST_A,
    installationId: 'install-one',
    provider: Provider.APNS,
    routingToken: TOKEN_B,
    version: 2,
    operationExpiresAt: firstExpiry,
  });
  assert.equal(rotated.rotated, true);
  assert.equal(rotated.registration.generation, 2);

  // The cap is full of active register fences, so there is no retry date to
  // offer: time alone will not free one.
  await assert.rejects(
    store.registerInstallation({
      hostId: HOST_A,
      installationId: 'install-two',
      provider: Provider.APNS,
      routingToken: TOKEN_A,
      version: 1,
      operationExpiresAt: firstExpiry,
    }),
    (error) =>
      error instanceof FenceCapacityError && error.retryAfterMs === undefined,
  );

  clock.advance(10 * MAX_OPERATION_LIFETIME_MS);
  const fresh = NOW + 11 * MAX_OPERATION_LIFETIME_MS;

  // A restarted host still holding the pre-rotation token and computing a
  // fresh deadline is older than the retained fence and cannot roll back the
  // live rotation.
  await assert.rejects(
    store.registerInstallation({
      hostId: HOST_A,
      installationId: 'install-one',
      provider: Provider.APNS,
      routingToken: TOKEN_A,
      version: 1,
      operationExpiresAt: fresh,
    }),
    (error) => error instanceof StaleOperationError,
  );

  // The current generation is still an exact repeat.
  const repeat = await store.registerInstallation({
    hostId: HOST_A,
    installationId: 'install-one',
    provider: Provider.APNS,
    routingToken: TOKEN_B,
    version: 2,
    operationExpiresAt: fresh,
  });
  assert.equal(repeat.version, 2);
  assert.equal(repeat.registration.generation, 2);

  // The active fence was not pruned, so the cap still has not freed.
  await assert.rejects(
    store.registerInstallation({
      hostId: HOST_A,
      installationId: 'install-two',
      provider: Provider.APNS,
      routingToken: TOKEN_A,
      version: 1,
      operationExpiresAt: fresh,
    }),
    (error) =>
      error instanceof FenceCapacityError && error.retryAfterMs === undefined,
  );
});

test('a pruned revoke fence leaves a known revoked binding final', async (t) => {
  const { open, clock, path } = workspace(t, { maxFencesPerHost: 2 });
  const store = open();
  const firstExpiry = NOW + MAX_OPERATION_LIFETIME_MS;

  for (const installationId of ['install-one', 'install-two']) {
    const result = await store.registerInstallation({
      hostId: HOST_A,
      installationId,
      provider: Provider.APNS,
      routingToken: TOKEN_A,
      version: 1,
      operationExpiresAt: firstExpiry,
    });
    assert.equal(result.created, true);
  }

  const revoked = await store.revokeInstallation({
    hostId: HOST_A,
    installationId: 'install-one',
    version: 2,
    operationExpiresAt: firstExpiry,
  });
  assert.equal(revoked.status, 'revoked');

  // One active register fence and one revoke fence fill the host. The revoke
  // fence will age out, so a retry date is real.
  await assert.rejects(
    store.registerInstallation({
      hostId: HOST_A,
      installationId: 'install-three',
      provider: Provider.APNS,
      routingToken: TOKEN_A,
      version: 1,
      operationExpiresAt: firstExpiry,
    }),
    (error) =>
      error instanceof FenceCapacityError &&
      error.retryAfterMs === MAX_OPERATION_LIFETIME_MS,
  );

  clock.advance(MAX_OPERATION_LIFETIME_MS);
  const fresh = NOW + 2 * MAX_OPERATION_LIFETIME_MS;
  const third = await store.registerInstallation({
    hostId: HOST_A,
    installationId: 'install-three',
    provider: Provider.APNS,
    routingToken: TOKEN_A,
    version: 1,
    operationExpiresAt: fresh,
  });
  assert.equal(third.created, true);

  const db = new DatabaseSync(path);
  try {
    assert.equal(
      db
        .prepare(
          `SELECT COUNT(*) AS count FROM registration_fences
           WHERE host_id = ? AND installation_id = ?`,
        )
        .get(HOST_A, 'install-one').count,
      0,
      'the aging revoke fence was pruned',
    );
    const row = db
      .prepare(
        `SELECT state, ordered, routing_token FROM registrations
         WHERE host_id = ? AND installation_id = ?`,
      )
      .get(HOST_A, 'install-one');
    assert.equal(row.state, 'revoked');
    assert.equal(row.ordered, 1);
    assert.equal(row.routing_token, null, 'the final row keeps no token');
  } finally {
    db.close();
  }

  // The ordered revoked row, not the missing fence, keeps the binding final.
  await assert.rejects(
    store.registerInstallation({
      hostId: HOST_A,
      installationId: 'install-one',
      provider: Provider.APNS,
      routingToken: TOKEN_B,
      version: 3,
      operationExpiresAt: fresh,
    }),
    (error) => error instanceof StaleOperationError,
  );
  await assert.rejects(
    register(store, { installationId: 'install-one' }),
    (error) => error instanceof StaleOperationError,
  );

  // A versioned revoke stays idempotent, and it does not need to recreate a
  // fence that could hit the cap.
  const again = await store.revokeInstallation({
    hostId: HOST_A,
    installationId: 'install-one',
    version: 3,
    operationExpiresAt: fresh,
  });
  assert.equal(again.status, 'revoked');
  assert.equal(again.version, 3);

  const after = new DatabaseSync(path);
  try {
    assert.equal(
      after
        .prepare(
          `SELECT COUNT(*) AS count FROM registration_fences
           WHERE host_id = ? AND installation_id = ?`,
        )
        .get(HOST_A, 'install-one').count,
      0,
      'the idempotent revoke does not recreate the pruned fence',
    );
  } finally {
    after.close();
  }
});

test('a missing-binding revocation keeps its finality and capacity slot', async (t) => {
  const { open, clock } = workspace(t, { maxFencesPerHost: 1 });
  const store = open();
  const missing = 'install-missing';

  const revoked = await store.revokeInstallation({
    hostId: HOST_A,
    installationId: missing,
    version: 5,
    operationExpiresAt: NOW + MAX_OPERATION_LIFETIME_MS,
  });
  assert.equal(revoked.status, 'revoked');

  clock.advance(MAX_OPERATION_LIFETIME_MS);
  const expiresAt = NOW + 2 * MAX_OPERATION_LIFETIME_MS;
  const registration = {
    hostId: HOST_A,
    installationId: missing,
    provider: Provider.APNS,
    routingToken: TOKEN_A,
  };
  await assert.rejects(
    store.registerInstallation(registration),
    (error) => error instanceof StaleOperationError,
  );
  await assert.rejects(
    store.registerInstallation({
      ...registration,
      installationId: 'install-other',
      version: 1,
      operationExpiresAt: expiresAt,
    }),
    (error) =>
      error instanceof FenceCapacityError && error.retryAfterMs === undefined,
  );
  await assert.rejects(
    store.registerInstallation({
      ...registration,
      version: 6,
      operationExpiresAt: expiresAt,
    }),
    (error) => error instanceof StaleOperationError,
  );
});

test('opens a version 1 database without rewriting its rows', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'ox-relay-migrate-'));
  const path = join(dir, 'relay.sqlite');
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  const createdAt = NOW - 60_000;
  const legacy = new DatabaseSync(path);
  try {
    legacy.exec(SCHEMA_V1_SQL);
    legacy.exec('PRAGMA user_version = 1');
    legacy
      .prepare(
        `INSERT INTO registrations
           (registration_id, host_id, installation_id, provider, routing_token,
            generation, state, created_at, updated_at)
         VALUES ('legacy-registration', ?, ?, 'apns', ?, 4, 'active', ?, ?)`,
      )
      .run(HOST_A, INSTALL_A, TOKEN_A, createdAt, createdAt);
    legacy
      .prepare(
        `INSERT INTO deliveries
           (delivery_id, host_id, registration_id, registration_generation,
            event_ref, state, attempts, max_attempts, expires_at,
            next_attempt_at, created_at, updated_at)
         VALUES ('legacy-delivery', ?, 'legacy-registration', 4, ?, 'queued',
                 0, 3, ?, ?, ?, ?)`,
      )
      .run(
        HOST_A,
        eventRef('legacy-delivery'),
        NOW + 60_000,
        NOW,
        createdAt,
        createdAt,
      );
  } finally {
    legacy.close();
  }

  const store = new SqliteRelayStore({
    path,
    now: () => NOW,
    maxAttempts: 3,
  });
  try {
    const unchanged = await register(store);
    assert.equal(unchanged.created, false);
    assert.equal(unchanged.rotated, false);
    assert.equal(unchanged.registration.registrationId, 'legacy-registration');
    assert.equal(unchanged.registration.generation, 4);
    assert.equal(unchanged.registration.createdAt, createdAt);
    assert.equal(unchanged.registration.updatedAt, createdAt);

    const db = new DatabaseSync(path);
    try {
      assert.equal(
        db.prepare('PRAGMA user_version').get().user_version,
        SCHEMA_VERSION,
      );
      assert.equal(
        db.prepare('SELECT COUNT(*) AS count FROM registration_fences').get()
          .count,
        0,
        'migration invents no fence for an existing binding',
      );
      assert.equal(
        db
          .prepare(
            'SELECT ordered FROM registrations WHERE registration_id = ?',
          )
          .get('legacy-registration').ordered,
        0,
        'a migrated row is legacy until its first versioned operation',
      );
      assert.equal(
        db
          .prepare(
            'SELECT approval_actions FROM registrations WHERE registration_id = ?',
          )
          .get('legacy-registration').approval_actions,
        0,
        'a version-1 registration keeps the legacy alert',
      );
      assert.deepEqual(
        {
          ...db
            .prepare('SELECT kind, state, attempts FROM deliveries WHERE delivery_id = ?')
            .get('legacy-delivery'),
        },
        { kind: 'approval', state: 'queued', attempts: 0 },
        'a version-1 delivery keeps its state and becomes the approval kind',
      );
    } finally {
      db.close();
    }

    const versioned = await versionedRegister(store);
    assert.equal(versioned.version, 1);
    assert.equal(versioned.registration.generation, 4);
    assert.equal(versioned.registration.createdAt, createdAt);

    const marked = new DatabaseSync(path);
    try {
      assert.equal(
        marked
          .prepare(
            'SELECT ordered FROM registrations WHERE registration_id = ?',
          )
          .get('legacy-registration').ordered,
        1,
      );
    } finally {
      marked.close();
    }
  } finally {
    await store.close();
  }
});

test('opens a version 2 database and keeps lease, retry and dedup state in version 3', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'ox-relay-v2-v3-'));
  const path = join(dir, 'relay.sqlite');
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  const createdAt = NOW - 60_000;
  const queuedRef = eventRef('migrated-queued');
  const leasedRef = eventRef('migrated-leased');
  const legacy = new DatabaseSync(path);
  try {
    legacy.exec(SCHEMA_V1_SQL);
    legacy.exec(MIGRATION_1_TO_2_SQL);
    legacy.exec('PRAGMA user_version = 2');
    legacy
      .prepare(
        `INSERT INTO registrations
           (registration_id, host_id, installation_id, provider, routing_token,
            generation, state, ordered, created_at, updated_at)
         VALUES ('v2-registration', ?, ?, 'apns', ?, 2, 'active', 1, ?, ?)`,
      )
      .run(HOST_A, INSTALL_A, TOKEN_A, createdAt, createdAt);
    legacy
      .prepare(
        `INSERT INTO registration_fences
           (host_id, installation_id, version, operation, recorded_at, retain_until)
         VALUES (?, ?, 5, 'register', ?, ?)`,
      )
      .run(HOST_A, INSTALL_A, createdAt, NOW + 60_000);
    legacy
      .prepare(
        `INSERT INTO deliveries
           (delivery_id, host_id, registration_id, registration_generation,
            event_ref, state, attempts, max_attempts, expires_at,
            next_attempt_at, created_at, updated_at)
         VALUES ('v2-queued', ?, 'v2-registration', 2, ?, 'queued', 0, 3, ?,
                 ?, ?, ?)`,
      )
      .run(HOST_A, queuedRef, NOW + 60_000, NOW, createdAt, createdAt);
    // An expired lease with one attempt already spent, as a worker that died
    // after claiming would leave it.
    legacy
      .prepare(
        `INSERT INTO deliveries
           (delivery_id, host_id, registration_id, registration_generation,
            event_ref, state, attempts, max_attempts, expires_at,
            next_attempt_at, lease_id, lease_expires_at, created_at, updated_at)
         VALUES ('v2-leased', ?, 'v2-registration', 2, ?, 'leased', 1, 3, ?,
                 ?, 'legacy-lease', ?, ?, ?)`,
      )
      .run(
        HOST_A,
        leasedRef,
        NOW + 60_000,
        NOW,
        NOW - 1,
        createdAt,
        createdAt,
      );
  } finally {
    legacy.close();
  }

  let store = new SqliteRelayStore({
    path,
    now: () => NOW,
    maxAttempts: 3,
    leaseMs: 1_000,
    retryDelayMs: 0,
  });
  try {
    const db = new DatabaseSync(path);
    try {
      assert.equal(
        db.prepare('PRAGMA user_version').get().user_version,
        SCHEMA_VERSION,
      );
      const kind = db
        .prepare("PRAGMA table_info('deliveries')")
        .all()
        .find((column) => column.name === 'kind');
      assert.deepEqual(
        { type: kind.type, notnull: kind.notnull, dflt_value: kind.dflt_value },
        { type: 'TEXT', notnull: 1, dflt_value: "'approval'" },
      );
      assert.deepEqual(
        db
          .prepare('SELECT delivery_id, kind FROM deliveries ORDER BY delivery_id')
          .all()
          .map((row) => ({ ...row })),
        [
          { delivery_id: 'v2-leased', kind: 'approval' },
          { delivery_id: 'v2-queued', kind: 'approval' },
        ],
      );
      assert.equal(
        db
          .prepare(
            'SELECT approval_actions FROM registrations WHERE registration_id = ?',
          )
          .get('v2-registration').approval_actions,
        0,
        'a version-2 registration keeps the legacy alert',
      );
    } finally {
      db.close();
    }

    // The register fence and its exact repeat survive the migration.
    const repeated = await store.registerInstallation({
      hostId: HOST_A,
      installationId: INSTALL_A,
      provider: Provider.APNS,
      routingToken: TOKEN_A,
      version: 5,
      operationExpiresAt: NOW + 60_000,
    });
    assert.equal(repeated.version, 5);
    assert.equal(repeated.created, false);

    const duplicate = await store.enqueueDelivery({
      hostId: HOST_A,
      installationId: INSTALL_A,
      eventRef: queuedRef,
      expiresAt: NOW + 60_000,
    });
    assert.equal(duplicate.status, EnqueueStatus.DUPLICATE);
    assert.equal(duplicate.delivery.deliveryId, 'v2-queued');
    assert.equal(duplicate.delivery.kind, DeliveryKind.APPROVAL);
  } finally {
    await store.close();
  }

  // Reopening a version-3 file changes nothing, and the queued and expired
  // lease rows are still claimed through the same retry and dedup path.
  store = new SqliteRelayStore({
    path,
    now: () => NOW,
    maxAttempts: 3,
    leaseMs: 1_000,
    retryDelayMs: 0,
  });
  try {
    const leases = await store.claimDeliveries({ limit: 10 });
    assert.equal(leases.length, 2);
    const queued = leases.find((lease) => lease.deliveryId === 'v2-queued');
    const leased = leases.find((lease) => lease.deliveryId === 'v2-leased');
    assert.equal(queued.attempt, 1);
    assert.equal(queued.kind, DeliveryKind.APPROVAL);
    assert.equal(leased.attempt, 2, 'the expired v2 lease is reclaimed');
    assert.equal(leased.kind, DeliveryKind.APPROVAL);

    assert.deepEqual(await store.failDelivery({
      leaseId: queued.leaseId,
      retryable: true,
    }), { status: 'queued', retryAt: NOW });
    const [retried] = await store.claimDeliveries({ limit: 1 });
    assert.equal(retried.deliveryId, 'v2-queued');
    assert.equal(retried.attempt, 2);
    assert.equal(retried.kind, DeliveryKind.APPROVAL);

    const duplicate = await store.enqueueDelivery({
      hostId: HOST_A,
      installationId: INSTALL_A,
      eventRef: queuedRef,
      expiresAt: NOW + 60_000,
    });
    assert.equal(duplicate.status, EnqueueStatus.DUPLICATE);
    assert.equal(duplicate.delivery.deliveryId, 'v2-queued');
  } finally {
    await store.close();
  }
});

test('opens a version 3 database and keeps its registration and queued approval', async (t) => {
  const { open, path } = workspace(t);
  const binding = {
    hostId: HOST_A,
    installationId: PAIRING_HINT_INSTALLATION,
    provider: Provider.FCM,
    routingToken: FCM_TOKEN,
    version: 5,
    operationExpiresAt: NOW + 60_000,
  };
  const legacy = new DatabaseSync(path);
  try {
    legacy.exec(SCHEMA_V1_SQL + MIGRATION_1_TO_2_SQL + MIGRATION_2_TO_3_SQL);
    legacy.exec('PRAGMA user_version = 3');
    legacy.prepare(`
      INSERT INTO registrations (registration_id, host_id, installation_id, provider,
        routing_token, generation, state, ordered, created_at, updated_at)
      VALUES ('v3-registration', ?, ?, 'fcm', ?, 2, 'active', 1, ?, ?)
    `).run(HOST_A, PAIRING_HINT_INSTALLATION, FCM_TOKEN, NOW, NOW);
    legacy.prepare(`
      INSERT INTO registration_fences
        (host_id, installation_id, version, operation, recorded_at, retain_until)
      VALUES (?, ?, 5, 'register', ?, ?)
    `).run(HOST_A, PAIRING_HINT_INSTALLATION, NOW, NOW + 60_000);
    legacy.prepare(`
      INSERT INTO deliveries (delivery_id, host_id, registration_id,
        registration_generation, event_ref, kind, state, max_attempts, expires_at,
        next_attempt_at, created_at, updated_at)
      VALUES ('v3-delivery', ?, 'v3-registration', 2, ?, 'approval', 'queued', 3, ?, ?, ?, ?)
    `).run(HOST_A, eventRef('v3-delivery'), NOW + 60_000, NOW, NOW, NOW);
  } finally {
    legacy.close();
  }

  const store = open();
  const repeated = await store.registerInstallation(binding);
  assert.equal(repeated.registration.generation, 2);
  assert.equal(repeated.registration.approvalActions, false);
  await assert.rejects(
    store.registerInstallation({ ...binding, approvalActions: true }),
    StaleOperationError,
  );
  const [lease] = await store.claimDeliveries({ limit: 1 });
  assert.equal(lease.deliveryId, 'v3-delivery');
  assert.equal(lease.attempt, 1);
  assert.equal(lease.routingToken, FCM_TOKEN);
});

test('migration and restart preserve the delivery format selected at enqueue', async (t) => {
  const { open, path } = workspace(t);
  const legacy = new DatabaseSync(path);
  try {
    legacy.exec(SCHEMA_V4_SQL);
    legacy.exec('PRAGMA user_version = 4');
    legacy.prepare(`
      INSERT INTO registrations (registration_id, host_id, installation_id,
        provider, routing_token, generation, state, ordered, approval_actions, created_at, updated_at)
      VALUES ('v4-registration', ?, ?, 'fcm', ?, 1, 'active', 1, 1, ?, ?)
    `).run(HOST_A, PAIRING_HINT_INSTALLATION, FCM_TOKEN, NOW, NOW);
    legacy.prepare(`
      INSERT INTO registration_fences
        (host_id, installation_id, version, operation, recorded_at, retain_until)
      VALUES (?, ?, 1, 'register', ?, ?)
    `).run(HOST_A, PAIRING_HINT_INSTALLATION, NOW, NOW + 60_000);
    legacy.prepare(`
      INSERT INTO deliveries (delivery_id, host_id, registration_id,
        registration_generation, event_ref, state, max_attempts, expires_at,
        next_attempt_at, created_at, updated_at)
      VALUES ('v4-delivery', ?, 'v4-registration', 1, ?, 'queued', 3, ?, ?, ?, ?)
    `).run(HOST_A, eventRef('v4'), NOW + 60_000, NOW, NOW, NOW);
  } finally {
    legacy.close();
  }
  const store = open();
  const first = await store.claimDeliveries({ limit: 1 });
  assert.equal(first[0].deliveryId, 'v4-delivery');
  assert.equal(first[0].approvalActions, undefined);
  const queued = await store.enqueueDelivery({
    hostId: HOST_A,
    installationId: PAIRING_HINT_INSTALLATION,
    eventRef: Buffer.alloc(32, 42).toString('base64url'),
    expiresAt: NOW + 60_000,
    registrationVersion: 1,
    approvalActions: true,
  });
  assert.equal(queued.status, EnqueueStatus.QUEUED);
  await store.close();
  const reopened = open();
  const [actionable] = await reopened.claimDeliveries({ limit: 1 });
  assert.equal(actionable.deliveryId, queued.delivery.deliveryId);
  assert.equal(actionable.approvalActions, true);
});

test('queues a typed session only for a canonical FCM registration', async (t) => {
  const { open } = workspace(t);
  let store = open();
  const sessionRef = `s1_${'A'.repeat(43)}`;

  // The canonical session reference is required before the store is touched.
  await assert.rejects(
    store.enqueueDelivery({
      hostId: HOST_A,
      installationId: PAIRING_HINT_INSTALLATION,
      eventRef: eventRef('not-a-session'),
      expiresAt: NOW + 60_000,
      kind: DeliveryKind.FINISHED,
    }),
    (error) => error instanceof InvalidInputError && error.field === 'eventRef',
  );
  // The dispatcher derives the pairing hint from the installation id, so a
  // non-canonical one cannot produce a valid session request.
  await assert.rejects(
    store.enqueueDelivery({
      hostId: HOST_A,
      installationId: INSTALL_A,
      eventRef: sessionRef,
      expiresAt: NOW + 60_000,
      kind: DeliveryKind.FINISHED,
    }),
    (error) => error instanceof InvalidInputError && error.field === 'installationId',
  );
  await assert.rejects(
    store.enqueueDelivery({
      hostId: HOST_A,
      installationId: INSTALL_A,
      eventRef: sessionRef,
      expiresAt: NOW + 60_000,
      kind: 'question',
    }),
    (error) => error instanceof InvalidInputError && error.field === 'kind',
  );

  await register(store, {
    installationId: PAIRING_HINT_INSTALLATION,
    provider: Provider.APNS,
  });
  assert.deepEqual(
    await store.enqueueDelivery({
      hostId: HOST_A,
      installationId: PAIRING_HINT_INSTALLATION,
      eventRef: sessionRef,
      expiresAt: NOW + 60_000,
      kind: DeliveryKind.GOAL_REACHED,
    }),
    { status: EnqueueStatus.KIND_UNAVAILABLE },
    'APNs carries approvals only',
  );

  await register(store, {
    installationId: PAIRING_HINT_INSTALLATION,
    provider: Provider.FCM,
    routingToken: `fcm:${'c'.repeat(40)}`,
  });
  const queued = await store.enqueueDelivery({
    hostId: HOST_A,
    installationId: PAIRING_HINT_INSTALLATION,
    eventRef: sessionRef,
    expiresAt: NOW + 60_000,
    kind: DeliveryKind.GOAL_REACHED,
  });
  assert.equal(queued.status, EnqueueStatus.QUEUED);
  assert.equal(queued.delivery.kind, DeliveryKind.GOAL_REACHED);
  await store.close();

  store = open();
  try {
    const [lease] = await store.claimDeliveries({ limit: 1 });
    assert.equal(lease.eventRef, sessionRef);
    assert.equal(lease.kind, DeliveryKind.GOAL_REACHED);
    assert.equal(lease.provider, Provider.FCM);
  } finally {
    await store.close();
  }
});

test('prunes terminal deliveries once past retention while preserving recent dedup rows', async (t) => {
  const { path, open, clock } = workspace(t, { terminalRetentionMs: 60_000 });
  const store = open();

  await register(store);
  const oldRef = eventRef('old-delivered');
  const recentRef = eventRef('recent-delivered');

  await enqueue(store, oldRef, { expiresAt: NOW + 1_000 });
  const [firstLease] = await store.claimDeliveries({ limit: 1 });
  assert.equal((await store.completeDelivery({ leaseId: firstLease.leaseId })).status, 'delivered');

  // Within retention: oldRef still deduplicates.
  clock.advance(30_000);
  assert.equal((await enqueue(store, oldRef, { expiresAt: clock.now + 1_000 })).status, EnqueueStatus.DUPLICATE);

  await enqueue(store, recentRef, { expiresAt: clock.now + 50_000 });
  const [secondLease] = await store.claimDeliveries({ limit: 1 });
  assert.equal((await store.completeDelivery({ leaseId: secondLease.leaseId })).status, 'delivered');

  // Past oldRef retention (expiresAt = NOW+1000, retention 60_000 -> NOW+61_000),
  // while recentRef (expiresAt = NOW+80_000) is still within retention.
  clock.set(NOW + 62_000);
  assert.deepEqual(await store.claimDeliveries({ limit: 1 }), []);

  const db = new DatabaseSync(path);
  try {
    const remaining = db
      .prepare('SELECT event_ref FROM deliveries ORDER BY event_ref')
      .all()
      .map((row) => row.event_ref);
    assert.deepEqual(remaining, [recentRef]);
  } finally {
    db.close();
  }
});
