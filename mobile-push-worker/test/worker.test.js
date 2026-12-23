import assert from 'node:assert/strict';
import { generateKeyPairSync, verify } from 'node:crypto';
import { test } from 'node:test';

import {
  buildActivityEndPayload,
  buildActivityUpdatePayload,
  buildApnsPayload,
  COPY,
  NOTIFICATION_BODY,
  NOTIFICATION_TITLE,
  handle,
  signProviderToken,
} from '../src/worker.js';

const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
const KEY_PEM = privateKey.export({ type: 'pkcs8', format: 'pem' });
const NOW = 1_800_000_000_000;
const TOKEN = 'ab'.repeat(32);
const EVENT_REF = 'A'.repeat(43);
const MARKED_REF = `s1_${EVENT_REF}`;
const HINT = 'AotRyyBJqaA9SJpj5QmKEth9c6Q0fAgK1whvlSmTBmQ';

function fakeKv() {
  const values = new Map();
  return {
    values,
    async get(key, type) {
      const value = values.get(key);
      return value === undefined ? null : type === 'json' ? JSON.parse(value) : value;
    },
    async put(key, value) {
      values.set(key, value);
    },
    async delete(key) {
      values.delete(key);
    },
  };
}

// Each test gets its own key id, so the isolate's in-memory token of one test
// is never the token of another.
let nextKey = 0;
function env(extra = {}) {
  nextKey += 1;
  return {
    APNS_KEY_P8: KEY_PEM,
    APNS_KEY_ID: `KEY${String(nextKey).padStart(7, '0')}`,
    APNS_TEAM_ID: 'TEAM123456',
    APNS_TOPIC: 'dev.ox.mobile',
    TOKENS: fakeKv(),
    ...extra,
  };
}

function alert(extra = {}) {
  return { provider: 'apns', routingToken: TOKEN, eventRef: EVENT_REF, expiresAt: NOW + 120_000, ...extra };
}

function post(body, path = '/v2/push') {
  return new Request(`https://push.example${path}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: typeof body === 'string' ? body : JSON.stringify(body),
  });
}

function endBody(extra = {}) {
  return { routingToken: TOKEN, expiresAt: NOW + 60_000, ...extra };
}

function updateBody(extra = {}) {
  return {
    routingToken: TOKEN,
    expiresAt: NOW + 60_000,
    phase: 'running',
    startedAt: NOW / 1000 - 60,
    ...extra,
  };
}

function apns(status = 200, body = '') {
  const calls = [];
  const fetch = async (url, init) => {
    calls.push({ url, init });
    return new Response(status === 200 ? null : body, { status });
  };
  return { calls, fetch };
}

async function run(request, environment, provider, now = NOW) {
  const response = await handle(request, environment, { fetch: provider.fetch, now: () => now });
  return { status: response.status, body: await response.json() };
}

test('a valid alert is signed and forwarded with the fixed copy', async () => {
  const provider = apns();
  const environment = env();
  const result = await run(post(alert({ pairingHint: HINT })), environment, provider);
  assert.deepEqual(result, { status: 200, body: { status: 'delivered' } });

  assert.equal(provider.calls.length, 1);
  const { url, init } = provider.calls[0];
  assert.equal(url, `https://api.push.apple.com/3/device/${TOKEN}`);
  assert.equal(init.method, 'POST');
  assert.equal(init.redirect, 'manual');
  assert.equal(init.headers['apns-topic'], 'dev.ox.mobile');
  assert.equal(init.headers['apns-push-type'], 'alert');
  assert.equal(init.headers['apns-priority'], '10');
  assert.equal(init.headers['apns-expiration'], String((NOW + 120_000) / 1000));
  assert.equal(init.headers['apns-collapse-id'], EVENT_REF);
  assert.deepEqual(JSON.parse(init.body), {
    aps: { alert: { title: NOTIFICATION_TITLE, body: NOTIFICATION_BODY }, sound: 'default' },
    ox: { approval_ref: EVENT_REF, pairing_hint: HINT },
  });

  const [head, claims, signature] = init.headers.authorization.replace(/^bearer /, '').split('.');
  assert.deepEqual(JSON.parse(Buffer.from(head, 'base64url')), { alg: 'ES256', kid: environment.APNS_KEY_ID });
  assert.deepEqual(JSON.parse(Buffer.from(claims, 'base64url')), { iss: 'TEAM123456', iat: NOW / 1000 });
  assert.ok(
    verify(
      'sha256',
      Buffer.from(`${head}.${claims}`),
      { key: publicKey, dsaEncoding: 'ieee-p1363' },
      Buffer.from(signature, 'base64url'),
    ),
  );
});

test('the pairing hint is optional and a long reference sends no collapse id', async () => {
  const provider = apns();
  const longRef = 'B'.repeat(65);
  await run(post(alert({ eventRef: longRef })), env(), provider);
  const { init } = provider.calls[0];
  assert.equal('apns-collapse-id' in init.headers, false);
  assert.deepEqual(JSON.parse(init.body).ox, { approval_ref: longRef });
});

test('approvalActions adds only the fixed category to a canonical approval', async () => {
  // Both the omitted kind and the explicit approval kind are approvals.
  for (const kind of [undefined, 'approval']) {
    const provider = apns();
    const result = await run(post(alert({ kind, pairingHint: HINT, approvalActions: true })), env(), provider);
    assert.deepEqual(result, { status: 200, body: { status: 'delivered' } }, kind);

    const { init } = provider.calls[0];
    assert.equal(init.headers['apns-collapse-id'], EVENT_REF, kind);
    // The copy, the reference and the hint are unchanged; category is the
    // only addition, and it is the one fixed id.
    assert.deepEqual(JSON.parse(init.body), {
      aps: { alert: { title: COPY.approval.title, body: COPY.approval.body }, sound: 'default', category: 'OX_APPROVAL_ACTIONS' },
      ox: { approval_ref: EVENT_REF, pairing_hint: HINT },
    }, kind);
  }
  assert.equal(buildApnsPayload(EVENT_REF, undefined, 'approval', true).aps.category, undefined);
});

test('an absent or false approvalActions keeps the payload byte-for-byte', async () => {
  const absent = apns();
  await run(post(alert({ pairingHint: HINT })), env(), absent);
  const explicit = apns();
  await run(post(alert({ pairingHint: HINT, approvalActions: false })), env(), explicit);
  const question = apns();
  await run(post(alert({ kind: 'question', pairingHint: HINT, approvalActions: false })), env(), question);
  const questionAbsent = apns();
  await run(post(alert({ kind: 'question', pairingHint: HINT })), env(), questionAbsent);

  assert.equal(explicit.calls[0].init.body, absent.calls[0].init.body);
  assert.equal(question.calls[0].init.body, questionAbsent.calls[0].init.body);
  assert.equal('category' in JSON.parse(absent.calls[0].init.body).aps, false);
  assert.equal(absent.calls[0].init.body.includes('OX_APPROVAL_ACTIONS'), false);
  assert.equal(question.calls[0].init.body.includes('OX_APPROVAL_ACTIONS'), false);
});

test('approvalActions true is refused outside an approval or without canonical fields', async () => {
  const bad = [
    // Only an approval (explicit or defaulted) may ask for action buttons.
    alert({ kind: 'question', pairingHint: HINT, approvalActions: true }),
    alert({ kind: 'finished', pairingHint: HINT, approvalActions: true }),
    alert({ kind: 'goal_reached', pairingHint: HINT, approvalActions: true }),
    alert({ kind: 'failed', pairingHint: HINT, approvalActions: true }),
    // The hint is required, and it must be the existing canonical form.
    alert({ approvalActions: true }),
    alert({ approvalActions: true, pairingHint: 'x' }),
    alert({ approvalActions: true, pairingHint: HINT.slice(0, 42) }),
    alert({ approvalActions: true, pairingHint: `${HINT.slice(0, -1)}R` }),
    alert({ approvalActions: true, pairingHint: `${HINT}=` }),
    // The reference must be exactly one canonical 43-character base64url.
    alert({ approvalActions: true, pairingHint: HINT, eventRef: 'A'.repeat(42) }),
    alert({ approvalActions: true, pairingHint: HINT, eventRef: 'A'.repeat(44) }),
    alert({ approvalActions: true, pairingHint: HINT, eventRef: `${'A'.repeat(42)}B` }),
    alert({ approvalActions: true, pairingHint: HINT, eventRef: `${EVENT_REF}=` }),
    alert({ approvalActions: true, pairingHint: HINT, eventRef: MARKED_REF }),
    // Only the boolean is accepted; content and categories are not fields.
    alert({ approvalActions: 'true' }),
    alert({ approvalActions: 1 }),
    alert({ approvalActions: null }),
    alert({ approvalActions: [] }),
    alert({ approvalActions: {} }),
    alert({ approvalActions: true, pairingHint: HINT, category: 'CUSTOM' }),
    alert({ approvalActions: true, pairingHint: HINT, title: 'caller text' }),
    alert({ category: 'OX_APPROVAL_ACTIONS' }),
  ];
  for (const body of bad) {
    const provider = apns();
    const result = await run(post(body), env(), provider);
    assert.deepEqual(result, { status: 400, body: { status: 'invalid_request' } }, JSON.stringify(body));
    assert.equal(provider.calls.length, 0, JSON.stringify(body));
  }
});

test('an invalid approvalActions combination is refused before config and auth', async () => {
  const provider = apns();
  // A configured env would still send; a keyless one answers not_configured.
  // Either way the shape is rejected first, so neither path runs.
  const result = await run(
    post(alert({ kind: 'question', pairingHint: HINT, approvalActions: true })),
    env({ APNS_KEY_P8: undefined }),
    provider,
  );
  assert.deepEqual(result, { status: 400, body: { status: 'invalid_request' } });
  assert.equal(provider.calls.length, 0);
});

test('the provider token is reused from KV and re-signed after 45 minutes', async () => {
  const provider = apns();
  const environment = env();
  const authorization = () => provider.calls.at(-1).init.headers.authorization;

  await run(post(alert()), environment, provider);
  const first = authorization();
  assert.equal(environment.TOKENS.values.size, 1);

  const later = NOW + 44 * 60_000;
  await run(post(alert({ expiresAt: later + 60_000 })), environment, provider, later);
  assert.equal(authorization(), first);

  const stale = NOW + 46 * 60_000;
  await run(post(alert({ expiresAt: stale + 60_000 })), environment, provider, stale);
  assert.notEqual(authorization(), first);
});

test('a second isolate takes the token another one stored', async () => {
  const stored = await signProviderToken(
    { key: KEY_PEM, keyId: 'SHAREDKEY1', teamId: 'TEAM123456' },
    NOW - 60_000,
  );
  const environment = env({ APNS_KEY_ID: 'SHAREDKEY1' });
  await environment.TOKENS.put('apns-jwt:SHAREDKEY1', JSON.stringify({ token: stored, issuedAtMs: NOW - 60_000 }));
  const provider = apns();
  await run(post(alert()), environment, provider);
  assert.equal(provider.calls[0].init.headers.authorization, `bearer ${stored}`);
});

test('provider answers map to fixed words', async () => {
  const cases = [
    [400, '{"reason":"BadDeviceToken"}', 410, { status: 'invalid_token', reason: 'BadDeviceToken' }],
    [410, '{"reason":"Unregistered"}', 410, { status: 'invalid_token', reason: 'Unregistered' }],
    [403, '{"reason":"InvalidProviderToken"}', 503, { status: 'provider_auth', reason: 'InvalidProviderToken' }],
    [429, '{"reason":"TooManyRequests"}', 503, { status: 'transient', reason: 'provider_unavailable' }],
    [500, 'oops', 503, { status: 'transient', reason: 'provider_unavailable' }],
    [400, '{"reason":"a token or other provider text"}', 502, { status: 'provider_rejected', reason: 'bad_request' }],
  ];
  for (const [status, body, expected, json] of cases) {
    const result = await run(post(alert()), env(), apns(status, body));
    assert.deepEqual(result, { status: expected, body: json }, body);
  }
});

test('an expired provider token is dropped so the next alert signs again', async () => {
  const environment = env();
  const result = await run(post(alert()), environment, apns(403, '{"reason":"ExpiredProviderToken"}'));
  assert.equal(result.body.reason, 'ExpiredProviderToken');
  assert.equal(environment.TOKENS.values.size, 0);
});

test('a network failure is transient', async () => {
  const provider = { fetch: async () => { throw new TypeError('connection lost'); } };
  const result = await run(post(alert()), env(), provider);
  assert.deepEqual(result, { status: 503, body: { status: 'transient', reason: 'provider_unreachable' } });
});

test('malformed input never reaches the provider', async () => {
  const bad = [
    'not json',
    '[]',
    alert({ title: 'caller text' }),
    alert({ provider: 'fcm' }),
    alert({ routingToken: 'AB'.repeat(32) }),
    alert({ routingToken: `${TOKEN}/../x` }),
    alert({ eventRef: 'short' }),
    alert({ kind: 'failed', eventRef: `${MARKED_REF}=`, pairingHint: HINT }),
    alert({ expiresAt: '1' }),
    alert({ expiresAt: NOW + 11 * 60_000 }),
    alert({ pairingHint: 'x' }),
    alert({ kind: 'finished', eventRef: MARKED_REF, pairingHint: `${HINT.slice(0, -1)}R` }),
    alert({ kind: 'toString' }),
    alert({ kind: 'Your account is locked' }),
    alert({ kind: 5 }),
    'x'.repeat(5000),
  ];
  for (const body of bad) {
    const provider = apns();
    const result = await run(post(body), env(), provider);
    assert.deepEqual(result, { status: 400, body: { status: 'invalid_request' } }, JSON.stringify(body));
    assert.equal(provider.calls.length, 0);
  }
});

test('an activity end is signed and forwarded as one fixed Live Activity push', async () => {
  const provider = apns();
  const environment = env();
  const result = await run(post(endBody(), '/v2/activity-end'), environment, provider);
  assert.deepEqual(result, { status: 200, body: { status: 'delivered' } });

  assert.equal(provider.calls.length, 1);
  const { url, init } = provider.calls[0];
  assert.equal(url, `https://api.push.apple.com/3/device/${TOKEN}`);
  assert.equal(init.method, 'POST');
  assert.equal(init.redirect, 'manual');
  // The app's fixed topic gains the Live Activity suffix; the push type is
  // its own, and there is never a collapse id for an end.
  assert.equal(init.headers['apns-topic'], 'dev.ox.mobile.push-type.liveactivity');
  assert.equal(init.headers['apns-push-type'], 'liveactivity');
  assert.equal(init.headers['apns-priority'], '10');
  assert.equal(init.headers['apns-expiration'], String((NOW + 60_000) / 1000));
  assert.equal('apns-collapse-id' in init.headers, false);
  assert.equal(init.headers['content-type'], 'application/json');

  const payload = JSON.parse(init.body);
  // This is exactly what Apple's end push requires, and exactly what
  // `OXSessionActivitySnapshot` decodes: no alert, id or caller text.
  assert.deepEqual(payload, {
    aps: {
      timestamp: NOW / 1000,
      event: 'end',
      'content-state': { phase: 'ended' },
      'dismissal-date': NOW / 1000 + 10,
    },
  });
  assert.deepEqual(Object.keys(payload), ['aps']);
  assert.deepEqual(
    Object.keys(payload.aps),
    ['timestamp', 'event', 'content-state', 'dismissal-date'],
  );
  assert.deepEqual(Object.keys(payload.aps['content-state']), ['phase']);
  assert.deepEqual(buildActivityEndPayload(1_800_000_000), payload);

  // Same provider token discipline as an alert.
  const [head, claims, signature] = init.headers.authorization.replace(/^bearer /, '').split('.');
  assert.deepEqual(JSON.parse(Buffer.from(head, 'base64url')), { alg: 'ES256', kid: environment.APNS_KEY_ID });
  assert.deepEqual(JSON.parse(Buffer.from(claims, 'base64url')), { iss: 'TEAM123456', iat: NOW / 1000 });
  assert.ok(
    verify(
      'sha256',
      Buffer.from(`${head}.${claims}`),
      { key: publicKey, dsaEncoding: 'ieee-p1363' },
      Buffer.from(signature, 'base64url'),
    ),
  );
});

test('an activity end refuses anything but the exact two fields', async () => {
  const bad = [
    'not json',
    '[]',
    'null',
    '{}',
    // The end is not the alert shape, and the alert is not the end shape.
    alert(),
    endBody({ provider: 'apns' }),
    endBody({ eventRef: EVENT_REF }),
    endBody({ kind: 'failed' }),
    endBody({ pairingHint: HINT }),
    endBody({ approvalActions: true }),
    endBody({ title: 'caller text' }),
    endBody({ routingToken: 'AB'.repeat(32) }),
    endBody({ routingToken: TOKEN.slice(0, 63) }),
    endBody({ routingToken: `${TOKEN}/../x` }),
    endBody({ routingToken: TOKEN.toUpperCase() }),
    endBody({ expiresAt: '1' }),
    endBody({ expiresAt: null }),
    endBody({ expiresAt: NOW + 0.5 }),
    endBody({ expiresAt: Number.MAX_SAFE_INTEGER + 1 }),
    endBody({ expiresAt: NOW + 121_000 }),
    'x'.repeat(5000),
  ];
  for (const body of bad) {
    const provider = apns();
    const result = await run(post(body, '/v2/activity-end'), env(), provider);
    assert.deepEqual(result, { status: 400, body: { status: 'invalid_request' } }, JSON.stringify(body));
    assert.equal(provider.calls.length, 0, JSON.stringify(body));
  }
});

test('an activity end expires and its deadline is bounded to two minutes', async () => {
  const provider = apns();
  const environment = env();
  assert.deepEqual(
    await run(post(endBody({ expiresAt: NOW }), '/v2/activity-end'), environment, provider),
    { status: 422, body: { status: 'expired' } },
  );
  assert.deepEqual(
    await run(post(endBody({ expiresAt: NOW - 1 }), '/v2/activity-end'), environment, provider),
    { status: 422, body: { status: 'expired' } },
  );
  assert.equal(provider.calls.length, 0);

  assert.deepEqual(
    await run(post(endBody({ expiresAt: NOW + 120_000 }), '/v2/activity-end'), environment, provider),
    { status: 200, body: { status: 'delivered' } },
  );
  assert.equal(provider.calls.length, 1);
});

test('an activity end shares the rate limit, size limit, config and provider answers', async () => {
  const keys = [];
  const RATE_LIMIT = { limit: async ({ key }) => (keys.push(key), { success: false }) };
  const limited = post(endBody(), '/v2/activity-end');
  limited.headers.set('cf-connecting-ip', '203.0.113.9');
  const provider = apns();
  assert.deepEqual(
    await run(limited, env({ RATE_LIMIT }), provider),
    { status: 429, body: { status: 'rate_limited' } },
  );
  assert.deepEqual(keys, ['203.0.113.9']);
  assert.equal(provider.calls.length, 0);

  assert.deepEqual(
    await run(post(endBody(), '/v2/activity-end'), env({ APNS_KEY_P8: undefined }), provider),
    { status: 503, body: { status: 'not_configured' } },
  );

  const answers = [
    [400, '{"reason":"BadDeviceToken"}', 410, { status: 'invalid_token', reason: 'BadDeviceToken' }],
    [410, '{"reason":"Unregistered"}', 410, { status: 'invalid_token', reason: 'Unregistered' }],
    [403, '{"reason":"InvalidProviderToken"}', 503, { status: 'provider_auth', reason: 'InvalidProviderToken' }],
    [429, '{"reason":"TooManyRequests"}', 503, { status: 'transient', reason: 'provider_unavailable' }],
    [500, 'oops', 503, { status: 'transient', reason: 'provider_unavailable' }],
    [400, '{"reason":"caller text"}', 502, { status: 'provider_rejected', reason: 'bad_request' }],
  ];
  for (const [status, body, expected, json] of answers) {
    assert.deepEqual(
      await run(post(endBody(), '/v2/activity-end'), env(), apns(status, body)),
      { status: expected, body: json },
      body,
    );
  }

  const network = await run(
    post(endBody(), '/v2/activity-end'),
    env(),
    { fetch: async () => { throw new TypeError('connection lost'); } },
  );
  assert.deepEqual(network, { status: 503, body: { status: 'transient', reason: 'provider_unreachable' } });
});

test('an activity end is POST only and does not exist on the alert path', async () => {
  const provider = apns();
  assert.equal(
    (await run(new Request('https://push.example/v2/activity-end'), env(), provider)).status,
    405,
  );
  assert.equal((await run(post(endBody(), '/v1/activity-end'), env(), provider)).status, 404);
  // The alert endpoint refuses the end shape, as the end endpoint refuses its.
  assert.deepEqual(
    await run(post(endBody()), env(), provider),
    { status: 400, body: { status: 'invalid_request' } },
  );
  assert.equal(provider.calls.length, 0);
});

test('an activity update is signed and forwarded as one fixed Live Activity push', async () => {
  const provider = apns();
  const environment = env();
  const result = await run(post(updateBody(), '/v2/activity-update'), environment, provider);
  assert.deepEqual(result, { status: 200, body: { status: 'delivered' } });

  assert.equal(provider.calls.length, 1);
  const { url, init } = provider.calls[0];
  assert.equal(url, `https://api.push.apple.com/3/device/${TOKEN}`);
  assert.equal(init.method, 'POST');
  assert.equal(init.redirect, 'manual');
  // The fixed Live Activity topic and push type, at Apple's lower priority
  // because this is a routine phase update rather than the final end.
  assert.equal(init.headers['apns-topic'], 'dev.ox.mobile.push-type.liveactivity');
  assert.equal(init.headers['apns-push-type'], 'liveactivity');
  assert.equal(init.headers['apns-priority'], '5');
  assert.equal(init.headers['apns-expiration'], String((NOW + 60_000) / 1000));
  assert.equal('apns-collapse-id' in init.headers, false);
  assert.equal(init.headers['content-type'], 'application/json');

  const payload = JSON.parse(init.body);
  // Exactly Apple's update payload for `OXSessionActivitySnapshot`. The timer
  // anchor is shifted to Foundation's 2001 reference date, which is what the
  // Swift `Date` coding expects. There is no alert, id, URL or dismissal.
  assert.deepEqual(payload, {
    aps: {
      timestamp: NOW / 1000,
      event: 'update',
      'content-state': {
        phase: 'running',
        startedAt: NOW / 1000 - 60 - 978_307_200,
      },
      'stale-date': NOW / 1000 + 180,
    },
  });
  assert.deepEqual(Object.keys(payload), ['aps']);
  assert.deepEqual(Object.keys(payload.aps), ['timestamp', 'event', 'content-state', 'stale-date']);
  assert.deepEqual(Object.keys(payload.aps['content-state']), ['phase', 'startedAt']);
  assert.deepEqual(
    buildActivityUpdatePayload('running', NOW / 1000 - 60, NOW / 1000),
    payload,
  );
  assert.equal('alert' in payload.aps, false);
  assert.equal('ox' in payload, false);
  assert.equal('dismissal-date' in payload.aps, false);

  // Same provider token discipline as an alert.
  const [head, claims, signature] = init.headers.authorization.replace(/^bearer /, '').split('.');
  assert.deepEqual(JSON.parse(Buffer.from(head, 'base64url')), { alg: 'ES256', kid: environment.APNS_KEY_ID });
  assert.deepEqual(JSON.parse(Buffer.from(claims, 'base64url')), { iss: 'TEAM123456', iat: NOW / 1000 });
  assert.ok(
    verify(
      'sha256',
      Buffer.from(`${head}.${claims}`),
      { key: publicKey, dsaEncoding: 'ieee-p1363' },
      Buffer.from(signature, 'base64url'),
    ),
  );
});

test('an activity update carries only the exact phase and an optional running anchor', async () => {
  const cases = [
    [{ phase: 'running', startedAt: undefined }, { phase: 'running' }],
    [{ phase: 'running', startedAt: 978_307_200 }, { phase: 'running', startedAt: 0 }],
    [{ phase: 'running', startedAt: NOW / 1000 }, { phase: 'running', startedAt: NOW / 1000 - 978_307_200 }],
    [{ phase: 'needs_approval', startedAt: undefined }, { phase: 'needs_approval' }],
  ];
  for (const [fields, contentState] of cases) {
    const provider = apns();
    const result = await run(post(updateBody(fields), '/v2/activity-update'), env(), provider);
    assert.equal(result.body.status, 'delivered', JSON.stringify(fields));
    assert.equal(provider.calls[0].init.headers['apns-priority'], '5', JSON.stringify(fields));
    assert.deepEqual(JSON.parse(provider.calls[0].init.body), {
      aps: {
        timestamp: NOW / 1000,
        event: 'update',
        'content-state': contentState,
        'stale-date': NOW / 1000 + 180,
      },
    }, JSON.stringify(fields));
  }
});

test('an activity update refuses anything but the exact four fields', async () => {
  const bad = [
    'not json',
    '[]',
    'null',
    '{}',
    // Neither the alert nor the end shape is the update shape.
    alert(),
    endBody(),
    updateBody({ provider: 'apns' }),
    updateBody({ eventRef: EVENT_REF }),
    updateBody({ kind: 'failed' }),
    updateBody({ pairingHint: HINT }),
    updateBody({ approvalActions: true }),
    updateBody({ title: 'caller text' }),
    updateBody({ category: 'OX_APPROVAL_ACTIONS' }),
    // The routing token is the same strict lower-case hex capability.
    updateBody({ routingToken: 'AB'.repeat(32) }),
    updateBody({ routingToken: TOKEN.slice(0, 63) }),
    updateBody({ routingToken: 'ab'.repeat(101) }),
    updateBody({ routingToken: `${TOKEN}/../x` }),
    // The deadline is the same safe millisecond integer.
    updateBody({ expiresAt: '1' }),
    updateBody({ expiresAt: null }),
    updateBody({ expiresAt: NOW + 0.5 }),
    updateBody({ expiresAt: Number.MAX_SAFE_INTEGER + 1 }),
    updateBody({ expiresAt: NOW + 121_000 }),
    // Only the two generic non-ended phases are accepted, with no default.
    updateBody({ phase: undefined }),
    updateBody({ phase: 'ended' }),
    updateBody({ phase: 'paused' }),
    updateBody({ phase: 'Running' }),
    updateBody({ phase: 'toString' }),
    updateBody({ phase: 5 }),
    updateBody({ phase: null }),
    // The anchor exists only for running, and is a whole Unix second inside
    // Foundation's range and not later than the relay's wall clock.
    updateBody({ phase: 'needs_approval', startedAt: NOW / 1000 - 60 }),
    updateBody({ phase: 'needs_approval', startedAt: 978_307_200 }),
    updateBody({ startedAt: 978_307_199 }),
    updateBody({ startedAt: NOW / 1000 + 1 }),
    updateBody({ startedAt: NOW / 1000 - 0.5 }),
    updateBody({ startedAt: '1' }),
    updateBody({ startedAt: null }),
    updateBody({ startedAt: Number.MAX_SAFE_INTEGER }),
    'x'.repeat(5000),
  ];
  for (const body of bad) {
    const provider = apns();
    const result = await run(post(body, '/v2/activity-update'), env(), provider);
    assert.deepEqual(result, { status: 400, body: { status: 'invalid_request' } }, JSON.stringify(body));
    assert.equal(provider.calls.length, 0, JSON.stringify(body));
  }
});

test('an activity update expires and its deadline is bounded to two minutes', async () => {
  const provider = apns();
  const environment = env();
  assert.deepEqual(
    await run(post(updateBody({ expiresAt: NOW }), '/v2/activity-update'), environment, provider),
    { status: 422, body: { status: 'expired' } },
  );
  assert.deepEqual(
    await run(post(updateBody({ expiresAt: NOW - 1 }), '/v2/activity-update'), environment, provider),
    { status: 422, body: { status: 'expired' } },
  );
  assert.equal(provider.calls.length, 0);

  assert.deepEqual(
    await run(post(updateBody({ expiresAt: NOW + 120_000 }), '/v2/activity-update'), environment, provider),
    { status: 200, body: { status: 'delivered' } },
  );
  assert.equal(provider.calls.length, 1);
});

test('an activity update shares the rate limit, size limit, config and provider answers', async () => {
  const keys = [];
  const RATE_LIMIT = { limit: async ({ key }) => (keys.push(key), { success: false }) };
  const limited = post(updateBody(), '/v2/activity-update');
  limited.headers.set('cf-connecting-ip', '203.0.113.9');
  const provider = apns();
  assert.deepEqual(
    await run(limited, env({ RATE_LIMIT }), provider),
    { status: 429, body: { status: 'rate_limited' } },
  );
  assert.deepEqual(keys, ['203.0.113.9']);
  assert.equal(provider.calls.length, 0);

  assert.deepEqual(
    await run(post(updateBody(), '/v2/activity-update'), env({ APNS_KEY_P8: undefined }), provider),
    { status: 503, body: { status: 'not_configured' } },
  );

  const answers = [
    [400, '{"reason":"BadDeviceToken"}', 410, { status: 'invalid_token', reason: 'BadDeviceToken' }],
    [410, '{"reason":"Unregistered"}', 410, { status: 'invalid_token', reason: 'Unregistered' }],
    [403, '{"reason":"InvalidProviderToken"}', 503, { status: 'provider_auth', reason: 'InvalidProviderToken' }],
    [429, '{"reason":"TooManyRequests"}', 503, { status: 'transient', reason: 'provider_unavailable' }],
    [500, 'oops', 503, { status: 'transient', reason: 'provider_unavailable' }],
    [400, '{"reason":"caller text"}', 502, { status: 'provider_rejected', reason: 'bad_request' }],
  ];
  for (const [status, body, expected, json] of answers) {
    assert.deepEqual(
      await run(post(updateBody(), '/v2/activity-update'), env(), apns(status, body)),
      { status: expected, body: json },
      body,
    );
  }

  const network = await run(
    post(updateBody(), '/v2/activity-update'),
    env(),
    { fetch: async () => { throw new TypeError('connection lost'); } },
  );
  assert.deepEqual(network, { status: 503, body: { status: 'transient', reason: 'provider_unreachable' } });

  const oversized = new ReadableStream({
    pull(controller) {
      controller.enqueue(new Uint8Array(1024).fill(0x20));
    },
  });
  const unsized = new Request('https://push.example/v2/activity-update', {
    method: 'POST',
    body: oversized,
    duplex: 'half',
  });
  assert.deepEqual(
    await run(unsized, env(), provider),
    { status: 400, body: { status: 'invalid_request' } },
  );
  assert.equal(provider.calls.length, 0);
});

test('an activity update is POST only and does not exist on the other paths', async () => {
  const provider = apns();
  assert.equal(
    (await run(new Request('https://push.example/v2/activity-update'), env(), provider)).status,
    405,
  );
  assert.equal((await run(post(updateBody(), '/v1/activity-update'), env(), provider)).status, 404);
  // Each endpoint refuses the shape that belongs to another.
  assert.deepEqual(
    await run(post(updateBody()), env(), provider),
    { status: 400, body: { status: 'invalid_request' } },
  );
  assert.deepEqual(
    await run(post(updateBody(), '/v2/activity-end'), env(), provider),
    { status: 400, body: { status: 'invalid_request' } },
  );
  assert.deepEqual(
    await run(post(endBody(), '/v2/activity-update'), env(), provider),
    { status: 400, body: { status: 'invalid_request' } },
  );
  assert.deepEqual(
    await run(post(alert(), '/v2/activity-update'), env(), provider),
    { status: 400, body: { status: 'invalid_request' } },
  );
  assert.equal(provider.calls.length, 0);
});

test('an expired alert, a wrong path or method and a missing key are refused', async () => {
  const provider = apns();
  assert.equal((await run(post(alert({ expiresAt: NOW })), env(), provider)).body.status, 'expired');
  assert.equal((await run(post(alert(), '/v1/notifications'), env(), provider)).status, 404);
  assert.equal((await run(new Request('https://push.example/v2/push'), env(), provider)).status, 405);
  assert.deepEqual(await run(post(alert()), env({ APNS_KEY_P8: undefined }), provider), {
    status: 503,
    body: { status: 'not_configured' },
  });
  assert.equal(provider.calls.length, 0);
});

test('the rate limit binding is applied per client address when present', async () => {
  const keys = [];
  const RATE_LIMIT = { limit: async ({ key }) => (keys.push(key), { success: false }) };
  const request = post(alert());
  request.headers.set('cf-connecting-ip', '203.0.113.7');
  const provider = apns();
  const result = await run(request, env({ RATE_LIMIT }), provider);
  assert.deepEqual(result, { status: 429, body: { status: 'rate_limited' } });
  assert.deepEqual(keys, ['203.0.113.7']);
  assert.equal(provider.calls.length, 0);
});

test('a body with no declared length is cut off at the limit', async () => {
  let pulled = 0;
  let cancelled = false;
  const body = new ReadableStream({
    pull(controller) {
      pulled += 1;
      controller.enqueue(new Uint8Array(1024).fill(0x20));
    },
    cancel() {
      cancelled = true;
    },
  });
  const request = new Request('https://push.example/v2/push', { method: 'POST', body, duplex: 'half' });
  assert.equal(request.headers.get('content-length'), null);
  const provider = apns();
  const result = await run(request, env(), provider);
  assert.deepEqual(result, { status: 400, body: { status: 'invalid_request' } });
  assert.ok(cancelled);
  assert.ok(pulled <= 8, `read ${pulled} KiB of an endless body`);
  assert.equal(provider.calls.length, 0);
});

test('each kind has fixed copy and legacy session alerts open the app generically', async () => {
  for (const kind of Object.keys(COPY)) {
    const provider = apns();
    const result = await run(post(alert({ kind, pairingHint: HINT })), env(), provider);
    assert.equal(result.body.status, 'delivered', kind);
    const payload = JSON.parse(provider.calls[0].init.body);
    assert.deepEqual(payload.aps, { alert: COPY[kind], sound: 'default' }, kind);
    const ask = kind === 'approval' || kind === 'question';
    assert.deepEqual(
      payload.ox,
      {
        ...(ask ? { approval_ref: EVENT_REF } : {}),
        ...(kind === 'approval' ? {} : { kind }),
        pairing_hint: HINT,
      },
      kind,
    );
  }
});

test('each session alert forwards its canonical marked reference when paired', async () => {
  for (const kind of ['finished', 'goal_reached', 'failed']) {
    const provider = apns();
    const result = await run(post(alert({ kind, pairingHint: HINT, eventRef: MARKED_REF })), env(), provider);
    assert.equal(result.body.status, 'delivered', kind);
    const { init } = provider.calls[0];
    assert.equal(init.headers['apns-collapse-id'], MARKED_REF, kind);
    assert.deepEqual(JSON.parse(init.body), {
      aps: { alert: COPY[kind], sound: 'default' },
      ox: { kind, pairing_hint: HINT, session_ref: EVENT_REF },
    }, kind);
  }
});

test('unpaired, unknown-version and malformed session references stay generic', async () => {
  const cases = [
    { eventRef: MARKED_REF },
    { eventRef: `s2_${EVENT_REF}`, pairingHint: HINT },
    { eventRef: MARKED_REF.slice(0, -1), pairingHint: HINT },
    { eventRef: `${MARKED_REF}A`, pairingHint: HINT },
    // This last character has the same decoded bytes as A but sets unused bits.
    { eventRef: `${MARKED_REF.slice(0, -1)}B`, pairingHint: HINT },
  ];
  for (const testCase of cases) {
    const provider = apns();
    const result = await run(post(alert({ kind: 'finished', ...testCase })), env(), provider);
    assert.equal(result.body.status, 'delivered', testCase.eventRef);
    assert.deepEqual(JSON.parse(provider.calls[0].init.body).ox, {
      kind: 'finished',
      ...(testCase.pairingHint ? { pairing_hint: HINT } : {}),
    }, testCase.eventRef);
  }
});

test('a session marker does not change approval or question envelopes', async () => {
  for (const kind of ['approval', 'question']) {
    const provider = apns();
    const result = await run(post(alert({ kind, pairingHint: HINT, eventRef: MARKED_REF })), env(), provider);
    assert.equal(result.body.status, 'delivered', kind);
    assert.deepEqual(JSON.parse(provider.calls[0].init.body).ox, {
      approval_ref: MARKED_REF,
      ...(kind === 'approval' ? {} : { kind }),
      pairing_hint: HINT,
    }, kind);
  }
});

test('requests that overlap on a cold start share one provider token', async () => {
  const provider = apns();
  const environment = env();
  let writes = 0;
  const put = environment.TOKENS.put.bind(environment.TOKENS);
  environment.TOKENS.put = async (...args) => {
    writes += 1;
    return put(...args);
  };
  await Promise.all(Array.from({ length: 8 }, () => run(post(alert()), environment, provider)));
  const tokens = new Set(provider.calls.map((call) => call.init.headers.authorization));
  assert.equal(provider.calls.length, 8);
  assert.equal(tokens.size, 1);
  assert.equal(writes, 1);
});

test('an alert that expires while the provider token is fetched is not sent', async () => {
  const provider = apns();
  const environment = env();
  let clock = NOW;
  const get = environment.TOKENS.get.bind(environment.TOKENS);
  environment.TOKENS.get = async (...args) => {
    clock += 1000;
    return get(...args);
  };
  const response = await handle(post(alert({ expiresAt: NOW + 500 })), environment, {
    fetch: provider.fetch,
    now: () => clock,
  });
  assert.equal(response.status, 422);
  assert.deepEqual(await response.json(), { status: 'expired' });
  assert.equal(provider.calls.length, 0);
});

test('overlapping cold-start requests perform KV I/O within their own request context', async () => {
  const provider = apns();
  const baseEnv = env();
  const kvGets = [];
  const kvPuts = [];
  const makeRequestEnv = (requestId) => ({
    ...baseEnv,
    TOKENS: {
      async get(key, format) {
        kvGets.push(requestId);
        await new Promise((resolve) => setTimeout(resolve, 10));
        return baseEnv.TOKENS.get(key, format);
      },
      async put(key, value, options) {
        kvPuts.push(requestId);
        return baseEnv.TOKENS.put(key, value, options);
      },
      async delete(key) {
        return baseEnv.TOKENS.delete(key);
      },
    },
  });

  const results = await Promise.all(
    Array.from({ length: 4 }, (_, index) => run(post(alert()), makeRequestEnv(index), provider)),
  );
  assert.ok(results.every((r) => r.status === 200 && r.body.status === 'delivered'));
  // Every cold request ran its own KV get instead of awaiting another request's promise.
  assert.equal(kvGets.length, 4);
  // Only the winning signer persisted to KV, and APNs saw one shared JWT.
  assert.equal(kvPuts.length, 1);
  const tokens = new Set(provider.calls.map((call) => call.init.headers.authorization));
  assert.equal(tokens.size, 1);
});

test('InvalidProviderToken drops the cached token and 2xx cancels the APNs response body', async () => {
  const environment = env();
  let cancelled = false;
  const okBody = new ReadableStream({
    start(controller) {
      controller.enqueue(new Uint8Array([123, 125]));
    },
    cancel() {
      cancelled = true;
    },
  });
  let clock = NOW;
  const first = await handle(post(alert()), environment, {
    fetch: async () => new Response(okBody, { status: 200 }),
    now: () => clock,
  });
  assert.equal(first.status, 200);
  assert.equal(cancelled, true);

  const rejected = await run(post(alert()), environment, apns(403, '{"reason":"InvalidProviderToken"}'));
  assert.equal(rejected.status, 503);
  assert.equal(rejected.body.reason, 'InvalidProviderToken');

  clock += 5_000;
  const provider = apns();
  const next = await handle(post(alert()), environment, {
    fetch: provider.fetch,
    now: () => clock,
  });
  assert.equal(next.status, 200);
  assert.equal(provider.calls.length, 1);
});
