import assert from 'node:assert/strict';
import test from 'node:test';
import { InvalidInputError } from '../src/errors.js';
import { readApprovalRequest } from '../src/input.js';
import { APPROVAL_REF, DEVICE_TOKEN, NOW, PAIRING_HINT, approvalRequest } from './helpers.js';

function rejects(input, field) {
  assert.throws(
    () => readApprovalRequest(input),
    (error) => error instanceof InvalidInputError && error.field === field,
  );
}

test('accepts the three fields and a millisecond or Date expiry', () => {
  const value = readApprovalRequest(approvalRequest());
  assert.deepEqual({ ...value }, {
    routingToken: DEVICE_TOKEN,
    approvalRef: APPROVAL_REF,
    expiresAtMs: NOW + 600_000,
  });
  assert.ok(Object.isFrozen(value));

  const asDate = readApprovalRequest(approvalRequest({ expiresAt: new Date(NOW + 120_000) }));
  assert.equal(asDate.expiresAtMs, NOW + 120_000);
});

test('rejects anything that is not an object', () => {
  rejects(null, 'approval request');
  rejects('approval', 'approval request');
  rejects([], 'approval request');
});

test('rejects an extra field without echoing its name', () => {
  rejects(approvalRequest({ title: 'Deploy now' }), 'field');
  rejects(approvalRequest({ prompt: 'rm -rf /' }), 'field');
  assert.throws(
    () => readApprovalRequest(approvalRequest({ 'device token': 'secret-token-value' })),
    (error) => {
      assert.ok(error instanceof InvalidInputError);
      assert.equal(error.field, 'field');
      assert.ok(!error.message.includes('device token'));
      assert.ok(!error.message.includes('secret-token-value'));
      return true;
    },
  );
});

test('the default approval parser rejects the FCM-only action selection', () => {
  rejects(approvalRequest({ approvalActions: true }), 'field');
});

test('rejects a malformed routing token without echoing it', () => {
  assert.throws(
    () => readApprovalRequest(approvalRequest({ routingToken: 'has space' })),
    (error) => {
      assert.ok(error instanceof InvalidInputError);
      assert.ok(!error.message.includes('has space'));
      return true;
    },
  );
  rejects(approvalRequest({ routingToken: 'short' }), 'routingToken');
  rejects(approvalRequest({ routingToken: `token\nheader: x` }), 'routingToken');
});

test('rejects an approval reference that is not opaque base64url', () => {
  rejects(approvalRequest({ approvalRef: 'too-short' }), 'approvalRef');
  rejects(approvalRequest({ approvalRef: `${'a'.repeat(129)}` }), 'approvalRef');
  rejects(approvalRequest({ approvalRef: `${'a'.repeat(20)} with space` }), 'approvalRef');
});

test('accepts only an exact 32-byte base64url pairing hint', () => {
  assert.equal(readApprovalRequest(approvalRequest({ pairingHint: PAIRING_HINT })).pairingHint, PAIRING_HINT);
  for (const pairingHint of [null, '', `${PAIRING_HINT}=`, `${PAIRING_HINT.slice(0, -1)}R`]) {
    rejects(approvalRequest({ pairingHint }), 'pairingHint');
  }
});

test('rejects an expiry that is not exact milliseconds', () => {
  rejects(approvalRequest({ expiresAt: new Date(NOW).toISOString() }), 'expiresAt');
  rejects(approvalRequest({ expiresAt: 1.5 }), 'expiresAt');
  rejects(approvalRequest({ expiresAt: Number.NaN }), 'expiresAt');
  rejects(approvalRequest({ expiresAt: undefined }), 'expiresAt');
});
