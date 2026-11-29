import { generateKeyPairSync } from 'node:crypto';

export const KEY_ID = 'KEYID12345';
export const TEAM_ID = 'TEAM123456';
export const TOPIC = 'dev.ox.mobile';
export const DEVICE_TOKEN = `apns-${'a'.repeat(59)}`;
export const APPROVAL_REF = 'AbCdEfGhIjKlMnOpQrStUvWx';
// Wire vector shared with docs/mobile-push-relay-host.md and the Rust host test.
export const PAIRING_HINT_INSTALLATION = 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA';
export const PAIRING_HINT = 'AotRyyBJqaA9SJpj5QmKEth9c6Q0fAgK1whvlSmTBmQ';
export const NOW = Date.UTC(2026, 10, 28, 12, 0, 0);

/** A throwaway P-256 key standing in for the APNs `.p8` file. */
export function apnsKey() {
  const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
  return {
    pem: privateKey.export({ type: 'pkcs8', format: 'pem' }),
    publicKey,
  };
}

/**
 * A transport that answers from a script. Each entry is a response object, an
 * Error to throw, or a function called with the 1-based call number so a test
 * can move its clock between calls.
 */
export function scriptedTransport(script) {
  const calls = [];
  const queue = [...script];
  return {
    calls,
    async send(spec) {
      calls.push(spec);
      const next = queue.shift();
      if (next === undefined) throw new Error('unexpected transport call');
      if (next instanceof Error) throw next;
      return typeof next === 'function' ? next(calls.length) : next;
    },
  };
}

export function approvalRequest(overrides = {}) {
  return {
    routingToken: DEVICE_TOKEN,
    approvalRef: APPROVAL_REF,
    expiresAt: NOW + 10 * 60_000,
    ...overrides,
  };
}
