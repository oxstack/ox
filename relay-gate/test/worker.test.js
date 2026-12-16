import assert from 'node:assert/strict';
import { test } from 'node:test';

import { cborDecode, handle, parseCertificate, RelayGate } from '../src/worker.js';

const NOW = 1_800_000_000_000;
const MINUTE = 60_000;
const DAY = 86_400_000;
const HOOK_TOKEN = 'hook-token-for-tests';
const OPERATOR_TOKEN = 'operator-token-for-tests';
const APP_ID = 'TEAM123456.dev.ox.mobile';
const OTHER_ID = 'cd'.repeat(32);
const encoder = new TextEncoder();
const { subtle } = globalThis.crypto;

// ---------------------------------------------------------------------------
// Bytes, DER and CBOR writers. The Worker only reads these formats, so the
// tests bring their own writers.

function concat(...parts) {
  return new Uint8Array(parts.flatMap((part) => [...part]));
}

async function sha256(bytes) {
  return new Uint8Array(await subtle.digest('SHA-256', bytes));
}

const base64 = (bytes) => Buffer.from(bytes).toString('base64');
const base64url = (bytes) => Buffer.from(bytes).toString('base64url');
const hex = (bytes) => Buffer.from(bytes).toString('hex');

function der(tag, ...content) {
  const body = concat(...content);
  if (body.length < 0x80) return concat([tag, body.length], body);
  const size = [];
  for (let rest = body.length; rest > 0; rest = Math.floor(rest / 256)) size.unshift(rest % 256);
  return concat([tag, 0x80 | size.length], size, body);
}

const sequence = (...content) => der(0x30, ...content);
const octets = (bytes) => der(0x04, bytes);
const bits = (bytes) => der(0x03, [0], bytes);
const explicit = (number, ...content) => der(0xa0 | number, ...content);

function integer(bytes) {
  let start = 0;
  while (start < bytes.length - 1 && bytes[start] === 0) start += 1;
  const trimmed = bytes.slice(start);
  return der(0x02, trimmed[0] & 0x80 ? [0] : [], trimmed);
}

function oid(dotted) {
  const [first, second, ...rest] = dotted.split('.').map(Number);
  const body = [first * 40 + second];
  for (const part of rest) {
    const groups = [part & 0x7f];
    for (let left = part >>> 7; left > 0; left >>>= 7) groups.unshift((left & 0x7f) | 0x80);
    body.push(...groups);
  }
  return der(0x06, body);
}

function utcTime(ms) {
  const text = new Date(ms).toISOString().replace(/[-:T]/g, '').slice(2, 14);
  return der(0x17, encoder.encode(`${text}Z`));
}

function name(commonName) {
  return sequence(der(0x31, sequence(oid('2.5.4.3'), der(0x0c, encoder.encode(commonName)))));
}

function ecdsaDer(raw) {
  const half = raw.length / 2;
  return sequence(integer(raw.slice(0, half)), integer(raw.slice(half)));
}

function cbor(value) {
  const head = (major, length) => {
    if (length < 24) return [(major << 5) | length];
    if (length < 256) return [(major << 5) | 24, length];
    return [(major << 5) | 25, length >> 8, length & 0xff];
  };
  if (typeof value === 'number') return Uint8Array.from(head(0, value));
  if (typeof value === 'string') {
    const text = encoder.encode(value);
    return concat(head(3, text.length), text);
  }
  if (value instanceof Uint8Array) return concat(head(2, value.length), value);
  if (Array.isArray(value)) return concat(head(4, value.length), ...value.map(cbor));
  const entries = Object.entries(value);
  return concat(head(5, entries.length), ...entries.flatMap(([key, item]) => [cbor(key), cbor(item)]));
}

// ---------------------------------------------------------------------------
// A certificate chain shaped like Apple's: a P-384 root and intermediate, and
// a P-256 credential certificate that carries the nonce.

const BASIC_CONSTRAINTS = '2.5.29.19';
const KEY_USAGE = '2.5.29.15';
const NONCE_EXTENSION = '1.2.840.113635.100.8.2';
const AUTHORITY = [
  { id: BASIC_CONSTRAINTS, critical: true, value: sequence(der(0x01, [0xff])) },
  { id: KEY_USAGE, critical: true, value: der(0x03, [1, 0x06]) },
];

function ecKeyPair(namedCurve) {
  return subtle.generateKey({ name: 'ECDSA', namedCurve }, true, ['sign', 'verify']);
}

async function certificate({
  subject,
  issuer,
  publicKey,
  signingKey,
  hash = 'SHA-384',
  notBefore = NOW - 365 * DAY,
  notAfter = NOW + 365 * DAY,
  extensions = [],
}) {
  const algorithm = sequence(oid(hash === 'SHA-384' ? '1.2.840.10045.4.3.3' : '1.2.840.10045.4.3.2'));
  const tbs = sequence(
    explicit(0, der(0x02, [2])),
    der(0x02, [1]),
    algorithm,
    name(issuer),
    sequence(utcTime(notBefore), utcTime(notAfter)),
    name(subject),
    new Uint8Array(await subtle.exportKey('spki', publicKey)),
    explicit(3, sequence(...extensions.map(({ id, critical, value }) =>
      sequence(oid(id), critical ? der(0x01, [0xff]) : [], octets(value))))),
  );
  const signature = new Uint8Array(await subtle.sign({ name: 'ECDSA', hash }, signingKey, tbs));
  return sequence(tbs, algorithm, bits(ecdsaDer(signature)));
}

async function authority(rootName = 'Test Attestation Root CA') {
  const rootKeys = await ecKeyPair('P-384');
  const intermediateKeys = await ecKeyPair('P-384');
  return {
    rootKeys,
    intermediateKeys,
    root: await certificate({
      subject: rootName,
      issuer: rootName,
      publicKey: rootKeys.publicKey,
      signingKey: rootKeys.privateKey,
      extensions: AUTHORITY,
    }),
    intermediate: await certificate({
      subject: 'Test Attestation CA 1',
      issuer: rootName,
      publicKey: intermediateKeys.publicKey,
      signingKey: rootKeys.privateKey,
      extensions: AUTHORITY,
    }),
  };
}

const pki = await authority();
const strangers = await authority();

const PRODUCTION = concat(encoder.encode('appattest'), new Uint8Array(7));
const DEVELOPMENT = encoder.encode('appattestdevelop');

function uint32(value) {
  return [value >>> 24, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff];
}

/** A phone: a P-256 key whose identifier is the hash of its public point. */
async function device() {
  const keys = await ecKeyPair('P-256');
  const point = new Uint8Array(await subtle.exportKey('raw', keys.publicKey));
  const id = await sha256(point);
  return { keys, point, id, keyId: base64(id), counter: 0 };
}

/**
 * What `attestKey` returns for `challenge`. Each option replaces one part
 * with a wrong one.
 */
async function attest(phone, challenge, {
  appId = APP_ID,
  counter = 0,
  aaguid = PRODUCTION,
  credentialId = phone.id,
  attestedChallenge = challenge,
  issuer = pki,
  leaf = {},
  intermediate = issuer.intermediate,
  certifiedKey = phone.keys.publicKey,
  nonceExtension = (nonce) => sequence(explicit(1, octets(nonce))),
  format = 'apple-appattest',
} = {}) {
  const authData = concat(
    await sha256(encoder.encode(appId)),
    [0x40],
    uint32(counter),
    aaguid,
    [0, credentialId.length],
    credentialId,
    // The encoded key and the extensions: 138 bytes in Apple's sample, unread here.
    new Uint8Array(138).fill(0xa5),
  );
  const clientDataHash = await sha256(Buffer.from(attestedChallenge, 'base64url'));
  const nonce = await sha256(concat(authData, clientDataHash));
  const credential = await certificate({
    subject: hex(phone.id),
    issuer: 'Test Attestation CA 1',
    publicKey: certifiedKey,
    signingKey: issuer.intermediateKeys.privateKey,
    hash: 'SHA-256',
    notBefore: NOW - DAY,
    notAfter: NOW + 2 * DAY,
    extensions: [
      { id: BASIC_CONSTRAINTS, critical: true, value: sequence() },
      { id: NONCE_EXTENSION, value: nonceExtension(nonce) },
    ],
    ...leaf,
  });
  return base64(cbor({
    fmt: format,
    attStmt: { x5c: [credential, intermediate], receipt: new Uint8Array(300) },
    authData,
  }));
}

function clientData(challenge, endpointIds) {
  return encoder.encode(`ox-relay-gate/vouch/1\n${challenge}\n${endpointIds.join(',')}`);
}

/** What `generateAssertion` returns for the vouch's client data. */
async function assert_(phone, challenge, endpointIds, {
  appId = APP_ID,
  counter = (phone.counter += 1),
  signingKey = phone.keys.privateKey,
} = {}) {
  const authenticatorData = concat(await sha256(encoder.encode(appId)), [0], uint32(counter));
  const nonce = await sha256(concat(authenticatorData, await sha256(clientData(challenge, endpointIds))));
  const signature = new Uint8Array(await subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, signingKey, nonce));
  return base64(cbor({ signature: ecdsaDer(signature), authenticatorData }));
}

// ---------------------------------------------------------------------------
// The Durable Object's storage and namespace, in memory.

function fakeStorage() {
  const values = new Map();
  const state = { alarm: null };
  return {
    values,
    state,
    async get(key) {
      return structuredClone(values.get(key));
    },
    async put(key, value) {
      values.set(key, structuredClone(value));
    },
    async delete(key) {
      const keys = Array.isArray(key) ? key : [key];
      assert.ok(keys.length <= 128, 'storage deletes at most 128 keys in one call');
      for (const each of keys) values.delete(each);
    },
    async list({ prefix = '', startAfter, limit = Infinity } = {}) {
      const keys = [...values.keys()]
        .filter((key) => key.startsWith(prefix) && (startAfter === undefined || key > startAfter))
        .sort();
      return new Map(keys.slice(0, limit).map((key) => [key, structuredClone(values.get(key))]));
    },
    async getAlarm() {
      return state.alarm;
    },
    async setAlarm(time) {
      state.alarm = time;
    },
  };
}

/** One Worker with its gate. `clock.now` is the time for both. */
function world(extraEnv = {}) {
  const clock = { now: NOW };
  const storage = fakeStorage();
  const gate = new RelayGate({ storage }, {}, { now: () => clock.now });
  const requests = [];
  const namespace = {
    idFromName: (name) => `id-of-${name}`,
    get(id) {
      assert.equal(id, 'id-of-gate');
      return {
        fetch(url, init) {
          requests.push(url);
          return gate.fetch(new Request(url, init));
        },
      };
    },
  };
  const env = {
    GATE: namespace,
    RELAY_HOOK_TOKEN: HOOK_TOKEN,
    OPERATOR_TOKEN,
    APPLE_APP_IDS: APP_ID,
    ...extraEnv,
  };
  const send = (request) => handle(request, env, { now: () => clock.now, appAttestRoot: pki.root });

  const post = async (path, body, headers = {}) => {
    const response = await send(new Request(`https://gate.example${path}`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', ...headers },
      ...(body === undefined ? {} : { body: typeof body === 'string' ? body : JSON.stringify(body) }),
    }));
    return { status: response.status, body: await response.json() };
  };
  /** What the relay is told about this id. */
  const admits = async (endpointId, headers = { authorization: `Bearer ${HOOK_TOKEN}` }) => {
    const response = await send(new Request('https://gate.example/v1/admit', {
      method: 'POST',
      headers: { 'x-iroh-endpoint-id': endpointId, 'x-iroh-nodeid': endpointId, ...headers },
    }));
    return { status: response.status, text: await response.text(), type: response.headers.get('content-type') };
  };
  const challenge = async () => (await post('/v1/attest/challenge')).body.challenge;
  /** A phone whose key this gate has registered. */
  const registered = async () => {
    const phone = await device();
    const issued = await challenge();
    const result = await post('/v1/attest/register', {
      platform: 'ios',
      keyId: phone.keyId,
      attestation: await attest(phone, issued),
      challenge: issued,
    });
    assert.deepEqual(result, { status: 200, body: { status: 'registered' } });
    return phone;
  };
  const vouch = async (phone, endpointIds, options) => {
    const issued = await challenge();
    return post('/v1/vouch', {
      platform: 'ios',
      keyId: phone.keyId,
      assertion: await assert_(phone, issued, endpointIds, options),
      challenge: issued,
      endpointIds,
    });
  };
  return { clock, storage, gate, env, requests, send, post, admits, challenge, registered, vouch };
}

const TRUE = { status: 200, text: 'true', type: 'text/plain' };
const FALSE = { status: 200, text: 'false', type: 'text/plain' };

/** A host: an Ed25519 key whose public half is the endpoint id. */
async function host() {
  const keys = await subtle.generateKey({ name: 'Ed25519' }, true, ['sign', 'verify']);
  const endpointId = hex(new Uint8Array(await subtle.exportKey('raw', keys.publicKey)));
  const request = async ({ issuedAt = NOW, signedId = endpointId, signedAt = issuedAt, context = 'ox-relay-gate/pairing/1' } = {}) => {
    const message = encoder.encode(`${context}\n${signedId}\n${signedAt}`);
    const signature = new Uint8Array(await subtle.sign({ name: 'Ed25519' }, keys.privateKey, message));
    return { endpointId, issuedAt, signature: base64url(signature) };
  };
  const sign = async (text) =>
    base64url(new Uint8Array(await subtle.sign({ name: 'Ed25519' }, keys.privateKey, encoder.encode(text))));
  /** The body of an endpoint vouch for `endpointIds`, signed by this key. */
  const endpointVouch = async (endpointIds, { issuedAt = NOW, signedIds = endpointIds, signedAt = issuedAt } = {}) => ({
    endpointId,
    issuedAt,
    endpointIds,
    signature: await sign(`ox-relay-gate/endpoint-vouch/1\n${endpointId}\n${signedAt}\n${signedIds.join(',')}`),
  });
  /** The body of a status question, signed by this key. */
  const status = async ({ issuedAt = NOW, context = 'ox-relay-gate/status/1' } = {}) => ({
    endpointId,
    issuedAt,
    signature: await sign(`${context}\n${endpointId}\n${issuedAt}`),
  });
  const enroll = async (app, issuedAt = NOW) => ({
    app,
    endpointId,
    issuedAt,
    signature: await sign(`ox-relay-gate/enroll/1\n${app}\n${endpointId}\n${issuedAt}`),
  });
  return { endpointId, request, endpointVouch, status, enroll };
}

// ---------------------------------------------------------------------------
// Routing

test('an unknown path is not found and only POST is allowed', async () => {
  const { send } = world();
  for (const path of ['/', '/v1', '/v1/admit/', '/v2/admit', '/v1/attest']) {
    const response = await send(new Request(`https://gate.example${path}`, { method: 'POST' }));
    assert.equal(response.status, 404, path);
    assert.deepEqual(await response.json(), { status: 'not_found' });
  }
  for (const path of ['/v1/admit', '/v1/pairing', '/v1/enroll', '/v1/attest/challenge', '/v1/attest/register', '/v1/vouch', '/v1/operator/vouch', '/v1/endpoint/vouch', '/v1/endpoint/status']) {
    const response = await send(new Request(`https://gate.example${path}`));
    assert.equal(response.status, 405, path);
    assert.equal(response.headers.get('allow'), 'POST');
    assert.deepEqual(await response.json(), { status: 'method_not_allowed' });
  }
});

test('without its Durable Object the Worker says it is not configured', async () => {
  const { post, admits } = world({ GATE: undefined });
  assert.deepEqual(await post('/v1/attest/challenge'), { status: 503, body: { status: 'not_configured' } });
  assert.equal((await admits(OTHER_ID)).status, 503);
});

test('a failing Durable Object denies and never admits', async () => {
  const failing = { idFromName: () => 'id', get: () => ({ fetch: async () => new Response('', { status: 500 }) }) };
  const throwing = { idFromName: () => 'id', get: () => ({ fetch: async () => { throw new Error('gone'); } }) };
  for (const GATE of [failing, throwing]) {
    const { post, admits } = world({ GATE });
    const answer = await admits(OTHER_ID);
    assert.equal(answer.status, 503);
    assert.notEqual(answer.text, 'true');
    assert.deepEqual(await post('/v1/attest/challenge'), { status: 503, body: { status: 'unavailable' } });
  }
});

test('the gate is the one instance named gate', async () => {
  const { admits, requests } = world();
  await admits(OTHER_ID);
  assert.deepEqual(requests, ['https://gate/admitted']);
});

// ---------------------------------------------------------------------------
// /v1/admit

test('the relay hook needs its bearer token', async () => {
  const { admits, post } = world();
  await post('/v1/pairing', await (await host()).request());
  for (const headers of [
    {},
    { authorization: 'Bearer wrong-token' },
    { authorization: `Bearer ${HOOK_TOKEN}x` },
    { authorization: `Bearer ${HOOK_TOKEN.slice(0, -1)}` },
    { authorization: `bearer ${HOOK_TOKEN}` },
    { authorization: HOOK_TOKEN },
    { authorization: 'Bearer ' },
  ]) {
    const answer = await admits(OTHER_ID, headers);
    assert.equal(answer.status, 401, JSON.stringify(headers));
    assert.equal(answer.text, '{"status":"unauthorized"}');
  }
});

test('a Worker without a hook token admits nobody', async () => {
  for (const RELAY_HOOK_TOKEN of [undefined, '']) {
    const { admits } = world({ RELAY_HOOK_TOKEN });
    for (const authorization of ['Bearer ', 'Bearer undefined']) {
      assert.equal((await admits(OTHER_ID, { authorization })).status, 503);
    }
  }
});

test('the hook refuses an id that is not 64 lowercase hex characters', async () => {
  const { admits } = world();
  for (const id of ['', 'ab', 'AB'.repeat(32), 'ab'.repeat(31), 'ab'.repeat(33), 'zz'.repeat(32), `${'ab'.repeat(32)},${'ab'.repeat(32)}`]) {
    const answer = await admits(id);
    assert.equal(answer.status, 400, id);
    assert.equal(answer.text, '{"status":"invalid_request"}');
  }
});

test('the hook reads the endpoint id header, not the deprecated one', async () => {
  const { send } = world();
  const response = await send(new Request('https://gate.example/v1/admit', {
    method: 'POST',
    headers: { authorization: `Bearer ${HOOK_TOKEN}`, 'x-iroh-nodeid': OTHER_ID },
  }));
  assert.equal(response.status, 400);
});

test('an id nobody admitted gets the text false', async () => {
  const { admits } = world();
  assert.deepEqual(await admits(OTHER_ID), FALSE);
});

test('the hook is not rate limited', async () => {
  const { admits } = world({ RATE_LIMIT: { limit: async () => ({ success: false }) } });
  assert.deepEqual(await admits(OTHER_ID), FALSE);
});

// ---------------------------------------------------------------------------
// /v1/pairing

test('a host that signs with its endpoint key is admitted for 15 minutes', async () => {
  const { post, admits, clock } = world();
  const machine = await host();
  assert.deepEqual(await admits(machine.endpointId), FALSE);
  assert.deepEqual(await post('/v1/pairing', await machine.request()), {
    status: 200,
    body: { status: 'admitted', admittedUntil: NOW + 15 * MINUTE },
  });
  assert.deepEqual(await admits(machine.endpointId), TRUE);
  assert.deepEqual(await admits(OTHER_ID), FALSE);

  clock.now = NOW + 15 * MINUTE - 1;
  assert.deepEqual(await admits(machine.endpointId), TRUE);
  clock.now = NOW + 15 * MINUTE;
  assert.deepEqual(await admits(machine.endpointId), FALSE);
});

test('OX and OXE enroll their own keys while ordinary Iroh stays out', async () => {
  const { post, admits, clock } = world();
  const generic = await host();
  assert.equal((await post('/v1/enroll', await generic.enroll('iroh'))).status, 400);
  assert.deepEqual(await admits(generic.endpointId), FALSE);

  for (const app of ['ox', 'oxe']) {
    const machine = await host();
    const request = await machine.enroll(app);
    assert.equal((await post('/v1/enroll', { ...request, endpointId: generic.endpointId })).status, 401);
    assert.equal((await post('/v1/enroll', { ...await machine.request(), app })).status, 401);
    assert.deepEqual(await admits(machine.endpointId), FALSE);
    const expected = { status: 200, body: { status: 'admitted', admittedUntil: NOW + 30 * DAY } };
    assert.deepEqual(await post('/v1/enroll', request), expected);
    assert.deepEqual((await post('/v1/endpoint/status', await machine.status())).body, {
      status: 'admitted', admittedUntil: NOW + 30 * DAY, source: 'endpoint', enrolled: true,
    });
    clock.now = NOW + MINUTE;
    assert.deepEqual(await post('/v1/enroll', request), expected);
    const peer = await host();
    assert.equal((await post('/v1/endpoint/vouch', await machine.endpointVouch([peer.endpointId]))).status, 200);
    assert.deepEqual(await admits(peer.endpointId), TRUE);
    assert.deepEqual(await admits(generic.endpointId), FALSE);
    clock.now = NOW + 30 * DAY;
    assert.deepEqual(await admits(machine.endpointId), FALSE);
    assert.deepEqual(await admits(peer.endpointId), FALSE);
    clock.now = NOW;
  }
});

test('a pairing request is good for five minutes either side of its time', async () => {
  const { post } = world();
  const machine = await host();
  for (const issuedAt of [NOW - 5 * MINUTE, NOW + 5 * MINUTE]) {
    assert.equal((await post('/v1/pairing', await machine.request({ issuedAt }))).status, 200);
  }
  for (const issuedAt of [NOW - 5 * MINUTE - 1, NOW + 5 * MINUTE + 1, 0]) {
    assert.deepEqual(await post('/v1/pairing', await machine.request({ issuedAt })), {
      status: 422,
      body: { status: 'expired' },
    });
  }
});

test('a pairing request signed by anything else is refused', async () => {
  const { post, admits } = world();
  const machine = await host();
  const other = await host();
  const forgeries = [
    // Another key signs for this id.
    { ...(await other.request()), endpointId: machine.endpointId },
    // The signature covers another time, another id or another purpose.
    await machine.request({ signedAt: NOW + 1 }),
    await machine.request({ signedId: other.endpointId }),
    await machine.request({ context: 'ox-relay-gate/pairing/2' }),
    { ...(await machine.request()), signature: base64url(new Uint8Array(64)) },
  ];
  for (const forgery of forgeries) {
    assert.deepEqual(await post('/v1/pairing', forgery), { status: 401, body: { status: 'unauthorized' } });
  }
  // 32 bytes that are not a point on the curve.
  const noKey = { ...(await machine.request()), endpointId: '02' + '00'.repeat(31) };
  assert.equal((await post('/v1/pairing', noKey)).status, 401);
  assert.deepEqual(await admits(machine.endpointId), FALSE);
});

test('a pairing request of the wrong shape is refused', async () => {
  const { post } = world();
  const good = await (await host()).request();
  const bad = [
    undefined,
    '',
    'not json',
    '[]',
    'null',
    {},
    { ...good, extra: 1 },
    { ...good, endpointId: good.endpointId.toUpperCase() },
    { ...good, endpointId: good.endpointId.slice(2) },
    { ...good, endpointId: 7 },
    { ...good, issuedAt: String(NOW) },
    { ...good, issuedAt: NOW + 0.5 },
    { ...good, signature: good.signature.slice(1) },
    { ...good, signature: `${good.signature}A` },
    { ...good, signature: good.signature.replace(/.$/, '+') },
    { ...good, signature: 7 },
    { endpointId: good.endpointId, issuedAt: good.issuedAt },
  ];
  for (const body of bad) {
    assert.deepEqual(await post('/v1/pairing', body), { status: 400, body: { status: 'invalid_request' } },
      JSON.stringify(body));
  }
});

test('a body over the limit is refused, declared or not', async () => {
  const { send } = world();
  const large = JSON.stringify({ endpointId: 'a'.repeat(17_000) });
  const declared = await send(new Request('https://gate.example/v1/pairing', { method: 'POST', body: large }));
  assert.equal(declared.status, 400);
  const stream = new ReadableStream({
    start(controller) {
      controller.enqueue(encoder.encode(large));
      controller.close();
    },
  });
  const streamed = await send(new Request('https://gate.example/v1/pairing', { method: 'POST', body: stream, duplex: 'half' }));
  assert.equal(streamed.status, 400);
});

test('an endpoint id pairs five times in 24 hours', async () => {
  const { post, admits, clock } = world();
  const machine = await host();
  const pair = async () => (await post('/v1/pairing', await machine.request({ issuedAt: clock.now })));
  for (let count = 0; count < 5; count += 1) {
    clock.now = NOW + count * 60 * MINUTE;
    assert.equal((await pair()).status, 200, `pairing ${count + 1}`);
  }
  clock.now = NOW + 5 * 60 * MINUTE;
  assert.deepEqual(await pair(), { status: 429, body: { status: 'rate_limited' } });
  assert.deepEqual(await admits(machine.endpointId), FALSE);

  // Another host has its own count.
  const other = await host();
  assert.equal((await post('/v1/pairing', await other.request({ issuedAt: clock.now }))).status, 200);

  // The first pairing leaves the window 24 hours after it was made.
  clock.now = NOW + DAY - 1;
  assert.equal((await pair()).status, 429);
  clock.now = NOW + DAY;
  assert.equal((await pair()).status, 200);
  assert.equal((await pair()).status, 429);
});

test('only 200 hosts are admitted by a pairing alone at one time', async () => {
  const { post, admits, clock } = world();
  const pair = async (machine) => post('/v1/pairing', await machine.request({ issuedAt: clock.now }));
  const first = await host();
  assert.equal((await pair(first)).status, 200);
  for (let count = 1; count < 200; count += 1) {
    assert.equal((await pair(await host())).status, 200, `host ${count + 1}`);
  }
  const late = await host();
  assert.deepEqual(await pair(late), { status: 503, body: { status: 'busy' } });
  assert.deepEqual(await admits(late.endpointId), FALSE);
  // A host that already holds a place may renew it.
  clock.now = NOW + MINUTE;
  assert.equal((await pair(first)).status, 200);
  // A refusal for lack of room does not use up one of the host's five.
  // Places come back as pairings end.
  clock.now = NOW + 15 * MINUTE + 1;
  for (let count = 0; count < 5; count += 1) assert.equal((await pair(late)).status, count < 5 ? 200 : 429);
  assert.equal((await admits(late.endpointId)).text, 'true');
});

test('a vouch frees the places of the hosts it admits, and a vouched host takes none', async () => {
  const stage = world();
  const { post, clock } = stage;
  const pair = async (machine) => post('/v1/pairing', await machine.request({ issuedAt: clock.now }));
  const machines = [];
  for (let count = 0; count < 200; count += 1) {
    const machine = await host();
    machines.push(machine);
    assert.equal((await pair(machine)).status, 200);
  }
  assert.deepEqual(await pair(await host()), { status: 503, body: { status: 'busy' } });

  // A phone vouches for eight of them: eight places come free.
  const phone = await stage.registered();
  const vouched = machines.slice(0, 8);
  assert.equal((await stage.vouch(phone, vouched.map((machine) => machine.endpointId))).status, 200);
  for (let count = 0; count < 8; count += 1) assert.equal((await pair(await host())).status, 200);
  assert.deepEqual(await pair(await host()), { status: 503, body: { status: 'busy' } });

  // A vouched host that pairs again is answered without taking a place.
  const again = await pair(vouched[0]);
  assert.equal(again.status, 200);
  assert.equal(again.body.admittedUntil, NOW + 30 * DAY);
  assert.deepEqual(await pair(await host()), { status: 503, body: { status: 'busy' } });
});

test('pairing asks its own, tighter limiter when there is one', async () => {
  const asked = [];
  const { post } = world({
    RATE_LIMIT: { limit: async () => (asked.push('general'), { success: true }) },
    PAIRING_LIMIT: { limit: async ({ key }) => (asked.push(`pairing ${key}`), { success: false }) },
  });
  const result = await post('/v1/pairing', await (await host()).request(), { 'cf-connecting-ip': '203.0.113.9' });
  assert.deepEqual(result, { status: 429, body: { status: 'rate_limited' } });
  assert.deepEqual(asked, ['pairing 203.0.113.9']);
});

test('a refused pairing request does not count against the host', async () => {
  const { post } = world();
  const machine = await host();
  for (let count = 0; count < 8; count += 1) {
    assert.equal((await post('/v1/pairing', await machine.request({ signedAt: 1 }))).status, 401);
  }
  assert.equal((await post('/v1/pairing', await machine.request())).status, 200);
});

test('every route but the hook asks the rate limiter, by address', async () => {
  const keys = [];
  const { post } = world({ RATE_LIMIT: { limit: async ({ key }) => (keys.push(key), { success: false }) } });
  const limited = { status: 429, body: { status: 'rate_limited' } };
  const from = { 'cf-connecting-ip': '203.0.113.7' };
  assert.deepEqual(await post('/v1/pairing', await (await host()).request(), from), limited);
  assert.deepEqual(await post('/v1/attest/challenge', undefined, from), limited);
  assert.deepEqual(await post('/v1/attest/register', {}, from), limited);
  assert.deepEqual(await post('/v1/vouch', {}), limited);
  assert.deepEqual(keys, ['203.0.113.7', '203.0.113.7', '203.0.113.7', 'unknown']);
});

// ---------------------------------------------------------------------------
// /v1/attest/challenge

test('a challenge is 32 random bytes, different every time', async () => {
  const { post, storage } = world();
  const first = await post('/v1/attest/challenge');
  const second = await post('/v1/attest/challenge', {});
  assert.equal(first.status, 200);
  assert.deepEqual(Object.keys(first.body), ['challenge']);
  assert.match(first.body.challenge, /^[A-Za-z0-9_-]{43}$/);
  assert.equal(Buffer.from(first.body.challenge, 'base64url').length, 32);
  assert.notEqual(first.body.challenge, second.body.challenge);
  assert.equal(storage.values.get(`chal:${first.body.challenge}`), NOW + 5 * MINUTE);
});

test('a challenge request with content is refused', async () => {
  const { post } = world();
  for (const body of [{ challenge: 'mine' }, '[]', 'x']) {
    assert.deepEqual(await post('/v1/attest/challenge', body), { status: 400, body: { status: 'invalid_request' } });
  }
});

// ---------------------------------------------------------------------------
// /v1/attest/register

/** Registers a new phone with one part of its attestation replaced. */
async function registerWith(options, extraEnv) {
  const stage = world(extraEnv);
  const phone = await device();
  const challenge = await stage.challenge();
  const result = await stage.post('/v1/attest/register', {
    platform: 'ios',
    keyId: phone.keyId,
    attestation: await attest(phone, challenge, options),
    challenge,
  });
  return { ...stage, phone, challenge, result };
}

const rejected = (reason) => ({ status: 403, body: { status: 'attestation_rejected', reason } });

test('a valid attestation registers the key with counter zero', async () => {
  const { result, storage, phone, challenge } = await registerWith();
  assert.deepEqual(result, { status: 200, body: { status: 'registered' } });
  assert.deepEqual(storage.values.get(`key:${phone.keyId}`), {
    publicKey: base64(phone.point),
    counter: 0,
    vouches: [],
    usedAt: NOW,
  });
  assert.equal(storage.values.has(`chal:${challenge}`), false);
});

test('an attestation over another challenge is refused', async () => {
  const stage = world();
  const other = await stage.challenge();
  const { result, storage, phone } = await registerWith({ attestedChallenge: other });
  assert.deepEqual(result, rejected('nonce'));
  assert.equal(storage.values.has(`key:${phone.keyId}`), false);
});

test('an attestation whose nonce extension is another shape is refused', async () => {
  const shapes = [
    (nonce) => octets(nonce),
    (nonce) => sequence(octets(nonce)),
    (nonce) => sequence(explicit(1, octets(nonce)), octets(nonce)),
    (nonce) => sequence(explicit(1, octets(nonce.slice(0, 31)))),
    (nonce) => concat(sequence(explicit(1, octets(nonce))), [0]),
  ];
  for (const nonceExtension of shapes) {
    assert.deepEqual((await registerWith({ nonceExtension })).result, rejected('nonce'));
  }
});

test('an attestation for another app is refused', async () => {
  assert.deepEqual((await registerWith({ appId: 'TEAM123456.dev.ox.other' })).result, rejected('app_id'));
  assert.deepEqual((await registerWith({ appId: 'OTHERTEAM1.dev.ox.mobile' })).result, rejected('app_id'));
});

test('any of the configured app ids is accepted', async () => {
  const env = { APPLE_APP_IDS: `TEAM123456.dev.ox.mobile, TEAM123456.dev.ox.mobile.beta` };
  assert.equal((await registerWith({ appId: 'TEAM123456.dev.ox.mobile.beta' }, env)).result.status, 200);
  assert.equal((await registerWith({}, env)).result.status, 200);
});

test('without valid app ids nothing is registered', async () => {
  for (const APPLE_APP_IDS of [undefined, '', 'dev.ox.mobile', `${APP_ID},`, `${APP_ID},team123456.x`]) {
    const { result } = await registerWith({}, { APPLE_APP_IDS });
    assert.deepEqual(result, { status: 503, body: { status: 'not_configured' } }, String(APPLE_APP_IDS));
  }
});

test('a chain that does not lead to the trusted root is refused', async () => {
  // Signed by an intermediate with the same name under another root.
  assert.deepEqual((await registerWith({ issuer: strangers })).result, rejected('chain'));
  // The right intermediate is presented, but it did not sign the credential.
  assert.deepEqual((await registerWith({ issuer: strangers, intermediate: pki.intermediate })).result, rejected('chain'));
  // The credential is good, but the intermediate presented is another one.
  assert.deepEqual((await registerWith({ intermediate: strangers.intermediate })).result, rejected('chain'));
});

test('a credential certificate signed by a certificate that is no authority is refused', async () => {
  const middle = await ecKeyPair('P-384');
  for (const extensions of [
    [],
    [{ id: BASIC_CONSTRAINTS, critical: true, value: sequence() }],
    [{ id: BASIC_CONSTRAINTS, critical: true, value: sequence(der(0x01, [0])) }],
    // An authority by its constraints whose key may only sign data.
    [AUTHORITY[0], { id: KEY_USAGE, critical: true, value: der(0x03, [7, 0x80]) }],
  ]) {
    const intermediate = await certificate({
      subject: 'Test Attestation CA 1',
      issuer: 'Test Attestation Root CA',
      publicKey: middle.publicKey,
      signingKey: pki.rootKeys.privateKey,
      extensions,
    });
    const issuer = { intermediate, intermediateKeys: middle };
    assert.deepEqual((await registerWith({ issuer })).result, rejected('chain'));
  }
  // The same intermediate key with the authority's extensions is accepted.
  const intermediate = await certificate({
    subject: 'Test Attestation CA 1',
    issuer: 'Test Attestation Root CA',
    publicKey: middle.publicKey,
    signingKey: pki.rootKeys.privateKey,
    extensions: AUTHORITY,
  });
  assert.equal((await registerWith({ issuer: { intermediate, intermediateKeys: middle } })).result.status, 200);
});

test('a certificate outside its dates is refused', async () => {
  assert.deepEqual((await registerWith({ leaf: { notBefore: NOW - 3 * DAY, notAfter: NOW - 1000 } })).result,
    rejected('validity'));
  assert.deepEqual((await registerWith({ leaf: { notBefore: NOW + 1000, notAfter: NOW + DAY } })).result,
    rejected('validity'));
  const lapsed = await certificate({
    subject: 'Test Attestation CA 1',
    issuer: 'Test Attestation Root CA',
    publicKey: pki.intermediateKeys.publicKey,
    signingKey: pki.rootKeys.privateKey,
    notAfter: NOW - 1000,
    extensions: AUTHORITY,
  });
  assert.deepEqual((await registerWith({ intermediate: lapsed })).result, rejected('validity'));
  // The same certificates a second before the end are accepted.
  assert.equal((await registerWith({ leaf: { notBefore: NOW - DAY, notAfter: NOW } })).result.status, 200);
});

test('a certificate for another key than the key id is refused', async () => {
  const other = await device();
  assert.deepEqual((await registerWith({ certifiedKey: other.keys.publicKey })).result, rejected('key_id'));
});

test('a credential id that is not the key id is refused', async () => {
  const other = await device();
  assert.deepEqual((await registerWith({ credentialId: other.id })).result, rejected('credential_id'));
  assert.deepEqual((await registerWith({ credentialId: other.id.slice(0, 16) })).result, rejected('credential_id'));
});

test('an attestation whose counter is not zero is refused', async () => {
  assert.deepEqual((await registerWith({ counter: 1 })).result, rejected('counter'));
});

test('a development key is refused unless the Worker allows it', async () => {
  assert.deepEqual((await registerWith({ aaguid: DEVELOPMENT })).result, rejected('environment'));
  assert.deepEqual((await registerWith({ aaguid: DEVELOPMENT }, { ALLOW_DEVELOPMENT_ATTEST: 'TRUE' })).result,
    rejected('environment'));
  assert.deepEqual((await registerWith({ aaguid: DEVELOPMENT }, { ALLOW_DEVELOPMENT_ATTEST: true })).result,
    rejected('environment'));
  assert.equal((await registerWith({ aaguid: DEVELOPMENT }, { ALLOW_DEVELOPMENT_ATTEST: 'true' })).result.status, 200);
  // Production keys stay good there, and no other value is an environment.
  assert.equal((await registerWith({}, { ALLOW_DEVELOPMENT_ATTEST: 'true' })).result.status, 200);
  assert.deepEqual((await registerWith({ aaguid: new Uint8Array(16) }, { ALLOW_DEVELOPMENT_ATTEST: 'true' })).result,
    rejected('environment'));
});

test('an attestation that is not the expected CBOR is refused', async () => {
  const stage = world();
  const phone = await device();
  const challenge = await stage.challenge();
  const good = Buffer.from(await attest(phone, challenge), 'base64');
  const register = (bytes) => stage.post('/v1/attest/register', {
    platform: 'ios', keyId: phone.keyId, attestation: base64(bytes), challenge,
  });
  const bad = [
    await attest(phone, challenge, { format: 'packed' }).then((text) => Buffer.from(text, 'base64')),
    good.subarray(0, good.length - 1),
    concat(good, [0]),
    cbor({ fmt: 'apple-appattest' }),
    cbor({ fmt: 'apple-appattest', attStmt: { x5c: [new Uint8Array(4)] }, authData: new Uint8Array(100) }),
    cbor({ fmt: 'apple-appattest', attStmt: { x5c: ['a', 'b'] }, authData: new Uint8Array(100) }),
    cbor({ fmt: 'apple-appattest', attStmt: { x5c: [pki.intermediate, pki.intermediate] }, authData: new Uint8Array(86) }),
    cbor(['apple-appattest']),
    Uint8Array.of(0xff),
  ];
  for (const bytes of bad) assert.deepEqual(await register(bytes), rejected('format'));
  // Certificates that are not DER are a broken chain.
  const junk = cbor({ fmt: 'apple-appattest', attStmt: { x5c: [new Uint8Array(40), new Uint8Array(40)] }, authData: new Uint8Array(100) });
  assert.deepEqual(await register(junk), rejected('chain'));
  // None of that used the challenge up.
  assert.equal((await register(good)).status, 200);
});

test('a challenge registers once', async () => {
  const { post, phone, challenge, result } = await registerWith();
  assert.equal(result.status, 200);
  // The same request again, and a second phone with the same challenge.
  const again = { platform: 'ios', keyId: phone.keyId, attestation: await attest(phone, challenge), challenge };
  assert.deepEqual(await post('/v1/attest/register', again), { status: 422, body: { status: 'expired' } });
  const second = await device();
  const reuse = { platform: 'ios', keyId: second.keyId, attestation: await attest(second, challenge), challenge };
  assert.deepEqual(await post('/v1/attest/register', reuse), { status: 422, body: { status: 'expired' } });
});

test('a challenge this Worker did not issue, or issued over five minutes ago, is refused', async () => {
  const { post, storage, clock, challenge } = world();
  const phone = await device();
  const register = async (issued) => post('/v1/attest/register', {
    platform: 'ios', keyId: phone.keyId, attestation: await attest(phone, issued), challenge: issued,
  });
  const invented = base64url(new Uint8Array(32).fill(7));
  assert.deepEqual(await register(invented), { status: 422, body: { status: 'expired' } });

  const late = await challenge();
  clock.now = NOW + 5 * MINUTE;
  assert.deepEqual(await register(late), { status: 422, body: { status: 'expired' } });
  assert.equal(storage.values.has(`key:${phone.keyId}`), false);

  const inTime = await challenge();
  clock.now += 5 * MINUTE - 1;
  assert.equal((await register(inTime)).status, 200);
});

test('registering a known key again keeps its counter', async () => {
  const stage = world();
  const phone = await stage.registered();
  assert.equal((await stage.vouch(phone, [OTHER_ID])).status, 200);
  const challenge = await stage.challenge();
  const again = { platform: 'ios', keyId: phone.keyId, attestation: await attest(phone, challenge), challenge };
  assert.equal((await stage.post('/v1/attest/register', again)).status, 200);
  assert.equal(stage.storage.values.get(`key:${phone.keyId}`).counter, 1);
});

test('a registration of the wrong shape is refused', async () => {
  const { post, challenge } = world();
  const phone = await device();
  const issued = await challenge();
  const good = { platform: 'ios', keyId: phone.keyId, attestation: await attest(phone, issued), challenge: issued };
  const bad = [
    undefined,
    {},
    '[]',
    { ...good, extra: true },
    { ...good, platform: 'macos' },
    { ...good, platform: undefined },
    { ...good, keyId: base64url(phone.id) },
    { ...good, keyId: phone.keyId.slice(0, -1) },
    { ...good, keyId: base64(phone.id.slice(0, 31)) },
    { ...good, keyId: 5 },
    { ...good, attestation: '' },
    { ...good, attestation: `${good.attestation.slice(0, -4)}!!!!` },
    { ...good, attestation: `${good.attestation}A` },
    { ...good, attestation: [good.attestation] },
    { ...good, challenge: `${issued}=` },
    { ...good, challenge: issued.slice(1) },
    { ...good, challenge: 5 },
  ];
  for (const body of bad) {
    assert.deepEqual(await post('/v1/attest/register', body), { status: 400, body: { status: 'invalid_request' } },
      JSON.stringify(body)?.slice(0, 80));
  }
  assert.equal((await post('/v1/attest/register', good)).status, 200);
});

test('Android is not supported yet', async () => {
  const { post } = world();
  const unsupported = { status: 501, body: { status: 'not_supported' } };
  assert.deepEqual(await post('/v1/attest/register', { platform: 'android' }), unsupported);
  assert.deepEqual(await post('/v1/attest/register', { platform: 'android', token: 'anything' }), unsupported);
  assert.deepEqual(await post('/v1/vouch', { platform: 'android', endpointIds: [OTHER_ID] }), unsupported);
});

// ---------------------------------------------------------------------------
// /v1/vouch

const refusedAssertion = (reason) => ({ status: 403, body: { status: 'assertion_rejected', reason } });

test('an attested phone admits endpoint ids for 30 days', async () => {
  const stage = world();
  const phone = await stage.registered();
  const ids = ['01'.repeat(32), '02'.repeat(32), '03'.repeat(32)];
  assert.deepEqual(await stage.vouch(phone, ids), {
    status: 200,
    body: { status: 'admitted', admittedUntil: NOW + 30 * DAY },
  });
  for (const id of ids) assert.deepEqual(await stage.admits(id), TRUE);
  assert.deepEqual(await stage.admits('04'.repeat(32)), FALSE);
  assert.equal(stage.storage.values.get(`key:${phone.keyId}`).counter, 1);

  stage.clock.now = NOW + 30 * DAY - 1;
  for (const id of ids) assert.deepEqual(await stage.admits(id), TRUE);
  stage.clock.now = NOW + 30 * DAY;
  for (const id of ids) assert.deepEqual(await stage.admits(id), FALSE);
});

test('a vouch takes one to eight distinct ids', async () => {
  const stage = world();
  const phone = await stage.registered();
  const ids = Array.from({ length: 9 }, (_, index) => String(index).repeat(64));
  assert.equal((await stage.vouch(phone, ids.slice(0, 8))).status, 200);
  assert.equal((await stage.vouch(phone, ids.slice(0, 1))).status, 200);
  const invalid = { status: 400, body: { status: 'invalid_request' } };
  for (const list of [[], ids, [ids[0], ids[0]], [ids[0], ids[0].toUpperCase().replace(/0/g, 'A')], [ids[0], 5], [ids[0].slice(1)]]) {
    assert.deepEqual(await stage.vouch(phone, list), invalid, JSON.stringify(list).slice(0, 60));
  }
  assert.deepEqual(await stage.admits(ids[8]), FALSE);
});

test('a vouch whose endpoint list was changed after signing is refused', async () => {
  const stage = world();
  const phone = await stage.registered();
  const signed = ['01'.repeat(32), '02'.repeat(32)];
  const attempts = [
    ['01'.repeat(32), '03'.repeat(32)],
    ['01'.repeat(32)],
    [...signed, '03'.repeat(32)],
    [...signed].reverse(),
  ];
  for (const endpointIds of attempts) {
    const challenge = await stage.challenge();
    const body = {
      platform: 'ios',
      keyId: phone.keyId,
      assertion: await assert_(phone, challenge, signed),
      challenge,
      endpointIds,
    };
    assert.deepEqual(await stage.post('/v1/vouch', body), refusedAssertion('signature'));
    // The assertion as it was signed is still good.
    assert.equal((await stage.post('/v1/vouch', { ...body, endpointIds: signed })).status, 200);
  }
  assert.deepEqual(await stage.admits('03'.repeat(32)), FALSE);
});

test('an assertion over another challenge is refused', async () => {
  const stage = world();
  const phone = await stage.registered();
  const signedOver = await stage.challenge();
  const sent = await stage.challenge();
  const body = {
    platform: 'ios',
    keyId: phone.keyId,
    assertion: await assert_(phone, signedOver, [OTHER_ID]),
    challenge: sent,
    endpointIds: [OTHER_ID],
  };
  assert.deepEqual(await stage.post('/v1/vouch', body), refusedAssertion('signature'));
});

test('an assertion signed by another key is refused', async () => {
  const stage = world();
  const phone = await stage.registered();
  const other = await stage.registered();
  assert.deepEqual(await stage.vouch(phone, [OTHER_ID], { signingKey: other.keys.privateKey }),
    refusedAssertion('signature'));
  assert.deepEqual(await stage.admits(OTHER_ID), FALSE);
});

test('an assertion for another app is refused', async () => {
  const stage = world();
  const phone = await stage.registered();
  assert.deepEqual(await stage.vouch(phone, [OTHER_ID], { appId: 'TEAM123456.dev.ox.other' }),
    refusedAssertion('app_id'));
  assert.deepEqual(await stage.admits(OTHER_ID), FALSE);
});

test('a counter that does not increase is refused', async () => {
  const stage = world();
  const phone = await stage.registered();
  assert.deepEqual(await stage.vouch(phone, [OTHER_ID], { counter: 0 }), refusedAssertion('counter'));
  assert.equal((await stage.vouch(phone, [OTHER_ID], { counter: 5 })).status, 200);
  for (const counter of [5, 4, 1]) {
    assert.deepEqual(await stage.vouch(phone, ['01'.repeat(32)], { counter }), refusedAssertion('counter'));
  }
  assert.equal((await stage.vouch(phone, ['01'.repeat(32)], { counter: 6 })).status, 200);
  assert.equal(stage.storage.values.get(`key:${phone.keyId}`).counter, 6);
});

test('the gate refuses a stale counter even when the Worker read an older one', async () => {
  // Two requests can read the key before either is stored.
  const { gate } = world();
  const call = async (operation, input) =>
    (await gate.fetch(new Request(`https://gate/${operation}`, { method: 'POST', body: JSON.stringify(input) }))).json();
  await call('challenge', { challenge: 'one' });
  await call('challenge', { challenge: 'two' });
  await call('challenge', { challenge: 'three' });
  await call('register', { challenge: 'one', keyId: 'key', publicKey: 'point' });
  const vouch = (challenge, counter) => call('vouch', { keyId: 'key', challenge, counter, endpointIds: [OTHER_ID] });
  assert.equal((await vouch('two', 3)).status, 'admitted');
  assert.deepEqual(await vouch('three', 3), { status: 'counter' });
  assert.deepEqual(await vouch('three', 2), { status: 'counter' });
  assert.equal((await vouch('three', 4)).status, 'admitted');
});

test('a vouch cannot be replayed', async () => {
  const stage = world();
  const phone = await stage.registered();
  const challenge = await stage.challenge();
  const body = {
    platform: 'ios',
    keyId: phone.keyId,
    assertion: await assert_(phone, challenge, [OTHER_ID]),
    challenge,
    endpointIds: [OTHER_ID],
  };
  assert.equal((await stage.post('/v1/vouch', body)).status, 200);
  assert.deepEqual(await stage.post('/v1/vouch', body), refusedAssertion('counter'));
});

test('a challenge vouches once, also under a higher counter', async () => {
  const stage = world();
  const phone = await stage.registered();
  const challenge = await stage.challenge();
  const vouchWith = async (endpointIds) => stage.post('/v1/vouch', {
    platform: 'ios',
    keyId: phone.keyId,
    assertion: await assert_(phone, challenge, endpointIds),
    challenge,
    endpointIds,
  });
  assert.equal((await vouchWith([OTHER_ID])).status, 200);
  assert.deepEqual(await vouchWith(['01'.repeat(32)]), { status: 422, body: { status: 'expired' } });
  assert.deepEqual(await stage.admits('01'.repeat(32)), FALSE);
  // The refusal stored nothing: the next assertion may use the next counter.
  assert.equal(stage.storage.values.get(`key:${phone.keyId}`).counter, 1);
});

test('a vouch needs a challenge this Worker issued in the last five minutes', async () => {
  const stage = world();
  const phone = await stage.registered();
  const vouchWith = async (challenge) => stage.post('/v1/vouch', {
    platform: 'ios',
    keyId: phone.keyId,
    assertion: await assert_(phone, challenge, [OTHER_ID]),
    challenge,
    endpointIds: [OTHER_ID],
  });
  const expired = { status: 422, body: { status: 'expired' } };
  assert.deepEqual(await vouchWith(base64url(new Uint8Array(32).fill(9))), expired);
  const late = await stage.challenge();
  stage.clock.now = NOW + 5 * MINUTE;
  assert.deepEqual(await vouchWith(late), expired);
  assert.deepEqual(await stage.admits(OTHER_ID), FALSE);
});

test('a key that was never registered cannot vouch', async () => {
  const stage = world();
  const stranger = await device();
  assert.deepEqual(await stage.vouch(stranger, [OTHER_ID]), { status: 409, body: { status: 'unknown_key' } });
  assert.deepEqual(await stage.admits(OTHER_ID), FALSE);
});

test('an assertion that is not the expected CBOR is refused', async () => {
  const stage = world();
  const phone = await stage.registered();
  const challenge = await stage.challenge();
  const good = Buffer.from(await assert_(phone, challenge, [OTHER_ID]), 'base64');
  const { signature, authenticatorData } = Object.fromEntries(cborDecode(new Uint8Array(good)));
  const send = (bytes) => stage.post('/v1/vouch', {
    platform: 'ios', keyId: phone.keyId, assertion: base64(bytes), challenge, endpointIds: [OTHER_ID],
  });
  for (const bytes of [
    good.subarray(1),
    concat(good, [0]),
    cbor({ signature }),
    cbor({ signature, authenticatorData: authenticatorData.slice(0, 36) }),
    cbor({ signature: 'text', authenticatorData }),
    cbor({ signature: new Uint8Array(81), authenticatorData }),
    cbor([signature, authenticatorData]),
  ]) {
    assert.deepEqual(await send(bytes), refusedAssertion('format'));
  }
  // A signature that is not two DER integers is no signature.
  for (const broken of [signature.slice(1), new Uint8Array(64), sequence(integer(Uint8Array.of(1)))]) {
    assert.deepEqual(await send(cbor({ signature: broken, authenticatorData })), refusedAssertion('signature'));
  }
  assert.equal((await send(good)).status, 200);
});

test('a vouch of the wrong shape is refused', async () => {
  const stage = world();
  const phone = await stage.registered();
  const challenge = await stage.challenge();
  const good = {
    platform: 'ios',
    keyId: phone.keyId,
    assertion: await assert_(phone, challenge, [OTHER_ID]),
    challenge,
    endpointIds: [OTHER_ID],
  };
  for (const body of [
    undefined,
    {},
    { ...good, note: 'hello' },
    { ...good, platform: 'web' },
    { ...good, keyId: 'short' },
    { ...good, assertion: '' },
    { ...good, assertion: 'not base64!' },
    { ...good, challenge: 'short' },
    { ...good, endpointIds: OTHER_ID },
    { ...good, endpointIds: undefined },
  ]) {
    assert.deepEqual(await stage.post('/v1/vouch', body), { status: 400, body: { status: 'invalid_request' } },
      JSON.stringify(body)?.slice(0, 80));
  }
  assert.equal((await stage.post('/v1/vouch', good)).status, 200);
});

test('a key vouches 30 times in 24 hours', async () => {
  const stage = world();
  const phone = await stage.registered();
  for (let count = 0; count < 30; count += 1) {
    stage.clock.now = NOW + count * MINUTE;
    assert.equal((await stage.vouch(phone, [OTHER_ID])).status, 200, `vouch ${count + 1}`);
  }
  stage.clock.now = NOW + 30 * MINUTE;
  assert.deepEqual(await stage.vouch(phone, ['01'.repeat(32)]), { status: 429, body: { status: 'rate_limited' } });
  assert.deepEqual(await stage.admits('01'.repeat(32)), FALSE);
  // The refused vouch did not move the counter, and another phone has its own count.
  assert.equal(stage.storage.values.get(`key:${phone.keyId}`).counter, 30);
  phone.counter = 30;
  assert.equal((await stage.vouch(await stage.registered(), ['01'.repeat(32)])).status, 200);

  stage.clock.now = NOW + DAY - 1;
  assert.equal((await stage.vouch(phone, [OTHER_ID])).status, 429);
  phone.counter = 30;
  stage.clock.now = NOW + DAY;
  assert.equal((await stage.vouch(phone, [OTHER_ID])).status, 200);
});

// ---------------------------------------------------------------------------
// /v1/operator/vouch

const operatorIds = (count) => Array.from({ length: count }, (_, index) => index.toString(16).padStart(64, '0'));
const operator = (post, body, token = OPERATOR_TOKEN, headers = {}) =>
  post('/v1/operator/vouch', body, { authorization: `Bearer ${token}`, ...headers });

test('the operator admits endpoint ids for 30 days', async () => {
  const { post, admits, clock } = world();
  const ids = [OTHER_ID, 'ef'.repeat(32)];
  assert.deepEqual(await admits(ids[0]), FALSE);
  assert.deepEqual(await operator(post, { endpointIds: ids }), {
    status: 200,
    body: { status: 'admitted', admittedUntil: NOW + 30 * DAY },
  });
  for (const id of ids) assert.deepEqual(await admits(id), TRUE);
  assert.deepEqual(await admits('ab'.repeat(32)), FALSE);
  clock.now = NOW + 30 * DAY - 1;
  assert.deepEqual(await admits(ids[1]), TRUE);
  clock.now = NOW + 30 * DAY;
  assert.deepEqual(await admits(ids[1]), FALSE);
});

test('an operator vouch needs the operator token, not the hook token', async () => {
  const { post, admits } = world();
  const body = { endpointIds: [OTHER_ID] };
  const refused = { status: 401, body: { status: 'unauthorized' } };
  for (const headers of [
    {},
    { authorization: `Bearer ${HOOK_TOKEN}` },
    { authorization: `Bearer ${OPERATOR_TOKEN}x` },
    { authorization: `Bearer ${OPERATOR_TOKEN.slice(0, -1)}` },
    { authorization: `bearer ${OPERATOR_TOKEN}` },
    { authorization: OPERATOR_TOKEN },
    { authorization: 'Bearer ' },
  ]) {
    assert.deepEqual(await post('/v1/operator/vouch', body, headers), refused, JSON.stringify(headers));
  }
  assert.deepEqual(await admits(OTHER_ID), FALSE);
});

test('a Worker without an operator token admits nobody by operator vouch', async () => {
  for (const OPERATOR_TOKEN of [undefined, '']) {
    const { post, admits } = world({ OPERATOR_TOKEN });
    for (const token of ['', 'undefined']) {
      assert.deepEqual(await operator(post, { endpointIds: [OTHER_ID] }, token), {
        status: 503,
        body: { status: 'not_configured' },
      });
    }
    assert.deepEqual(await admits(OTHER_ID), FALSE);
  }
});

test('an operator vouch takes one to 64 distinct ids and nothing else', async () => {
  const { post, admits } = world();
  const invalid = { status: 400, body: { status: 'invalid_request' } };
  for (const body of [
    {},
    { endpointIds: [] },
    { endpointIds: operatorIds(65) },
    { endpointIds: [OTHER_ID, OTHER_ID] },
    { endpointIds: ['AB'.repeat(32)] },
    { endpointIds: ['ab'.repeat(31)] },
    { endpointIds: [7] },
    { endpointIds: OTHER_ID },
    { endpointIds: [OTHER_ID], platform: 'ios' },
    [OTHER_ID],
    'not json',
  ]) {
    assert.deepEqual(await operator(post, body), invalid, JSON.stringify(body));
  }
  assert.deepEqual(await admits(OTHER_ID), FALSE);
  const all = operatorIds(64);
  assert.equal((await operator(post, { endpointIds: all })).status, 200);
  for (const id of [all[0], all[63]]) assert.deepEqual(await admits(id), TRUE);
});

test('an operator vouch asks the rate limiter before reading the token', async () => {
  const keys = [];
  const { post, admits } = world({ RATE_LIMIT: { limit: async ({ key }) => (keys.push(key), { success: false }) } });
  assert.deepEqual(
    await operator(post, { endpointIds: [OTHER_ID] }, OPERATOR_TOKEN, { 'cf-connecting-ip': '203.0.113.8' }),
    { status: 429, body: { status: 'rate_limited' } },
  );
  assert.deepEqual(keys, ['203.0.113.8']);
  assert.deepEqual(await admits(OTHER_ID), FALSE);
});

test('an operator vouch lengthens other admissions, frees pairing places and is never shortened', async () => {
  const stage = world();
  const machine = await host();
  assert.equal((await stage.post('/v1/pairing', await machine.request())).status, 200);
  assert.equal((await operator(stage.post, { endpointIds: [machine.endpointId] })).status, 200);
  assert.deepEqual(await stage.storage.get('open'), {});
  assert.deepEqual(await stage.post('/v1/pairing', await machine.request()), {
    status: 200,
    body: { status: 'admitted', admittedUntil: NOW + 30 * DAY },
  });
  stage.clock.now = NOW + DAY;
  assert.equal((await operator(stage.post, { endpointIds: [machine.endpointId] })).body.admittedUntil, NOW + 31 * DAY);
  stage.clock.now = NOW + 31 * DAY - 1;
  assert.deepEqual(await stage.admits(machine.endpointId), TRUE);
});

// ---------------------------------------------------------------------------
// /v1/endpoint/vouch and /v1/endpoint/status

const statusOf = async (stage, machine, options) => stage.post('/v1/endpoint/status', await machine.status(options));
const endpointVouch = async (stage, machine, ids, options) =>
  stage.post('/v1/endpoint/vouch', await machine.endpointVouch(ids, options));
const NOT_ADMITTED = { status: 403, body: { status: 'not_admitted' } };

test('an endpoint learns its own admission and where it came from', async () => {
  const stage = world();
  const machine = await host();
  assert.deepEqual(await statusOf(stage, machine), {
    status: 200,
    body: { status: 'not_admitted', admittedUntil: null },
  });
  await stage.post('/v1/pairing', await machine.request());
  assert.deepEqual(await statusOf(stage, machine), {
    status: 200,
    body: { status: 'admitted', admittedUntil: NOW + 15 * MINUTE, source: 'pairing' },
  });
  const phone = await stage.registered();
  await stage.vouch(phone, [machine.endpointId]);
  assert.deepEqual((await statusOf(stage, machine)).body, {
    status: 'admitted',
    admittedUntil: NOW + 30 * DAY,
    source: 'phone',
  });
  const other = await host();
  await operator(stage.post, { endpointIds: [other.endpointId] });
  assert.equal((await statusOf(stage, other)).body.source, 'operator');
  stage.clock.now = NOW + 30 * DAY;
  assert.deepEqual((await statusOf(stage, machine, { issuedAt: stage.clock.now })).body, {
    status: 'not_admitted',
    admittedUntil: null,
  });
});

test('a status question must be signed by the endpoint, recently, and nothing else', async () => {
  const stage = world();
  const machine = await host();
  const other = await host();
  await operator(stage.post, { endpointIds: [machine.endpointId] });
  // A pairing signature is not a status signature.
  assert.deepEqual(await statusOf(stage, machine, { context: 'ox-relay-gate/pairing/1' }), {
    status: 401,
    body: { status: 'unauthorized' },
  });
  const forged = { ...(await other.status()), endpointId: machine.endpointId };
  assert.deepEqual(await stage.post('/v1/endpoint/status', forged), { status: 401, body: { status: 'unauthorized' } });
  assert.deepEqual(await statusOf(stage, machine, { issuedAt: NOW - 5 * MINUTE - 1 }), {
    status: 422,
    body: { status: 'expired' },
  });
  const invalid = { status: 400, body: { status: 'invalid_request' } };
  const good = await machine.status();
  for (const body of [{}, { ...good, extra: 1 }, { ...good, issuedAt: '1' }, { ...good, signature: 'x' }, 'x']) {
    assert.deepEqual(await stage.post('/v1/endpoint/status', body), invalid, JSON.stringify(body));
  }
});

test('the iPhone, a host and its worker host: the whole chain is admitted until the phone vouch ends', async () => {
  const stage = world();
  const phone = await stage.registered();
  const yoga = await host();
  const yogaClient = await host();
  const n0rpan = await host();
  const desktop = await host();
  // The phone vouches for itself and the host it uses.
  assert.equal((await stage.vouch(phone, ['0a'.repeat(32), yoga.endpointId])).status, 200);
  // The host vouches for the key it dials with, its desktop and the worker host it links to.
  const ids = [yogaClient.endpointId, desktop.endpointId, n0rpan.endpointId];
  stage.clock.now = NOW + DAY;
  assert.deepEqual(await endpointVouch(stage, yoga, ids, { issuedAt: stage.clock.now }), {
    status: 200,
    body: { status: 'admitted', admittedUntil: NOW + 30 * DAY },
  });
  for (const id of ids) assert.deepEqual(await stage.admits(id), TRUE);
  assert.deepEqual((await statusOf(stage, n0rpan, { issuedAt: stage.clock.now })).body, {
    status: 'admitted',
    admittedUntil: NOW + 30 * DAY,
    source: 'endpoint',
  });
  // The worker host vouches further, never past the phone's vouch.
  const n0rpanClient = await host();
  assert.deepEqual(await endpointVouch(stage, n0rpan, [n0rpanClient.endpointId], { issuedAt: stage.clock.now }), {
    status: 200,
    body: { status: 'admitted', admittedUntil: NOW + 30 * DAY },
  });
  // Vouching back around the chain lengthens nothing.
  assert.equal((await endpointVouch(stage, n0rpanClient, [yoga.endpointId, n0rpan.endpointId], { issuedAt: stage.clock.now })).body.admittedUntil, NOW + 30 * DAY);
  assert.equal((await statusOf(stage, yoga, { issuedAt: stage.clock.now })).body.admittedUntil, NOW + 30 * DAY);

  stage.clock.now = NOW + 30 * DAY - 1;
  for (const id of [...ids, n0rpanClient.endpointId, yoga.endpointId]) assert.deepEqual(await stage.admits(id), TRUE);
  stage.clock.now = NOW + 30 * DAY;
  for (const id of [...ids, n0rpanClient.endpointId, yoga.endpointId]) assert.deepEqual(await stage.admits(id), FALSE);
  // With the phone's vouch over, the chain cannot vouch again.
  assert.deepEqual(await endpointVouch(stage, yoga, ids, { issuedAt: stage.clock.now }), NOT_ADMITTED);
  assert.deepEqual(await endpointVouch(stage, n0rpan, [n0rpanClient.endpointId], { issuedAt: stage.clock.now }), NOT_ADMITTED);
});

test('a phone vouching again lets the chain be renewed for as long', async () => {
  const stage = world();
  const phone = await stage.registered();
  const yoga = await host();
  const n0rpan = await host();
  await stage.vouch(phone, [yoga.endpointId]);
  await endpointVouch(stage, yoga, [n0rpan.endpointId]);
  stage.clock.now = NOW + 10 * DAY;
  await stage.vouch(phone, [yoga.endpointId]);
  // Until the host vouches again its peer keeps the old end.
  assert.equal((await statusOf(stage, n0rpan, { issuedAt: stage.clock.now })).body.admittedUntil, NOW + 30 * DAY);
  assert.equal((await endpointVouch(stage, yoga, [n0rpan.endpointId], { issuedAt: stage.clock.now })).body.admittedUntil, NOW + 40 * DAY);
  assert.equal((await statusOf(stage, n0rpan, { issuedAt: stage.clock.now })).body.admittedUntil, NOW + 40 * DAY);
});

test('an endpoint vouch keeps a longer admission the peer already has', async () => {
  const stage = world();
  const phone = await stage.registered();
  const yoga = await host();
  const peer = await host();
  await stage.vouch(phone, [yoga.endpointId]);
  stage.clock.now = NOW + 20 * DAY;
  await operator(stage.post, { endpointIds: [peer.endpointId] });
  assert.equal((await endpointVouch(stage, yoga, [peer.endpointId], { issuedAt: stage.clock.now })).body.admittedUntil, NOW + 30 * DAY);
  assert.deepEqual((await statusOf(stage, peer, { issuedAt: stage.clock.now })).body, {
    status: 'admitted',
    admittedUntil: NOW + 50 * DAY,
    source: 'operator',
  });
  stage.clock.now = NOW + 50 * DAY - 1;
  assert.deepEqual(await stage.admits(peer.endpointId), TRUE);
});

test('an endpoint admitted by a pairing alone, or by nothing, cannot vouch', async () => {
  const stage = world();
  const lonely = await host();
  const paired = await host();
  assert.deepEqual(await endpointVouch(stage, lonely, [OTHER_ID]), NOT_ADMITTED);
  assert.equal((await stage.post('/v1/pairing', await paired.request())).status, 200);
  assert.deepEqual(await endpointVouch(stage, paired, [OTHER_ID]), NOT_ADMITTED);
  assert.deepEqual(await stage.admits(OTHER_ID), FALSE);
  // Its pairing does not lengthen what it may vouch for once a phone has.
  const phone = await stage.registered();
  stage.clock.now = NOW + 30 * DAY - 5 * MINUTE;
  await stage.vouch(phone, [paired.endpointId]);
  assert.equal((await stage.post('/v1/pairing', await paired.request({ issuedAt: stage.clock.now }))).status, 200);
  assert.equal((await endpointVouch(stage, paired, [OTHER_ID], { issuedAt: stage.clock.now })).body.admittedUntil, NOW + 60 * DAY - 5 * MINUTE);
});

test('an expired signer cannot vouch, and a pairing on top does not help', async () => {
  const stage = world();
  const yoga = await host();
  await operator(stage.post, { endpointIds: [yoga.endpointId] });
  stage.clock.now = NOW + 30 * DAY;
  assert.equal((await stage.post('/v1/pairing', await yoga.request({ issuedAt: stage.clock.now }))).status, 200);
  assert.deepEqual(await endpointVouch(stage, yoga, [OTHER_ID], { issuedAt: stage.clock.now }), NOT_ADMITTED);
  assert.deepEqual(await stage.admits(OTHER_ID), FALSE);
});

test('an endpoint vouch is signed by the endpoint over exactly its ids and time', async () => {
  const stage = world();
  const yoga = await host();
  const other = await host();
  await operator(stage.post, { endpointIds: [yoga.endpointId] });
  const unauthorized = { status: 401, body: { status: 'unauthorized' } };
  // The list was changed after signing.
  assert.deepEqual(await endpointVouch(stage, yoga, [OTHER_ID, 'ef'.repeat(32)], { signedIds: [OTHER_ID] }), unauthorized);
  assert.deepEqual(await endpointVouch(stage, yoga, [OTHER_ID], { signedAt: NOW + 1 }), unauthorized);
  // Signed by another key in the name of the admitted one.
  const forged = { ...(await other.endpointVouch([OTHER_ID])), endpointId: yoga.endpointId };
  assert.deepEqual(await stage.post('/v1/endpoint/vouch', forged), unauthorized);
  // A pairing signature is not a vouch.
  const pairing = await yoga.request();
  assert.deepEqual(await stage.post('/v1/endpoint/vouch', { ...pairing, endpointIds: [OTHER_ID] }), unauthorized);
  for (const issuedAt of [NOW - 5 * MINUTE - 1, NOW + 5 * MINUTE + 1]) {
    assert.deepEqual(await endpointVouch(stage, yoga, [OTHER_ID], { issuedAt }), {
      status: 422,
      body: { status: 'expired' },
    });
  }
  assert.deepEqual(await stage.admits(OTHER_ID), FALSE);
});

test('an endpoint vouch takes one to 64 distinct ids and nothing else', async () => {
  const stage = world();
  const yoga = await host();
  await operator(stage.post, { endpointIds: [yoga.endpointId] });
  const invalid = { status: 400, body: { status: 'invalid_request' } };
  const good = await yoga.endpointVouch([OTHER_ID]);
  for (const body of [
    {},
    await yoga.endpointVouch([]),
    await yoga.endpointVouch(operatorIds(65)),
    await yoga.endpointVouch([OTHER_ID, OTHER_ID]),
    await yoga.endpointVouch(['AB'.repeat(32)]),
    { ...good, endpointIds: OTHER_ID },
    { ...good, platform: 'ios' },
    { ...good, endpointId: 'AB'.repeat(32) },
    { ...good, issuedAt: 1.5 },
    { ...good, signature: 'short' },
    'not json',
  ]) {
    assert.deepEqual(await stage.post('/v1/endpoint/vouch', body), invalid, JSON.stringify(body).slice(0, 80));
  }
  const all = operatorIds(64);
  assert.equal((await endpointVouch(stage, yoga, all)).status, 200);
  for (const id of [all[0], all[63]]) assert.deepEqual(await stage.admits(id), TRUE);
});

test('an endpoint vouches 50 times in 24 hours, and a refusal does not count', async () => {
  const stage = world();
  const yoga = await host();
  const lonely = await host();
  for (let count = 0; count < 3; count += 1) assert.deepEqual(await endpointVouch(stage, lonely, [OTHER_ID]), NOT_ADMITTED);
  await operator(stage.post, { endpointIds: [yoga.endpointId, lonely.endpointId] });
  assert.equal((await endpointVouch(stage, lonely, [OTHER_ID])).status, 200);
  for (let count = 0; count < 50; count += 1) {
    stage.clock.now = NOW + count * MINUTE;
    assert.equal((await endpointVouch(stage, yoga, [OTHER_ID], { issuedAt: stage.clock.now })).status, 200, `vouch ${count + 1}`);
  }
  stage.clock.now = NOW + 50 * MINUTE;
  assert.deepEqual(await endpointVouch(stage, yoga, [OTHER_ID], { issuedAt: stage.clock.now }), {
    status: 429,
    body: { status: 'rate_limited' },
  });
  stage.clock.now = NOW + DAY + 1;
  assert.equal((await endpointVouch(stage, yoga, [OTHER_ID], { issuedAt: stage.clock.now })).status, 200);
});

test('endpoint vouches and status ask the rate limiter by address', async () => {
  const keys = [];
  const stage = world({ RATE_LIMIT: { limit: async ({ key }) => (keys.push(key), { success: false }) } });
  const yoga = await host();
  const from = { 'cf-connecting-ip': '203.0.113.5' };
  const limited = { status: 429, body: { status: 'rate_limited' } };
  assert.deepEqual(await stage.post('/v1/endpoint/vouch', await yoga.endpointVouch([OTHER_ID]), from), limited);
  assert.deepEqual(await stage.post('/v1/endpoint/status', await yoga.status(), from), limited);
  assert.deepEqual(keys, ['203.0.113.5', '203.0.113.5']);
});

test('an endpoint vouch frees the pairing places of the ids it admits', async () => {
  const stage = world();
  const yoga = await host();
  const peer = await host();
  await operator(stage.post, { endpointIds: [yoga.endpointId] });
  await stage.post('/v1/pairing', await peer.request());
  assert.deepEqual(Object.keys(await stage.storage.get('open')), [peer.endpointId]);
  await endpointVouch(stage, yoga, [peer.endpointId]);
  assert.deepEqual(await stage.storage.get('open'), {});
});

test('admissions stored before endpoint vouches keep their meaning', async () => {
  const stage = world();
  const vouched = await host();
  const paired = await host();
  const expired = await host();
  // What the previous gate stored: the end alone, and the pairing places.
  stage.storage.values.set(`admit:${vouched.endpointId}`, NOW + 20 * DAY);
  stage.storage.values.set(`admit:${paired.endpointId}`, NOW + 10 * MINUTE);
  stage.storage.values.set(`admit:${expired.endpointId}`, NOW - 1);
  stage.storage.values.set('open', { [paired.endpointId]: NOW + 10 * MINUTE });
  for (const machine of [vouched, paired]) assert.deepEqual(await stage.admits(machine.endpointId), TRUE);
  assert.deepEqual(await stage.admits(expired.endpointId), FALSE);
  assert.deepEqual((await statusOf(stage, vouched)).body, { status: 'admitted', admittedUntil: NOW + 20 * DAY, source: 'phone' });
  assert.deepEqual((await statusOf(stage, paired)).body, { status: 'admitted', admittedUntil: NOW + 10 * MINUTE, source: 'pairing' });
  assert.deepEqual((await statusOf(stage, expired)).body, { status: 'not_admitted', admittedUntil: null });
  // A phone-vouched host from before may vouch; a paired one may not.
  assert.equal((await endpointVouch(stage, vouched, [OTHER_ID])).body.admittedUntil, NOW + 20 * DAY);
  assert.deepEqual(await endpointVouch(stage, paired, [OTHER_ID]), NOT_ADMITTED);
  // A new grant keeps the old end as its own source.
  await operator(stage.post, { endpointIds: [paired.endpointId] });
  assert.deepEqual(stage.storage.values.get(`admit:${paired.endpointId}`), {
    until: NOW + 30 * DAY,
    grants: { pairing: NOW + 10 * MINUTE, operator: NOW + 30 * DAY },
  });
  // The sweep reads both formats.
  stage.clock.now = NOW + 25 * DAY;
  await stage.gate.alarm();
  assert.equal(stage.storage.values.has(`admit:${vouched.endpointId}`), false);
  assert.equal(stage.storage.values.has(`admit:${paired.endpointId}`), true);
});

// ---------------------------------------------------------------------------
// Admissions together

test('a pairing never shortens a vouched admission', async () => {
  const stage = world();
  const machine = await host();
  const phone = await stage.registered();
  assert.equal((await stage.vouch(phone, [machine.endpointId])).status, 200);
  assert.deepEqual(await stage.post('/v1/pairing', await machine.request()), {
    status: 200,
    body: { status: 'admitted', admittedUntil: NOW + 30 * DAY },
  });
  stage.clock.now = NOW + 29 * DAY;
  assert.deepEqual(await stage.admits(machine.endpointId), TRUE);
});

test('a vouch lengthens a pairing admission, and a later vouch a vouch', async () => {
  const stage = world();
  const machine = await host();
  const phone = await stage.registered();
  assert.equal((await stage.post('/v1/pairing', await machine.request())).status, 200);
  assert.equal((await stage.vouch(phone, [machine.endpointId])).status, 200);
  stage.clock.now = NOW + 10 * DAY;
  assert.deepEqual(await stage.admits(machine.endpointId), TRUE);
  assert.deepEqual((await stage.vouch(phone, [machine.endpointId])).body.admittedUntil, NOW + 40 * DAY);
  stage.clock.now = NOW + 40 * DAY - 1;
  assert.deepEqual(await stage.admits(machine.endpointId), TRUE);
});

// ---------------------------------------------------------------------------
// The Durable Object

test('the gate answers only its own operations', async () => {
  const { gate } = world();
  const call = (path, init) => gate.fetch(new Request(`https://gate/${path}`, init));
  assert.equal((await call('admitted')).status, 404);
  assert.equal((await call('constructor', { method: 'POST', body: '{}' })).status, 404);
  assert.equal((await call('alarm', { method: 'POST', body: '{}' })).status, 404);
  assert.equal((await call('admitted', { method: 'POST', body: 'x' })).status, 400);
  const answer = await call('admitted', { method: 'POST', body: JSON.stringify({ endpointId: OTHER_ID }) });
  assert.deepEqual(await answer.json(), { admitted: false });
});

test('the first write schedules the sweep and later writes leave it alone', async () => {
  const { post, storage, clock } = world();
  assert.equal(storage.state.alarm, null);
  await post('/v1/attest/challenge');
  assert.equal(storage.state.alarm, NOW + 15 * MINUTE);
  clock.now = NOW + MINUTE;
  await post('/v1/attest/challenge');
  assert.equal(storage.state.alarm, NOW + 15 * MINUTE);
});

test('the alarm deletes what has expired and keeps the rest', async () => {
  const stage = world();
  const { storage, clock, gate } = stage;
  const machine = await host();
  const phone = await stage.registered();
  const idle = await stage.registered();
  await stage.post('/v1/pairing', await machine.request());
  await stage.vouch(phone, [OTHER_ID]);
  const unused = await stage.challenge();
  const keys = () => [...storage.values.keys()].sort();

  // Nothing has expired yet.
  await gate.alarm();
  assert.deepEqual(keys(), [
    `admit:${OTHER_ID}`,
    `admit:${machine.endpointId}`,
    `chal:${unused}`,
    `key:${idle.keyId}`,
    `key:${phone.keyId}`,
    'open',
    `pair:${machine.endpointId}`,
  ].sort());
  assert.equal(storage.state.alarm, NOW + 15 * MINUTE);

  // The challenge, the pairing admission and its place go; the day's count stays.
  clock.now = NOW + 15 * MINUTE;
  await gate.alarm();
  assert.deepEqual(keys(), [`admit:${OTHER_ID}`, `key:${idle.keyId}`, `key:${phone.keyId}`, `pair:${machine.endpointId}`].sort());
  assert.equal(storage.state.alarm, NOW + 30 * MINUTE);

  clock.now = NOW + DAY;
  await gate.alarm();
  assert.deepEqual(keys(), [`admit:${OTHER_ID}`, `key:${idle.keyId}`, `key:${phone.keyId}`].sort());

  // The phone vouches again later, so its key outlives the idle one.
  clock.now = NOW + 100 * DAY;
  assert.equal((await stage.vouch(phone, [OTHER_ID])).status, 200);
  clock.now = NOW + 180 * DAY - 1;
  assert.equal((await gate.key({ keyId: idle.keyId })).status, 'found');
  clock.now = NOW + 180 * DAY;
  assert.deepEqual(await gate.key({ keyId: idle.keyId }), { status: 'unknown_key' });
  assert.equal(storage.values.has(`key:${idle.keyId}`), true);
  await gate.alarm();
  assert.deepEqual(keys(), [`key:${phone.keyId}`]);
  assert.equal(storage.state.alarm, NOW + 180 * DAY + 15 * MINUTE);

  // With nothing left the alarm is not set again.
  clock.now = NOW + 280 * DAY;
  storage.state.alarm = null;
  await gate.alarm();
  assert.deepEqual(keys(), []);
  assert.equal(storage.state.alarm, null);
});

test('the alarm works through more entries than one page or one delete holds', async () => {
  const { storage, gate, clock } = world();
  for (let index = 0; index < 2500; index += 1) {
    const id = index.toString(16).padStart(64, '0');
    storage.values.set(`admit:${id}`, index % 5 === 0 ? NOW + DAY : NOW - 1);
  }
  storage.values.set('other:entry', 1);
  await gate.alarm();
  assert.equal(storage.values.size, 500);
  assert.ok([...storage.values.values()].every((until) => until === NOW + DAY));
  clock.now = NOW + DAY;
  await gate.alarm();
  assert.equal(storage.values.size, 0);
});

// ---------------------------------------------------------------------------
// The readers

test('the CBOR reader takes definite maps, arrays, text, bytes and integers', () => {
  const decoded = cborDecode(cbor({ a: 1, b: [new Uint8Array([1, 2]), 'x', 300], c: { d: 23 } }));
  assert.deepEqual([...decoded.keys()], ['a', 'b', 'c']);
  assert.equal(decoded.get('a'), 1);
  assert.deepEqual(decoded.get('b'), [new Uint8Array([1, 2]), 'x', 300]);
  assert.equal(decoded.get('c').get('d'), 23);
  assert.equal(cborDecode(Uint8Array.of(0x38, 0x63)), -100);
  assert.equal(cborDecode(Uint8Array.of(0xf5)), true);
});

test('the CBOR reader refuses what App Attest does not use and what is malformed', () => {
  const refused = {
    'nothing': [],
    'trailing byte': [0x01, 0x00],
    'indefinite map': [0xbf, 0x61, 0x61, 0x01, 0xff],
    'indefinite bytes': [0x5f, 0x41, 0x00, 0xff],
    'indefinite array': [0x9f, 0x01, 0xff],
    'tag': [0xc0, 0x01],
    'float': [0xfa, 0, 0, 0, 0],
    'undefined': [0xf7],
    'reserved length': [0x1c],
    'bytes past the end': [0x45, 1, 2, 3],
    'bytes of length 2^32': [0x5a, 0xff, 0xff, 0xff, 0xff],
    'length over 2^53': [0x5b, 0xff, 0, 0, 0, 0, 0, 0, 0],
    'truncated length': [0x59, 0x01],
    'map with a missing value': [0xa1, 0x61, 0x61],
    'map with an integer key': [0xa1, 0x01, 0x01],
    'map with a repeated key': [0xa2, 0x61, 0x61, 0x01, 0x61, 0x61, 0x02],
    'array of 17': [0x91, ...new Array(17).fill(0)],
    'text that is not UTF-8': [0x62, 0xc3, 0x28],
    'six levels': [0x81, 0x81, 0x81, 0x81, 0x81, 0x01],
    'over 64 items': [0x84, ...new Array(4).fill([0x90, ...new Array(16).fill(0)]).flat()],
  };
  for (const [what, bytes] of Object.entries(refused)) {
    assert.throws(() => cborDecode(Uint8Array.from(bytes)), what);
  }
  // Five levels and 52 items are within the limits.
  assert.doesNotThrow(() => cborDecode(Uint8Array.from([0x81, 0x81, 0x81, 0x81, 0x01])));
  assert.doesNotThrow(() => cborDecode(Uint8Array.from([0x83, ...new Array(3).fill([0x90, ...new Array(16).fill(0)]).flat()])));
});

test('the certificate reader takes the test chain and refuses damaged DER', () => {
  const parsed = parseCertificate(pki.intermediate);
  assert.equal(parsed.authority, true);
  assert.equal(parsed.curve.name, 'P-384');
  assert.equal(parsed.notAfter, NOW + 365 * DAY);
  assert.deepEqual(parsed.issuer, parseCertificate(pki.root).subject);

  const good = pki.intermediate;
  const damaged = {
    'empty': new Uint8Array(0),
    'truncated': good.slice(0, good.length - 1),
    'trailing byte': concat(good, [0]),
    'indefinite length': concat([0x30, 0x80], good.slice(4), [0, 0]),
    'length longer than needed': concat([0x30, 0x83, 0x00, good[2], good[3]], good.slice(4)),
    'not a sequence': concat([0x31], good.slice(1)),
    'no signature': sequence(...[good.slice(4, 4 + 10)]),
  };
  for (const [what, bytes] of Object.entries(damaged)) {
    assert.throws(() => parseCertificate(bytes), what);
  }
});

test('the certificate reader refuses what it does not verify', () => {
  const build = (tbsEdit, outerAlgorithm) => {
    const algorithm = sequence(oid('1.2.840.10045.4.3.3'));
    const spki = sequence(sequence(oid('1.2.840.10045.2.1'), oid('1.3.132.0.34')), bits(concat([4], new Uint8Array(96))));
    const parts = {
      version: explicit(0, der(0x02, [2])),
      serial: der(0x02, [1]),
      algorithm,
      issuer: name('a'),
      validity: sequence(utcTime(NOW), utcTime(NOW + DAY)),
      subject: name('b'),
      spki,
      extensions: explicit(3, sequence()),
      ...tbsEdit,
    };
    return sequence(sequence(...Object.values(parts)), outerAlgorithm ?? algorithm, bits(sequence(integer([1]), integer([1]))));
  };
  assert.doesNotThrow(() => parseCertificate(build({})));
  const rsa = sequence(oid('1.2.840.113549.1.1.1'), der(0x05));
  const refused = {
    'an inner algorithm that differs from the outer one': build({}, sequence(oid('1.2.840.10045.4.3.2'))),
    'an RSA key': build({ spki: sequence(rsa, bits(new Uint8Array(97))) }),
    'an unknown curve': build({ spki: sequence(sequence(oid('1.2.840.10045.2.1'), oid('1.3.132.0.35')), bits(concat([4], new Uint8Array(132)))) }),
    'a compressed point': build({ spki: sequence(sequence(oid('1.2.840.10045.2.1'), oid('1.3.132.0.34')), bits(concat([2], new Uint8Array(48)))) }),
    'a point of the wrong length': build({ spki: sequence(sequence(oid('1.2.840.10045.2.1'), oid('1.3.132.0.34')), bits(concat([4], new Uint8Array(64)))) }),
    'a date with month 13': build({ validity: sequence(der(0x17, encoder.encode('261301000000Z')), utcTime(NOW)) }),
    'a date of 30 February': build({ validity: sequence(der(0x17, encoder.encode('260230000000Z')), utcTime(NOW)) }),
    'a date without seconds': build({ validity: sequence(der(0x17, encoder.encode('2601010000Z')), utcTime(NOW)) }),
    'a date with an offset': build({ validity: sequence(der(0x17, encoder.encode('260101000000+0100')), utcTime(NOW)) }),
    'one date': build({ validity: sequence(utcTime(NOW)) }),
    'the same extension twice': build({
      extensions: explicit(3, sequence(sequence(oid(KEY_USAGE), octets([1])), sequence(oid(KEY_USAGE), octets([1])))),
    }),
    'two extension lists': build({ extensions: concat(explicit(3, sequence()), explicit(3, sequence())) }),
  };
  for (const [what, bytes] of Object.entries(refused)) {
    assert.throws(() => parseCertificate(bytes), what);
  }
  // A four-digit year is read as written.
  const far = build({ validity: sequence(utcTime(NOW), der(0x18, encoder.encode('20500101000000Z'))) });
  assert.equal(parseCertificate(far).notAfter, Date.UTC(2050, 0, 1));
  const old = build({ validity: sequence(der(0x17, encoder.encode('500101000000Z')), utcTime(NOW)) });
  assert.equal(parseCertificate(old).notBefore, Date.UTC(1950, 0, 1));
});
