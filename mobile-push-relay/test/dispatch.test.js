import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { ApnsPushAdapter } from '../src/apns/adapter.js';
import { DispatchCode, DispatchStatus, PushDispatcher } from '../src/dispatch.js';
import { InvalidInputError, StoreError } from '../src/errors.js';
import { FcmPushAdapter } from '../src/fcm/adapter.js';
import { Status } from '../src/outcome.js';
import {
  DeliveryKind,
  DeliveryState,
  EnqueueStatus,
  Provider,
} from '../src/store/relay-store.js';
import { SqliteRelayStore } from '../src/store/sqlite-store.js';
import {
  DEVICE_TOKEN,
  KEY_ID,
  NOW,
  PAIRING_HINT,
  PAIRING_HINT_INSTALLATION,
  TEAM_ID,
  TOPIC,
  apnsKey,
  scriptedTransport,
} from './helpers.js';

const HOST = 'host-alpha';
const INSTALL = 'install-alpha';
const TOKEN_A = DEVICE_TOKEN;
const TOKEN_B = `apns-${'b'.repeat(59)}`;
const FCM_TOKEN = `fcm:${'c'.repeat(40)}`;
const FCM_PROJECT = 'ox-push-12345';
const FCM_ACCESS_TOKEN = 'ya29.test-access-token-value';

function eventRef(label) {
  return label.padEnd(24, 'A');
}

/**
 * A real SQLite file plus a mutable clock. Every test uses its own directory,
 * so a regression cannot depend on another test's file.
 */
function workspace(t, overrides = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'ox-relay-dispatch-'));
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
      enqueueLimit: 50,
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
    },
  };
}

function register(store, overrides = {}) {
  return store.registerInstallation({
    hostId: HOST,
    installationId: INSTALL,
    provider: Provider.APNS,
    routingToken: TOKEN_A,
    ...overrides,
  });
}

function enqueue(store, event, overrides = {}) {
  return store.enqueueDelivery({
    hostId: HOST,
    installationId: INSTALL,
    eventRef: event,
    expiresAt: NOW + 60_000,
    ...overrides,
  });
}

function delegate(store, overrides = {}) {
  const wrapped = {};
  for (const method of [
    'claimDeliveries',
    'validateLease',
    'completeDelivery',
    'failDelivery',
    'registerInstallation',
    'enqueueDelivery',
    'revokeInstallation',
  ]) {
    wrapped[method] = (...args) => store[method](...args);
  }
  return Object.assign(wrapped, overrides);
}

/** A dependency-injected adapter that answers from a script. */
function stubAdapter(script = []) {
  const calls = [];
  return {
    calls,
    async send(request) {
      calls.push({ ...request });
      const next = script.shift();
      if (next === undefined) throw new Error('unexpected adapter send');
      if (next instanceof Error) throw next;
      return typeof next === 'function' ? next(request) : next;
    },
  };
}

function outcome(status, extra = {}) {
  return { provider: 'apns', status, ...extra };
}

test('dispatches an APNs lease and settles it as delivered', async (t) => {
  const { open, clock } = workspace(t);
  const store = open();
  await register(store);
  const ref = eventRef('dispatch-apns');
  await enqueue(store, ref);

  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '' }]);
  const apns = new ApnsPushAdapter({
    key: apnsKey().pem,
    keyId: KEY_ID,
    teamId: TEAM_ID,
    topic: TOPIC,
    transport,
    now: () => clock.now,
  });
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  const result = await dispatcher.dispatchBatch({ limit: 5 });
  assert.equal(result.claimed, 1);
  assert.equal(result.sent, 1);
  assert.equal(result.delivered, 1);
  assert.equal(result.errors, 0);
  assert.equal(result.results.length, 1);
  assert.equal(result.results[0].status, DispatchStatus.DELIVERED);
  assert.equal(typeof result.results[0].deliveryId, 'string');

  const [call] = transport.calls;
  assert.equal(call.deviceToken, TOKEN_A);
  assert.deepEqual(JSON.parse(call.payload).ox, { approval_ref: ref });

  const duplicate = await enqueue(store, ref);
  assert.equal(duplicate.status, EnqueueStatus.DUPLICATE);
  assert.equal(duplicate.delivery.state, DeliveryState.DELIVERED);

  // The caller's aggregate must not carry the token or the event reference.
  const encoded = JSON.stringify(result);
  assert.equal(encoded.includes(TOKEN_A), false);
  assert.equal(encoded.includes(ref), false);
});

test('derives the host wire vector from a validated FCM lease and settles it', async (t) => {
  const { open, clock } = workspace(t);
  const store = open();
  await register(store, {
    installationId: PAIRING_HINT_INSTALLATION,
    provider: Provider.FCM,
    routingToken: FCM_TOKEN,
  });
  const ref = eventRef('dispatch-fcm');
  const target = { installationId: PAIRING_HINT_INSTALLATION };
  await enqueue(store, ref, target);

  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  const fcm = new FcmPushAdapter({
    projectId: FCM_PROJECT,
    accessTokenProvider: async () => ({
      accessToken: FCM_ACCESS_TOKEN,
      expiresAtMs: NOW + 3_600_000,
    }),
    transport,
    now: () => clock.now,
  });
  const dispatcher = new PushDispatcher({ store, adapters: { fcm } });

  const result = await dispatcher.dispatchBatch();
  assert.equal(result.claimed, 1);
  assert.equal(result.sent, 1);
  assert.equal(result.delivered, 1);

  const [call] = transport.calls;
  assert.equal(call.projectId, FCM_PROJECT);
  assert.equal(JSON.parse(call.body).message.token, FCM_TOKEN);
  assert.deepEqual(JSON.parse(call.body).message.data, { approval_ref: ref, pairing_hint: PAIRING_HINT });
  for (const value of [HOST, PAIRING_HINT_INSTALLATION, FCM_ACCESS_TOKEN]) {
    assert.ok(!call.body.includes(value));
  }
  assert.ok(!JSON.stringify(result).includes(PAIRING_HINT));
  assert.equal(
    (await enqueue(store, ref, target)).delivery.state,
    DeliveryState.DELIVERED,
  );
});

test('dispatches a typed FCM session with the derived hint and no approval field', async (t) => {
  const { open, clock } = workspace(t);
  const store = open();
  const installationId = PAIRING_HINT_INSTALLATION;
  await register(store, {
    installationId,
    provider: Provider.FCM,
    routingToken: FCM_TOKEN,
  });
  const suffix = Buffer.alloc(32, 1).toString('base64url');
  const ref = `s1_${suffix}`;
  const target = { installationId, kind: DeliveryKind.FINISHED };
  await enqueue(store, ref, target);

  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  const fcm = new FcmPushAdapter({
    projectId: FCM_PROJECT,
    accessTokenProvider: async () => ({
      accessToken: FCM_ACCESS_TOKEN,
      expiresAtMs: NOW + 3_600_000,
    }),
    transport,
    now: () => clock.now,
  });
  const dispatcher = new PushDispatcher({ store, adapters: { fcm } });

  const result = await dispatcher.dispatchBatch();
  assert.equal(result.delivered, 1);
  const data = JSON.parse(transport.calls[0].body).message.data;
  assert.deepEqual(data, {
    kind: DeliveryKind.FINISHED,
    session_ref: suffix,
    pairing_hint: PAIRING_HINT,
  });
  assert.equal('approval_ref' in data, false);
  for (const value of [HOST, PAIRING_HINT_INSTALLATION, FCM_ACCESS_TOKEN]) {
    assert.ok(!transport.calls[0].body.includes(value));
  }

  const duplicate = await enqueue(store, ref, target);
  assert.equal(duplicate.status, EnqueueStatus.DUPLICATE);
  assert.equal(duplicate.delivery.state, DeliveryState.DELIVERED);
  assert.equal(duplicate.delivery.kind, DeliveryKind.FINISHED);
});

test('dispatches a legacy 43-character installation ID without a hint', async (t) => {
  const { open } = workspace(t);
  const store = open();
  const target = { installationId: `${PAIRING_HINT_INSTALLATION.slice(0, -1)}B` };
  await register(store, target);
  const ref = eventRef('legacy-installation');
  await enqueue(store, ref, target);
  const apns = stubAdapter([outcome(Status.DELIVERED)]);
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  assert.equal((await dispatcher.dispatchBatch()).delivered, 1);
  assert.deepEqual(apns.calls, [{ routingToken: TOKEN_A, approvalRef: ref, expiresAt: NOW + 60_000 }]);
});

test('never forwards a session kind to an APNs adapter', async (t) => {
  const { open } = workspace(t);
  const base = open();
  await register(base);
  const ref = eventRef('apns-approval-only');
  await enqueue(base, ref);
  const [lease] = await base.claimDeliveries();

  // The store refuses this combination. This store double proves the
  // dispatcher itself keeps the APNs request on the legacy approval shape.
  const store = delegate(base, {
    async claimDeliveries() {
      return [{ ...lease, kind: DeliveryKind.FINISHED }];
    },
  });
  const apns = stubAdapter([outcome(Status.DELIVERED)]);
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  const result = await dispatcher.dispatchBatch();
  assert.equal(result.delivered, 1);
  assert.deepEqual(apns.calls, [
    { routingToken: TOKEN_A, approvalRef: ref, expiresAt: NOW + 60_000 },
  ]);
});

test('revalidates the lease before the send and skips a rotated registration', async (t) => {
  const { open } = workspace(t);
  const base = open();
  const target = { installationId: PAIRING_HINT_INSTALLATION };
  await register(base, target);
  await enqueue(base, eventRef('rotate-before-send'), target);

  // Rotate after the claim and before the dispatcher's own lease check, which
  // is the window a real rotation or revocation lands in.
  const store = delegate(base, {
    async claimDeliveries(request) {
      const leases = await base.claimDeliveries(request);
      if (leases.length > 0) await register(base, { ...target, routingToken: TOKEN_B });
      return leases;
    },
  });
  const apns = stubAdapter([outcome(Status.DELIVERED)]);
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  const result = await dispatcher.dispatchBatch();
  assert.equal(result.claimed, 1);
  assert.equal(result.staleLeases, 1);
  assert.equal(result.sent, 0);
  assert.equal(apns.calls.length, 0, 'the old token was never sent');

  const fresh = await enqueue(base, eventRef('after-rotation'), target);
  assert.equal(fresh.status, EnqueueStatus.QUEUED);
  const [lease] = await base.claimDeliveries();
  assert.equal(lease.routingToken, TOKEN_B);
});

test('settles a rejected token for that delivery without revoking the registration', async (t) => {
  const { open } = workspace(t);
  const store = open();
  await register(store);
  const ref = eventRef('invalid-token');
  await enqueue(store, ref);

  const apns = stubAdapter([
    outcome(Status.INVALID_TOKEN, { reason: 'Unregistered' }),
  ]);
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  const result = await dispatcher.dispatchBatch();
  assert.equal(result.failed, 1);
  assert.equal(result.errors, 0);
  assert.equal(JSON.stringify(result).includes(TOKEN_A), false);
  assert.equal(JSON.stringify(result).includes(ref), false);

  // Only the delivery is terminal; the registration stays usable for the next
  // event, which is what a rotated or re-registered phone needs.
  assert.equal((await enqueue(store, ref)).delivery.state, DeliveryState.FAILED);
  const next = await enqueue(store, eventRef('after-invalid-token'));
  assert.equal(next.status, EnqueueStatus.QUEUED);
  const [lease] = await store.claimDeliveries();
  assert.equal(lease.routingToken, TOKEN_A);
  assert.equal(lease.attempt, 1);
});

test('an invalid token that raced a rotation cannot revoke the new registration', async (t) => {
  const { open } = workspace(t);
  const base = open();
  await register(base);
  const ref = eventRef('token-rotation-race');
  await enqueue(base, ref);

  let revocations = 0;
  let rotatedDuringSend = false;
  const store = delegate(base, {
    async revokeInstallation(request) {
      revocations += 1;
      return base.revokeInstallation(request);
    },
  });
  const apns = {
    calls: 0,
    async send(request) {
      this.calls += 1;
      assert.equal(request.routingToken, TOKEN_A);
      // The new registration lands after the dispatcher's lease check but
      // before the provider answers for the old token.
      await register(base, { routingToken: TOKEN_B });
      rotatedDuringSend = true;
      return outcome(Status.INVALID_TOKEN, { reason: 'Unregistered' });
    },
  };
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  const result = await dispatcher.dispatchBatch();
  assert.equal(rotatedDuringSend, true);
  assert.equal(apns.calls, 1);
  assert.equal(revocations, 0);
  // The rotation invalidated the old lease in the same transaction, so even
  // the failed settlement is stale rather than a change to the registration.
  assert.equal(result.staleLeases, 1);
  assert.equal(result.failed, 0);

  const fresh = await enqueue(base, eventRef('after-token-race'));
  assert.equal(fresh.status, EnqueueStatus.QUEUED);
  const [lease] = await base.claimDeliveries();
  assert.equal(lease.routingToken, TOKEN_B);
  assert.equal(lease.attempt, 1);
});

test('honors a provider Retry-After when the retry still fits the event deadline', async (t) => {
  const { open, clock } = workspace(t);
  const store = open({ maxAttempts: 3, retryDelayMs: 0 });
  await register(store);
  await enqueue(store, eventRef('retry-after'), { expiresAt: NOW + 60_000 });

  const apns = stubAdapter([
    outcome(Status.TRANSIENT, {
      reason: 'provider_unavailable',
      retryAfterMs: 30_000,
    }),
    outcome(Status.DELIVERED),
  ]);
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  let result = await dispatcher.dispatchBatch();
  assert.equal(result.retried, 1);
  assert.equal(result.sent, 1);
  // The store's default delay is zero, so a claim before Retry-After is only
  // skipped if the provider's value was carried through.
  assert.equal((await dispatcher.dispatchBatch()).claimed, 0);
  clock.advance(29_999);
  assert.equal((await dispatcher.dispatchBatch()).claimed, 0);
  clock.advance(1);

  result = await dispatcher.dispatchBatch();
  assert.equal(result.claimed, 1);
  assert.equal(result.delivered, 1);
  assert.equal(apns.calls.length, 2);
});

test('expires a retry whose Retry-After would start at or after the event deadline', async (t) => {
  const { open } = workspace(t);
  const store = open({ maxAttempts: 3, retryDelayMs: 0 });
  await register(store);
  const ref = eventRef('retry-after-expiry');
  await enqueue(store, ref, { expiresAt: NOW + 10_000 });

  const apns = stubAdapter([
    outcome(Status.TRANSIENT, {
      reason: 'provider_unavailable',
      retryAfterMs: 30_000,
    }),
  ]);
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  const result = await dispatcher.dispatchBatch();
  assert.equal(result.expired, 1);
  assert.equal(result.retried, 0);
  assert.equal(result.sent, 1);
  assert.equal((await dispatcher.dispatchBatch()).claimed, 0);
  assert.equal((await enqueue(store, ref)).delivery.state, DeliveryState.EXPIRED);
});

test('bounds transient retries at the store attempt count', async (t) => {
  const { open, clock } = workspace(t);
  const store = open({ maxAttempts: 2, retryDelayMs: 1_000 });
  await register(store);
  await enqueue(store, eventRef('bounded-dispatch'), { expiresAt: NOW + 60_000 });

  const apns = stubAdapter([
    outcome(Status.TRANSIENT, { reason: 'provider_unavailable' }),
    outcome(Status.TRANSIENT, { reason: 'provider_unavailable' }),
    outcome(Status.DELIVERED),
  ]);
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  assert.equal((await dispatcher.dispatchBatch()).retried, 1);
  clock.advance(1_000);
  assert.equal((await dispatcher.dispatchBatch()).failed, 1);
  assert.equal((await dispatcher.dispatchBatch()).claimed, 0);
  assert.equal(apns.calls.length, 2);
});

test('claims each delivery just before its send so a slow send cannot age a later lease', async (t) => {
  const { open, clock } = workspace(t);
  const store = open({ maxAttempts: 1, leaseMs: 1_000, retryDelayMs: 0 });
  await register(store);
  const firstRef = eventRef('slow-first');
  const secondRef = eventRef('slow-second');
  await enqueue(store, firstRef, { expiresAt: NOW + 60_000 });
  clock.advance(1); // make the claim order deterministic
  await enqueue(store, secondRef, { expiresAt: NOW + 60_000 });

  // Each provider call consumes 900ms of a 1000ms lease. Claiming the whole
  // batch first would leave the second lease with 100ms when its send starts.
  const apns = stubAdapter([
    () => {
      clock.advance(900);
      return outcome(Status.DELIVERED);
    },
    () => {
      clock.advance(900);
      return outcome(Status.DELIVERED);
    },
  ]);
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  const result = await dispatcher.dispatchBatch({ limit: 2 });
  assert.equal(result.claimed, 2);
  assert.equal(result.sent, 2);
  assert.equal(result.delivered, 2);
  assert.equal(result.staleLeases, 0);
  assert.equal(result.failed, 0);
  assert.equal(result.errors, 0);
  assert.equal(
    (await enqueue(store, firstRef)).delivery.state,
    DeliveryState.DELIVERED,
  );
  assert.equal(
    (await enqueue(store, secondRef)).delivery.state,
    DeliveryState.DELIVERED,
  );
});

test('leaves an outstanding lease when the provider send throws', async (t) => {
  const { open, clock } = workspace(t);
  const store = open({ maxAttempts: 3, leaseMs: 1_000, retryDelayMs: 0 });
  await register(store);
  const ref = eventRef('worker-throw');
  await enqueue(store, ref, { expiresAt: NOW + 60_000 });

  const apns = stubAdapter([
    new Error(`transport failed for ${TOKEN_A} ${ref}`),
    outcome(Status.DELIVERED),
  ]);
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  let result = await dispatcher.dispatchBatch();
  assert.equal(result.errors, 1);
  assert.equal(result.sent, 1);
  assert.equal(result.results[0].status, DispatchStatus.ERROR);
  assert.equal(result.results[0].code, DispatchCode.SEND_FAILED);
  assert.equal(JSON.stringify(result).includes(TOKEN_A), false);
  assert.equal(JSON.stringify(result).includes(ref), false);

  // The lease is still live, so a second worker cannot claim it yet.
  assert.deepEqual(await store.claimDeliveries(), []);
  clock.advance(1_001);
  result = await dispatcher.dispatchBatch();
  assert.equal(result.claimed, 1);
  assert.equal(result.delivered, 1);
  assert.equal(apns.calls.length, 2);
});

test('leaves an outstanding lease when the settlement write fails', async (t) => {
  const { open, clock } = workspace(t);
  const base = open({ maxAttempts: 3, leaseMs: 1_000, retryDelayMs: 0 });
  await register(base);
  await enqueue(base, eventRef('settle-throw'), { expiresAt: NOW + 60_000 });

  let settlementFailures = 1;
  const store = delegate(base, {
    async completeDelivery(request) {
      if (settlementFailures > 0) {
        settlementFailures -= 1;
        throw new StoreError();
      }
      return base.completeDelivery(request);
    },
  });
  const apns = stubAdapter([
    outcome(Status.DELIVERED),
    outcome(Status.DELIVERED),
  ]);
  const dispatcher = new PushDispatcher({ store, adapters: { apns } });

  let result = await dispatcher.dispatchBatch();
  assert.equal(result.errors, 1);
  assert.equal(result.results[0].code, DispatchCode.SETTLE_FAILED);
  assert.deepEqual(await base.claimDeliveries(), []);

  clock.advance(1_001);
  result = await dispatcher.dispatchBatch();
  assert.equal(result.delivered, 1);
});

test('validates dependencies and a bounded batch request without echoing input', async () => {
  const store = {
    claimDeliveries: async () => [],
    validateLease: async () => ({ status: 'valid' }),
    completeDelivery: async () => ({ status: 'delivered' }),
    failDelivery: async () => ({ status: 'failed' }),
  };
  const apns = stubAdapter([]);

  assert.throws(
    () => new PushDispatcher({}),
    (error) => error instanceof InvalidInputError && error.field === 'store',
  );
  assert.throws(
    () => new PushDispatcher({ store }),
    (error) => error instanceof InvalidInputError && error.field === 'adapters',
  );
  assert.throws(
    () => new PushDispatcher({ store, adapters: {} }),
    (error) => error instanceof InvalidInputError && error.field === 'adapters',
  );
  assert.throws(
    () => new PushDispatcher({ store, adapters: { apns: {} } }),
    (error) => error instanceof InvalidInputError && error.field === 'adapter',
  );

  const dispatcher = new PushDispatcher({ store, adapters: { apns } });
  await assert.rejects(
    dispatcher.dispatchBatch({ prompt: 'rm -rf /' }),
    (error) =>
      error instanceof InvalidInputError &&
      error.field === 'field' &&
      !error.message.includes('rm -rf /'),
  );
  await assert.rejects(
    dispatcher.dispatchBatch('limit=1e9'),
    (error) => error instanceof InvalidInputError && error.field === 'dispatch request',
  );
  await assert.rejects(
    dispatcher.dispatchBatch({ limit: 0 }),
    (error) => error instanceof InvalidInputError && error.field === 'limit',
  );
  await assert.rejects(
    dispatcher.dispatchBatch({ limit: 101 }),
    (error) => error instanceof InvalidInputError && error.field === 'limit',
  );
});

test('sanitizes an unexpected claim failure', async () => {
  const store = {
    claimDeliveries: async () => {
      throw new Error(`database failed next to ${TOKEN_A}`);
    },
    validateLease: async () => ({ status: 'valid' }),
    completeDelivery: async () => ({ status: 'delivered' }),
    failDelivery: async () => ({ status: 'failed' }),
  };
  const dispatcher = new PushDispatcher({ store, adapters: { apns: stubAdapter([]) } });

  await assert.rejects(
    dispatcher.dispatchBatch(),
    (error) =>
      error instanceof StoreError &&
      error.code === 'storage' &&
      error.message === 'relay store failed: storage' &&
      !error.message.includes(TOKEN_A),
  );
});
