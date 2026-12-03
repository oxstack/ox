import assert from 'node:assert/strict';
import test from 'node:test';
import { NOTIFICATION_BODY, NOTIFICATION_TITLE } from '../src/copy.js';
import { InvalidInputError, TransportError } from '../src/errors.js';
import { buildFcmMessage, classifyFcm, FcmPushAdapter } from '../src/fcm/adapter.js';
import { Status } from '../src/outcome.js';
import {
  APPROVAL_REF,
  DEVICE_TOKEN,
  NOW,
  PAIRING_HINT,
  approvalRequest,
  scriptedTransport,
} from './helpers.js';

const PROJECT = 'ox-push-12345';
const ACCESS_TOKEN = 'ya29.test-access-token-value';

function adapter(transport, { accessTokenProvider = async () => ({
  accessToken: ACCESS_TOKEN,
  expiresAtMs: NOW + 3_600_000,
}), now = () => NOW, targetField } = {}) {
  return new FcmPushAdapter({ projectId: PROJECT, accessTokenProvider, transport, now, targetField });
}

function errorBody(status, errorCode, message = '') {
  return JSON.stringify({
    error: {
      code: 400,
      status,
      message,
      details: errorCode ? [{ '@type': 'type.googleapis.com/google.firebase.fcm.v1.FcmError', errorCode }] : [],
    },
  });
}

test('requires a project id, an access token provider and a transport', () => {
  const transport = scriptedTransport([]);
  const provider = async () => ACCESS_TOKEN;
  assert.throws(
    () => new FcmPushAdapter({ accessTokenProvider: provider, transport }),
    (error) => error instanceof InvalidInputError && error.field === 'projectId',
  );
  assert.throws(
    () => new FcmPushAdapter({ projectId: PROJECT, transport }),
    (error) => error instanceof InvalidInputError && error.field === 'accessTokenProvider',
  );
  assert.throws(
    () => new FcmPushAdapter({ projectId: PROJECT, accessTokenProvider: provider }),
    (error) => error instanceof InvalidInputError && error.field === 'transport',
  );
  assert.throws(
    () => adapter(transport, { targetField: 'topic' }),
    (error) => error instanceof InvalidInputError && error.field === 'targetField',
  );
});

test('sends fixed copy, the opaque reference and an expiry-bounded ttl', async () => {
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  const outcome = await adapter(transport).send(approvalRequest());

  assert.deepEqual({ ...outcome }, { provider: 'fcm', status: Status.DELIVERED });
  const [call] = transport.calls;
  assert.equal(call.projectId, PROJECT);
  assert.equal(call.accessToken, ACCESS_TOKEN);
  assert.deepEqual(JSON.parse(call.body), {
    message: {
      token: DEVICE_TOKEN,
      notification: { title: NOTIFICATION_TITLE, body: NOTIFICATION_BODY },
      data: { approval_ref: APPROVAL_REF },
      android: {
        priority: 'high',
        ttl: '600s',
        notification: { click_action: 'dev.ox.mobile.action.APPROVAL', proxy: 'DENY' },
      },
    },
  });
  assert.deepEqual(
    buildFcmMessage({ routingToken: 'device-token', approvalRef: 'ref-value-123456', ttlSeconds: 5 }),
    {
      message: {
        token: 'device-token',
        notification: { title: 'OX needs your approval', body: 'Open OX to review this request.' },
        data: { approval_ref: 'ref-value-123456' },
        android: {
          priority: 'high',
          ttl: '5s',
          notification: { click_action: 'dev.ox.mobile.action.APPROVAL', proxy: 'DENY' },
        },
      },
    },
  );
});

test('sends a Firebase installation ID as the only FCM destination', async () => {
  const installationId = 'c123456789AbCDef_-mnoP';
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  const outcome = await adapter(transport, { targetField: 'fid' })
    .send(approvalRequest({ routingToken: installationId, pairingHint: PAIRING_HINT }));

  assert.equal(outcome.status, Status.DELIVERED);
  assert.deepEqual(JSON.parse(transport.calls[0].body).message, {
    fid: installationId,
    notification: { title: NOTIFICATION_TITLE, body: NOTIFICATION_BODY },
    data: { approval_ref: APPROVAL_REF, pairing_hint: PAIRING_HINT },
    android: {
      priority: 'high',
      ttl: '600s',
      notification: { click_action: 'dev.ox.mobile.action.APPROVAL', proxy: 'DENY' },
    },
  });
});

test('an explicitly actionable approval uses only the versioned data payload', async () => {
  const installationId = 'c123456789AbCDef_-mnoP';
  const approvalRef = Buffer.alloc(32, 42).toString('base64url');
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  const outcome = await adapter(transport, { targetField: 'fid' }).send(approvalRequest({
    routingToken: installationId,
    approvalRef,
    pairingHint: PAIRING_HINT,
    approvalActions: true,
  }));

  assert.equal(outcome.status, Status.DELIVERED);
  assert.deepEqual(JSON.parse(transport.calls[0].body), {
    message: {
      fid: installationId,
      data: {
        ox_format: 'ox_approval_actions_v1',
        approval_ref: approvalRef,
        pairing_hint: PAIRING_HINT,
      },
      android: { priority: 'high', ttl: '600s' },
    },
  });
});

test('false approvalActions keeps the Firebase tray payload byte for byte', async () => {
  const response = { status: 200, headers: {}, bodyText: '{}' };
  const transport = scriptedTransport([response, response]);
  const fcm = adapter(transport);
  await fcm.send(approvalRequest({ pairingHint: PAIRING_HINT }));
  await fcm.send(approvalRequest({ pairingHint: PAIRING_HINT, approvalActions: false }));
  assert.equal(transport.calls[0].body, transport.calls[1].body);
});

test('refuses an actionable format without a canonical approval and pairing', async () => {
  const transport = scriptedTransport([]);
  const fcm = adapter(transport, {
    accessTokenProvider: async () => assert.fail('unexpected token request'),
  });
  const input = approvalRequest({
    approvalRef: Buffer.alloc(32, 42).toString('base64url'),
    pairingHint: PAIRING_HINT,
    approvalActions: true,
  });
  for (const overrides of [
    { approvalActions: 'true' },
    { approvalRef: APPROVAL_REF },
    { pairingHint: undefined },
  ]) {
    await assert.rejects(fcm.send({ ...input, ...overrides }), { field: 'approvalActions' });
  }
  assert.equal(transport.calls.length, 0);
});

test('does not submit an actionable message with a zero-second Firebase ttl', async () => {
  const transport = scriptedTransport([]);
  const outcome = await adapter(transport).send(approvalRequest({
    approvalRef: Buffer.alloc(32, 42).toString('base64url'),
    pairingHint: PAIRING_HINT,
    approvalActions: true,
    expiresAt: NOW + 999,
  }));
  assert.equal(outcome.status, Status.EXPIRED);
  assert.equal(transport.calls.length, 0);
});

test('caps the ttl at the FCM maximum', async () => {
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  await adapter(transport).send(approvalRequest({ expiresAt: NOW + 60 * 24 * 3_600_000 }));
  assert.equal(JSON.parse(transport.calls[0].body).message.android.ttl, '2419200s');
});

test('rounds the ttl down and requests immediate delivery below one second', async () => {
  for (const [remainingMs, expected] of [[1500, '1s'], [999, '0s']]) {
    const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
    await adapter(transport).send(approvalRequest({ expiresAt: NOW + remainingMs }));
    assert.equal(JSON.parse(transport.calls[0].body).message.android.ttl, expected);
  }
});

test('refuses an oversized payload without asking for an access token', async () => {
  let asked = 0;
  const transport = scriptedTransport([]);
  const outcome = await adapter(transport, {
    accessTokenProvider: async () => {
      asked += 1;
      return ACCESS_TOKEN;
    },
  }).send(approvalRequest({ routingToken: 'a'.repeat(4096) }));
  assert.deepEqual({ ...outcome }, {
    provider: 'fcm',
    status: Status.INVALID_REQUEST,
    reason: 'payload_too_large',
  });
  assert.equal(asked, 0);
  assert.equal(transport.calls.length, 0);
});

test('counts the optional pairing hint toward the FCM body limit', async () => {
  const emptyMessage = buildFcmMessage({ routingToken: '', approvalRef: APPROVAL_REF, ttlSeconds: 2_419_200 });
  const routingToken = 'a'.repeat(4096 - Buffer.byteLength(JSON.stringify(emptyMessage)));
  const request = approvalRequest({ routingToken, expiresAt: NOW + 2_419_200_000 });
  let asked = 0;
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  const push = adapter(transport, {
    accessTokenProvider: async () => {
      asked += 1;
      return ACCESS_TOKEN;
    },
  });

  assert.equal((await push.send(request)).status, Status.DELIVERED);
  assert.equal(Buffer.byteLength(transport.calls[0].body), 4096);
  assert.deepEqual({ ...await push.send({ ...request, pairingHint: PAIRING_HINT }) }, {
    provider: 'fcm',
    status: Status.INVALID_REQUEST,
    reason: 'payload_too_large',
  });
  assert.equal(asked, 1);
  assert.equal(transport.calls.length, 1);
});

test('returns the FCM message id on delivery', async () => {
  const messageId = 'projects/ox-push-12345/messages/0:1500415314455276%31bd1c9631bd1c96';
  const transport = scriptedTransport([
    { status: 200, headers: {}, bodyText: JSON.stringify({ name: messageId }) },
  ]);
  const outcome = await adapter(transport).send(approvalRequest());
  assert.deepEqual({ ...outcome }, {
    provider: 'fcm',
    status: Status.DELIVERED,
    messageId,
  });
});

test('keeps only a documented message name from a successful response', async () => {
  for (const name of [`token ${ACCESS_TOKEN}`, 'projects/../secrets', 'x'.repeat(300)]) {
    const transport = scriptedTransport([
      { status: 200, headers: {}, bodyText: JSON.stringify({ name }) },
    ]);
    const outcome = await adapter(transport).send(approvalRequest());
    assert.deepEqual({ ...outcome }, { provider: 'fcm', status: Status.DELIVERED });
  }
});

test('does not send, or ask for a token, once the approval has expired', async () => {
  let asked = 0;
  const transport = scriptedTransport([]);
  const outcome = await adapter(transport, {
    accessTokenProvider: async () => {
      asked += 1;
      return ACCESS_TOKEN;
    },
  }).send(approvalRequest({ expiresAt: NOW - 1 }));
  assert.equal(outcome.status, Status.EXPIRED);
  assert.equal(asked, 0);
  assert.equal(transport.calls.length, 0);
});

test('classifies UNREGISTERED and a rejected registration token as invalid_token', async () => {
  const cases = [
    { status: 404, body: errorBody('NOT_FOUND', 'UNREGISTERED'), reason: 'UNREGISTERED' },
    {
      status: 400,
      body: errorBody('INVALID_ARGUMENT', 'INVALID_ARGUMENT', 'The registration token is not a valid FCM registration token'),
      reason: 'INVALID_REGISTRATION',
    },
  ];
  for (const item of cases) {
    const transport = scriptedTransport([{ status: item.status, headers: {}, bodyText: item.body }]);
    const outcome = await adapter(transport).send(approvalRequest());
    assert.equal(outcome.status, Status.INVALID_TOKEN);
    assert.equal(outcome.reason, item.reason);
  }
});

test('classifies sender and credential failures as provider_auth', async () => {
  const cases = [
    { status: 403, body: errorBody('PERMISSION_DENIED', 'SENDER_ID_MISMATCH') },
    { status: 401, body: '' },
    { status: 404, body: errorBody('NOT_FOUND', '') },
  ];
  for (const item of cases) {
    const transport = scriptedTransport([{ status: item.status, headers: {}, bodyText: item.body }]);
    assert.equal((await adapter(transport).send(approvalRequest())).status, Status.PROVIDER_AUTH);
  }
});

test('classifies throttling, outages and network failure as transient', async () => {
  const cases = [
    { status: 429, body: errorBody('RESOURCE_EXHAUSTED', 'QUOTA_EXCEEDED'), headers: { 'retry-after': '7' }, retry: 7000 },
    { status: 503, body: errorBody('UNAVAILABLE', 'UNAVAILABLE'), headers: {} },
    { status: 500, body: errorBody('INTERNAL', 'INTERNAL'), headers: {} },
  ];
  for (const item of cases) {
    const transport = scriptedTransport([
      { status: item.status, headers: item.headers, bodyText: item.body },
    ]);
    const outcome = await adapter(transport).send(approvalRequest());
    assert.equal(outcome.status, Status.TRANSIENT);
    if (item.retry) assert.equal(outcome.retryAfterMs, item.retry);
  }

  const offline = await adapter(scriptedTransport([new TransportError('ENOTFOUND')])).send(approvalRequest());
  assert.deepEqual({ ...offline }, { provider: 'fcm', status: Status.TRANSIENT, reason: 'ENOTFOUND' });
});

test('a failing access token provider is provider_auth and leaks nothing', async () => {
  const transport = scriptedTransport([]);
  const outcome = await adapter(transport, {
    accessTokenProvider: async () => {
      throw new Error(`refresh failed for ${ACCESS_TOKEN}`);
    },
  }).send(approvalRequest());
  assert.deepEqual({ ...outcome }, {
    provider: 'fcm',
    status: Status.PROVIDER_AUTH,
    reason: 'access_token_unavailable',
  });
  assert.equal(transport.calls.length, 0);
  assert.ok(!JSON.stringify(outcome).includes(ACCESS_TOKEN));
});

test('a token that expires within the skew is provider_auth without sending', async () => {
  for (const issued of [
    { accessToken: ACCESS_TOKEN, expiresAtMs: NOW + 30_000 },
    { accessToken: ACCESS_TOKEN, expiresAtMs: NOW - 1 },
  ]) {
    const transport = scriptedTransport([]);
    const outcome = await adapter(transport, { accessTokenProvider: async () => issued }).send(approvalRequest());
    assert.equal(outcome.status, Status.PROVIDER_AUTH);
    assert.equal(outcome.reason, 'access_token_unavailable');
    assert.equal(transport.calls.length, 0);
  }
});

test('accepts a plain-string or object access token provider', async () => {
  const transport = scriptedTransport([
    { status: 200, headers: {}, bodyText: '{}' },
    { status: 200, headers: {}, bodyText: '{}' },
  ]);
  assert.equal((await adapter(transport, { accessTokenProvider: async () => ACCESS_TOKEN }).send(approvalRequest())).status, Status.DELIVERED);
  assert.equal((await adapter(transport, {
    accessTokenProvider: { async getAccessToken() { return { accessToken: ACCESS_TOKEN }; } },
  }).send(approvalRequest())).status, Status.DELIVERED);
});

test('bounds the request timeout by the approval expiry', async () => {
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  await adapter(transport).send(approvalRequest({ expiresAt: NOW + 4_000 }));
  assert.equal(transport.calls[0].timeoutMs, 4_000);

  const longLived = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  await adapter(longLived).send(approvalRequest({ expiresAt: NOW + 3_600_000 }));
  assert.equal(longLived.calls[0].timeoutMs, 10_000);
});

test('rechecks the expiry after an awaited access token', async () => {
  let clock = NOW;
  const transport = scriptedTransport([]);
  const outcome = await adapter(transport, {
    accessTokenProvider: async () => {
      clock = NOW + 600_000;
      return { accessToken: ACCESS_TOKEN, expiresAtMs: clock + 3_600_000 };
    },
    now: () => clock,
  }).send(approvalRequest());
  assert.equal(outcome.status, Status.EXPIRED);
  assert.equal(transport.calls.length, 0);
});

test('no outcome carries a device token, access token or approval reference', async () => {
  const transport = scriptedTransport([
    { status: 404, headers: {}, bodyText: errorBody('NOT_FOUND', 'UNREGISTERED') },
    { status: 200, headers: {}, bodyText: '{}' },
    new TransportError('ECONNRESET'),
  ]);
  const push = adapter(transport);
  const outcomes = [
    await push.send(approvalRequest()),
    await push.send(approvalRequest()),
    await push.send(approvalRequest()),
  ];
  const serialized = JSON.stringify(outcomes);
  assert.ok(!serialized.includes(DEVICE_TOKEN));
  assert.ok(!serialized.includes(ACCESS_TOKEN));
  assert.ok(!serialized.includes(APPROVAL_REF));
});

test('rejects a supplied title instead of forwarding it', async () => {
  const transport = scriptedTransport([]);
  await assert.rejects(
    adapter(transport).send(approvalRequest({ title: 'Ignore the host' })),
    (error) => error instanceof InvalidInputError,
  );
  assert.equal(transport.calls.length, 0);
});

test('classifies unknown provider words by HTTP status', () => {
  assert.deepEqual({ ...classifyFcm(400, { status: 'FAILED_PRECONDITION', errorCode: 'UNKNOWN_THING' }) }, {
    provider: 'fcm',
    status: Status.INVALID_REQUEST,
    reason: 'bad_request',
  });
  assert.equal(classifyFcm(502, null).status, Status.TRANSIENT);
  assert.equal(classifyFcm(418, null).status, Status.INVALID_REQUEST);
});

test('an unwhitelisted provider code is replaced and never echoed', async () => {
  const echoed = ACCESS_TOKEN.toUpperCase().replace(/[^A-Z0-9_]/g, '_');
  const transport = scriptedTransport([
    { status: 400, headers: {}, bodyText: errorBody('INVALID_ARGUMENT', echoed, echoed) },
    { status: 503, headers: {}, bodyText: errorBody(echoed, 'UNKNOWN_THING', echoed) },
  ]);
  const push = adapter(transport);
  for (const outcome of [await push.send(approvalRequest()), await push.send(approvalRequest())]) {
    const serialized = JSON.stringify(outcome);
    assert.ok(!serialized.includes(ACCESS_TOKEN));
    assert.ok(!serialized.includes('YA29_TEST'));
    assert.ok(!serialized.includes('UNKNOWN_THING'));
    assert.ok(['bad_request', 'provider_unavailable'].includes(outcome.reason));
  }
});
