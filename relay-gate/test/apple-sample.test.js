// The verifier against data Apple signed, with the embedded Apple root.

import assert from 'node:assert/strict';
import { createHash, X509Certificate } from 'node:crypto';
import { test } from 'node:test';

import {
  APPLE_APP_ATTESTATION_ROOT_CA,
  cborDecode,
  parseCertificate,
  verifyAttestation,
} from '../src/worker.js';
import { APP_ID, ATTESTATION, CLIENT_DATA_HASH, KEY_ID, NONCE, VALID_AT } from './apple-sample.js';

const ROOT = new Uint8Array(Buffer.from(APPLE_APP_ATTESTATION_ROOT_CA, 'base64'));
const DAY_MS = 86_400_000;

function sample(extra = {}) {
  return {
    attestation: new Uint8Array(Buffer.from(ATTESTATION, 'base64')),
    keyId: new Uint8Array(Buffer.from(KEY_ID, 'base64')),
    clientDataHash: new TextEncoder().encode(CLIENT_DATA_HASH),
    appIds: [APP_ID],
    root: ROOT,
    now: VALID_AT,
    ...extra,
  };
}

async function refusal(input) {
  try {
    await verifyAttestation(input);
  } catch (error) {
    return error.reason;
  }
  return 'accepted';
}

test('the embedded root is the certificate Apple publishes', () => {
  assert.equal(
    createHash('sha256').update(ROOT).digest('hex'),
    '1cb9823ba28ba6ad2d33a006941de2ae4f513ef1d4e831b9f7e0fa7b6242c932',
  );
  const reference = new X509Certificate(ROOT);
  const parsed = parseCertificate(ROOT);
  assert.equal(parsed.notBefore, Date.parse(reference.validFrom));
  assert.equal(parsed.notAfter, Date.parse(reference.validTo));
  assert.equal(parsed.authority, true);
  assert.equal(parsed.curve.name, 'P-384');
  assert.deepEqual(Buffer.from(parsed.publicKey), reference.publicKey.export({ type: 'spki', format: 'der' }).subarray(-97));
});

test("Apple's sample attestation is accepted and yields the attested key", async () => {
  const publicKey = await verifyAttestation(sample());
  assert.equal(publicKey.length, 65);
  assert.equal(createHash('sha256').update(publicKey).digest('base64'), KEY_ID);
});

test("the sample's certificates parse to what Node reads from them", () => {
  const { x5c } = Object.fromEntries(cborDecode(sample().attestation).get('attStmt'));
  assert.equal(x5c.length, 2);
  for (const der of x5c) {
    const reference = new X509Certificate(der);
    const parsed = parseCertificate(der);
    assert.equal(parsed.notBefore, Date.parse(reference.validFrom));
    assert.equal(parsed.notAfter, Date.parse(reference.validTo));
    assert.equal(parsed.authority, reference.ca);
  }
  // The nonce Apple's guide gives for this sample is the one in the leaf.
  const nonce = parseCertificate(x5c[0]).extensions.get('2a864886f763640802');
  assert.equal(Buffer.from(nonce.subarray(-32)).toString('base64'), NONCE);
});

test('the sample is refused outside its certificate dates', async () => {
  assert.equal(await refusal(sample({ now: VALID_AT - 2 * DAY_MS })), 'validity');
  assert.equal(await refusal(sample({ now: VALID_AT + 3 * DAY_MS })), 'validity');
});

test('the sample is refused for another challenge, app or key', async () => {
  assert.equal(await refusal(sample({ clientDataHash: new TextEncoder().encode('another_challenge') })), 'nonce');
  assert.equal(await refusal(sample({ appIds: ['1234567890.com.example.other'] })), 'app_id');
  const otherKey = sample().keyId;
  otherKey[0] ^= 1;
  assert.equal(await refusal(sample({ keyId: otherKey })), 'key_id');
});

test('one changed byte anywhere in the sample certificates breaks the chain', async () => {
  const pristine = sample().attestation;
  const leafStart = Buffer.from(pristine).indexOf(Buffer.from('308204', 'hex'));
  // Inside the leaf's subject, inside its signature, and inside the intermediate.
  for (const offset of [leafStart + 200, leafStart + 1050, leafStart + 1100 + 300]) {
    const attestation = pristine.slice();
    attestation[offset] ^= 1;
    assert.equal(await refusal(sample({ attestation })), 'chain', `offset ${offset}`);
  }
});
