import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import http2 from 'node:http2';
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

test('APNs transport destroys only the stalled stream on timeout', async () => {
  const { session, requests } = fakeSession(null);
  const transport = createApnsHttp2Transport({ connect: () => session, timeoutMs: 20 });
  await assert.rejects(apnsSend(transport), (error) => {
    assert.ok(error instanceof TransportError);
    assert.equal(error.code, 'timeout');
    assert.ok(!error.message.includes(DEVICE_TOKEN));
    return true;
  });
  assert.equal(requests[0].destroyed, true);
  assert.equal(session.destroyed, false);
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

test('an expired stream leaves another send on the same HTTP/2 session running', async (t) => {
  const server = http2.createServer();
  let connections = 0;
  let finishOther;
  let cancelled = false;
  const respondWhenReady = () => {
    if (cancelled && finishOther) finishOther();
  };
  server.on('session', () => { connections += 1; });
  server.on('stream', (stream, headers) => {
    if (headers[':path'].endsWith('/expired')) {
      stream.on('close', () => {
        cancelled = true;
        respondWhenReady();
      });
      return;
    }
    finishOther = () => {
      stream.respond({ ':status': 200 });
      stream.end();
    };
    respondWhenReady();
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const transport = createApnsHttp2Transport({
    connect: () => http2.connect(`http://127.0.0.1:${server.address().port}`),
  });
  t.after(() => {
    transport.close();
    server.close();
  });
  const send = (deviceToken, timeoutMs) =>
    transport.send({ deviceToken, timeoutMs, headers: {}, payload: '{}' });
  const results = await Promise.allSettled([send('expired', 100), send('other', 2_000)]);
  assert.equal(results[0].status, 'rejected');
  assert.equal(results[0].reason.code, 'timeout');
  assert.equal(results[1].status, 'fulfilled');
  assert.equal(results[1].value.status, 200);
  assert.equal(connections, 1);
});

test('a peer reset before headers is a transient transport failure', async (t) => {
  const server = http2.createServer();
  server.on('stream', (stream) => stream.close(http2.constants.NGHTTP2_CANCEL));
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const transport = createApnsHttp2Transport({
    connect: () => http2.connect(`http://127.0.0.1:${server.address().port}`),
  });
  t.after(() => {
    transport.close();
    server.close();
  });
  await assert.rejects(apnsSend(transport), TransportError);
});

test('APNs transport replaces a blackholed HTTP/2 session after a failed PING probe', async () => {
  let connectCount = 0;
  let blackholedSession = null;
  const transport = createApnsHttp2Transport({
    timeoutMs: 25,
    pingTimeoutMs: 20,
    connect: () => {
      connectCount += 1;
      if (connectCount === 1) {
        const { session } = fakeSession(null);
        // Simulate a half-open socket: PING never receives an ACK.
        session.ping = () => true;
        blackholedSession = session;
        return session;
      }
      const { session } = fakeSession(OK);
      session.ping = (cb) => {
        setImmediate(() => cb(null, 1, Buffer.alloc(8)));
        return true;
      };
      return session;
    },
  });

  await assert.rejects(apnsSend(transport), (error) => {
    assert.ok(error instanceof TransportError);
    assert.equal(error.code, 'timeout');
    return true;
  });

  // The retry detects the failed PING probe, drops the dead session, and reconnects.
  const retry = await apnsSend(transport);
  assert.equal(retry.status, 200);
  assert.equal(blackholedSession.destroyed, true);
  assert.equal(connectCount, 2);
});

test('APNs transport probes an idle session before sending and reconnects if dead', async () => {
  let clock = 1_000_000;
  let connectCount = 0;
  let staleSession = null;
  let pings = 0;
  const transport = createApnsHttp2Transport({
    now: () => clock,
    idlePingMs: 60_000,
    pingTimeoutMs: 20,
    connect: () => {
      connectCount += 1;
      if (connectCount === 1) {
        const { session } = fakeSession(OK);
        session.ping = () => {
          pings += 1;
          return true; // Never answers
        };
        staleSession = session;
        return session;
      }
      return fakeSession(OK).session;
    },
  });

  assert.equal((await apnsSend(transport)).status, 200);
  clock += 61_000;
  assert.equal((await apnsSend(transport)).status, 200);
  assert.equal(pings, 1);
  assert.equal(staleSession.destroyed, true);
  assert.equal(connectCount, 2);
});

test('APNs transport bounds each caller independently when joining an in-flight PING probe', async () => {
  let releasePing;
  const { session, requests } = fakeSession(OK);
  session.ping = (cb) => {
    releasePing = () => cb(null, 1, Buffer.alloc(8));
    return true;
  };
  let clock = 1_000_000;
  const transport = createApnsHttp2Transport({
    now: () => clock,
    idlePingMs: 60_000,
    pingTimeoutMs: 500,
    connect: () => session,
  });

  assert.equal((await apnsSend(transport)).status, 200);
  clock += 61_000;

  // Caller A starts the shared idle PING probe with a generous deadline;
  // caller B joins with a short deadline and must time out without sending.
  const callerA = apnsSend(transport, { timeoutMs: 500 });
  const callerB = apnsSend(transport, { timeoutMs: 25 });

  await assert.rejects(callerB, (error) => {
    assert.ok(error instanceof TransportError);
    assert.equal(error.code, 'timeout');
    return true;
  });
  // Only the first request ran before the probe; caller B never opened a stream.
  assert.equal(requests.length, 1);

  releasePing();
  assert.equal((await callerA).status, 200);
  assert.equal(requests.length, 2);
});

test('a short-lived timed-out send does not shorten the shared PING health check', async () => {
  let finishSecond;
  const { session } = fakeSession((request) => {
    if (request.headers[':path'].endsWith('/slow-ok')) {
      finishSecond = () => {
        request.emit('response', { ':status': 200 });
        request.emit('data', '{}');
        request.emit('end');
      };
    }
  });
  session.ping = (cb) => {
    setTimeout(() => cb(null, 50, Buffer.alloc(8)), 55);
    return true;
  };
  const transport = createApnsHttp2Transport({
    pingTimeoutMs: 250,
    connect: () => session,
  });

  const shortSend = apnsSend(transport, { deviceToken: 'short-expiry', timeoutMs: 15 });
  const longSend = apnsSend(transport, { deviceToken: 'slow-ok', timeoutMs: 1_000 });

  await assert.rejects(shortSend, (error) => error instanceof TransportError && error.code === 'timeout');
  // Wait past 2x shortSend's timeout (30ms) while the PING (55ms) is still healthy.
  await new Promise((resolve) => setTimeout(resolve, 75));
  assert.equal(session.destroyed, false);
  finishSecond();
  assert.equal((await longSend).status, 200);
});
