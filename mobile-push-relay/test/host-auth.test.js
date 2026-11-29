import assert from 'node:assert/strict';
import test from 'node:test';
import { InvalidInputError } from '../src/errors.js';
import {
  createHostAuthenticator,
  generateHostCredential,
} from '../src/http/host-auth.js';

const HOST_A = 'host-alpha';
const HOST_B = 'host-bravo';

test('generates a canonical 32-byte base64url credential', () => {
  const credential = generateHostCredential();
  assert.match(credential, /^[A-Za-z0-9_-]{43}$/);
  assert.equal(Buffer.from(credential, 'base64url').length, 32);
  assert.equal(Buffer.from(credential, 'base64url').toString('base64url'), credential);
  assert.notEqual(generateHostCredential(), credential);
});

test('accepts several credentials for one host and scopes them to that host', () => {
  const first = generateHostCredential();
  const second = generateHostCredential();
  const other = generateHostCredential();
  const auth = createHostAuthenticator([
    { hostId: HOST_A, credentials: [first, second] },
    { hostId: HOST_B, credentials: [other] },
  ]);

  assert.equal(auth.authenticate(`Bearer ${first}`), HOST_A);
  assert.equal(auth.authenticate(`Bearer ${second}`), HOST_A);
  assert.equal(auth.authenticate(`bearer ${other}`), HOST_B);
  assert.equal(auth.authenticate(`Bearer ${generateHostCredential()}`), undefined);
});

test('a credential repeated for the same host is not a conflict', () => {
  const credential = generateHostCredential();
  const auth = createHostAuthenticator([
    { hostId: HOST_A, credentials: [credential] },
    { hostId: HOST_A, credentials: [credential] },
  ]);
  assert.equal(auth.authenticate(`Bearer ${credential}`), HOST_A);
});

test('the same credential for two hosts fails configuration', () => {
  const credential = generateHostCredential();
  assert.throws(
    () =>
      createHostAuthenticator([
        { hostId: HOST_A, credentials: [credential] },
        { hostId: HOST_B, credentials: [credential] },
      ]),
    (error) => {
      assert.ok(error instanceof InvalidInputError);
      assert.equal(error.message, 'invalid hosts');
      // Neither the credential nor a host id may appear in the error.
      assert.ok(!error.message.includes(credential));
      assert.ok(!error.message.includes(HOST_A));
      return true;
    },
  );
});

test('refuses malformed credentials and host ids without echoing them', () => {
  const short = 'A'.repeat(42);
  const notBase64url = `${'A'.repeat(42)}+`;
  const nonCanonical = `${'A'.repeat(42)}B`;
  const cases = [
    [{ hostId: HOST_A, credentials: [short] }, short],
    [{ hostId: HOST_A, credentials: [notBase64url] }, notBase64url],
    [{ hostId: HOST_A, credentials: [nonCanonical] }, nonCanonical],
    [{ hostId: HOST_A, credentials: [12] }, undefined],
    [{ hostId: HOST_A, credentials: [] }, undefined],
    [{ hostId: 'with space', credentials: [generateHostCredential()] }, undefined],
    [{ hostId: '', credentials: [generateHostCredential()] }, undefined],
    [{ hostId: HOST_A, credentials: [generateHostCredential()], extra: true }, undefined],
    [null, undefined],
  ];

  for (const [entry, echoed] of cases) {
    assert.throws(
      () => createHostAuthenticator([entry]),
      (error) => {
        assert.ok(error instanceof InvalidInputError);
        if (echoed !== undefined) assert.ok(!error.message.includes(echoed));
        return true;
      },
    );
  }

  assert.throws(() => createHostAuthenticator('not a list'), InvalidInputError);
});

test('rejects non-bearer and ambiguous authorization values', () => {
  const credential = generateHostCredential();
  const auth = createHostAuthenticator([{ hostId: HOST_A, credentials: [credential] }]);

  for (const value of [
    undefined,
    null,
    12,
    '',
    credential,
    `Basic ${credential}`,
    'Bearer',
    'Bearer ',
    'Bearer  ' + credential,
    `Bearer ${credential} extra`,
    `Bearer ${credential}\n`,
    `Bearer ${credential}, Bearer ${credential}`,
    `Bearer ${credential.slice(0, 42)}`,
  ]) {
    assert.equal(auth.authenticate(value), undefined);
  }
});
