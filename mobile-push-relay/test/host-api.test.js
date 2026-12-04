import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { mkdtempSync, rmSync } from 'node:fs';
import { createServer, request as httpRequest } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { PushDispatcher } from '../src/dispatch.js';
import { FcmPushAdapter } from '../src/fcm/adapter.js';
import { generateHostCredential } from '../src/http/host-auth.js';
import {
  createHostApi,
  DEFAULT_MAX_BODY_BYTES,
  DEFAULT_MAX_NOTIFICATION_LIFETIME_MS,
  MAX_BODY_BYTES_CEILING,
} from '../src/http/host-api.js';
import { DeliveryKind, EnqueueStatus, Provider } from '../src/store/relay-store.js';
import {
  MAX_OPERATION_LIFETIME_MS,
  SqliteRelayStore,
} from '../src/store/sqlite-store.js';
import { PAIRING_HINT, PAIRING_HINT_INSTALLATION, scriptedTransport } from './helpers.js';

const NOW = Date.UTC(2026, 10, 28, 12, 0, 0);
const HOST_A = 'host-alpha';
const HOST_B = 'host-bravo';
const INSTALLATION = 'install-alpha';
const TOKEN_A = `apns-${'a'.repeat(59)}`;
const TOKEN_B = `apns-${'b'.repeat(59)}`;
const CONTENT_TYPE = 'application/json';

function eventRef(label) {
  return `${label}-${'e'.repeat(20)}`;
}

function sessionRef(seed) {
  return `s1_${Buffer.alloc(32, seed).toString('base64url')}`;
}

function authHeaders(credential, extra = {}) {
  return {
    authorization: `Bearer ${credential}`,
    'content-type': CONTENT_TYPE,
    ...extra,
  };
}

/**
 * One SQLite file, one mutable clock and zero or more loopback servers over
 * the same store. Nothing here is reachable off the machine, and the server
 * listens on an ephemeral port.
 */
function workspace(t, overrides = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'ox-relay-api-'));
  let now = NOW;
  const store = new SqliteRelayStore({
    path: join(dir, 'relay.sqlite'),
    now: () => now,
    maxAttempts: 3,
    leaseMs: 1_000,
    retryDelayMs: 0,
    enqueueLimit: 10,
    enqueueWindowMs: 60_000,
    ...overrides,
  });
  const servers = [];
  const credentials = {
    a: generateHostCredential(),
    aNext: generateHostCredential(),
    b: generateHostCredential(),
    unknown: generateHostCredential(),
  };

  const start = async ({ hosts, ...settings } = {}) => {
    const handler = createHostApi({
      store,
      hosts: hosts ?? [
        { hostId: HOST_A, credentials: [credentials.a, credentials.aNext] },
        { hostId: HOST_B, credentials: [credentials.b] },
      ],
      now: () => now,
      maxBodyBytes: 256,
      maxNotificationLifetimeMs: 60_000,
      ...settings,
    });
    const server = createServer(handler);
    await new Promise((resolve, reject) => {
      server.once('error', reject);
      server.listen(0, '127.0.0.1', resolve);
    });
    servers.push(server);
    const { port } = server.address();
    return {
      port,
      call: (options) => call(port, options),
    };
  };

  t.after(async () => {
    for (const server of servers) {
      await new Promise((resolve) => {
        server.close(resolve);
        server.closeAllConnections?.();
      });
    }
    await store.close();
    rmSync(dir, { recursive: true, force: true });
  });

  return {
    store,
    credentials,
    start,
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

/**
 * Send one request and read the complete (always tiny) response. A supplied
 * body is declared with `Content-Length` (Node does not chunk a DELETE);
 * `chunks` is written without one and therefore exercises the streamed path.
 */
function call(port, { method, path = '/v1/registrations', headers = {}, body, chunks }) {
  const requestHeaders =
    body !== undefined && headers['content-length'] === undefined
      ? { ...headers, 'content-length': String(Buffer.byteLength(body)) }
      : headers;
  return new Promise((resolve, reject) => {
    const request = httpRequest(
      { host: '127.0.0.1', port, method, path, headers: requestHeaders, agent: false },
      (response) => {
        const received = [];
        response.on('data', (chunk) => received.push(chunk));
        response.on('end', () => {
          const text = Buffer.concat(received).toString('utf8');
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
    if (chunks) {
      for (const chunk of chunks) request.write(chunk);
    } else if (body !== undefined) {
      request.write(body);
    }
    request.end();
  });
}

/**
 * Open a request without ending it, so a test can cross the byte bound and
 * still receive the early answer. The returned promise settles with the
 * response, and ignores a client-side error after the response arrived.
 */
function startRequest(port, { method, path = '/v1/registrations', headers = {} }) {
  let responded = false;
  const request = httpRequest({
    host: '127.0.0.1',
    port,
    method,
    path,
    headers,
    agent: false,
  });
  const response = new Promise((resolve, reject) => {
    request.on('response', (res) => {
      responded = true;
      const received = [];
      res.on('data', (chunk) => received.push(chunk));
      res.on('end', () => {
        const text = Buffer.concat(received).toString('utf8');
        let json;
        try {
          json = JSON.parse(text);
        } catch {
          json = undefined;
        }
        resolve({ status: res.statusCode, headers: res.headers, text, json });
      });
      res.on('error', reject);
    });
    request.on('error', (error) => {
      if (!responded) reject(error);
    });
  });
  return { request, response };
}

function registerBody(overrides = {}) {
  return JSON.stringify({
    installationId: INSTALLATION,
    provider: Provider.APNS,
    routingToken: TOKEN_A,
    ...overrides,
  });
}

function versionedRegisterBody(overrides = {}) {
  return registerBody({
    version: 1,
    operationExpiresAt: NOW + 60_000,
    ...overrides,
  });
}

function versionedRevokeBody(overrides = {}) {
  return JSON.stringify({
    installationId: INSTALLATION,
    version: 2,
    operationExpiresAt: NOW + 60_000,
    ...overrides,
  });
}

function notifyBody(overrides = {}) {
  return JSON.stringify({
    installationId: INSTALLATION,
    eventRef: eventRef('event'),
    expiresAt: NOW + 30_000,
    ...overrides,
  });
}

async function register({ call }, credential, body = registerBody()) {
  return call({
    method: 'PUT',
    headers: authHeaders(credential),
    body,
  });
}

test('native enqueue accepts the current registration version only', async (t) => {
  const ws = workspace(t, { enqueueLimit: 1 });
  const { call } = await ws.start();
  const credential = ws.credentials.a;
  const notify = (registrationVersion) => call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(credential),
    body: notifyBody({ registrationVersion }),
  });

  assert.equal((await register({ call }, credential, versionedRegisterBody())).status, 200);
  assert.equal((await register({ call }, credential, versionedRegisterBody({
    version: 2,
    routingToken: TOKEN_B,
  }))).status, 200);

  const earlier = await notify(1);
  assert.equal(earlier.status, 409);
  assert.deepEqual(earlier.json, { error: 'stale' });
  assert.equal((await notify(0)).status, 400);

  const current = await notify(2);
  assert.equal(current.status, 202);
  assert.deepEqual(current.json, { status: 'queued' });
  assert.deepEqual((await notify(2)).json, { status: 'duplicate' });
});

test('queues typed FCM session kinds and leaves absence as approval', async (t) => {
  const ws = workspace(t, { enqueueLimit: 10 });
  const { call } = await ws.start({ providers: ['fcm'] });
  const credential = ws.credentials.a;
  const installationId = PAIRING_HINT_INSTALLATION;

  const registered = await register({ call }, credential, registerBody({
    installationId,
    provider: Provider.FCM,
    routingToken: `fcm:${'c'.repeat(40)}`,
  }));
  assert.equal(registered.status, 200);
  assert.deepEqual(registered.json, { status: 'registered' });

  const refs = new Map();
  for (const kind of ['finished', 'failed', 'goal_reached']) {
    const ref = sessionRef(kind.length);
    refs.set(kind, ref);
    const body = notifyBody({ installationId, eventRef: ref, kind });
    const queued = await call({
      method: 'POST',
      path: '/v1/notifications',
      headers: authHeaders(credential),
      body,
    });
    assert.equal(queued.status, 202, kind);
    assert.deepEqual(queued.json, { status: 'queued' });
    const duplicate = await call({
      method: 'POST',
      path: '/v1/notifications',
      headers: authHeaders(credential),
      body,
    });
    assert.deepEqual(duplicate.json, { status: 'duplicate' });
  }

  // The legacy body has no kind field and still becomes an approval.
  const approvalRef = eventRef('legacy-approval');
  const approval = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(credential),
    body: notifyBody({ installationId, eventRef: approvalRef }),
  });
  assert.equal(approval.status, 202);

  const leases = await ws.store.claimDeliveries({ limit: 10 });
  assert.equal(leases.length, 4);
  const byRef = new Map(leases.map((lease) => [lease.eventRef, lease]));
  for (const [kind, ref] of refs) {
    assert.equal(byRef.get(ref).kind, kind);
    assert.equal(byRef.get(ref).provider, Provider.FCM);
  }
  assert.equal(byRef.get(approvalRef).kind, DeliveryKind.APPROVAL);
});

test('refuses a typed session for an APNs installation without queueing it', async (t) => {
  const ws = workspace(t, { enqueueLimit: 1 });
  const { call } = await ws.start();
  const credential = ws.credentials.a;
  const installationId = PAIRING_HINT_INSTALLATION;
  await register({ call }, credential, registerBody({ installationId }));

  const refused = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(credential),
    body: notifyBody({ installationId, eventRef: sessionRef(1), kind: 'finished' }),
  });
  assert.equal(refused.status, 422);
  assert.deepEqual(refused.json, { error: 'kind_unavailable' });
  assert.deepEqual(await ws.store.claimDeliveries(), []);

  // The refusal did not consume the host's only enqueue slot.
  const approval = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(credential),
    body: notifyBody({ installationId, eventRef: eventRef('after-session') }),
  });
  assert.equal(approval.status, 202);
  assert.deepEqual(approval.json, { status: 'queued' });
});

test('rejects unknown kinds and non-canonical session values before queueing', async (t) => {
  const ws = workspace(t, { enqueueLimit: 10 });
  const { call } = await ws.start();
  const credential = ws.credentials.a;
  const installationId = PAIRING_HINT_INSTALLATION;
  const body = (overrides) => notifyBody({ installationId, ...overrides });

  const bad = [
    body({ kind: 'approval', eventRef: sessionRef(2) }),
    body({ kind: 'question', eventRef: sessionRef(2) }),
    body({ kind: 5, eventRef: sessionRef(2) }),
    body({ kind: null, eventRef: sessionRef(2) }),
    body({ kind: 'finished', eventRef: eventRef('not-a-session') }),
    body({ kind: 'finished', installationId: INSTALLATION, eventRef: sessionRef(2) }),
  ];
  for (const payload of bad) {
    const answer = await call({
      method: 'POST',
      path: '/v1/notifications',
      headers: authHeaders(credential),
      body: payload,
    });
    assert.equal(answer.status, 400, payload);
    assert.deepEqual(answer.json, { error: 'bad_request' });
  }
  assert.deepEqual(await ws.store.claimDeliveries(), []);
});

test('registers, queues and deduplicates through the loopback handler', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();

  const registered = await register({ call }, ws.credentials.a);
  assert.equal(registered.status, 200);
  assert.deepEqual(registered.json, { status: 'registered' });
  assert.equal(registered.headers['cache-control'], 'no-store');
  assert.equal(registered.headers['content-type'], 'application/json; charset=utf-8');
  assert.equal(Number(registered.headers['content-length']), Buffer.byteLength(registered.text));

  const queued = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody(),
  });
  assert.equal(queued.status, 202);
  assert.deepEqual(queued.json, { status: 'queued' });
  assert.equal(queued.headers['cache-control'], 'no-store');

  const duplicate = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody(),
  });
  assert.equal(duplicate.status, 202);
  assert.deepEqual(duplicate.json, { status: 'duplicate' });

  const leases = await ws.store.claimDeliveries({ limit: 10 });
  assert.equal(leases.length, 1);
  assert.equal(leases[0].hostId, HOST_A);
  assert.equal(leases[0].eventRef, eventRef('event'));
});

test('PUT is idempotent and accepts a rotated provider token', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();

  assert.equal((await register({ call }, ws.credentials.a)).status, 200);
  assert.equal((await register({ call }, ws.credentials.a)).status, 200);
  const rotated = await register(
    { call },
    ws.credentials.a,
    registerBody({ routingToken: TOKEN_B }),
  );
  assert.equal(rotated.status, 200);
  assert.deepEqual(rotated.json, { status: 'registered' });

  const queued = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody(),
  });
  assert.equal(queued.status, 202);
});

test('accepts both providers by default and narrows to an explicit provider set', async (t) => {
  const ws = workspace(t);

  // A standalone handler has no adapter list of its own. Its default keeps
  // both providers accepted, exactly as before the option existed.
  const standalone = await ws.start();
  const both = await register(
    { call: standalone.call },
    ws.credentials.a,
    registerBody({ provider: Provider.FCM }),
  );
  assert.equal(both.status, 200);
  assert.deepEqual(both.json, { status: 'registered' });

  const apnsOnly = await ws.start({ providers: ['apns'] });
  const refused = await register(
    { call: apnsOnly.call },
    ws.credentials.a,
    registerBody({ installationId: 'install-bravo', provider: Provider.FCM }),
  );
  assert.equal(refused.status, 422);
  assert.deepEqual(refused.json, { error: 'provider_unavailable' });

  // The configured provider still registers through the same handler.
  assert.equal(
    (await register({ call: apnsOnly.call }, ws.credentials.a)).status,
    200,
  );
});

test('reports session alert readiness from the configured provider set', async (t) => {
  const ws = workspace(t);
  const read = (instance) => instance.call({
    method: 'GET',
    path: '/v1/capabilities',
    // No content type and no body: this route is a plain authenticated read.
    headers: { authorization: `Bearer ${ws.credentials.a}` },
  });

  // A standalone handler defaults to both providers, so FCM session alerts
  // are available. The answer is exactly the fixed capability object.
  const both = await ws.start();
  const withFcm = await read(both);
  assert.equal(withFcm.status, 200);
  assert.equal(withFcm.text, '{"sessionAlerts":1}');
  assert.deepEqual(withFcm.json, { sessionAlerts: 1 });
  assert.equal(withFcm.headers['cache-control'], 'no-store');
  assert.equal(withFcm.headers['content-type'], 'application/json; charset=utf-8');
  // The response is fixed JSON: no credential, host id or token can fit in it.
  assert.ok(!withFcm.text.includes(ws.credentials.a));
  assert.ok(!withFcm.text.includes('host-alpha'));

  const apnsOnly = await ws.start({ providers: ['apns'] });
  const withoutFcm = await read(apnsOnly);
  assert.equal(withoutFcm.status, 200);
  assert.equal(withoutFcm.text, '{"sessionAlerts":0}');
  assert.deepEqual(withoutFcm.json, { sessionAlerts: 0 });
  assert.equal(withoutFcm.headers['cache-control'], 'no-store');

  // An FCM-only deployment reports the same readiness as one with both.
  const fcmOnly = await ws.start({ providers: ['fcm'] });
  assert.deepEqual((await read(fcmOnly)).json, { sessionAlerts: 1 });
});

test('advertises FCM approval actions separately from session alerts', async (t) => {
  const ws = workspace(t);
  const path = '/v1/capabilities/approval-actions';
  const headers = { authorization: `Bearer ${ws.credentials.a}` };
  const { call } = await ws.start({ providers: ['fcm'] });
  const available = await call({ method: 'GET', path, headers });
  assert.equal(available.status, 200);
  assert.equal(available.text, '{"approvalActions":1}');
  assert.equal(available.headers['cache-control'], 'no-store');
  assert.equal((await call({ method: 'GET', path })).status, 401);
  assert.equal((await call({ method: 'POST', path, headers })).status, 405);
  assert.equal((await call({ method: 'GET', path: `${path}/`, headers })).status, 404);

  const apns = await ws.start({ providers: ['apns'] });
  const unavailable = await apns.call({ method: 'GET', path, headers });
  assert.equal(unavailable.status, 200);
  assert.equal(unavailable.text, '{"approvalActions":0}');
});

test('guards the capability read with auth, the exact path and GET only', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  const authorization = { authorization: `Bearer ${ws.credentials.a}` };

  const unauthenticated = await call({ method: 'GET', path: '/v1/capabilities' });
  assert.equal(unauthenticated.status, 401);
  assert.deepEqual(unauthenticated.json, { error: 'unauthorized' });
  assert.equal(unauthenticated.headers['www-authenticate'], 'Bearer');
  assert.equal(unauthenticated.headers['cache-control'], 'no-store');

  const unknown = await call({
    method: 'GET',
    path: '/v1/capabilities',
    headers: { authorization: `Bearer ${ws.credentials.unknown}` },
  });
  assert.equal(unknown.status, 401);
  assert.deepEqual(unknown.json, { error: 'unauthorized' });

  for (const method of ['POST', 'PUT', 'DELETE']) {
    const answer = await call({ method, path: '/v1/capabilities', headers: authorization });
    assert.equal(answer.status, 405, method);
    assert.deepEqual(answer.json, { error: 'method_not_allowed' });
    assert.equal(answer.headers.allow, 'GET');
    assert.equal(answer.headers['cache-control'], 'no-store');
  }

  for (const path of [
    '/v1/capability',
    '/v1/capabilities/',
    '/v1/capabilities?x=1',
    '/v1/capabilities#fragment',
    '/v1/capabilities%2F',
  ]) {
    const answer = await call({ method: 'GET', path, headers: authorization });
    assert.equal(answer.status, 404, path);
    assert.deepEqual(answer.json, { error: 'not_found' });
  }

  // A non-JSON request content type is not the contract here; the route reads
  // no body, so it neither requires nor refuses one.
  const plain = await call({
    method: 'GET',
    path: '/v1/capabilities',
    headers: { ...authorization, 'content-type': 'text/plain' },
  });
  assert.equal(plain.status, 200);
  assert.deepEqual(plain.json, { sessionAlerts: 1 });
});

test('rejects an expired event and an expiry past the configured bound', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  await register({ call }, ws.credentials.a);

  for (const expiresAt of [NOW, NOW - 1]) {
    const expired = await call({
      method: 'POST',
      path: '/v1/notifications',
      headers: authHeaders(ws.credentials.a),
      body: notifyBody({ eventRef: eventRef('past'), expiresAt }),
    });
    assert.equal(expired.status, 400);
    assert.deepEqual(expired.json, { error: 'expired' });
  }

  const tooFar = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody({ eventRef: eventRef('far'), expiresAt: NOW + 60_001 }),
  });
  assert.equal(tooFar.status, 400);
  assert.deepEqual(tooFar.json, { error: 'expiry_too_far' });

  const atBound = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody({ eventRef: eventRef('edge'), expiresAt: NOW + 60_000 }),
  });
  assert.equal(atBound.status, 202);
});

test('returns the store retry-after when the host window is full', async (t) => {
  const ws = workspace(t, { enqueueLimit: 2, enqueueWindowMs: 1_000 });
  const { call } = await ws.start();
  await register({ call }, ws.credentials.a);

  for (const label of ['one', 'two']) {
    const accepted = await call({
      method: 'POST',
      path: '/v1/notifications',
      headers: authHeaders(ws.credentials.a),
      body: notifyBody({ eventRef: eventRef(label) }),
    });
    assert.equal(accepted.status, 202);
  }

  const limited = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody({ eventRef: eventRef('three') }),
  });
  assert.equal(limited.status, 429);
  assert.deepEqual(limited.json, { error: 'rate_limited' });
  assert.match(limited.headers['retry-after'], /^[1-9][0-9]*$/);
  assert.equal(limited.headers['cache-control'], 'no-store');

  ws.clock.advance(1_000);
  const accepted = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody({ eventRef: eventRef('four'), expiresAt: NOW + 31_000 }),
  });
  assert.equal(accepted.status, 202);
});

test('revocation invalidates queued events and refuses new ones', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  await register({ call }, ws.credentials.a);

  const queued = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody({ eventRef: eventRef('queued') }),
  });
  assert.equal(queued.status, 202);

  const revoked = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.a),
    body: JSON.stringify({ installationId: INSTALLATION }),
  });
  assert.equal(revoked.status, 200);
  assert.deepEqual(revoked.json, { status: 'revoked' });

  assert.deepEqual(await ws.store.claimDeliveries({ limit: 10 }), []);

  const afterRevocation = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody({ eventRef: eventRef('later') }),
  });
  assert.equal(afterRevocation.status, 410);
  assert.deepEqual(afterRevocation.json, { error: 'revoked' });

  const again = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.a),
    body: JSON.stringify({ installationId: INSTALLATION }),
  });
  assert.equal(again.status, 200);
  assert.deepEqual(again.json, { status: 'revoked' });

  const missing = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.a),
    body: JSON.stringify({ installationId: 'install-missing' }),
  });
  assert.equal(missing.status, 200);
  assert.deepEqual(missing.json, { status: 'not_registered' });

  const notifyMissing = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody({ installationId: 'install-missing' }),
  });
  assert.equal(notifyMissing.status, 404);
  assert.deepEqual(notifyMissing.json, { error: 'not_registered' });
});

test('keeps one host from reading or revoking another host binding', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();

  assert.equal((await register({ call }, ws.credentials.a)).status, 200);

  const foreignNotify = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.b),
    body: notifyBody(),
  });
  assert.equal(foreignNotify.status, 404);
  assert.deepEqual(foreignNotify.json, { error: 'not_registered' });

  const foreignRevoke = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.b),
    body: JSON.stringify({ installationId: INSTALLATION }),
  });
  assert.equal(foreignRevoke.status, 200);
  assert.deepEqual(foreignRevoke.json, { status: 'not_registered' });

  const queued = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody({ eventRef: eventRef('alpha') }),
  });
  assert.equal(queued.status, 202);

  assert.equal(
    (
      await call({
        method: 'DELETE',
        headers: authHeaders(ws.credentials.a),
        body: JSON.stringify({ installationId: INSTALLATION }),
      })
    ).status,
    200,
  );

  assert.equal((await register({ call }, ws.credentials.b, registerBody({ routingToken: TOKEN_B }))).status, 200);
  const bravo = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.b),
    body: notifyBody({ eventRef: eventRef('bravo') }),
  });
  assert.equal(bravo.status, 202);

  const alpha = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(ws.credentials.a),
    body: notifyBody({ eventRef: eventRef('alpha2') }),
  });
  assert.equal(alpha.status, 410);

  assert.equal((await ws.store.claimDeliveries({ hostId: HOST_A, limit: 10 })).length, 0);
  const bravoLeases = await ws.store.claimDeliveries({ hostId: HOST_B, limit: 10 });
  assert.equal(bravoLeases.length, 1);
  assert.equal(bravoLeases[0].eventRef, eventRef('bravo'));
});

test('rotates credentials for one host and refuses a removed one', async (t) => {
  const ws = workspace(t);
  const first = await ws.start();

  assert.equal((await register(first, ws.credentials.a)).status, 200);
  assert.equal((await register(first, ws.credentials.aNext)).status, 200);

  const unknown = await register(first, ws.credentials.unknown);
  assert.equal(unknown.status, 401);

  // A new configuration with only the new credential retires the old one.
  const second = await ws.start({
    hosts: [{ hostId: HOST_A, credentials: [ws.credentials.aNext] }],
  });
  assert.equal((await register(second, ws.credentials.a)).status, 401);
  assert.equal((await register(second, ws.credentials.aNext)).status, 200);
});

test('answers every authentication failure the same generic way', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();

  const values = [
    undefined,
    '',
    'Bearer',
    'Basic abc',
    `Bearer ${'A'.repeat(42)}`,
    `Bearer ${ws.credentials.unknown}`,
    `Bearer  ${ws.credentials.a}`,
    `Bearer ${ws.credentials.a} extra`,
  ];

  const answers = [];
  for (const authorization of values) {
    const headers = { 'content-type': CONTENT_TYPE };
    if (authorization !== undefined) headers.authorization = authorization;
    const answer = await call({
      method: 'PUT',
      headers,
      body: registerBody(),
    });
    assert.equal(answer.status, 401);
    assert.deepEqual(answer.json, { error: 'unauthorized' });
    assert.equal(answer.headers['www-authenticate'], 'Bearer');
    assert.equal(answer.headers['cache-control'], 'no-store');
    answers.push(answer.text);
  }

  assert.equal(new Set(answers).size, 1);
  for (const answer of answers) {
    assert.ok(!answer.includes(ws.credentials.a));
    assert.ok(!answer.includes(ws.credentials.unknown));
    assert.ok(!answer.includes(HOST_A));
    assert.ok(!answer.includes(TOKEN_A));
  }
});

test('requires a UTF-8 JSON content type', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  const base = { authorization: `Bearer ${ws.credentials.a}` };

  for (const contentType of [undefined, 'text/plain', 'application/x-www-form-urlencoded', 'application/json; charset=latin1']) {
    const headers = { ...base };
    if (contentType !== undefined) headers['content-type'] = contentType;
    const answer = await call({ method: 'PUT', headers, body: registerBody() });
    assert.equal(answer.status, 415);
    assert.deepEqual(answer.json, { error: 'unsupported_media_type' });
    assert.equal(answer.headers['cache-control'], 'no-store');
  }

  for (const contentType of ['application/json', 'APPLICATION/JSON', 'application/json; charset=UTF-8']) {
    const answer = await call({
      method: 'PUT',
      headers: { ...base, 'content-type': contentType },
      body: registerBody(),
    });
    assert.equal(answer.status, 200);
  }
});

test('refuses a declared body over the limit without reading it', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  const body = 'x'.repeat(257);

  const answer = await call({
    method: 'PUT',
    headers: authHeaders(ws.credentials.a, { 'content-length': '257' }),
    body,
  });
  assert.equal(answer.status, 413);
  assert.deepEqual(answer.json, { error: 'payload_too_large' });
  assert.equal(answer.headers['cache-control'], 'no-store');
});

test('refuses a streamed body over the limit', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();

  const answer = await call({
    method: 'PUT',
    headers: authHeaders(ws.credentials.a),
    chunks: [Buffer.alloc(200, 0x20), Buffer.alloc(200, 0x20)],
  });
  assert.equal(answer.status, 413);
  assert.deepEqual(answer.json, { error: 'payload_too_large' });
});

test('answers 413 at the byte bound without waiting for the client to finish', async (t) => {
  const ws = workspace(t);
  const { port } = await ws.start();
  const { request, response } = startRequest(port, {
    method: 'PUT',
    headers: authHeaders(ws.credentials.a),
  });

  // No Content-Length, so this is chunked. Two chunks cross the 256-byte
  // bound with the request still open; awaiting the response would hang if
  // the handler waited for `end`.
  request.write(Buffer.alloc(200, 0x20));
  request.write(Buffer.alloc(100, 0x20));
  assert.equal(request.writableEnded, false);

  const answer = await response;
  assert.equal(answer.status, 413);
  assert.deepEqual(answer.json, { error: 'payload_too_large' });
  assert.equal(answer.headers['cache-control'], 'no-store');
  assert.equal(request.writableEnded, false);

  request.destroy();
});

test('a client that aborts mid-body leaves the server serving', async (t) => {
  const ws = workspace(t);
  const { call, port } = await ws.start();

  const { request, response } = startRequest(port, {
    method: 'PUT',
    headers: authHeaders(ws.credentials.a),
  });
  // The abort path is not a response; keep the rejection from going unhandled.
  response.catch(() => {});
  request.write(Buffer.alloc(100, 0x20));
  await new Promise((resolve) => setTimeout(resolve, 20));
  request.destroy();
  await new Promise((resolve) => setTimeout(resolve, 20));

  // Node emits `aborted` and then `error` on the request for this. A removed
  // `error` listener would throw out of the request's emitter; the next
  // request proves the handler's listener stayed attached.
  const answer = await register({ call }, ws.credentials.a);
  assert.equal(answer.status, 200);
  assert.deepEqual(answer.json, { status: 'registered' });
});

test('handles aborted followed by error on the same request', async (t) => {
  const ws = workspace(t);
  const handler = createHostApi({
    store: ws.store,
    hosts: [{ hostId: HOST_A, credentials: [ws.credentials.a] }],
    now: () => NOW,
  });

  // Node does not emit the second, real error on every version, so this
  // deterministic request proves the listener bookkeeping: once the abort
  // settles the read, a later error must still have a listener.
  const request = new EventEmitter();
  request.url = '/v1/registrations';
  request.method = 'PUT';
  request.headers = {
    authorization: `Bearer ${ws.credentials.a}`,
    'content-type': CONTENT_TYPE,
  };
  request.resume = () => {};
  let destroyed = false;
  const response = {
    headersSent: false,
    setHeader() {},
    end() {},
    destroy() {
      destroyed = true;
    },
  };

  const handled = handler(request, response);
  request.emit('aborted');
  request.emit('error', new Error('socket reset'));
  await handled;

  assert.equal(destroyed, true);
});

test('accepts a chunked JSON body within the limit', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();

  const answer = await call({
    method: 'PUT',
    headers: authHeaders(ws.credentials.a),
    chunks: [Buffer.from(registerBody())],
  });
  assert.equal(answer.status, 200);
  assert.deepEqual(answer.json, { status: 'registered' });
});

test('refuses malformed, non-object, duplicate-key and unknown-field bodies', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  await register({ call }, ws.credentials.a);

  // Whitespace anywhere a JSON token allows it still parses, and the
  // duplicate-key scan must not mistake it for a second key.
  const spaced = await call({
    method: 'PUT',
    headers: authHeaders(ws.credentials.a),
    body: `{ "installationId" : "${INSTALLATION}" , "provider" : "apns" , "routingToken" : "${TOKEN_A}" }`,
  });
  assert.equal(spaced.status, 200);

  const badBodies = [
    '',
    'not json',
    '[]',
    'null',
    '"text"',
    '{"installationId":"a"',
    Buffer.from([0x7b, 0xff, 0x7d]),
    '{"installationId":"a","installationId":"b"}',
    '{"installationId":"a","installation\\u0049d":"b"}',
    '{"installationId":"a","provider":"apns","routingToken":"x","routingToken":"y"}',
    '{"hostId":"host-alpha"}',
  ];

  for (const body of badBodies) {
    const answer = await call({
      method: 'PUT',
      headers: authHeaders(ws.credentials.a),
      body,
    });
    assert.equal(answer.status, 400, `body ${String(body)}`);
    assert.deepEqual(answer.json, { error: 'bad_request' });
  }

  for (const body of [
    JSON.stringify({ installationId: INSTALLATION, hostId: HOST_A }),
    JSON.stringify({ installationId: 5 }),
    JSON.stringify({ installationId: {}, provider: Provider.APNS, routingToken: TOKEN_A }),
    JSON.stringify({ installationId: INSTALLATION, provider: 1, routingToken: TOKEN_A }),
    JSON.stringify({ installationId: INSTALLATION, provider: Provider.APNS, routingToken: {} }),
  ]) {
    const answer = await call({ method: 'PUT', headers: authHeaders(ws.credentials.a), body });
    assert.equal(answer.status, 400);
  }

  for (const body of [
    JSON.stringify({ installationId: INSTALLATION, hostId: HOST_A }),
    JSON.stringify({ installationId: [] }),
  ]) {
    const answer = await call({ method: 'DELETE', headers: authHeaders(ws.credentials.a), body });
    assert.equal(answer.status, 400);
  }

  for (const body of [
    JSON.stringify({ installationId: INSTALLATION, eventRef: eventRef('x'), expiresAt: NOW + 1_000, hostId: HOST_A }),
    notifyBody({ pairingHint: PAIRING_HINT }),
    notifyBody({ pairing_hint: PAIRING_HINT }),
    JSON.stringify({ installationId: INSTALLATION, eventRef: eventRef('x'), expiresAt: '1000' }),
    JSON.stringify({ installationId: INSTALLATION, eventRef: eventRef('x'), expiresAt: 1.5 }),
    JSON.stringify({ installationId: INSTALLATION, eventRef: 7, expiresAt: NOW + 1_000 }),
    JSON.stringify({ installationId: INSTALLATION, eventRef: 'short', expiresAt: NOW + 1_000 }),
  ]) {
    const answer = await call({ method: 'POST', path: '/v1/notifications', headers: authHeaders(ws.credentials.a), body });
    assert.equal(answer.status, 400);
  }
});

test('refuses unknown paths, queries and methods without reading the body', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();

  const wrongMethods = [
    { method: 'GET', path: '/v1/registrations', allow: 'PUT, DELETE' },
    { method: 'POST', path: '/v1/registrations', allow: 'PUT, DELETE' },
    { method: 'GET', path: '/v1/notifications', allow: 'POST' },
    { method: 'PUT', path: '/v1/notifications', allow: 'POST' },
  ];
  for (const { method, path, allow } of wrongMethods) {
    const answer = await call({ method, path, headers: authHeaders(ws.credentials.a) });
    assert.equal(answer.status, 405);
    assert.deepEqual(answer.json, { error: 'method_not_allowed' });
    assert.equal(answer.headers.allow, allow);
    assert.equal(answer.headers['cache-control'], 'no-store');
  }

  for (const path of ['/v1/other', '/v1', '/', '/v1/notifications?x=1', '/v1/registrations/']) {
    const answer = await call({ method: 'GET', path, headers: authHeaders(ws.credentials.a) });
    assert.equal(answer.status, 404, path);
    assert.deepEqual(answer.json, { error: 'not_found' });
  }
});

test('returns a sanitized 503 when the store fails', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  await register({ call }, ws.credentials.a);
  await ws.store.close();

  const answers = [
    await call({ method: 'PUT', headers: authHeaders(ws.credentials.a), body: registerBody() }),
    await call({
      method: 'POST',
      path: '/v1/notifications',
      headers: authHeaders(ws.credentials.a),
      body: notifyBody({ eventRef: eventRef('closed') }),
    }),
    await call({
      method: 'DELETE',
      headers: authHeaders(ws.credentials.a),
      body: JSON.stringify({ installationId: INSTALLATION }),
    }),
  ];

  for (const answer of answers) {
    assert.equal(answer.status, 503);
    assert.deepEqual(answer.json, { error: 'store_unavailable' });
    assert.equal(answer.headers['cache-control'], 'no-store');
    assert.ok(!answer.text.includes('relay.sqlite'));
    assert.ok(!answer.text.includes('relay store'));
  }
});

test('never puts a credential, provider token or host id in a response', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  const secretInstallation = 'install-secret-identifier';

  const answers = [
    await register({ call }, ws.credentials.a, registerBody({ installationId: secretInstallation })),
    await call({
      method: 'POST',
      path: '/v1/notifications',
      headers: authHeaders(ws.credentials.a),
      body: notifyBody({ installationId: secretInstallation, eventRef: eventRef('ok') }),
    }),
    await call({ method: 'GET', path: '/v1/registrations', headers: authHeaders(ws.credentials.a) }),
    await call({ method: 'PUT', headers: { authorization: `Bearer ${ws.credentials.unknown}`, 'content-type': CONTENT_TYPE }, body: registerBody() }),
    await call({ method: 'PUT', headers: { 'content-type': CONTENT_TYPE }, body: registerBody() }),
    await call({ method: 'PUT', headers: authHeaders(ws.credentials.a), body: '{' }),
    await call({ method: 'DELETE', headers: authHeaders(ws.credentials.a), body: JSON.stringify({ installationId: secretInstallation }) }),
  ];

  for (const answer of answers) {
    for (const forbidden of [
      ws.credentials.a,
      ws.credentials.unknown,
      TOKEN_A,
      HOST_A,
      secretInstallation,
      eventRef('ok'),
    ]) {
      assert.ok(!answer.text.includes(forbidden), `response leaked ${forbidden}`);
    }
    assert.equal(answer.headers['cache-control'], 'no-store');
    assert.ok(Buffer.byteLength(answer.text) < 128);
  }
});

test('validates handler configuration before serving', () => {
  const store = {
    registerInstallation() {},
    revokeInstallation() {},
    enqueueDelivery() {},
  };
  const hosts = [{ hostId: HOST_A, credentials: [generateHostCredential()] }];

  assert.ok(DEFAULT_MAX_BODY_BYTES > 0);
  assert.ok(DEFAULT_MAX_BODY_BYTES <= MAX_BODY_BYTES_CEILING);
  assert.ok(DEFAULT_MAX_NOTIFICATION_LIFETIME_MS > 0);

  assert.throws(() => createHostApi({ hosts }), { name: 'InvalidInputError' });
  assert.throws(() => createHostApi({ store }), { name: 'InvalidInputError' });
  assert.throws(
    () => createHostApi({ store, hosts, maxBodyBytes: MAX_BODY_BYTES_CEILING + 1 }),
    { name: 'InvalidInputError' },
  );
  assert.throws(
    () => createHostApi({ store, hosts, maxBodyBytes: 0 }),
    { name: 'InvalidInputError' },
  );
  assert.throws(
    () => createHostApi({ store, hosts, maxNotificationLifetimeMs: 0 }),
    { name: 'InvalidInputError' },
  );
  assert.throws(
    () => createHostApi({ store, hosts, maxNotificationLifetimeMs: 1.5 }),
    { name: 'InvalidInputError' },
  );
  assert.throws(
    () => createHostApi({ store, hosts, now: 1 }),
    { name: 'InvalidInputError' },
  );
  for (const providers of [null, 'apns', [], ['apns', 'gcm']]) {
    assert.throws(
      () => createHostApi({ store, hosts, providers }),
      { name: 'InvalidInputError' },
    );
  }
  assert.throws(
    () => createHostApi({ store, hosts: [] }),
    { name: 'InvalidInputError' },
  );
});

test('versioned registration echoes the version and rejects reordering', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();

  const registered = await register(
    { call },
    ws.credentials.a,
    versionedRegisterBody(),
  );
  assert.equal(registered.status, 200);
  assert.deepEqual(registered.json, { status: 'registered', version: 1 });

  // The exact repeat is the same operation and the same answer.
  const repeated = await register(
    { call },
    ws.credentials.a,
    versionedRegisterBody(),
  );
  assert.equal(repeated.status, 200);
  assert.deepEqual(repeated.json, { status: 'registered', version: 1 });

  const revoked = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.a),
    body: versionedRevokeBody(),
  });
  assert.equal(revoked.status, 200);
  assert.deepEqual(revoked.json, { status: 'revoked', version: 2 });

  // Older, same-version and newer registers are all lost to the final
  // revoked fence and share one fixed answer.
  for (const version of [1, 2, 3]) {
    const stale = await register(
      { call },
      ws.credentials.a,
      versionedRegisterBody({ version }),
    );
    assert.equal(stale.status, 409, `register ${version} after revoke 2`);
    assert.deepEqual(stale.json, { error: 'stale' });
  }

  const olderRevoke = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.a),
    body: versionedRevokeBody({ version: 1 }),
  });
  assert.equal(olderRevoke.status, 409);
  assert.deepEqual(olderRevoke.json, { error: 'stale' });

  const unversioned = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.a),
    body: JSON.stringify({ installationId: INSTALLATION }),
  });
  assert.equal(unversioned.status, 409);
  assert.deepEqual(unversioned.json, { error: 'stale' });

  const repeatRevoke = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.a),
    body: versionedRevokeBody(),
  });
  assert.equal(repeatRevoke.status, 200);
  assert.deepEqual(repeatRevoke.json, { status: 'revoked', version: 2 });

  for (const answer of [registered, repeated, revoked, repeatRevoke]) {
    assert.ok(!answer.text.includes(TOKEN_A));
    assert.ok(!answer.text.includes(HOST_A));
    assert.ok(!answer.text.includes(INSTALLATION));
  }
});

test('records approval actions only for a canonical versioned FCM registration', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  const credential = ws.credentials.a;
  const fcmToken = `fcm:${'c'.repeat(40)}`;
  const body = (overrides = {}) =>
    versionedRegisterBody({
      installationId: PAIRING_HINT_INSTALLATION,
      provider: Provider.FCM,
      routingToken: fcmToken,
      approvalActions: true,
      ...overrides,
    });

  // The capability needs the ordering envelope, FCM and a canonical id.
  for (const request of [
    registerBody({
      installationId: PAIRING_HINT_INSTALLATION,
      provider: Provider.FCM,
      routingToken: fcmToken,
      approvalActions: true,
    }),
    body({ provider: Provider.APNS }),
    versionedRegisterBody({
      provider: Provider.FCM,
      routingToken: fcmToken,
      approvalActions: true,
    }),
    body({ approvalActions: 'true' }),
  ]) {
    const refused = await register({ call }, credential, request);
    assert.equal(refused.status, 400, request);
    assert.deepEqual(refused.json, { error: 'bad_request' });
  }

  const registered = await register({ call }, credential, body());
  assert.equal(registered.status, 200);
  // The capability is stored, never echoed, and adds no field to the wire.
  assert.deepEqual(registered.json, { status: 'registered', version: 1 });
  assert.ok(!registered.text.includes(PAIRING_HINT_INSTALLATION));
  assert.ok(!registered.text.includes(fcmToken));

  // Omitted is false, so the same version without the capability is a
  // different operation and shares the fixed stale answer.
  const downgraded = await register(
    { call },
    credential,
    body({ approvalActions: false }),
  );
  assert.equal(downgraded.status, 409);
  assert.deepEqual(downgraded.json, { error: 'stale' });
  const omitted = await register(
    { call },
    credential,
    body({ approvalActions: undefined }),
  );
  assert.equal(omitted.status, 409);
  assert.deepEqual(omitted.json, { error: 'stale' });

  // A newer version may change the capability; the success body is unchanged.
  const legacy = await register(
    { call },
    credential,
    body({ version: 2, approvalActions: false }),
  );
  assert.equal(legacy.status, 200);
  assert.deepEqual(legacy.json, { status: 'registered', version: 2 });

  // The downgrade invalidated the old generation: its version is stale even
  // though its installation row is still active.
  const stale = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(credential),
    body: notifyBody({
      installationId: PAIRING_HINT_INSTALLATION,
      registrationVersion: 1,
    }),
  });
  assert.equal(stale.status, 409);
  assert.deepEqual(stale.json, { error: 'stale' });
  const queued = await call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(credential),
    body: notifyBody({
      installationId: PAIRING_HINT_INSTALLATION,
      registrationVersion: 2,
    }),
  });
  assert.equal(queued.status, 202);
  assert.deepEqual(queued.json, { status: 'queued' });
});

test('dispatches actions only when an approval and its live registration both opt in', async (t) => {
  const ws = workspace(t);
  const api = await ws.start();
  const credential = ws.credentials.a;
  const binding = {
    installationId: PAIRING_HINT_INSTALLATION,
    provider: Provider.FCM,
    routingToken: `fcm:${'a'.repeat(40)}`,
  };
  const response = { status: 200, headers: {}, bodyText: '{}' };
  const transport = scriptedTransport([response, response, response, response]);
  const fcm = new FcmPushAdapter({
    projectId: 'ox-push-12345',
    targetField: 'fid',
    accessTokenProvider: async () => 'fixture-token',
    transport,
    now: () => NOW,
  });
  let beforeLeaseCheck;
  const store = {
    claimDeliveries: (request) => ws.store.claimDeliveries(request),
    async validateLease(request) {
      await beforeLeaseCheck?.();
      return ws.store.validateLease(request);
    },
    completeDelivery: (request) => ws.store.completeDelivery(request),
    failDelivery: (request) => ws.store.failDelivery(request),
  };
  const dispatcher = new PushDispatcher({ store, adapters: { fcm } });
  const notify = (fields) => api.call({
    method: 'POST',
    path: '/v1/notifications',
    headers: authHeaders(credential),
    body: notifyBody({ installationId: binding.installationId, ...fields }),
  });

  for (const [version, capability] of [[1, false], [2, true]]) {
    const registered = await register(api, credential, versionedRegisterBody({
      ...binding, version, approvalActions: capability,
    }));
    assert.equal(registered.status, 200);
    const approvalRef = Buffer.alloc(32, version).toString('base64url');
    const queued = await notify({ eventRef: approvalRef, registrationVersion: version, approvalActions: true });
    assert.equal(queued.status, 202);
    assert.equal((await dispatcher.dispatchBatch({ limit: 1 })).delivered, 1);
    const message = JSON.parse(transport.calls.at(-1).body).message;
    assert.deepEqual(message.data, {
      approval_ref: approvalRef,
      pairing_hint: PAIRING_HINT,
      ...(capability ? { ox_format: 'ox_approval_actions_v1' } : {}),
    });
    assert.equal(Object.hasOwn(message, 'notification'), !capability);
  }

  const tray = await notify({ registrationVersion: 2 });
  assert.equal(tray.status, 202);
  assert.equal((await dispatcher.dispatchBatch({ limit: 1 })).delivered, 1);
  assert.ok(JSON.parse(transport.calls.at(-1).body).message.notification);
  const mixed = await notify({
    eventRef: sessionRef(4), kind: 'finished', registrationVersion: 2, approvalActions: true,
  });
  assert.deepEqual(mixed.json, { error: 'bad_request' });

  const oldRef = Buffer.alloc(32, 3).toString('base64url');
  assert.equal((await notify({
    eventRef: oldRef, registrationVersion: 2, approvalActions: true,
  })).status, 202);
  beforeLeaseCheck = async () => {
    const downgraded = await register(api, credential, versionedRegisterBody({
      ...binding, version: 3, approvalActions: false,
    }));
    assert.equal(downgraded.status, 200);
  };
  const discarded = await dispatcher.dispatchBatch({ limit: 1 });
  beforeLeaseCheck = undefined;
  assert.equal(discarded.claimed, 1);
  assert.equal(discarded.staleLeases, 1);
  assert.equal(discarded.sent, 0);
  assert.equal(transport.calls.length, 3);

  const freshRef = Buffer.alloc(32, 4).toString('base64url');
  assert.equal((await notify({
    eventRef: freshRef, registrationVersion: 3, approvalActions: true,
  })).status, 202);
  assert.equal((await dispatcher.dispatchBatch({ limit: 1 })).delivered, 1);
  const freshMessage = JSON.parse(transport.calls.at(-1).body).message;
  assert.deepEqual(freshMessage.data, { approval_ref: freshRef, pairing_hint: PAIRING_HINT });
  assert.ok(freshMessage.notification);
});

test('versioned revoke of a missing installation records a tombstone', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  const missing = 'install-never-registered';

  const revoked = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.a),
    body: versionedRevokeBody({ installationId: missing, version: 5 }),
  });
  assert.equal(revoked.status, 200);
  assert.deepEqual(revoked.json, { status: 'revoked', version: 5 });

  const unversioned = await register(
    { call },
    ws.credentials.a,
    registerBody({ installationId: missing }),
  );
  assert.equal(unversioned.status, 409);
  assert.deepEqual(unversioned.json, { error: 'stale' });

  for (const version of [4, 5, 6]) {
    const stale = await register(
      { call },
      ws.credentials.a,
      versionedRegisterBody({ installationId: missing, version }),
    );
    assert.equal(stale.status, 409);
    assert.deepEqual(stale.json, { error: 'stale' });
  }

  const again = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.a),
    body: versionedRevokeBody({ installationId: missing, version: 5 }),
  });
  assert.equal(again.status, 200);
  assert.deepEqual(again.json, { status: 'revoked', version: 5 });
  assert.ok(!again.text.includes(missing));
});

test('refuses a partial or out-of-range version envelope', async (t) => {
  const ws = workspace(t);
  const { call } = await ws.start();
  const put = (body) =>
    call({ method: 'PUT', headers: authHeaders(ws.credentials.a), body });
  const del = (body) =>
    call({ method: 'DELETE', headers: authHeaders(ws.credentials.a), body });

  for (const body of [
    JSON.stringify({
      installationId: INSTALLATION,
      provider: Provider.APNS,
      routingToken: TOKEN_A,
      version: 1,
    }),
    JSON.stringify({
      installationId: INSTALLATION,
      provider: Provider.APNS,
      routingToken: TOKEN_A,
      operationExpiresAt: NOW + 1_000,
    }),
    JSON.stringify({ installationId: INSTALLATION, version: 1 }),
    JSON.stringify({
      installationId: INSTALLATION,
      operationExpiresAt: NOW + 1_000,
    }),
  ]) {
    const answer = await (body.includes('routingToken') ? put(body) : del(body));
    assert.equal(answer.status, 400);
    assert.deepEqual(answer.json, { error: 'bad_request' });
  }

  for (const body of [
    versionedRegisterBody({ version: 0 }),
    versionedRegisterBody({ version: -1 }),
    versionedRegisterBody({ version: 1.5 }),
    versionedRegisterBody({ version: '1' }),
    versionedRegisterBody({ operationExpiresAt: 'now' }),
    versionedRegisterBody({ operationExpiresAt: 1.5 }),
    versionedRegisterBody({
      operationExpiresAt: NOW + MAX_OPERATION_LIFETIME_MS + 1,
    }),
  ]) {
    const answer = await put(body);
    assert.equal(answer.status, 400, body);
    assert.deepEqual(answer.json, { error: 'bad_request' });
  }

  // The freshness check belongs to the store clock, so a request that is
  // still four bytes short of valid is an ordering loss rather than a shape
  // error.
  const late = await put(versionedRegisterBody({ operationExpiresAt: NOW }));
  assert.equal(late.status, 409);
  assert.deepEqual(late.json, { error: 'stale' });

  await ws.clock.advance(MAX_OPERATION_LIFETIME_MS);
  const atBound = await put(
    versionedRegisterBody({
      operationExpiresAt: NOW + 2 * MAX_OPERATION_LIFETIME_MS,
    }),
  );
  assert.equal(atBound.status, 200);
  assert.deepEqual(atBound.json, { status: 'registered', version: 1 });
});

test('fence capacity for active fences has no Retry-After', async (t) => {
  const ws = workspace(t, { maxFencesPerHost: 1 });
  const { call } = await ws.start();

  const first = await register(
    { call },
    ws.credentials.a,
    versionedRegisterBody({
      installationId: 'install-one',
      operationExpiresAt: NOW + MAX_OPERATION_LIFETIME_MS,
    }),
  );
  assert.equal(first.status, 200);

  const full = await register(
    { call },
    ws.credentials.a,
    versionedRegisterBody({
      installationId: 'install-two',
      operationExpiresAt: NOW + MAX_OPERATION_LIFETIME_MS,
    }),
  );
  assert.equal(full.status, 429);
  assert.deepEqual(full.json, { error: 'fence_capacity' });
  assert.equal(full.headers['retry-after'], undefined);
  assert.equal(full.headers['cache-control'], 'no-store');

  // Active register fences are kept indefinitely, so time does not free the
  // cap and the answer must not claim that it will.
  ws.clock.advance(10 * MAX_OPERATION_LIFETIME_MS);
  const stillFull = await register(
    { call },
    ws.credentials.a,
    versionedRegisterBody({
      installationId: 'install-two',
      operationExpiresAt: NOW + 11 * MAX_OPERATION_LIFETIME_MS,
    }),
  );
  assert.equal(stillFull.status, 429);
  assert.deepEqual(stillFull.json, { error: 'fence_capacity' });
  assert.equal(stillFull.headers['retry-after'], undefined);
});

test('fence capacity from an aging revoke fence has a Retry-After', async (t) => {
  const ws = workspace(t, { maxFencesPerHost: 1 });
  const { call } = await ws.start();

  const first = await register(
    { call },
    ws.credentials.a,
    versionedRegisterBody({
      installationId: 'install-one',
      operationExpiresAt: NOW + MAX_OPERATION_LIFETIME_MS,
    }),
  );
  assert.equal(first.status, 200);

  const revoked = await call({
    method: 'DELETE',
    headers: authHeaders(ws.credentials.a),
    body: versionedRevokeBody({
      installationId: 'install-one',
      operationExpiresAt: NOW + MAX_OPERATION_LIFETIME_MS,
    }),
  });
  assert.equal(revoked.status, 200);

  const full = await register(
    { call },
    ws.credentials.a,
    versionedRegisterBody({
      installationId: 'install-two',
      operationExpiresAt: NOW + MAX_OPERATION_LIFETIME_MS,
    }),
  );
  assert.equal(full.status, 429);
  assert.deepEqual(full.json, { error: 'fence_capacity' });
  assert.match(full.headers['retry-after'], /^[1-9][0-9]*$/);

  ws.clock.advance(MAX_OPERATION_LIFETIME_MS);
  const after = await register(
    { call },
    ws.credentials.a,
    versionedRegisterBody({
      installationId: 'install-two',
      operationExpiresAt: NOW + 2 * MAX_OPERATION_LIFETIME_MS,
    }),
  );
  assert.equal(after.status, 200);
  assert.deepEqual(after.json, { status: 'registered', version: 1 });

  // The pruned revoke fence is replaced by the ordered revoked row, so the
  // known binding stays final without a stored token or a retained fence.
  const reopened = await register(
    { call },
    ws.credentials.a,
    versionedRegisterBody({
      installationId: 'install-one',
      version: 3,
      operationExpiresAt: NOW + 2 * MAX_OPERATION_LIFETIME_MS,
    }),
  );
  assert.equal(reopened.status, 409);
  assert.deepEqual(reopened.json, { error: 'stale' });
});
