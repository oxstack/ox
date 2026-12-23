import assert from 'node:assert/strict';
import { verify } from 'node:crypto';
import test from 'node:test';
import { ApnsPushAdapter, buildApnsPayload, classifyApns } from '../src/apns/adapter.js';
import {
  APNS_JWT_TTL_MS,
  createApnsJwt,
} from '../src/apns/jwt.js';
import { NOTIFICATION_BODY, NOTIFICATION_TITLE } from '../src/copy.js';
import { InvalidInputError, TransportError } from '../src/errors.js';
import { Status } from '../src/outcome.js';
import {
  APPROVAL_REF,
  DEVICE_TOKEN,
  KEY_ID,
  NOW,
  PAIRING_HINT,
  TEAM_ID,
  TOPIC,
  apnsKey,
  approvalRequest,
  scriptedTransport,
} from './helpers.js';

function adapter(transport, { now = () => NOW, key = apnsKey(), jwt } = {}) {
  return new ApnsPushAdapter({
    key: key.pem,
    keyId: KEY_ID,
    teamId: TEAM_ID,
    topic: TOPIC,
    transport,
    jwt,
    now,
  });
}

function signer(now = () => NOW) {
  const key = apnsKey();
  return {
    key,
    jwt: createApnsJwt({ key: key.pem, keyId: KEY_ID, teamId: TEAM_ID, now }),
  };
}

test('the provider token is a verifiable ES256 JWT with the configured ids', async () => {
  const { key, jwt } = signer();
  const { token } = await jwt.getToken();
  const [header, claims, signature] = token.split('.');
  assert.equal(header && claims && signature ? true : false, true);

  assert.deepEqual(JSON.parse(Buffer.from(header, 'base64url')), {
    alg: 'ES256',
    kid: KEY_ID,
  });
  assert.deepEqual(JSON.parse(Buffer.from(claims, 'base64url')), {
    iss: TEAM_ID,
    iat: Math.floor(NOW / 1000),
  });
  assert.equal(
    verify(
      'sha256',
      Buffer.from(`${header}.${claims}`),
      { key: key.publicKey, dsaEncoding: 'ieee-p1363' },
      Buffer.from(signature, 'base64url'),
    ),
    true,
  );
});

test('the provider token is cached until its ttl and re-signed after', async () => {
  let clock = NOW;
  const { jwt } = signer(() => clock);
  const first = await jwt.getToken();
  clock += APNS_JWT_TTL_MS - 1;
  assert.equal((await jwt.getToken()).token, first.token);
  clock += 1;
  assert.notEqual((await jwt.getToken()).token, first.token);
});

test('invalidating another token leaves the cached token in place', async () => {
  let clock = NOW;
  const { jwt } = signer(() => clock);
  const first = await jwt.getToken();
  jwt.invalidate('some-other-token');
  assert.equal((await jwt.getToken()).token, first.token);
  clock += 1_000;
  jwt.invalidate(first.token);
  assert.notEqual(
    JSON.parse(Buffer.from((await jwt.getToken()).token.split('.')[1], 'base64url')).iat,
    Math.floor(first.issuedAtMs / 1000),
  );
});

test('requires explicit key, key id, team id and topic', () => {
  const transport = scriptedTransport([]);
  const { pem } = apnsKey();
  const base = { key: pem, keyId: KEY_ID, teamId: TEAM_ID, topic: TOPIC, transport };
  for (const field of ['key', 'keyId', 'teamId', 'topic']) {
    assert.throws(
      () => new ApnsPushAdapter({ ...base, [field]: undefined }),
      (error) => error instanceof InvalidInputError && error.field === field,
    );
  }
  assert.throws(
    () => new ApnsPushAdapter({ ...base, key: 'not-a-key' }),
    (error) => error instanceof InvalidInputError && error.field === 'key',
  );
});

test('sends fixed copy, the opaque reference and the APNs headers', async () => {
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '' }]);
  const push = adapter(transport);
  const outcome = await push.send(approvalRequest());

  assert.deepEqual({ ...outcome }, { provider: 'apns', status: Status.DELIVERED });
  const [call] = transport.calls;
  assert.equal(call.deviceToken, DEVICE_TOKEN);
  assert.equal(call.headers['apns-topic'], TOPIC);
  assert.equal(call.headers['apns-push-type'], 'alert');
  assert.equal(call.headers['apns-priority'], '10');
  assert.equal(call.headers['apns-expiration'], String(Math.ceil((NOW + 600_000) / 1000)));
  assert.match(call.headers.authorization, /^bearer [\w-]+\.[\w-]+\.[\w-]+$/);

  assert.deepEqual(JSON.parse(call.payload), {
    aps: { alert: { title: NOTIFICATION_TITLE, body: NOTIFICATION_BODY }, sound: 'default' },
    ox: { approval_ref: APPROVAL_REF },
  });
  assert.deepEqual(buildApnsPayload('AbCdEfGhIjKlMnOpQrSt'), {
    aps: { alert: { title: 'OX needs your approval', body: 'Open OX to review this request.' }, sound: 'default' },
    ox: { approval_ref: 'AbCdEfGhIjKlMnOpQrSt' },
  });
});

test('returns the apns-id of a delivered notification', async () => {
  const apnsId = '11111111-2222-3333-4444-555555555555';
  const transport = scriptedTransport([{ status: 200, headers: { 'apns-id': apnsId }, bodyText: '' }]);
  const outcome = await adapter(transport).send(approvalRequest());
  assert.deepEqual({ ...outcome }, { provider: 'apns', status: Status.DELIVERED, messageId: apnsId });
});

test('adds the pairing hint inside APNs approval data', async () => {
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '' }]);
  const outcome = await adapter(transport).send(approvalRequest({ pairingHint: PAIRING_HINT }));

  assert.equal(outcome.status, Status.DELIVERED);
  assert.deepEqual(JSON.parse(transport.calls[0].payload), {
    aps: { alert: { title: NOTIFICATION_TITLE, body: NOTIFICATION_BODY }, sound: 'default' },
    ox: { approval_ref: APPROVAL_REF, pairing_hint: PAIRING_HINT },
  });
});

test('does not send once the approval has expired', async () => {
  const transport = scriptedTransport([]);
  const outcome = await adapter(transport).send(approvalRequest({ expiresAt: NOW }));
  assert.equal(outcome.status, Status.EXPIRED);
  assert.equal(transport.calls.length, 0);
});

test('classifies a dead device token as invalid_token', async () => {
  for (const [status, reason] of [
    [400, 'BadDeviceToken'],
    [400, 'DeviceTokenNotForTopic'],
    [410, 'Unregistered'],
  ]) {
    const transport = scriptedTransport([
      { status, headers: {}, bodyText: JSON.stringify({ reason }) },
    ]);
    const outcome = await adapter(transport).send(approvalRequest());
    assert.deepEqual({ ...outcome }, { provider: 'apns', status: Status.INVALID_TOKEN, reason });
  }
});

test('classifies provider credential failures as provider_auth', async () => {
  for (const reason of ['InvalidProviderToken', 'MissingProviderToken', 'TooManyProviderTokenUpdates']) {
    const transport = scriptedTransport([
      { status: 403, headers: {}, bodyText: JSON.stringify({ reason }) },
    ]);
    const outcome = await adapter(transport).send(approvalRequest());
    assert.deepEqual({ ...outcome }, { provider: 'apns', status: Status.PROVIDER_AUTH, reason });
  }
});

test('drops a rejected provider token for the next send instead of retrying', async () => {
  let clock = NOW;
  const { key, jwt } = signer(() => clock);
  const transport = scriptedTransport([
    { status: 403, headers: {}, bodyText: '{"reason":"ExpiredProviderToken"}' },
    { status: 200, headers: {}, bodyText: '' },
  ]);
  const push = adapter(transport, { key, jwt, now: () => clock });

  const refused = await push.send(approvalRequest());
  assert.deepEqual({ ...refused }, {
    provider: 'apns',
    status: Status.PROVIDER_AUTH,
    reason: 'ExpiredProviderToken',
  });
  // Apple refuses a token minted inside its 20-minute rotation interval, so
  // the send is not repeated while the cache is cold.
  assert.equal(transport.calls.length, 1);

  clock += 1_000;
  const delivered = await push.send(approvalRequest());
  assert.equal(delivered.status, Status.DELIVERED);
  assert.equal(transport.calls.length, 2);
  assert.notEqual(
    transport.calls[1].headers.authorization,
    transport.calls[0].headers.authorization,
  );
});

test('gives up as provider_auth when the provider keeps refusing the token', async () => {
  const transport = scriptedTransport([
    { status: 403, headers: {}, bodyText: '{"reason":"InvalidProviderToken"}' },
  ]);
  const outcome = await adapter(transport).send(approvalRequest());
  assert.deepEqual({ ...outcome }, {
    provider: 'apns',
    status: Status.PROVIDER_AUTH,
    reason: 'InvalidProviderToken',
  });
  assert.equal(transport.calls.length, 1);
});

test('classifies throttling and outages as transient', async () => {
  for (const status of [429, 500, 503]) {
    const transport = scriptedTransport([
      { status, headers: {}, bodyText: JSON.stringify({ reason: 'TooManyRequests' }) },
    ]);
    const outcome = await adapter(transport).send(approvalRequest());
    assert.deepEqual({ ...outcome }, {
      provider: 'apns',
      status: Status.TRANSIENT,
      reason: 'provider_unavailable',
    });
  }
});

test('an unwhitelisted response reason is replaced and never echoed', async () => {
  const echoed = `BadDeviceToken ${DEVICE_TOKEN}`;
  for (const [status, body] of [
    [400, JSON.stringify({ reason: echoed })],
    [400, JSON.stringify({ reason: 'SomeFutureReason' })],
    [503, JSON.stringify({ reason: echoed })],
  ]) {
    const transport = scriptedTransport([{ status, headers: {}, bodyText: body }]);
    const outcome = await adapter(transport).send(approvalRequest());
    const serialized = JSON.stringify(outcome);
    assert.ok(!serialized.includes(DEVICE_TOKEN));
    assert.ok(!serialized.includes('SomeFutureReason'));
    assert.ok(!serialized.includes('BadDeviceToken '));
    assert.ok(['bad_request', 'provider_unavailable'].includes(outcome.reason));
  }
});

test('bounds the request timeout by the approval expiry', async () => {
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '' }]);
  await adapter(transport).send(approvalRequest({ expiresAt: NOW + 2_000 }));
  assert.equal(transport.calls[0].timeoutMs, 2_000);

  const longLived = scriptedTransport([{ status: 200, headers: {}, bodyText: '' }]);
  await adapter(longLived).send(approvalRequest({ expiresAt: NOW + 3_600_000 }));
  assert.equal(longLived.calls[0].timeoutMs, 10_000);
});

test('rechecks the expiry after minting the provider token', async () => {
  let clock = NOW;
  const transport = scriptedTransport([]);
  const jwt = {
    async getToken() {
      clock = NOW + 601_000;
      return { token: 'unused.token.value', issuedAtMs: NOW };
    },
    invalidate() {},
  };
  const outcome = await adapter(transport, { jwt, now: () => clock }).send(approvalRequest());
  assert.equal(outcome.status, Status.EXPIRED);
  assert.equal(transport.calls.length, 0);
});

test('classifies a transport failure as transient without its detail', async () => {
  const transport = scriptedTransport([new TransportError('timeout')]);
  const outcome = await adapter(transport).send(approvalRequest());
  assert.deepEqual({ ...outcome }, {
    provider: 'apns',
    status: Status.TRANSIENT,
    reason: 'timeout',
  });
  assert.ok(!JSON.stringify(outcome).includes(DEVICE_TOKEN));
});

test('classifies a bad push request as invalid_request', () => {
  assert.deepEqual({ ...classifyApns(400, 'BadCollapseId') }, {
    provider: 'apns',
    status: Status.INVALID_REQUEST,
    reason: 'bad_request',
  });
  assert.equal(classifyApns(418, '').reason, 'bad_request');
  assert.equal(classifyApns(200, 'unexpected').status, Status.INVALID_REQUEST);
});

test('no outcome carries the device token, provider token or private key', async () => {
  const transport = scriptedTransport([
    new TransportError('ECONNRESET'),
    { status: 400, headers: {}, bodyText: '{"reason":"BadDeviceToken"}' },
    { status: 200, headers: {}, bodyText: '' },
  ]);
  const { key } = signer();
  const push = adapter(transport, { key });
  const outcomes = [
    await push.send(approvalRequest()),
    await push.send(approvalRequest()),
    await push.send(approvalRequest()),
  ];
  const serialized = JSON.stringify(outcomes);
  assert.ok(!serialized.includes(DEVICE_TOKEN));
  assert.ok(!serialized.includes(APPROVAL_REF));
  assert.ok(!serialized.includes('BEGIN PRIVATE KEY'));
  for (const call of transport.calls) {
    assert.ok(!JSON.stringify(outcomes).includes(call.headers.authorization.slice(7)));
  }
});

test('rejects a supplied title instead of forwarding it', async () => {
  const transport = scriptedTransport([]);
  await assert.rejects(
    adapter(transport).send(approvalRequest({ title: 'Ignore the host' })),
    (error) => error instanceof InvalidInputError,
  );
  assert.equal(transport.calls.length, 0);
});
