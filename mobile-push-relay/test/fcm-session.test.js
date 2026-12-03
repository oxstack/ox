import assert from 'node:assert/strict';
import test from 'node:test';
import { SESSION_COPY } from '../src/copy.js';
import { InvalidInputError, TransportError } from '../src/errors.js';
import { FcmPushAdapter, buildFcmSessionMessage } from '../src/fcm/adapter.js';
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
const CLICK_ACTION = 'dev.ox.mobile.action.APPROVAL';
// An exact 32-byte base64url digest and the host's `s1_` reference around it.
const SESSION_REF_SUFFIX = 'A'.repeat(43);
const SESSION_REF = `s1_${SESSION_REF_SUFFIX}`;

function adapter(transport, {
  accessTokenProvider = async () => ({ accessToken: ACCESS_TOKEN, expiresAtMs: NOW + 3_600_000 }),
  now = () => NOW,
  targetField,
} = {}) {
  return new FcmPushAdapter({ projectId: PROJECT, accessTokenProvider, transport, now, targetField });
}

function sessionRequest(overrides = {}) {
  return {
    routingToken: DEVICE_TOKEN,
    kind: 'finished',
    eventRef: SESSION_REF,
    expiresAt: NOW + 10 * 60_000,
    pairingHint: PAIRING_HINT,
    ...overrides,
  };
}

for (const kind of Object.keys(SESSION_COPY)) {
  test(`sends the fixed ${kind} copy and exactly the session data`, async () => {
    const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
    const outcome = await adapter(transport).sendSession(sessionRequest({ kind }));

    assert.deepEqual({ ...outcome }, { provider: 'fcm', status: Status.DELIVERED });
    const [call] = transport.calls;
    assert.equal(call.projectId, PROJECT);
    assert.equal(call.accessToken, ACCESS_TOKEN);
    assert.deepEqual(JSON.parse(call.body), {
      message: {
        token: DEVICE_TOKEN,
        notification: { title: SESSION_COPY[kind].title, body: SESSION_COPY[kind].body },
        data: {
          kind,
          session_ref: SESSION_REF_SUFFIX,
          pairing_hint: PAIRING_HINT,
        },
        android: {
          priority: 'high',
          ttl: '600s',
          notification: { click_action: CLICK_ACTION, proxy: 'DENY' },
        },
      },
    });
    assert.equal('approval_ref' in JSON.parse(call.body).message.data, false);
  });
}

test('sends a session to a Firebase installation id', async () => {
  const installationId = 'c123456789AbCDef_-mnoP';
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  const outcome = await adapter(transport, { targetField: 'fid' })
    .sendSession(sessionRequest({ routingToken: installationId, kind: 'goal_reached' }));

  assert.equal(outcome.status, Status.DELIVERED);
  const message = JSON.parse(transport.calls[0].body).message;
  assert.equal(message.fid, installationId);
  assert.equal('token' in message, false);
  assert.deepEqual(message.data, {
    kind: 'goal_reached',
    session_ref: SESSION_REF_SUFFIX,
    pairing_hint: PAIRING_HINT,
  });
});

test('send routes an explicitly typed request and the builder renders the full reference', async () => {
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  const outcome = await adapter(transport).send(sessionRequest({ kind: 'failed' }));

  assert.equal(outcome.status, Status.DELIVERED);
  assert.deepEqual(JSON.parse(transport.calls[0].body).message.data, {
    kind: 'failed',
    session_ref: SESSION_REF_SUFFIX,
    pairing_hint: PAIRING_HINT,
  });
  assert.deepEqual(
    buildFcmSessionMessage({
      routingToken: DEVICE_TOKEN,
      kind: 'finished',
      eventRef: SESSION_REF,
      pairingHint: PAIRING_HINT,
      ttlSeconds: 5,
    }).message.data,
    {
      kind: 'finished',
      session_ref: SESSION_REF_SUFFIX,
      pairing_hint: PAIRING_HINT,
    },
  );
});

test('rejects bad kinds, references, hints and custom copy before a token or transport', async () => {
  const bad = [
    [sessionRequest({ kind: 'approval' }), 'kind'],
    [sessionRequest({ kind: 'question' }), 'kind'],
    [sessionRequest({ kind: 'unknown' }), 'kind'],
    [sessionRequest({ kind: 5 }), 'kind'],
    [sessionRequest({ kind: undefined }), 'kind'],
    [sessionRequest({ eventRef: SESSION_REF_SUFFIX }), 'eventRef'],
    [sessionRequest({ eventRef: 's1_short' }), 'eventRef'],
    [sessionRequest({ eventRef: `s1_${'A'.repeat(42)}` }), 'eventRef'],
    [sessionRequest({ eventRef: `s1_${'A'.repeat(44)}` }), 'eventRef'],
    [sessionRequest({ eventRef: `s1_${'A'.repeat(42)}B` }), 'eventRef'],
    [sessionRequest({ eventRef: `S1_${SESSION_REF_SUFFIX}` }), 'eventRef'],
    [sessionRequest({ eventRef: 5 }), 'eventRef'],
    [sessionRequest({ pairingHint: undefined }), 'pairingHint'],
    [sessionRequest({ pairingHint: null }), 'pairingHint'],
    [sessionRequest({ pairingHint: '' }), 'pairingHint'],
    [sessionRequest({ pairingHint: `${PAIRING_HINT}=` }), 'pairingHint'],
    [sessionRequest({ pairingHint: `${PAIRING_HINT.slice(0, -1)}R` }), 'pairingHint'],
    [sessionRequest({ expiresAt: 'soon' }), 'expiresAt'],
    [sessionRequest({ title: 'Caller text' }), 'field'],
    [sessionRequest({ body: 'Caller text' }), 'field'],
    [sessionRequest({ copy: { title: 'x', body: 'y' } }), 'field'],
    [sessionRequest({ approvalRef: APPROVAL_REF }), 'field'],
  ];

  let asked = 0;
  const transport = scriptedTransport([]);
  const push = adapter(transport, {
    accessTokenProvider: async () => {
      asked += 1;
      return ACCESS_TOKEN;
    },
  });
  for (const [request, field] of bad) {
    await assert.rejects(
      push.sendSession(request),
      (error) => error instanceof InvalidInputError && error.field === field,
      JSON.stringify(request),
    );
  }
  assert.equal(asked, 0);
  assert.equal(transport.calls.length, 0);
});

test('does not send an expired session or ask for a token', async () => {
  let asked = 0;
  const transport = scriptedTransport([]);
  const outcome = await adapter(transport, {
    accessTokenProvider: async () => {
      asked += 1;
      return ACCESS_TOKEN;
    },
  }).sendSession(sessionRequest({ expiresAt: NOW - 1 }));

  assert.deepEqual({ ...outcome }, {
    provider: 'fcm',
    status: Status.EXPIRED,
    reason: 'expires_at_passed',
  });
  assert.equal(asked, 0);
  assert.equal(transport.calls.length, 0);
});

test('refuses an oversized session payload before asking for an access token', async () => {
  let asked = 0;
  const transport = scriptedTransport([]);
  const outcome = await adapter(transport, {
    accessTokenProvider: async () => {
      asked += 1;
      return ACCESS_TOKEN;
    },
  }).sendSession(sessionRequest({ routingToken: 'a'.repeat(4096) }));

  assert.deepEqual({ ...outcome }, {
    provider: 'fcm',
    status: Status.INVALID_REQUEST,
    reason: 'payload_too_large',
  });
  assert.equal(asked, 0);
  assert.equal(transport.calls.length, 0);
});

test('bounds the session ttl and timeout by the expiry', async () => {
  const transport = scriptedTransport([{ status: 200, headers: {}, bodyText: '{}' }]);
  await adapter(transport).sendSession(sessionRequest({ expiresAt: NOW + 4_000 }));

  assert.equal(JSON.parse(transport.calls[0].body).message.android.ttl, '4s');
  assert.equal(transport.calls[0].timeoutMs, 4_000);
});

test('classifies a provider answer for a session like any FCM alert', async () => {
  const unregistered = JSON.stringify({
    error: {
      code: 404,
      status: 'NOT_FOUND',
      message: '',
      details: [
        {
          '@type': 'type.googleapis.com/google.firebase.fcm.v1.FcmError',
          errorCode: 'UNREGISTERED',
        },
      ],
    },
  });
  const transport = scriptedTransport([
    { status: 404, headers: {}, bodyText: unregistered },
    new TransportError('ENOTFOUND'),
  ]);
  const push = adapter(transport);

  const invalid = await push.sendSession(sessionRequest());
  assert.equal(invalid.status, Status.INVALID_TOKEN);
  assert.equal(invalid.reason, 'UNREGISTERED');

  const offline = await push.sendSession(sessionRequest({ kind: 'failed' }));
  assert.deepEqual({ ...offline }, {
    provider: 'fcm',
    status: Status.TRANSIENT,
    reason: 'ENOTFOUND',
  });
});

test('keeps the approval payload byte-for-byte', async () => {
  const transport = scriptedTransport([
    { status: 200, headers: {}, bodyText: '{}' },
    { status: 200, headers: {}, bodyText: '{}' },
  ]);
  const push = adapter(transport);

  const plain = await push.send(approvalRequest());
  assert.deepEqual({ ...plain }, { provider: 'fcm', status: Status.DELIVERED });
  assert.equal(
    transport.calls[0].body,
    `{"message":{"token":"${DEVICE_TOKEN}","notification":{"title":"OX needs your approval","body":"Open OX to review this request."},"data":{"approval_ref":"${APPROVAL_REF}"},"android":{"priority":"high","ttl":"600s","notification":{"click_action":"dev.ox.mobile.action.APPROVAL","proxy":"DENY"}}}}`,
  );

  const hinted = await push.send(approvalRequest({ pairingHint: PAIRING_HINT }));
  assert.deepEqual({ ...hinted }, { provider: 'fcm', status: Status.DELIVERED });
  assert.equal(
    transport.calls[1].body,
    `{"message":{"token":"${DEVICE_TOKEN}","notification":{"title":"OX needs your approval","body":"Open OX to review this request."},"data":{"approval_ref":"${APPROVAL_REF}","pairing_hint":"${PAIRING_HINT}"},"android":{"priority":"high","ttl":"600s","notification":{"click_action":"dev.ox.mobile.action.APPROVAL","proxy":"DENY"}}}}`,
  );
});
