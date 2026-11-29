import { createPrivateKey, sign } from 'node:crypto';
import { InvalidInputError } from '../errors.js';

/** Apple accepts a provider token for one hour and forbids refreshing sooner than 20 minutes. */
export const APNS_JWT_MAX_TTL_MS = 60 * 60 * 1000;
export const APNS_JWT_MIN_ROTATION_MS = 20 * 60 * 1000;
/** Rotate well inside the hour so a cached token is never near expiry. */
export const APNS_JWT_TTL_MS = 50 * 60 * 1000;

const KEY_ID = /^[A-Z0-9]{10}$/;

/**
 * APNs provider token (ES256), cached and re-signed at most once per `ttlMs`.
 * One instance belongs to one APNs key: `key` is the PKCS#8 PEM contents of
 * the `.p8` file, `keyId` its Apple key ID and `teamId` the Apple team ID.
 *
 * The cache is invalidated only for the exact token a caller used, so a slow
 * request cannot discard a token another request just minted.
 */
export function createApnsJwt({
  key,
  keyId,
  teamId,
  now = Date.now,
  ttlMs = APNS_JWT_TTL_MS,
} = {}) {
  const privateKey = parseKey(key);
  if (typeof keyId !== 'string' || !KEY_ID.test(keyId)) throw new InvalidInputError('keyId');
  if (typeof teamId !== 'string' || !KEY_ID.test(teamId)) throw new InvalidInputError('teamId');
  if (typeof now !== 'function') throw new InvalidInputError('now');
  if (!Number.isFinite(ttlMs) || ttlMs <= 0 || ttlMs > APNS_JWT_MAX_TTL_MS) {
    throw new InvalidInputError('ttlMs');
  }

  let cached = null;

  return {
    ttlMs,
    async getToken() {
      const issuedAtMs = now();
      if (!Number.isSafeInteger(issuedAtMs)) throw new InvalidInputError('now result');
      if (cached && issuedAtMs - cached.issuedAtMs < ttlMs) return cached;
      cached = signToken(privateKey, keyId, teamId, issuedAtMs);
      return cached;
    },
    invalidate(token) {
      if (cached && cached.token === token) cached = null;
    },
  };
}

function parseKey(pem) {
  if (typeof pem !== 'string' || pem.length === 0) throw new InvalidInputError('key');
  let key;
  try {
    key = createPrivateKey(pem);
  } catch {
    throw new InvalidInputError('key');
  }
  if (key.asymmetricKeyType !== 'ec' || key.asymmetricKeyDetails?.namedCurve !== 'prime256v1') {
    throw new InvalidInputError('key');
  }
  return key;
}

function signToken(privateKey, keyId, teamId, issuedAtMs) {
  const header = Buffer.from(JSON.stringify({ alg: 'ES256', kid: keyId })).toString('base64url');
  const claims = Buffer.from(
    JSON.stringify({ iss: teamId, iat: Math.floor(issuedAtMs / 1000) }),
  ).toString('base64url');
  const signingInput = `${header}.${claims}`;
  const signature = sign('sha256', Buffer.from(signingInput), {
    key: privateKey,
    dsaEncoding: 'ieee-p1363',
  });
  return Object.freeze({
    token: `${signingInput}.${signature.toString('base64url')}`,
    issuedAtMs,
  });
}
