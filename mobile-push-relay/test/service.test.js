import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { request as httpRequest } from 'node:http';
import { createConnection } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { generateHostCredential } from '../src/http/host-auth.js';
import { createRelayService } from '../src/service.js';
import { Provider } from '../src/store/relay-store.js';
import { SqliteRelayStore } from '../src/store/sqlite-store.js';

const HOST = 'host-alpha';
const INSTALLATION = 'install-alpha';
const TOKEN = `apns-${'a'.repeat(59)}`;
const EVENT_REF = 'ServiceEventRefAbCdEfGh';
const CONTENT_TYPE = 'application/json';

/**
 * One SQLite file, one mutable clock, one credential and every service the
 * test starts. Cleanup stops the services before it closes the stores, so a
 * lingering dispatch cannot touch a closed database.
 */
function workspace(t, storeOverrides = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'ox-relay-service-'));
  const path = join(dir, 'relay.sqlite');
  let now = Date.now();
  const stores = [];
  const services = [];
  const credential = generateHostCredential();

  const openStore = (extra = {}) => {
    const store = new SqliteRelayStore({
      path,
      now: () => now,
      maxAttempts: 3,
      leaseMs: 1_000,
      retryDelayMs: 0,
      enqueueLimit: 20,
      enqueueWindowMs: 1_000,
      ...storeOverrides,
      ...extra,
    });
    stores.push(store);
    return store;
  };

  const start = async (settings = {}) => {
    const service = createRelayService({
      store: settings.store ?? openStore(),
      hosts: settings.hosts ?? [{ hostId: HOST, credentials: [credential] }],
      adapters: settings.adapters ?? {
        apns: { send: async () => ({ provider: Provider.APNS, status: 'delivered' }) },
      },
      now: () => now,
      idleDelayMs: 5,
      minBackoffMs: 5,
      maxBackoffMs: 20,
      ...settings,
    });
    services.push(service);
    const address = await service.start();
    return { service, address };
  };

  t.after(async () => {
    for (const service of services) {
      try {
        await service.stop();
      } catch {
        // Cleanup continues even if a stop failed.
      }
    }
    for (const store of stores) {
      try {
        await store.close();
      } catch {
        // The test already reported the useful failure.
      }
    }
    rmSync(dir, { recursive: true, force: true });
  });

  return {
    path,
    credential,
    openStore,
    start,
    now: () => now,
    advance(ms) {
      now += ms;
    },
  };
}

function authHeaders(credential, extra = {}) {
  return {
    authorization: `Bearer ${credential}`,
    'content-type': CONTENT_TYPE,
    ...extra,
  };
}

function registerBody(overrides = {}) {
  return JSON.stringify({
    installationId: INSTALLATION,
    provider: Provider.APNS,
    routingToken: TOKEN,
    ...overrides,
  });
}

function notificationBody(expiresAt, overrides = {}) {
  return JSON.stringify({
    installationId: INSTALLATION,
    eventRef: EVENT_REF,
    expiresAt,
    ...overrides,
  });
}

/** Send one request to the loopback listener and read its small response. */
function call(port, { method, path = '/v1/registrations', headers = {}, body } = {}) {
  const requestHeaders =
    body !== undefined && headers['content-length'] === undefined
      ? { ...headers, 'content-length': String(Buffer.byteLength(body)) }
      : headers;
  return new Promise((resolve, reject) => {
    const request = httpRequest(
      { host: '127.0.0.1', port, method, path, headers: requestHeaders, agent: false },
      (response) => {
        const chunks = [];
        response.on('data', (chunk) => chunks.push(chunk));
        response.on('end', () => {
          const text = Buffer.concat(chunks).toString('utf8');
          let json;
          try {
            json = JSON.parse(text);
          } catch {
            json = undefined;
          }
          resolve({ status: response.statusCode, headers: response.headers, text, json });
        });
        response.on('error', reject);
      },
    );
    request.on('error', reject);
    if (body !== undefined) request.write(body);
    request.end();
  });
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitFor(predicate, { timeoutMs = 2_000, intervalMs = 5 } = {}) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await predicate()) return;
    await sleep(intervalMs);
  }
  throw new Error('timed out waiting for the service');
}

/** A fresh connection is refused once the listener is closed. */
function connectionRefused(port) {
  return new Promise((resolve) => {
    const socket = createConnection({ host: '127.0.0.1', port });
    socket.once('connect', () => {
      socket.destroy();
      resolve(false);
    });
    socket.once('error', () => resolve(true));
  });
}

/** Collect console calls so a test can prove the service wrote nothing. */
function captureConsole(t) {
  const lines = [];
  const names = ['log', 'info', 'warn', 'error', 'debug', 'trace'];
  const original = {};
  for (const name of names) {
    original[name] = console[name];
    console[name] = (...args) => {
      lines.push(args.map((value) => String(value)).join(' '));
    };
  }
  t.after(() => {
    for (const name of names) console[name] = original[name];
  });
  return lines;
}

test('starts on loopback, serves a request, and closes the listener on stop', async (t) => {
  const ws = workspace(t);
  const { service, address } = await ws.start();

  assert.equal(address.address, '127.0.0.1');
  assert.ok(address.port > 0);
  assert.equal(service.stats().state, 'running');

  const registered = await call(address.port, {
    method: 'PUT',
    headers: authHeaders(ws.credential),
    body: registerBody(),
  });
  assert.equal(registered.status, 200);
  assert.deepEqual(registered.json, { status: 'registered' });

  await assert.rejects(service.start(), { name: 'ServiceError', code: 'started' });

  assert.deepEqual(await service.stop(), { drained: true });
  assert.equal(service.stats().state, 'stopped');
  assert.equal(service.address(), null);
  assert.equal(await connectionRefused(address.port), true);

  // `stop()` is idempotent, and a stopped service cannot start again.
  assert.deepEqual(await service.stop(), { drained: true });
  await assert.rejects(service.start(), { name: 'ServiceError', code: 'stopped' });
});

test('serves a real SQLite request through the fake provider adapter', async (t) => {
  const ws = workspace(t);
  const store = ws.openStore();
  const sends = [];
  const { service, address } = await ws.start({
    store,
    adapters: {
      apns: {
        async send(request) {
          sends.push(request);
          return { provider: Provider.APNS, status: 'delivered' };
        },
      },
    },
  });

  const registered = await call(address.port, {
    method: 'PUT',
    headers: authHeaders(ws.credential),
    body: registerBody(),
  });
  assert.equal(registered.status, 200);

  const expiresAt = ws.now() + 30_000;
  const queued = await call(address.port, {
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credential),
    body: notificationBody(expiresAt),
  });
  assert.equal(queued.status, 202);
  assert.deepEqual(queued.json, { status: 'queued' });

  await waitFor(() => sends.length === 1);
  assert.deepEqual(sends[0], {
    routingToken: TOKEN,
    approvalRef: EVENT_REF,
    expiresAt,
  });

  // The duplicate enqueue returns the same delivery, so this reads the state
  // the dispatcher settled through the real store.
  await waitFor(async () => {
    const duplicate = await store.enqueueDelivery({
      hostId: HOST,
      installationId: INSTALLATION,
      eventRef: EVENT_REF,
      expiresAt,
    });
    return duplicate.status === 'duplicate' && duplicate.delivery.state === 'delivered';
  });
  assert.equal(sends.length, 1);

  assert.deepEqual(await service.stop(), { drained: true });
});

test('refuses a registration for a provider this service did not configure', async (t) => {
  for (const [configured, refused] of [
    [Provider.APNS, Provider.FCM],
    [Provider.FCM, Provider.APNS],
  ]) {
    const ws = workspace(t);
    const store = ws.openStore();
    const { service, address } = await ws.start({
      store,
      adapters: {
        [configured]: {
          send: async () => ({ provider: configured, status: 'delivered' }),
        },
      },
    });

    const tokenFor = (provider) => `${provider}-${'a'.repeat(40)}`;
    const acceptedInstallation = `install-${configured}`;
    const refusedInstallation = `install-${refused}`;
    const refusedBody = registerBody({
      installationId: refusedInstallation,
      provider: refused,
      routingToken: tokenFor(refused),
    });

    const accepted = await call(address.port, {
      method: 'PUT',
      headers: authHeaders(ws.credential),
      body: registerBody({
        installationId: acceptedInstallation,
        provider: configured,
        routingToken: tokenFor(configured),
      }),
    });
    assert.equal(accepted.status, 200);
    assert.deepEqual(accepted.json, { status: 'registered' });

    // Authentication is answered first: the disabled provider does not turn a
    // missing credential into anything but the usual 401.
    const unauthenticated = await call(address.port, {
      method: 'PUT',
      headers: { 'content-type': CONTENT_TYPE },
      body: refusedBody,
    });
    assert.equal(unauthenticated.status, 401);
    assert.deepEqual(unauthenticated.json, { error: 'unauthorized' });

    const rejected = await call(address.port, {
      method: 'PUT',
      headers: authHeaders(ws.credential),
      body: refusedBody,
    });
    assert.equal(rejected.status, 422);
    assert.deepEqual(rejected.json, { error: 'provider_unavailable' });

    // The refusal happened before the store: the installation was never
    // registered, so a delivery for it is not accepted either.
    assert.deepEqual(
      await store.enqueueDelivery({
        hostId: HOST,
        installationId: refusedInstallation,
        eventRef: EVENT_REF,
        expiresAt: ws.now() + 30_000,
      }),
      { status: 'not_registered' },
    );

    // Revocation does not consult the provider set, so an installation
    // registered while that provider was configured can still be removed.
    await store.registerInstallation({
      hostId: HOST,
      installationId: refusedInstallation,
      provider: refused,
      routingToken: tokenFor(refused),
    });
    const revoked = await call(address.port, {
      method: 'DELETE',
      headers: authHeaders(ws.credential),
      body: JSON.stringify({ installationId: refusedInstallation }),
    });
    assert.equal(revoked.status, 200);
    assert.deepEqual(revoked.json, { status: 'revoked' });

    assert.deepEqual(await service.stop(), { drained: true });
  }
});

test('advertises session alerts from the adapters the service built', async (t) => {
  for (const [configured, sessionAlerts] of [
    [Provider.APNS, 0],
    [Provider.FCM, 1],
  ]) {
    const ws = workspace(t);
    const { address } = await ws.start({
      adapters: {
        [configured]: {
          send: async () => ({ provider: configured, status: 'delivered' }),
        },
      },
    });

    // The service passes `PushDispatcher.providers()` to the host API, so the
    // advertised bit follows exactly the adapter set it built. The read needs
    // no request body or content type, and reveals no deployment secret.
    const answer = await call(address.port, {
      method: 'GET',
      path: '/v1/capabilities',
      headers: { authorization: `Bearer ${ws.credential}` },
    });
    assert.equal(answer.status, 200, configured);
    assert.equal(answer.text, `{"sessionAlerts":${sessionAlerts}}`);
    assert.deepEqual(answer.json, { sessionAlerts });
    assert.equal(answer.headers['cache-control'], 'no-store');
    assert.ok(!answer.text.includes(ws.credential));
  }
});

test('contains a failing dispatch store and never writes its error', async (t) => {
  const ws = workspace(t);
  const base = ws.openStore();
  const secret = `token ${TOKEN} host ${HOST} event ${EVENT_REF} path ${ws.path}`;
  let claimCalls = 0;
  const store = {
    registerInstallation: (...args) => base.registerInstallation(...args),
    revokeInstallation: (...args) => base.revokeInstallation(...args),
    enqueueDelivery: (...args) => base.enqueueDelivery(...args),
    claimDeliveries: async () => {
      claimCalls += 1;
      throw new Error(secret);
    },
    validateLease: (...args) => base.validateLease(...args),
    completeDelivery: (...args) => base.completeDelivery(...args),
    failDelivery: (...args) => base.failDelivery(...args),
    expireDeliveries: (...args) => base.expireDeliveries(...args),
    close: (...args) => base.close(...args),
  };
  const lines = captureConsole(t);
  const { service, address } = await ws.start({ store });

  await waitFor(() => service.stats().workerErrors >= 2);
  assert.ok(claimCalls >= 2);
  assert.equal(service.stats().state, 'running');

  const statsText = JSON.stringify(service.stats());
  for (const fragment of [TOKEN, HOST, INSTALLATION, EVENT_REF, ws.path]) {
    assert.ok(!statsText.includes(fragment));
  }
  assert.deepEqual(lines, []);

  // A worker failure does not stop the host API: the same service still
  // registers an installation through the real store.
  const registered = await call(address.port, {
    method: 'PUT',
    headers: authHeaders(ws.credential),
    body: registerBody(),
  });
  assert.equal(registered.status, 200);

  assert.deepEqual(await service.stop(), { drained: true });
  assert.deepEqual(lines, []);
});

test('never overlaps dispatch batches and dispatches nothing after stop', async (t) => {
  const ws = workspace(t);
  let active = 0;
  let maxActive = 0;
  let claims = 0;
  const store = {
    claimDeliveries: async () => {
      claims += 1;
      active += 1;
      maxActive = Math.max(maxActive, active);
      await sleep(5);
      active -= 1;
      return [];
    },
    validateLease: async () => ({ status: 'valid' }),
    completeDelivery: async () => ({ status: 'delivered' }),
    failDelivery: async () => ({ status: 'failed' }),
    registerInstallation: async () => ({}),
    revokeInstallation: async () => ({}),
    enqueueDelivery: async () => ({}),
    expireDeliveries: async () => ({}),
    close: async () => {},
  };
  const { service } = await ws.start({ store, idleDelayMs: 2 });

  await waitFor(() => service.stats().batches >= 3);
  assert.equal(maxActive, 1);
  assert.ok(claims >= 3);

  assert.deepEqual(await service.stop(), { drained: true });
  const claimsAtStop = claims;
  const batchesAtStop = service.stats().batches;
  await sleep(50);
  assert.equal(claims, claimsAtStop);
  assert.equal(service.stats().batches, batchesAtStop);
  assert.equal(service.stats().inFlight, false);
});

test('zero idle delay gives HTTP and timers a turn between SQLite claims', async (t) => {
  const ws = workspace(t);
  const store = ws.openStore();
  const claim = store.claimDeliveries.bind(store);
  let yielded = false;
  let claimsBeforeYield = 0;
  store.claimDeliveries = async (options) => {
    if (!yielded) {
      claimsBeforeYield += 1;
      if (claimsBeforeYield === 1) {
        setImmediate(() => { yielded = true; });
      }
      // Let the test report and shut down even if the loop stops yielding.
      if (claimsBeforeYield === 50) await sleep(1);
    }
    return claim(options);
  };

  const { service, address } = await ws.start({ store, idleDelayMs: 0 });
  await waitFor(() => yielded);
  assert.ok(claimsBeforeYield < 50);
  const registered = await call(address.port, {
    method: 'PUT',
    headers: authHeaders(ws.credential),
    body: registerBody(),
  });
  assert.equal(registered.status, 200);
  assert.deepEqual(await service.stop(), { drained: true });
});

test('bounds shutdown when an injected adapter blocks and starts no duplicate batch', async (t) => {
  const ws = workspace(t);
  let releaseSend;
  const blocked = new Promise((resolve) => {
    releaseSend = resolve;
  });
  let sends = 0;
  let claims = 0;
  let closeCalls = 0;
  const lease = {
    leaseId: 'lease-alpha',
    deliveryId: 'delivery-alpha',
    hostId: HOST,
    registrationId: 'registration-alpha',
    installationId: INSTALLATION,
    provider: Provider.APNS,
    routingToken: TOKEN,
    eventRef: EVENT_REF,
    expiresAt: ws.now() + 60_000,
    attempt: 1,
    maxAttempts: 3,
    leaseExpiresAt: ws.now() + 1_000,
  };
  const store = {
    claimDeliveries: async () => {
      claims += 1;
      return claims === 1 ? [lease] : [];
    },
    validateLease: async () => ({ status: 'valid' }),
    completeDelivery: async () => ({ status: 'delivered' }),
    failDelivery: async () => ({ status: 'failed' }),
    registerInstallation: async () => ({}),
    revokeInstallation: async () => ({}),
    enqueueDelivery: async () => ({}),
    expireDeliveries: async () => ({}),
    close: async () => {
      closeCalls += 1;
    },
  };
  const { service } = await ws.start({
    store,
    adapters: {
      apns: {
        async send() {
          sends += 1;
          return blocked;
        },
      },
    },
    shutdownTimeoutMs: 50,
  });

  await waitFor(() => sends === 1);
  const startedAt = Date.now();
  assert.deepEqual(await service.stop(), { drained: false });
  const elapsed = Date.now() - startedAt;
  assert.ok(elapsed >= 25, `stop returned after ${elapsed}ms`);
  assert.ok(elapsed < 2_000, `stop returned after ${elapsed}ms`);
  assert.equal(claims, 1);
  assert.equal(closeCalls, 0);

  // The abandoned send may still settle. It must complete the batch without
  // the loop claiming another one, and the service still must not close the
  // injected store.
  releaseSend({ provider: Provider.APNS, status: 'delivered' });
  await sleep(50);
  assert.equal(claims, 1);
  assert.equal(closeCalls, 0);
  assert.equal(service.stats().inFlight, false);
});

test('reports an unfinished store request after closing the HTTP connection', async (t) => {
  const ws = workspace(t);
  const store = ws.openStore();
  const register = store.registerInstallation.bind(store);
  const { promise: blocked, resolve: release } = Promise.withResolvers();
  let started = false;
  store.registerInstallation = async (input) => {
    started = true;
    await blocked;
    return register(input);
  };

  const { service, address } = await ws.start({ store, shutdownTimeoutMs: 50 });
  const request = call(address.port, {
    method: 'PUT',
    headers: authHeaders(ws.credential),
    body: registerBody(),
  }).catch(() => null);
  try {
    await waitFor(() => started);
    assert.deepEqual(await service.stop(), { drained: false });
    assert.equal(await request, null);
    assert.equal(service.stats().inFlight, true);
  } finally {
    release();
  }
  await waitFor(() => !service.stats().inFlight);
});

test('validates lifecycle settings before binding a socket', async (t) => {
  const ws = workspace(t);
  const store = ws.openStore();
  const common = {
    store,
    hosts: [{ hostId: HOST, credentials: [ws.credential] }],
    adapters: { apns: { send: async () => ({ status: 'delivered' }) } },
  };

  assert.throws(
    () => createRelayService({ ...common, headersTimeoutMs: 2_000, requestTimeoutMs: 1_000 }),
    { name: 'InvalidInputError' },
  );
  for (const settings of [
    { port: -1 },
    { port: 65_536 },
    { headersTimeoutMs: 0 },
    { keepAliveTimeoutMs: 0 },
    { batchLimit: 0 },
    { batchLimit: 101 },
    { minBackoffMs: 100, maxBackoffMs: 10 },
    { shutdownTimeoutMs: 0 },
  ]) {
    assert.throws(() => createRelayService({ ...common, ...settings }), {
      name: 'InvalidInputError',
    });
  }

  const service = createRelayService(common);
  assert.equal(service.address(), null);
  assert.equal(service.stats().state, 'created');
  assert.deepEqual(await service.stop(), { drained: true });
});

test('wakes the idle dispatch loop immediately when a notification is enqueued', async (t) => {
  const ws = workspace(t);
  const store = ws.openStore();
  let deliveredCount = 0;
  const { address } = await ws.start({
    store,
    idleDelayMs: 5_000,
    adapters: {
      apns: {
        async send() {
          deliveredCount += 1;
          return { provider: Provider.APNS, status: 'delivered' };
        },
      },
    },
  });

  // Let the initial empty claim settle into the 5-second idle sleep.
  await sleep(40);
  const reg = await call(address.port, {
    method: 'PUT',
    path: '/v1/registrations',
    headers: authHeaders(ws.credential),
    body: registerBody(),
  });
  assert.equal(reg.status, 200);

  const startedAt = Date.now();
  const enqueued = await call(address.port, {
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credential),
    body: JSON.stringify({
      installationId: INSTALLATION,
      eventRef: EVENT_REF,
      expiresAt: ws.now() + 60_000,
    }),
  });
  assert.equal(enqueued.status, 202);
  await waitFor(() => deliveredCount === 1, 1_500);
  const elapsed = Date.now() - startedAt;
  assert.ok(elapsed < 1_000, `expected immediate wakeup, took ${elapsed}ms`);
});
