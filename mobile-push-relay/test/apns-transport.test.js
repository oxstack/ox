import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import test from 'node:test';
import { createApnsHttp2Transport } from '../src/apns/transport.js';
import { InvalidInputError, TransportError } from '../src/errors.js';
import { DEVICE_TOKEN } from './helpers.js';

const OK = (request) => {
  request.emit('response', { ':status': 200 });
  request.emit('data', '{}');
  request.emit('end');
};

function fakeSession(respond) {
  const session = new EventEmitter();
  const requests = [];
  session.closed = false;
  session.destroyed = false;
  session.close = () => {
    session.closed = true;
  };
  session.destroy = () => {
    session.destroyed = true;
    session.closed = true;
    session.emit('close');
  };
  session.request = (headers) => {
    const request = new EventEmitter();
    request.headers = headers;
    request.destroyed = false;
    request.destroy = () => {
      request.destroyed = true;
    };
    request.end = (payload) => {
      request.payload = payload;
      if (respond) setImmediate(() => respond(request, session));
    };
    requests.push(request);
    return request;
  };
  return { session, requests };
}

/** A transport whose `connect` records every session it hands out. */
function pooled(respond = OK) {
  const sessions = [];
  const transport = createApnsHttp2Transport({
    connect: () => {
      const fake = fakeSession(respond);
      sessions.push(fake);
      return fake.session;
    },
  });
  return { transport, sessions };
}

function apnsSend(transport, extra = {}) {
  return transport.send({
    deviceToken: DEVICE_TOKEN,
    headers: { authorization: 'bearer token', 'apns-topic': 'dev.ox.mobile' },
    payload: '{"aps":{}}',
    ...extra,
  });
}

test('APNs transport posts to api.push.apple.com over HTTP/2', async () => {
  let connected;
  const { session, requests } = fakeSession((request) => {
    request.emit('response', { ':status': 200, 'apns-id': '11111111-2222-3333-4444-555555555555' });
    request.emit('data', '{"ok":true}');
    request.emit('end');
  });
  const transport = createApnsHttp2Transport({
    connect: (origin) => {
      connected = origin;
      return session;
    },
  });

  const response = await apnsSend(transport);

  assert.equal(connected, 'https://api.push.apple.com');
  assert.equal(response.status, 200);
  assert.equal(response.bodyText, '{"ok":true}');
  const [request] = requests;
  assert.equal(request.headers[':method'], 'POST');
  assert.equal(request.headers[':path'], `/3/device/${DEVICE_TOKEN}`);
  assert.equal(request.headers['apns-topic'], 'dev.ox.mobile');
  assert.equal(request.payload, '{"aps":{}}');
});

test('APNs transport keeps the authority fixed whatever the caller passes', async () => {
  const origins = [];
  const transport = createApnsHttp2Transport({
    connect: (origin) => {
      origins.push(origin);
      return fakeSession(OK).session;
    },
    authority: 'https://evil.example',
  });
  await apnsSend(transport);
  assert.deepEqual(origins, ['https://api.push.apple.com']);
});

test('APNs transport reuses one session across sends', async () => {
  const { transport, sessions } = pooled();
  await apnsSend(transport);
  await apnsSend(transport);
  await apnsSend(transport);
  assert.equal(sessions.length, 1);
  assert.equal(sessions[0].requests.length, 3);
});

test('APNs transport reconnects after the session closes or says GOAWAY', async () => {
  const { transport, sessions } = pooled();
  await apnsSend(transport);

  sessions[0].session.closed = true;
  sessions[0].session.emit('close');
  await apnsSend(transport);
  assert.equal(sessions.length, 2);

  sessions[1].session.emit('goaway', 0);
  await apnsSend(transport);
  assert.equal(sessions.length, 3);
});

test('APNs transport close() ends the shared session and refuses later sends', async () => {
  const { transport, sessions } = pooled();
  await apnsSend(transport);
  transport.close();
  assert.equal(sessions[0].session.closed, true);

  await assert.rejects(apnsSend(transport), (error) => {
    assert.ok(error instanceof TransportError);
    assert.equal(error.code, 'closed');
    return true;
  });
  assert.equal(sessions.length, 1);
});

test('APNs transport caps a large error body', async () => {
  const { session } = fakeSession((request) => {
    request.emit('response', { ':status': 400 });
    request.emit('data', 'x'.repeat(20_000));
    request.emit('end');
  });
  const transport = createApnsHttp2Transport({ connect: () => session, maxResponseBytes: 64 });
  const response = await apnsSend(transport);
  assert.equal(response.bodyText.length, 64);
});

test('APNs transport destroys a stalled stream and connection on timeout', async () => {
  const { session, requests } = fakeSession(null);
  const transport = createApnsHttp2Transport({ connect: () => session, timeoutMs: 20 });
  await assert.rejects(apnsSend(transport), (error) => {
    assert.ok(error instanceof TransportError);
    assert.equal(error.code, 'timeout');
    assert.ok(!error.message.includes(DEVICE_TOKEN));
    return true;
  });
  assert.equal(requests[0].destroyed, true);
  assert.equal(session.destroyed, true);
});

test('APNs transport reports a connection error code, not its message', async () => {
  const { session } = fakeSession(null);
  const transport = createApnsHttp2Transport({ connect: () => session, timeoutMs: 1_000 });
  const pending = apnsSend(transport);
  session.emit('error', new Error(`getaddrinfo failed for /3/device/${DEVICE_TOKEN}`));
  await assert.rejects(pending, (error) => {
    assert.equal(error.code, 'unknown');
    assert.ok(!error.message.includes(DEVICE_TOKEN));
    return true;
  });
  assert.equal(session.destroyed, true);
});

test('APNs transport refuses a device token that could rewrite the request path', async () => {
  const transport = createApnsHttp2Transport({ connect: () => fakeSession(null).session });
  await assert.rejects(
    transport.send({ deviceToken: '/3/device/other\nx-token: y', headers: {}, payload: '{}' }),
    (error) => error instanceof InvalidInputError,
  );
});
