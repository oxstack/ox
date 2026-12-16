// OX relay gate: decides which iroh endpoint ids the OX relay admits.
//
// `iroh-relay` asks `/v1/admit` about every endpoint that connects, after it
// has checked that the client owns the key. An id is admitted while it has an
// unexpired admission.
//
// - OX and OXE can enroll their own endpoint keys for 30 days.
// - A phone proves with Apple App Attest that it runs the signed OX app, then
//   vouches for endpoint ids: its own and its hosts'. Those last 30 days.
// - A host that opens a pairing signs a request with its endpoint key and is
//   admitted for 15 minutes, a few times a day. That covers the first pairing,
//   before any phone can vouch for it.
// - The relay's operator vouches with a secret token for the endpoint ids of
//   their own hosts and devices. Those last 30 days. An OX host given the
//   token does this for itself and everything paired with it.
// - An endpoint that a phone, the operator or another such endpoint vouched
//   for vouches with its own key for the endpoints it works with: an OX host
//   for its devices and the hosts it links to. Those last until the signer's
//   own admission ends, so every chain ends when the phone's or operator's
//   vouch at its root does.
//
// The code is public, so nothing here depends on a secret shipped in a client.
// All state lives in one SQLite-backed Durable Object, because an admission
// must be visible to the relay's next request from any location.
//
// One file, no dependencies: it is uploaded as a single module.

const ADMIT_PAIRING_MS = 15 * 60_000;
const DAY_MS = 86_400_000;
const ADMIT_VOUCH_MS = 30 * DAY_MS;
const CHALLENGE_MS = 5 * 60_000;
/** A pairing request is signed over its own time, which may be this far off. */
const PAIRING_SKEW_MS = 5 * 60_000;
const PAIRINGS_PER_DAY = 5;
// Hosts admitted by a pairing alone, at one time. Anyone can make a key and
// sign with it, so this bounds what the relay carries for unvouched keys.
const MAX_OPEN_PAIRINGS = 200;
const VOUCHES_PER_DAY = 30;
const MAX_ENDPOINT_IDS = 8;
const MAX_OPERATOR_IDS = 64;
const MAX_ENDPOINT_VOUCH_IDS = 64;
const ENDPOINT_VOUCHES_PER_DAY = 50;
/** An attested key nobody has used for this long is forgotten. */
const KEY_IDLE_MS = 180 * DAY_MS;
const SWEEP_INTERVAL_MS = 15 * 60_000;
const SWEEP_PAGE = 1000;
/** `ctx.storage.delete` takes at most this many keys in one call. */
const DELETE_BATCH = 128;
/** Apple's sample attestation is 5.9 kB, 7.9 kB as base64. */
const MAX_BODY_BYTES = 16 * 1024;
const MAX_APP_IDS = 8;

const ENROLLMENT_CONTEXT = 'ox-relay-gate/enroll/1';
const PAIRING_CONTEXT = 'ox-relay-gate/pairing/1';
const VOUCH_CONTEXT = 'ox-relay-gate/vouch/1';
const ENDPOINT_VOUCH_CONTEXT = 'ox-relay-gate/endpoint-vouch/1';
const STATUS_CONTEXT = 'ox-relay-gate/status/1';

/**
 * Where an admission came from. `pairing` alone never lets an endpoint vouch;
 * the others do, until they end.
 */
const SOURCES = ['phone', 'operator', 'endpoint', 'enrollment', 'pairing'];
const VOUCHING_SOURCES = ['phone', 'operator', 'endpoint', 'enrollment'];

const ENROLLMENT_FIELDS = new Set(['app', 'endpointId', 'issuedAt', 'signature']);
const PAIRING_FIELDS = new Set(['endpointId', 'issuedAt', 'signature']);
const REGISTER_FIELDS = new Set(['platform', 'keyId', 'attestation', 'challenge']);
const VOUCH_FIELDS = new Set(['platform', 'keyId', 'assertion', 'challenge', 'endpointIds']);
const OPERATOR_FIELDS = new Set(['endpointIds']);
const ENDPOINT_VOUCH_FIELDS = new Set(['endpointId', 'issuedAt', 'endpointIds', 'signature']);
const ENDPOINT_ID = /^[0-9a-f]{64}$/;
const BASE64URL_32 = /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/;
const BASE64URL_64 = /^[A-Za-z0-9_-]{85}[AQgw]$/;
/** Apple hands the app its key id as padded base64 of a SHA-256 hash. */
const KEY_ID = /^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$/;
const BASE64 = /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/;
const APP_ID = /^[A-Z0-9]{10}\.[A-Za-z0-9.-]{1,155}$/;

const AAGUID_PRODUCTION = new Uint8Array([0x61, 0x70, 0x70, 0x61, 0x74, 0x74, 0x65, 0x73, 0x74, 0, 0, 0, 0, 0, 0, 0]);
const AAGUID_DEVELOPMENT = new TextEncoder().encode('appattestdevelop');

// Object identifiers, as the hex of their DER content bytes.
const OID_EC_PUBLIC_KEY = '2a8648ce3d0201'; // 1.2.840.10045.2.1
const OID_BASIC_CONSTRAINTS = '551d13'; // 2.5.29.19
const OID_KEY_USAGE = '551d0f'; // 2.5.29.15
const OID_APP_ATTEST_NONCE = '2a864886f763640802'; // 1.2.840.113635.100.8.2
const CURVES = new Map([
  ['2a8648ce3d030107', { name: 'P-256', size: 32 }], // 1.2.840.10045.3.1.7
  ['2b81040022', { name: 'P-384', size: 48 }], // 1.3.132.0.34
]);
const SIGNATURE_HASHES = new Map([
  ['2a8648ce3d040302', 'SHA-256'], // ecdsa-with-SHA256, 1.2.840.10045.4.3.2
  ['2a8648ce3d040303', 'SHA-384'], // ecdsa-with-SHA384, 1.2.840.10045.4.3.3
]);

// Apple App Attestation Root CA, from
// https://www.apple.com/certificateauthority/Apple_App_Attestation_Root_CA.pem
// SHA-256 fingerprint of the certificate:
// 1C:B9:82:3B:A2:8B:A6:AD:2D:33:A0:06:94:1D:E2:AE:4F:51:3E:F1:D4:E8:31:B9:F7:E0:FA:7B:62:42:C9:32
// Valid from 2020-03-18 to 2045-03-15.
export const APPLE_APP_ATTESTATION_ROOT_CA =
  'MIICITCCAaegAwIBAgIQC/O+DvHN0uD7jG5yH2IXmDAKBggqhkjOPQQDAzBSMSYw' +
  'JAYDVQQDDB1BcHBsZSBBcHAgQXR0ZXN0YXRpb24gUm9vdCBDQTETMBEGA1UECgwK' +
  'QXBwbGUgSW5jLjETMBEGA1UECAwKQ2FsaWZvcm5pYTAeFw0yMDAzMTgxODMyNTNa' +
  'Fw00NTAzMTUwMDAwMDBaMFIxJjAkBgNVBAMMHUFwcGxlIEFwcCBBdHRlc3RhdGlv' +
  'biBSb290IENBMRMwEQYDVQQKDApBcHBsZSBJbmMuMRMwEQYDVQQIDApDYWxpZm9y' +
  'bmlhMHYwEAYHKoZIzj0CAQYFK4EEACIDYgAERTHhmLW07ATaFQIEVwTtT4dyctdh' +
  'NbJhFs/Ii2FdCgAHGbpphY3+d8qjuDngIN3WVhQUBHAoMeQ/cLiP1sOUtgjqK9au' +
  'Yen1mMEvRq9Sk3Jm5X8U62H+xTD3FE9TgS41o0IwQDAPBgNVHRMBAf8EBTADAQH/' +
  'MB0GA1UdDgQWBBSskRBTM72+aEH/pwyp5frq5eWKoTAOBgNVHQ8BAf8EBAMCAQYw' +
  'CgYIKoZIzj0EAwMDaAAwZQIwQgFGnByvsiVbpTKwSga0kP0e8EeDS4+sQmTvb7vn' +
  '53O5+FRXgeLhpJ06ysC5PrOyAjEAp5U4xDgEgllF7En3VcE3iexZZtKeYnpqtijV' +
  'oyFraWVIyd/dganmrduC1bmTBGwD';

const ROUTES = new Map([
  ['/v1/admit', admit],
  ['/v1/pairing', pairing],
  ['/v1/enroll', enroll],
  ['/v1/attest/challenge', challenge],
  ['/v1/attest/register', register],
  ['/v1/vouch', vouch],
  ['/v1/operator/vouch', operatorVouch],
  ['/v1/endpoint/vouch', endpointVouch],
  ['/v1/endpoint/status', endpointStatus],
]);

/** An empty request body, as opposed to one that is not JSON. */
const EMPTY = Symbol('empty');

export default {
  async fetch(request, env) {
    return handle(request, env);
  },
};

/**
 * `deps` lets a test replace the clock, the random source and the trusted
 * App Attest root (DER bytes).
 */
export async function handle(request, env, deps = {}) {
  const route = ROUTES.get(new URL(request.url).pathname);
  if (!route) return reply(404, 'not_found');
  if (request.method !== 'POST') return reply(405, 'method_not_allowed', {}, { allow: 'POST' });
  if (!env.GATE) return reply(503, 'not_configured');
  const context = {
    now: deps.now ?? Date.now,
    root: deps.appAttestRoot ?? fromBase64(APPLE_APP_ATTESTATION_ROOT_CA),
    randomBytes: deps.randomBytes ?? ((length) => crypto.getRandomValues(new Uint8Array(length))),
    gate: gateClient(env.GATE),
  };
  try {
    return await route(request, env, context);
  } catch {
    return reply(503, 'unavailable');
  }
}

/**
 * The relay's question. Anything but `200` with the text `true` denies, so a
 * failure here closes the relay to new connections; it never opens it.
 */
async function admit(request, env, { gate }) {
  const token = env.RELAY_HOOK_TOKEN;
  if (typeof token !== 'string' || token === '') return reply(503, 'not_configured');
  if (!(await bearer(request, token))) return reply(401, 'unauthorized');
  const endpointId = request.headers.get('x-iroh-endpoint-id') ?? '';
  if (!ENDPOINT_ID.test(endpointId)) return reply(400, 'invalid_request');
  const answer = await gate('admitted', { endpointId });
  return new Response(answer.admitted === true ? 'true' : 'false', {
    status: 200,
    headers: { 'content-type': 'text/plain', 'cache-control': 'no-store' },
  });
}

/** A host admits itself for a short time by signing with its endpoint key. */
async function pairing(request, env, { now, gate }) {
  if (!(await withinRateLimit(request, env, env.PAIRING_LIMIT ?? env.RATE_LIMIT))) return reply(429, 'rate_limited');
  const input = await readBody(request);
  if (!hasOnly(input, PAIRING_FIELDS)) return reply(400, 'invalid_request');
  const { endpointId, issuedAt, signature } = input;
  if (typeof endpointId !== 'string' || !ENDPOINT_ID.test(endpointId)) return reply(400, 'invalid_request');
  if (!Number.isSafeInteger(issuedAt)) return reply(400, 'invalid_request');
  if (typeof signature !== 'string' || !BASE64URL_64.test(signature)) return reply(400, 'invalid_request');
  if (Math.abs(now() - issuedAt) > PAIRING_SKEW_MS) return reply(422, 'expired');
  if (!(await signedBy(endpointId, signature, `${PAIRING_CONTEXT}\n${endpointId}\n${issuedAt}`))) {
    return reply(401, 'unauthorized');
  }

  // The count is per endpoint id and only a signed request reaches it, so
  // nobody else can use up a host's pairings.
  const result = await gate('pair', { endpointId });
  if (result.status === 'rate_limited') return reply(429, 'rate_limited');
  if (result.status === 'busy') return reply(503, 'busy');
  return reply(200, 'admitted', { admittedUntil: result.admittedUntil });
}

/** An endpoint explicitly opts in to this relay from OX or OXE. */
async function enroll(request, env, { now, gate }) {
  if (!(await withinRateLimit(request, env))) return reply(429, 'rate_limited');
  const input = await readBody(request);
  if (!hasOnly(input, ENROLLMENT_FIELDS)) return reply(400, 'invalid_request');
  const { app, endpointId, issuedAt, signature } = input;
  if ((app !== 'ox' && app !== 'oxe') || !validSigned(endpointId, issuedAt, signature)) {
    return reply(400, 'invalid_request');
  }
  if (Math.abs(now() - issuedAt) > PAIRING_SKEW_MS) return reply(422, 'expired');
  const message = `${ENROLLMENT_CONTEXT}\n${app}\n${endpointId}\n${issuedAt}`;
  if (!(await signedBy(endpointId, signature, message))) return reply(401, 'unauthorized');

  const result = await gate('enroll', { endpointId, issuedAt });
  return reply(200, 'admitted', { admittedUntil: result.admittedUntil });
}

async function challenge(request, env, { gate, randomBytes }) {
  if (!(await withinRateLimit(request, env))) return reply(429, 'rate_limited');
  const input = await readBody(request);
  if (input !== EMPTY && !hasOnly(input, new Set())) return reply(400, 'invalid_request');
  const value = toBase64url(randomBytes(32));
  await gate('challenge', { challenge: value });
  return json(200, { challenge: value });
}

async function register(request, env, { now, root, gate }) {
  if (!(await withinRateLimit(request, env))) return reply(429, 'rate_limited');
  const input = await readBody(request);
  if (isRecord(input) && input.platform === 'android') return reply(501, 'not_supported');
  if (!hasOnly(input, REGISTER_FIELDS)) return reply(400, 'invalid_request');
  const { platform, keyId, attestation, challenge: issued } = input;
  if (platform !== 'ios') return reply(400, 'invalid_request');
  if (typeof keyId !== 'string' || !KEY_ID.test(keyId)) return reply(400, 'invalid_request');
  if (typeof attestation !== 'string' || attestation === '' || !BASE64.test(attestation)) {
    return reply(400, 'invalid_request');
  }
  if (typeof issued !== 'string' || !BASE64URL_32.test(issued)) return reply(400, 'invalid_request');
  const appIds = readAppIds(env);
  if (!appIds) return reply(503, 'not_configured');

  let publicKey;
  try {
    publicKey = await verifyAttestation({
      attestation: fromBase64(attestation),
      keyId: fromBase64(keyId),
      clientDataHash: await sha256(fromBase64url(issued)),
      appIds,
      allowDevelopment: env.ALLOW_DEVELOPMENT_ATTEST === 'true',
      root,
      now: now(),
    });
  } catch (error) {
    return reply(403, 'attestation_rejected', { reason: refusalReason(error) });
  }

  // The gate uses up the challenge and stores the key in one step.
  const result = await gate('register', { challenge: issued, keyId, publicKey: toBase64(publicKey) });
  if (result.status === 'expired') return reply(422, 'expired');
  return reply(200, 'registered');
}

async function vouch(request, env, { gate }) {
  if (!(await withinRateLimit(request, env))) return reply(429, 'rate_limited');
  const input = await readBody(request);
  if (isRecord(input) && input.platform === 'android') return reply(501, 'not_supported');
  if (!hasOnly(input, VOUCH_FIELDS)) return reply(400, 'invalid_request');
  const { platform, keyId, assertion, challenge: issued, endpointIds } = input;
  if (platform !== 'ios') return reply(400, 'invalid_request');
  if (typeof keyId !== 'string' || !KEY_ID.test(keyId)) return reply(400, 'invalid_request');
  if (typeof assertion !== 'string' || assertion === '' || !BASE64.test(assertion)) {
    return reply(400, 'invalid_request');
  }
  if (typeof issued !== 'string' || !BASE64URL_32.test(issued)) return reply(400, 'invalid_request');
  if (!validEndpointIds(endpointIds, MAX_ENDPOINT_IDS)) return reply(400, 'invalid_request');
  const appIds = readAppIds(env);
  if (!appIds) return reply(503, 'not_configured');

  const known = await gate('key', { keyId });
  if (known.status !== 'found') return reply(409, 'unknown_key');

  let counter;
  try {
    counter = await verifyAssertion({
      assertion: fromBase64(assertion),
      clientData: new TextEncoder().encode(`${VOUCH_CONTEXT}\n${issued}\n${endpointIds.join(',')}`),
      publicKey: fromBase64(known.publicKey),
      storedCounter: known.counter,
      appIds,
    });
  } catch (error) {
    return reply(403, 'assertion_rejected', { reason: refusalReason(error) });
  }

  // The gate checks the counter again, uses up the challenge, counts the
  // vouch and admits the ids in one step. A refusal changes nothing.
  const result = await gate('vouch', { keyId, challenge: issued, counter, endpointIds });
  if (result.status === 'admitted') return reply(200, 'admitted', { admittedUntil: result.admittedUntil });
  if (result.status === 'unknown_key') return reply(409, 'unknown_key');
  if (result.status === 'counter') return reply(403, 'assertion_rejected', { reason: 'counter' });
  if (result.status === 'rate_limited') return reply(429, 'rate_limited');
  return reply(422, 'expired');
}

/**
 * The relay's operator admits endpoint ids for 30 days with the operator
 * token: their own hosts, and the devices and hosts paired with them.
 */
async function operatorVouch(request, env, { gate }) {
  if (!(await withinRateLimit(request, env))) return reply(429, 'rate_limited');
  const token = env.OPERATOR_TOKEN;
  if (typeof token !== 'string' || token === '') return reply(503, 'not_configured');
  if (!(await bearer(request, token))) return reply(401, 'unauthorized');
  const input = await readBody(request);
  if (!hasOnly(input, OPERATOR_FIELDS)) return reply(400, 'invalid_request');
  const { endpointIds } = input;
  if (!validEndpointIds(endpointIds, MAX_OPERATOR_IDS)) return reply(400, 'invalid_request');
  const result = await gate('operator', { endpointIds });
  return reply(200, 'admitted', { admittedUntil: result.admittedUntil });
}

/**
 * An endpoint that a phone, the operator or another such endpoint admitted
 * vouches for other endpoint ids with its own key. Each is admitted until the
 * signer's own admission ends, never longer.
 */
async function endpointVouch(request, env, { now, gate }) {
  if (!(await withinRateLimit(request, env))) return reply(429, 'rate_limited');
  const input = await readBody(request);
  if (!hasOnly(input, ENDPOINT_VOUCH_FIELDS)) return reply(400, 'invalid_request');
  const { endpointId, issuedAt, endpointIds, signature } = input;
  if (!validSigned(endpointId, issuedAt, signature)) return reply(400, 'invalid_request');
  if (!validEndpointIds(endpointIds, MAX_ENDPOINT_VOUCH_IDS)) return reply(400, 'invalid_request');
  if (Math.abs(now() - issuedAt) > PAIRING_SKEW_MS) return reply(422, 'expired');
  const message = `${ENDPOINT_VOUCH_CONTEXT}\n${endpointId}\n${issuedAt}\n${endpointIds.join(',')}`;
  if (!(await signedBy(endpointId, signature, message))) return reply(401, 'unauthorized');

  const result = await gate('endpointVouch', { endpointId, endpointIds });
  if (result.status === 'not_admitted') return reply(403, 'not_admitted');
  if (result.status === 'rate_limited') return reply(429, 'rate_limited');
  return reply(200, 'admitted', { admittedUntil: result.admittedUntil });
}

/**
 * An endpoint asks how long it is admitted and by what, signed with its own
 * key so nobody learns another endpoint's admission.
 */
async function endpointStatus(request, env, { now, gate }) {
  if (!(await withinRateLimit(request, env))) return reply(429, 'rate_limited');
  const input = await readBody(request);
  if (!hasOnly(input, PAIRING_FIELDS)) return reply(400, 'invalid_request');
  const { endpointId, issuedAt, signature } = input;
  if (!validSigned(endpointId, issuedAt, signature)) return reply(400, 'invalid_request');
  if (Math.abs(now() - issuedAt) > PAIRING_SKEW_MS) return reply(422, 'expired');
  if (!(await signedBy(endpointId, signature, `${STATUS_CONTEXT}\n${endpointId}\n${issuedAt}`))) {
    return reply(401, 'unauthorized');
  }
  const result = await gate('status', { endpointId });
  if (result.admittedUntil === null) return reply(200, 'not_admitted', { admittedUntil: null });
  const { admittedUntil, source, enrolled } = result;
  return reply(200, 'admitted', { admittedUntil, source, ...(enrolled === true ? { enrolled } : {}) });
}

function validSigned(endpointId, issuedAt, signature) {
  return (
    typeof endpointId === 'string' &&
    ENDPOINT_ID.test(endpointId) &&
    Number.isSafeInteger(issuedAt) &&
    typeof signature === 'string' &&
    BASE64URL_64.test(signature)
  );
}

/** Whether `signature` is the endpoint key's Ed25519 signature over `text`. */
async function signedBy(endpointId, signature, text) {
  try {
    const key = await crypto.subtle.importKey('raw', fromHex(endpointId), { name: 'Ed25519' }, false, ['verify']);
    return await crypto.subtle.verify(
      { name: 'Ed25519' },
      key,
      fromBase64url(signature),
      new TextEncoder().encode(text),
    );
  } catch {
    // Not every 32 bytes are a public key.
    return false;
  }
}

// ---------------------------------------------------------------------------
// App Attest, following Apple's "Validating apps that connect to your server".

/** Why an attestation or assertion was refused: one fixed word. */
class Refusal extends Error {
  constructor(reason) {
    super(reason);
    this.reason = reason;
  }
}

function refuse(reason) {
  throw new Refusal(reason);
}

function refusalReason(error) {
  return error instanceof Refusal ? error.reason : 'format';
}

/** Any failure inside `work` that carries no reason of its own gets this one. */
async function stage(reason, work) {
  try {
    return await work();
  } catch (error) {
    throw error instanceof Refusal ? error : new Refusal(reason);
  }
}

/**
 * Checks an attestation object and returns the attested public key as an
 * uncompressed P-256 point. Throws a `Refusal` otherwise.
 *
 * `clientDataHash` is the value the app passed to `attestKey`. For this
 * Worker that is the SHA-256 of the 32 challenge bytes.
 */
export async function verifyAttestation({
  attestation,
  keyId,
  clientDataHash,
  appIds,
  allowDevelopment = false,
  root,
  now,
}) {
  const { x5c, authData } = await stage('format', () => {
    const decoded = cborDecode(attestation);
    if (!(decoded instanceof Map) || decoded.get('fmt') !== 'apple-appattest') throw new Error();
    const statement = decoded.get('attStmt');
    const chain = statement instanceof Map ? statement.get('x5c') : undefined;
    const data = decoded.get('authData');
    // The leaf and at least one intermediate, as Apple sends them.
    if (!Array.isArray(chain) || chain.length < 2 || chain.length > 4) throw new Error();
    if (!chain.every((certificate) => certificate instanceof Uint8Array)) throw new Error();
    // rpIdHash 32, flags 1, counter 4, aaguid 16, length 2, credentialId 32.
    // The key and, on newer systems, extensions follow and are not read.
    if (!(data instanceof Uint8Array) || data.length < 87) throw new Error();
    return { x5c: chain, authData: data };
  });

  // 1. The chain leads from the credential certificate to Apple's root.
  const credential = await stage('chain', () => verifyChain(x5c, root, now));

  // 2-4. The certificate carries the hash of the authenticator data and of
  // what the app was challenged with.
  const nonce = await sha256(concat(authData, clientDataHash));
  const carried = await stage('nonce', () => attestedNonce(credential));
  if (!sameBytes(carried, nonce)) refuse('nonce');

  // 5. The key identifier is the hash of the attested public key.
  if (credential.curve.name !== 'P-256') refuse('key_id');
  if (!sameBytes(await sha256(credential.publicKey), keyId)) refuse('key_id');

  // 6. The app is one of ours.
  if (!(await isAppId(authData.subarray(0, 32), appIds))) refuse('app_id');

  // 7. The key has signed nothing yet.
  if (readUint32(authData, 33) !== 0) refuse('counter');

  // 8. A development key is only good where that is switched on.
  const aaguid = authData.subarray(37, 53);
  const production = sameBytes(aaguid, AAGUID_PRODUCTION);
  if (!production && !(allowDevelopment && sameBytes(aaguid, AAGUID_DEVELOPMENT))) refuse('environment');

  // 9. The credential is the same key.
  if (readUint16(authData, 53) !== 32) refuse('credential_id');
  if (!sameBytes(authData.subarray(55, 87), keyId)) refuse('credential_id');

  return credential.publicKey;
}

/**
 * Checks an assertion over `clientData` and returns its counter. The caller
 * stores the counter and owns the challenge inside the client data.
 */
export async function verifyAssertion({ assertion, clientData, publicKey, storedCounter, appIds }) {
  const { signature, authenticatorData } = await stage('format', () => {
    const decoded = cborDecode(assertion);
    if (!(decoded instanceof Map)) throw new Error();
    const signed = decoded.get('signature');
    const data = decoded.get('authenticatorData');
    if (!(signed instanceof Uint8Array) || signed.length > 80) throw new Error();
    // rpIdHash 32, flags 1, counter 4; newer systems append extensions.
    if (!(data instanceof Uint8Array) || data.length < 37) throw new Error();
    return { signature: signed, authenticatorData: data };
  });

  // 1-3. The stored key signed the hash of the authenticator data and of the
  // client data's hash. ECDSA hashes that 32-byte value once more.
  const nonce = await sha256(concat(authenticatorData, await sha256(clientData)));
  const valid = await stage('signature', () =>
    ecdsaVerify(CURVES.get('2a8648ce3d030107'), publicKey, 'SHA-256', signature, nonce));
  if (!valid) refuse('signature');

  // 4. The app is one of ours.
  if (!(await isAppId(authenticatorData.subarray(0, 32), appIds))) refuse('app_id');

  // 5. The counter only moves forward.
  const counter = readUint32(authenticatorData, 33);
  if (!(counter > storedCounter)) refuse('counter');
  return counter;
}

async function isAppId(rpIdHash, appIds) {
  for (const appId of appIds) {
    if (sameBytes(await sha256(new TextEncoder().encode(appId)), rpIdHash)) return true;
  }
  return false;
}

/**
 * Each certificate is signed by the next and the last by the trusted root,
 * every issuer is a certificate authority, and all are valid at `now`.
 * Revocation is not checked.
 */
async function verifyChain(x5c, rootDer, now) {
  const root = parseCertificate(rootDer);
  const chain = x5c.map(parseCertificate);
  for (const certificate of [...chain, root]) {
    if (now < certificate.notBefore || now > certificate.notAfter) refuse('validity');
  }
  for (let index = 0; index < chain.length; index += 1) {
    const subject = chain[index];
    const issuer = chain[index + 1] ?? root;
    if (!issuer.authority) throw new Error();
    if (!sameBytes(subject.issuer, issuer.subject)) throw new Error();
    const hash = SIGNATURE_HASHES.get(subject.signatureAlgorithm);
    if (!hash) throw new Error();
    if (!(await ecdsaVerify(issuer.curve, issuer.publicKey, hash, subject.signature, subject.signed))) {
      throw new Error();
    }
  }
  return chain[0];
}

/**
 * The extension is `SEQUENCE { [1] EXPLICIT OCTET STRING }` holding 32 bytes.
 */
function attestedNonce(certificate) {
  const value = certificate.extensions.get(OID_APP_ATTEST_NONCE);
  if (!value) throw new Error();
  const sequence = derWhole(value, 0x30);
  const [tagged, ...restOfSequence] = derChildren(value, sequence);
  if (!tagged || tagged.tag !== 0xa1 || restOfSequence.length !== 0) throw new Error();
  const [octets, ...restOfTagged] = derChildren(value, tagged);
  if (!octets || octets.tag !== 0x04 || restOfTagged.length !== 0) throw new Error();
  if (octets.end - octets.start !== 32) throw new Error();
  return value.subarray(octets.start, octets.end);
}

async function ecdsaVerify(curve, point, hash, derSignature, data) {
  const key = await crypto.subtle.importKey(
    'raw',
    point,
    { name: 'ECDSA', namedCurve: curve.name },
    false,
    ['verify'],
  );
  return crypto.subtle.verify({ name: 'ECDSA', hash }, key, ecdsaRaw(derSignature, curve.size), data);
}

/** `SEQUENCE { INTEGER r, INTEGER s }` to the fixed-width `r || s` WebCrypto takes. */
function ecdsaRaw(der, size) {
  const numbers = derChildren(der, derWhole(der, 0x30));
  if (numbers.length !== 2) throw new Error();
  const raw = new Uint8Array(size * 2);
  numbers.forEach((number, index) => {
    if (number.tag !== 0x02 || number.end === number.start) throw new Error();
    if (der[number.start] & 0x80) throw new Error();
    let start = number.start;
    while (start < number.end - 1 && der[start] === 0) start += 1;
    const length = number.end - start;
    if (length > size) throw new Error();
    raw.set(der.subarray(start, number.end), size * (index + 1) - length);
  });
  return raw;
}

// ---------------------------------------------------------------------------
// DER and X.509: only what an ECDSA certificate chain needs.

/**
 * Reads one element's header inside `[at, limit)`. Lengths are definite and
 * minimal, as DER requires, and tags are one byte.
 */
function derNode(bytes, at, limit) {
  if (at + 2 > limit) throw new Error();
  const tag = bytes[at];
  if ((tag & 0x1f) === 0x1f) throw new Error();
  let length = bytes[at + 1];
  let start = at + 2;
  if (length === 0x80) throw new Error();
  if (length > 0x80) {
    const count = length & 0x7f;
    if (count > 3 || start + count > limit) throw new Error();
    if (bytes[start] === 0) throw new Error();
    length = 0;
    for (let index = 0; index < count; index += 1) length = length * 256 + bytes[start + index];
    if (length < 0x80) throw new Error();
    start += count;
  }
  if (start + length > limit) throw new Error();
  return { tag, at, start, end: start + length };
}

/** The single element that fills `bytes`, which must have this tag. */
function derWhole(bytes, tag) {
  const node = derNode(bytes, 0, bytes.length);
  if (node.tag !== tag || node.end !== bytes.length) throw new Error();
  return node;
}

function derChildren(bytes, parent) {
  const children = [];
  let at = parent.start;
  while (at < parent.end) {
    if (children.length === 64) throw new Error();
    const child = derNode(bytes, at, parent.end);
    children.push(child);
    at = child.end;
  }
  return children;
}

function derContent(bytes, node) {
  return bytes.subarray(node.start, node.end);
}

/** A BIT STRING that is a whole number of bytes. */
function derBits(bytes, node) {
  if (node.tag !== 0x03 || node.end - node.start < 2 || bytes[node.start] !== 0) throw new Error();
  return bytes.subarray(node.start + 1, node.end);
}

function derTime(bytes, node) {
  let text = '';
  for (const byte of derContent(bytes, node)) text += String.fromCharCode(byte);
  let year;
  let rest;
  if (node.tag === 0x17 && /^\d{12}Z$/.test(text)) {
    const short = Number(text.slice(0, 2));
    year = short >= 50 ? 1900 + short : 2000 + short;
    rest = text.slice(2);
  } else if (node.tag === 0x18 && /^\d{14}Z$/.test(text)) {
    year = Number(text.slice(0, 4));
    rest = text.slice(4);
  } else {
    throw new Error();
  }
  const [month, day, hour, minute, second] = [0, 2, 4, 6, 8].map((at) => Number(rest.slice(at, at + 2)));
  const time = Date.UTC(year, month - 1, day, hour, minute, second);
  const date = new Date(time);
  if (
    date.getUTCFullYear() !== year || date.getUTCMonth() !== month - 1 || date.getUTCDate() !== day
    || hour > 23 || minute > 59 || second > 59
  ) {
    throw new Error();
  }
  return time;
}

/** Throws on anything that is not a well-formed certificate with an EC key. */
export function parseCertificate(der) {
  const [tbs, algorithm, signature, ...extra] = derChildren(der, derWhole(der, 0x30));
  if (!signature || extra.length !== 0) throw new Error();
  if (tbs.tag !== 0x30 || algorithm.tag !== 0x30) throw new Error();

  const fields = derChildren(der, tbs);
  let index = fields[0]?.tag === 0xa0 ? 1 : 0;
  const [serial, innerAlgorithm, issuer, validity, subject, keyInfo] = fields.slice(index, index + 6);
  index += 6;
  if (!keyInfo || serial.tag !== 0x02) throw new Error();
  for (const node of [innerAlgorithm, issuer, validity, subject, keyInfo]) {
    if (node.tag !== 0x30) throw new Error();
  }
  // The signed algorithm is the one the signature claims.
  if (!sameBytes(der.subarray(innerAlgorithm.at, innerAlgorithm.end), der.subarray(algorithm.at, algorithm.end))) {
    throw new Error();
  }
  const [algorithmId] = derChildren(der, algorithm);
  if (!algorithmId || algorithmId.tag !== 0x06) throw new Error();

  const times = derChildren(der, validity);
  if (times.length !== 2) throw new Error();

  const [keyAlgorithm, keyBits, ...keyExtra] = derChildren(der, keyInfo);
  if (!keyBits || keyExtra.length !== 0 || keyAlgorithm.tag !== 0x30) throw new Error();
  const [keyType, keyCurve, ...algorithmExtra] = derChildren(der, keyAlgorithm);
  if (!keyCurve || algorithmExtra.length !== 0 || keyType.tag !== 0x06 || keyCurve.tag !== 0x06) throw new Error();
  if (toHex(derContent(der, keyType)) !== OID_EC_PUBLIC_KEY) throw new Error();
  const curve = CURVES.get(toHex(derContent(der, keyCurve)));
  if (!curve) throw new Error();
  const publicKey = derBits(der, keyBits);
  if (publicKey.length !== 1 + 2 * curve.size || publicKey[0] !== 0x04) throw new Error();

  const extensions = new Map();
  let listed = false;
  for (const field of fields.slice(index)) {
    // Unique identifiers, [1] and [2], are skipped.
    if (field.tag === 0x81 || field.tag === 0x82 || field.tag === 0xa1 || field.tag === 0xa2) continue;
    if (field.tag !== 0xa3 || listed) throw new Error();
    listed = true;
    const [list, ...listExtra] = derChildren(der, field);
    if (!list || list.tag !== 0x30 || listExtra.length !== 0) throw new Error();
    for (const extension of derChildren(der, list)) {
      if (extension.tag !== 0x30) throw new Error();
      const parts = derChildren(der, extension);
      const id = parts[0];
      const value = parts[parts.length - 1];
      if (parts.length < 2 || parts.length > 3 || id.tag !== 0x06 || value.tag !== 0x04) throw new Error();
      if (parts.length === 3 && parts[1].tag !== 0x01) throw new Error();
      const name = toHex(derContent(der, id));
      if (extensions.has(name)) throw new Error();
      extensions.set(name, derContent(der, value));
    }
  }

  return {
    signed: der.subarray(tbs.at, tbs.end),
    signatureAlgorithm: toHex(derContent(der, algorithmId)),
    signature: derBits(der, signature),
    issuer: der.subarray(issuer.at, issuer.end),
    subject: der.subarray(subject.at, subject.end),
    notBefore: derTime(der, times[0]),
    notAfter: derTime(der, times[1]),
    curve,
    publicKey,
    extensions,
    authority: isAuthority(extensions),
  };
}

/** Basic constraints say CA, and a key usage, when present, allows signing certificates. */
function isAuthority(extensions) {
  const constraints = extensions.get(OID_BASIC_CONSTRAINTS);
  if (!constraints) return false;
  const [flag] = derChildren(constraints, derWhole(constraints, 0x30));
  if (!flag || flag.tag !== 0x01 || flag.end - flag.start !== 1 || constraints[flag.start] === 0) return false;
  const usage = extensions.get(OID_KEY_USAGE);
  if (!usage) return true;
  const bits = derWhole(usage, 0x03);
  // keyCertSign is bit 5, counted from the most significant bit.
  return bits.end - bits.start >= 2 && (usage[bits.start + 1] & 0x04) !== 0;
}

// ---------------------------------------------------------------------------
// CBOR: the definite-length subset App Attest uses.

const CBOR_MAX_DEPTH = 4;
const CBOR_MAX_ITEMS = 64;
const CBOR_MAX_ENTRIES = 16;

/**
 * Decodes one item that fills `bytes`. Maps become `Map`s with text keys.
 * Indefinite lengths, tags, floats, deep nesting, repeated keys and trailing
 * bytes are refused.
 */
export function cborDecode(bytes) {
  const state = { at: 0, items: 0 };
  const value = cborItem(bytes, state, 0);
  if (state.at !== bytes.length) throw new Error();
  return value;
}

function cborItem(bytes, state, depth) {
  state.items += 1;
  if (depth > CBOR_MAX_DEPTH || state.items > CBOR_MAX_ITEMS) throw new Error();
  const take = (count) => {
    if (state.at + count > bytes.length) throw new Error();
    const taken = bytes.subarray(state.at, state.at + count);
    state.at += count;
    return taken;
  };
  const [lead] = take(1);
  const major = lead >> 5;
  const info = lead & 0x1f;
  if (major === 7) {
    if (info === 20) return false;
    if (info === 21) return true;
    if (info === 22) return null;
    throw new Error();
  }
  let argument;
  if (info < 24) {
    argument = info;
  } else if (info <= 27) {
    argument = 0;
    for (const byte of take(1 << (info - 24))) argument = argument * 256 + byte;
    if (!Number.isSafeInteger(argument)) throw new Error();
  } else {
    throw new Error();
  }
  switch (major) {
    case 0:
      return argument;
    case 1:
      return -1 - argument;
    case 2:
      return take(argument);
    case 3:
      return new TextDecoder('utf-8', { fatal: true }).decode(take(argument));
    case 4: {
      if (argument > CBOR_MAX_ENTRIES) throw new Error();
      const list = [];
      for (let index = 0; index < argument; index += 1) list.push(cborItem(bytes, state, depth + 1));
      return list;
    }
    case 5: {
      if (argument > CBOR_MAX_ENTRIES) throw new Error();
      const map = new Map();
      for (let index = 0; index < argument; index += 1) {
        const key = cborItem(bytes, state, depth + 1);
        if (typeof key !== 'string' || map.has(key)) throw new Error();
        map.set(key, cborItem(bytes, state, depth + 1));
      }
      return map;
    }
    default:
      throw new Error();
  }
}

// ---------------------------------------------------------------------------
// The Durable Object. One instance, named `gate`, holds everything:
//
//   admit:<endpoint id>  -> { until, grants: { <source>: end } }
//   pair:<endpoint id>   -> times of the pairing admissions in the last day
//   evouch:<endpoint id> -> times of its endpoint vouches in the last day
//   chal:<challenge>     -> time the challenge expires
//   key:<key id>         -> { publicKey, counter, vouches, usedAt }
//
// A request runs to its end before the next one starts, so each operation
// below is one step. An expired entry never counts; the alarm deletes it.
//
// `until` is the latest end of any grant. Each grant is the end of the
// admission from one source (see SOURCES); a grant only ever grows. Before
// endpoint vouches, `admit:` held the end alone, as a number. Such an entry is
// read as a pairing grant when the id holds a pairing place that lasts as
// long, and as a phone's vouch otherwise: those were the only two ways in that
// a host could not tell apart, and an operator vouch counts the same.

function gateClient(namespace) {
  const stub = namespace.get(namespace.idFromName('gate'));
  return async (operation, input) => {
    const response = await stub.fetch(`https://gate/${operation}`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(input),
    });
    if (response.status !== 200) throw new Error();
    return response.json();
  };
}

export class RelayGate {
  /** `deps` lets a test replace the clock; the runtime passes two arguments. */
  constructor(ctx, _env, deps = {}) {
    this.storage = ctx.storage;
    this.now = deps.now ?? Date.now;
    this.operations = new Map([
      ['admitted', (input) => this.admitted(input)],
      ['pair', (input) => this.pair(input)],
      ['enroll', (input) => this.enroll(input)],
      ['challenge', (input) => this.challenge(input)],
      ['key', (input) => this.key(input)],
      ['register', (input) => this.register(input)],
      ['vouch', (input) => this.vouch(input)],
      ['operator', (input) => this.operator(input)],
      ['endpointVouch', (input) => this.endpointVouch(input)],
      ['status', (input) => this.status(input)],
    ]);
  }

  /** Only the Worker above can reach this, through its binding. */
  async fetch(request) {
    const operation = this.operations.get(new URL(request.url).pathname.slice(1));
    if (!operation || request.method !== 'POST') return json(404, { status: 'not_found' });
    let input;
    try {
      input = await request.json();
    } catch {
      return json(400, { status: 'invalid_request' });
    }
    return json(200, await operation(input));
  }

  async admitted({ endpointId }) {
    const record = await this.admission(endpointId);
    return { admitted: record !== undefined && record.until > this.now() };
  }

  async status({ endpointId }) {
    const now = this.now();
    const record = await this.admission(endpointId);
    const best = record && strongest(record.grants, now, SOURCES);
    if (!best) return { admittedUntil: null };
    // Older hosts can use and pass along a grant reported as an endpoint grant.
    if (best.source === 'enrollment') {
      return { admittedUntil: best.until, source: 'endpoint', enrolled: true };
    }
    return { admittedUntil: best.until, source: best.source };
  }

  async pair({ endpointId }) {
    const now = this.now();
    const recent = ((await this.storage.get(`pair:${endpointId}`)) ?? []).filter((at) => at > now - DAY_MS);
    if (recent.length >= PAIRINGS_PER_DAY) return { status: 'rate_limited' };
    // A host a phone vouched for is admitted beyond any pairing and takes no
    // place among the hosts admitted by a pairing alone.
    const current = (await this.admission(endpointId))?.until;
    if (!(typeof current === 'number' && current >= now + ADMIT_PAIRING_MS)) {
      // `open` maps each host admitted by a pairing alone to the end of that pairing.
      const open = await this.openPairings(now);
      if (!(endpointId in open) && Object.keys(open).length >= MAX_OPEN_PAIRINGS) return { status: 'busy' };
      open[endpointId] = now + ADMIT_PAIRING_MS;
      await this.storage.put('open', open);
    }
    await this.storage.put(`pair:${endpointId}`, [...recent, now]);
    const admittedUntil = await this.extend(endpointId, 'pairing', now + ADMIT_PAIRING_MS, now);
    await this.scheduleSweep(now);
    return { status: 'admitted', admittedUntil };
  }

  async enroll({ endpointId, issuedAt }) {
    const now = this.now();
    // Retrying the same signed request keeps the original expiry.
    return this.admitVouched([endpointId], 'enrollment', issuedAt + ADMIT_VOUCH_MS, now);
  }

  async challenge({ challenge: value }) {
    const now = this.now();
    await this.storage.put(`chal:${value}`, now + CHALLENGE_MS);
    await this.scheduleSweep(now);
    return { status: 'stored' };
  }

  async key({ keyId }) {
    const record = await this.liveKey(keyId, this.now());
    if (!record) return { status: 'unknown_key' };
    return { status: 'found', publicKey: record.publicKey, counter: record.counter };
  }

  async register({ challenge: value, keyId, publicKey }) {
    const now = this.now();
    if (!(await this.challengeIsLive(value, now))) return { status: 'expired' };
    await this.storage.delete(`chal:${value}`);
    // A key that is already known keeps its counter.
    if (!(await this.liveKey(keyId, now))) {
      await this.storage.put(`key:${keyId}`, { publicKey, counter: 0, vouches: [], usedAt: now });
    }
    await this.scheduleSweep(now);
    return { status: 'registered' };
  }

  async vouch({ keyId, challenge: value, counter, endpointIds }) {
    const now = this.now();
    const record = await this.liveKey(keyId, now);
    if (!record) return { status: 'unknown_key' };
    if (!(counter > record.counter)) return { status: 'counter' };
    if (!(await this.challengeIsLive(value, now))) return { status: 'expired' };
    const recent = record.vouches.filter((at) => at > now - DAY_MS);
    if (recent.length >= VOUCHES_PER_DAY) return { status: 'rate_limited' };

    await this.storage.delete(`chal:${value}`);
    await this.storage.put(`key:${keyId}`, {
      publicKey: record.publicKey,
      counter,
      vouches: [...recent, now],
      usedAt: now,
    });
    return this.admitVouched(endpointIds, 'phone', now + ADMIT_VOUCH_MS, now);
  }

  async operator({ endpointIds }) {
    const now = this.now();
    return this.admitVouched(endpointIds, 'operator', now + ADMIT_VOUCH_MS, now);
  }

  /**
   * The signer must hold a live admission from a phone, the operator or an
   * endpoint vouch. Each id is admitted until that admission ends.
   */
  async endpointVouch({ endpointId, endpointIds }) {
    const now = this.now();
    const record = await this.admission(endpointId);
    const root = record && strongest(record.grants, now, VOUCHING_SOURCES);
    if (!root) return { status: 'not_admitted' };
    const recent = ((await this.storage.get(`evouch:${endpointId}`)) ?? []).filter((at) => at > now - DAY_MS);
    if (recent.length >= ENDPOINT_VOUCHES_PER_DAY) return { status: 'rate_limited' };
    await this.storage.put(`evouch:${endpointId}`, [...recent, now]);
    return this.admitVouched(endpointIds, 'endpoint', root.until, now);
  }

  async admitVouched(endpointIds, source, admittedUntil, now) {
    for (const endpointId of endpointIds) await this.extend(endpointId, source, admittedUntil, now);
    // Vouched hosts free their place among those admitted by a pairing alone.
    const open = await this.openPairings(now);
    if (endpointIds.some((endpointId) => endpointId in open)) {
      for (const endpointId of endpointIds) delete open[endpointId];
      await this.storage.put('open', open);
    }
    await this.scheduleSweep(now);
    return { status: 'admitted', admittedUntil };
  }

  /** Deletes what has expired and comes back while anything is left. */
  async alarm() {
    const now = this.now();
    let after;
    let anythingLeft = false;
    for (;;) {
      const page = await this.storage.list({ limit: SWEEP_PAGE, ...(after === undefined ? {} : { startAfter: after }) });
      const expired = [];
      for (const [key, value] of page) {
        after = key;
        if (hasExpired(key, value, now)) expired.push(key);
        else anythingLeft = true;
      }
      for (let at = 0; at < expired.length; at += DELETE_BATCH) {
        await this.storage.delete(expired.slice(at, at + DELETE_BATCH));
      }
      if (page.size < SWEEP_PAGE) break;
    }
    if (anythingLeft) await this.storage.setAlarm(now + SWEEP_INTERVAL_MS);
  }

  /**
   * Grants `source` admission until `until`, or keeps a longer one from the
   * same source. Returns the end of the whole admission.
   */
  async extend(endpointId, source, until, now) {
    const record = (await this.admission(endpointId)) ?? { until: 0, grants: {} };
    const grants = Object.fromEntries(Object.entries(record.grants).filter(([, end]) => end > now));
    if (!(grants[source] >= until)) grants[source] = until;
    const end = Math.max(record.until, until);
    await this.storage.put(`admit:${endpointId}`, { until: end, grants });
    return end;
  }

  /** The admission of an id as `{ until, grants }`, from either format. */
  async admission(endpointId) {
    const stored = await this.storage.get(`admit:${endpointId}`);
    if (typeof stored === 'number') {
      const open = (await this.storage.get('open')) ?? {};
      const source = typeof open[endpointId] === 'number' && open[endpointId] >= stored ? 'pairing' : 'phone';
      return { until: stored, grants: { [source]: stored } };
    }
    if (isRecord(stored) && typeof stored.until === 'number' && isRecord(stored.grants)) return stored;
    return undefined;
  }

  async openPairings(now) {
    return Object.fromEntries(
      Object.entries((await this.storage.get('open')) ?? {}).filter(([, until]) => until > now),
    );
  }

  async challengeIsLive(value, now) {
    const expires = await this.storage.get(`chal:${value}`);
    return typeof expires === 'number' && expires > now;
  }

  async liveKey(keyId, now) {
    const record = await this.storage.get(`key:${keyId}`);
    return record && !hasExpired('key:', record, now) ? record : undefined;
  }

  async scheduleSweep(now) {
    if ((await this.storage.getAlarm()) === null) await this.storage.setAlarm(now + SWEEP_INTERVAL_MS);
  }
}

/**
 * The live grant from `sources` that lasts longest, as `{ source, until }`.
 * A tie goes to the source listed first.
 */
function strongest(grants, now, sources) {
  let best;
  for (const source of sources) {
    const until = grants[source];
    if (typeof until === 'number' && until > now && !(best && best.until >= until)) best = { source, until };
  }
  return best;
}

function hasExpired(key, value, now) {
  if (key.startsWith('admit:')) {
    const until = typeof value === 'number' ? value : value?.until;
    return !(typeof until === 'number' && until > now);
  }
  if (key.startsWith('chal:')) return !(typeof value === 'number' && value > now);
  if (key.startsWith('pair:') || key.startsWith('evouch:')) return !(Array.isArray(value) && value.some((at) => at > now - DAY_MS));
  if (key.startsWith('key:')) return !(typeof value?.usedAt === 'number' && value.usedAt + KEY_IDLE_MS > now);
  if (key === 'open') return !Object.values(value ?? {}).some((until) => until > now);
  return true;
}

// ---------------------------------------------------------------------------

/**
 * Best effort: Cloudflare counts per location and loosely. The hostname's
 * rate limiting rule is the firm limit.
 */
async function withinRateLimit(request, env, limiter = env.RATE_LIMIT) {
  if (!limiter) return true;
  const key = request.headers.get('cf-connecting-ip') ?? 'unknown';
  const { success } = await limiter.limit({ key });
  return success;
}

/** `Authorization: Bearer <token>`, compared without leaking where it differs. */
async function bearer(request, token) {
  const header = request.headers.get('authorization') ?? '';
  return header.startsWith('Bearer ') && sameText(header.slice(7), token);
}

/** One to `max` distinct endpoint ids. */
function validEndpointIds(endpointIds, max) {
  return (
    Array.isArray(endpointIds) &&
    endpointIds.length >= 1 &&
    endpointIds.length <= max &&
    endpointIds.every((id) => typeof id === 'string' && ENDPOINT_ID.test(id)) &&
    new Set(endpointIds).size === endpointIds.length
  );
}

/** `TEAMID.bundle.id`, comma separated. A list with a bad entry is no list. */
function readAppIds(env) {
  if (typeof env.APPLE_APP_IDS !== 'string') return undefined;
  const appIds = env.APPLE_APP_IDS.split(',').map((appId) => appId.trim());
  if (appIds.length > MAX_APP_IDS || !appIds.every((appId) => APP_ID.test(appId))) return undefined;
  return appIds;
}

/** Reads at most the limit: a body without a declared length is cut off there. */
async function readBody(request) {
  const declared = Number(request.headers.get('content-length') ?? '0');
  if (!Number.isFinite(declared) || declared > MAX_BODY_BYTES) return undefined;
  if (!request.body) return EMPTY;
  const reader = request.body.getReader();
  const bytes = new Uint8Array(MAX_BODY_BYTES);
  let length = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (length + value.byteLength > MAX_BODY_BYTES) {
        await reader.cancel().catch(() => {});
        return undefined;
      }
      bytes.set(value, length);
      length += value.byteLength;
    }
  } catch {
    return undefined;
  }
  if (length === 0) return EMPTY;
  try {
    return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(0, length)));
  } catch {
    return undefined;
  }
}

function isRecord(input) {
  return input !== null && typeof input === 'object' && !Array.isArray(input);
}

/** Unknown fields are refused. */
function hasOnly(input, fields) {
  return isRecord(input) && Object.keys(input).every((field) => fields.has(field));
}

/** Compares digests, so the time taken says nothing about where two texts differ. */
async function sameText(left, right) {
  const encoder = new TextEncoder();
  const [a, b] = await Promise.all([sha256(encoder.encode(left)), sha256(encoder.encode(right))]);
  let difference = 0;
  for (let index = 0; index < a.length; index += 1) difference |= a[index] ^ b[index];
  return difference === 0;
}

function sameBytes(left, right) {
  if (left.length !== right.length) return false;
  let difference = 0;
  for (let index = 0; index < left.length; index += 1) difference |= left[index] ^ right[index];
  return difference === 0;
}

async function sha256(bytes) {
  return new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
}

function concat(...parts) {
  const joined = new Uint8Array(parts.reduce((length, part) => length + part.length, 0));
  let at = 0;
  for (const part of parts) {
    joined.set(part, at);
    at += part.length;
  }
  return joined;
}

function readUint16(bytes, at) {
  return bytes[at] * 256 + bytes[at + 1];
}

function readUint32(bytes, at) {
  return readUint16(bytes, at) * 65536 + readUint16(bytes, at + 2);
}

function toHex(bytes) {
  let hex = '';
  for (const byte of bytes) hex += byte.toString(16).padStart(2, '0');
  return hex;
}

function fromHex(hex) {
  return Uint8Array.from(hex.match(/../g), (pair) => Number.parseInt(pair, 16));
}

function fromBase64(text) {
  return Uint8Array.from(atob(text), (char) => char.charCodeAt(0));
}

function fromBase64url(text) {
  return fromBase64(text.replace(/-/g, '+').replace(/_/g, '/'));
}

function toBase64(bytes) {
  let binary = '';
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

function toBase64url(bytes) {
  return toBase64(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function json(status, body, headers = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', 'cache-control': 'no-store', ...headers },
  });
}

function reply(status, word, fields = {}, headers = {}) {
  return json(status, { status: word, ...fields }, headers);
}
