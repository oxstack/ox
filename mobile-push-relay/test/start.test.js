import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { createConnection } from 'node:net';
import { join } from 'node:path';
import test from 'node:test';
import { CONFIG_KEYS, loadRelayConfig } from '../src/config.js';
import { createProviderAdapters } from '../src/providers.js';
import { openRelay, openRelayFromEnvironment, main } from '../src/start.js';
import { Provider } from '../src/store/relay-store.js';
import { SqliteRelayStore } from '../src/store/sqlite-store.js';
import { HOST_ID, relayFixture } from './fixture-files.js';

const EVENT_REF = 'StartEventRefAbCdEfGh';

async function waitFor(predicate, timeoutMs = 5_000) {
  const deadline = Date.now() + timeoutMs;
  while (!predicate()) {
    if (Date.now() >= deadline) throw new Error('condition not reached');
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

function refusesConnection(port) {
  return new Promise((resolve, reject) => {
    const socket = createConnection({ host: '127.0.0.1', port });
    socket.setTimeout(1_000);
    socket.once('connect', () => {
      socket.destroy();
      reject(new Error('listener still accepts connections'));
    });
    socket.once('error', () => {
      socket.destroy();
      resolve();
    });
    socket.once('timeout', () => {
      socket.destroy();
      reject(new Error('connection attempt timed out'));
    });
  });
}

test('opens one listener over the configured providers and stops cleanly', async (t) => {
  const fixture = relayFixture(t);
  const running = await openRelayFromEnvironment(fixture.env);
  t.after(async () => {
    await running.stop();
  });

  assert.equal(running.address.address, '127.0.0.1');
  assert.ok(running.address.port > 0);
  assert.deepEqual([...running.providers].sort(), ['apns', 'fcm']);
  assert.ok(existsSync(join(fixture.stateDir, 'relay.sqlite')));

  const result = await running.stop();
  assert.deepEqual(result, { drained: true, released: true });
  // Idempotent: a second call returns the same promise and answer.
  assert.equal(await running.stop(), result);
  await refusesConnection(running.address.port);
});

test('creates only the configured provider adapters', async (t) => {
  const onlyApns = relayFixture(t, { fcm: false });
  const apns = await openRelayFromEnvironment(onlyApns.env);
  assert.deepEqual(apns.providers, ['apns']);
  assert.deepEqual(await apns.stop(), { drained: true, released: true });

  const onlyFcm = relayFixture(t, { apns: false });
  const fcm = await openRelayFromEnvironment(onlyFcm.env);
  assert.deepEqual(fcm.providers, ['fcm']);
  assert.deepEqual(await fcm.stop(), { drained: true, released: true });
});

test('reserves time to refresh an FCM token, send and settle one delivery', async (t) => {
  const fixture = relayFixture(t, { apns: false });
  const config = loadRelayConfig({ ...fixture.env, [CONFIG_KEYS.ACCESS_TOKEN_TIMEOUT_MS]: '30000' });
  let leaseMs;
  const running = await openRelay(config, {
    createStore: (options) => {
      leaseMs = options.leaseMs;
      return new SqliteRelayStore(options);
    },
  });
  t.after(() => running.stop());
  assert.equal(leaseMs, 45_000);
});

test('uses installation IDs for Android deliveries in the configured relay', async (t) => {
  const fixture = relayFixture(t, { apns: false });
  const config = loadRelayConfig(fixture.env);
  const routedTo = [];
  const { adapters, close } = createProviderAdapters(config, {
    createFcmTransport: () => ({
      async send({ body }) {
        const { fid, token } = JSON.parse(body).message;
        routedTo.push({ fid, token });
        return { status: 200, headers: {}, bodyText: '{}' };
      },
    }),
    createAccessTokenProvider: () => async () => 'fixture-access-token',
  });
  t.after(close);

  const fid = 'c123456789AbCDef_-mnoP';
  const outcome = await adapters.fcm.send({
    routingToken: fid,
    approvalRef: EVENT_REF,
    expiresAt: Date.now() + 60_000,
  });
  assert.equal(outcome.status, 'delivered');
  assert.deepEqual(routedTo, [{ fid, token: undefined }]);
});

test('does not release the store when a blocked adapter outlives the bound', async (t) => {
  const fixture = relayFixture(t, { apns: false });
  const config = loadRelayConfig({
    ...fixture.env,
    [CONFIG_KEYS.SHUTDOWN_TIMEOUT_MS]: '1000',
  });

  let store;
  let adaptersClosed = false;
  let signalSendStarted;
  const sendStarted = new Promise((resolve) => {
    signalSendStarted = resolve;
  });
  let releaseSend;
  const blockedSend = new Promise((resolve) => {
    releaseSend = resolve;
  });

  const running = await openRelay(config, {
    createAdapters: () => ({
      adapters: {
        fcm: {
          async send() {
            signalSendStarted();
            await blockedSend;
            return { provider: Provider.FCM, status: 'delivered' };
          },
        },
      },
      close() {
        adaptersClosed = true;
      },
    }),
    createStore: (options) => {
      store = new SqliteRelayStore(options);
      return store;
    },
  });
  t.after(async () => {
    await running.stop();
    await store?.close();
  });

  await store.registerInstallation({
    hostId: HOST_ID,
    installationId: 'install-alpha',
    provider: Provider.FCM,
    routingToken: `fcm-${'a'.repeat(40)}`,
  });
  await store.enqueueDelivery({
    hostId: HOST_ID,
    installationId: 'install-alpha',
    eventRef: EVENT_REF,
    expiresAt: Date.now() + 60_000,
  });
  await sendStarted;

  const result = await running.stop();
  assert.deepEqual(result, { drained: false, released: false });
  assert.equal(adaptersClosed, false);

  // Let the abandoned call settle, so cleanup can close the store.
  releaseSend();
  await new Promise((resolve) => setTimeout(resolve, 50));
});

test('a startup failure closes what was already opened', async (t) => {
  const fixture = relayFixture(t);
  const config = loadRelayConfig(fixture.env);
  let closed = false;

  await assert.rejects(
    openRelay(config, {
      createAdapters: () => ({
        adapters: { apns: { async send() {} } },
        close() {
          closed = true;
        },
      }),
      createStore: () => {
        throw new Error('store construction failed');
      },
    }),
    /store construction failed/,
  );
  assert.equal(closed, true);
});

test('main announces a fixed address and stops on SIGTERM', async (t) => {
  const fixture = relayFixture(t);
  const signals = new EventEmitter();
  const writes = [];

  const pending = main({
    env: fixture.env,
    processRef: signals,
    write: (line) => writes.push(line),
  });
  await waitFor(() => signals.listenerCount('SIGTERM') === 1);
  signals.emit('SIGTERM');

  assert.equal(await pending, 0);
  assert.match(writes[0], /^ox-push-relay: listening on 127\.0\.0\.1:\d+$/);
  assert.equal(writes.at(-1), 'ox-push-relay: stopped');

  const output = writes.join('\n');
  assert.ok(!output.includes(fixture.credential));
  assert.ok(!output.includes('PRIVATE KEY'));
  assert.ok(!output.includes(fixture.serviceAccountFile));
});

test('main stops on SIGINT too', async (t) => {
  const fixture = relayFixture(t, { fcm: false });
  const signals = new EventEmitter();
  const writes = [];

  const pending = main({
    env: fixture.env,
    processRef: signals,
    write: (line) => writes.push(line),
  });
  await waitFor(() => signals.listenerCount('SIGINT') === 1);
  signals.emit('SIGINT');

  assert.equal(await pending, 0);
  assert.equal(writes.at(-1), 'ox-push-relay: stopped');
});

test('main prints a fixed code and no path or secret on startup failure', async () => {
  const writes = [];
  const code = await main({
    env: {
      [CONFIG_KEYS.STATE_DIR]: '/does/not/exist',
      [CONFIG_KEYS.HOSTS_FILE]: '/does/not/exist/hosts.json',
    },
    processRef: new EventEmitter(),
    write: (line) => writes.push(line),
  });
  assert.equal(code, 1);
  assert.deepEqual(writes, ['ox-push-relay: startup failed (config:state_dir)']);
  assert.ok(!writes[0].includes('/does/not/exist'));
});

test('main refuses a process-like object it cannot observe signals on', async () => {
  await assert.rejects(main({ processRef: {} }), /invalid process/);
});
