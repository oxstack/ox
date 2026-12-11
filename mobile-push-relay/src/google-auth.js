import { JWT } from 'google-auth-library';

/** The single scope this relay may request: Firebase Cloud Messaging send. */
export const FIREBASE_MESSAGING_SCOPE =
  'https://www.googleapis.com/auth/firebase.messaging';
/** The endpoint Google's own single-service-account path uses. */
export const GOOGLE_TOKEN_ENDPOINT = 'https://oauth2.googleapis.com/token';
export const DEFAULT_REFRESH_TIMEOUT_MS = 10_000;
/** Refresh this long before the token expires, as FCM sends take time. */
export const DEFAULT_TOKEN_SKEW_MS = 60_000;

const MIN_TOKEN_LENGTH = 8;
const ACCESS_TOKEN_ERROR_CODES = new Set(['configuration', 'refresh', 'timeout', 'response']);

/**
 * A Firebase access token could not be minted. `code` is one fixed word; the
 * message never carries the token, the service account JSON, Google's error
 * body or the private key, and the original error is deliberately not
 * attached.
 */
export class AccessTokenError extends Error {
  constructor(code = 'refresh') {
    const reason = ACCESS_TOKEN_ERROR_CODES.has(code) ? code : 'refresh';
    super(`firebase access token unavailable: ${reason}`);
    this.name = 'AccessTokenError';
    this.code = reason;
  }
}

/**
 * Build the official Google Auth Library client for one service account.
 *
 * Only the standard single-service-account path is used: an email and a key
 * are handed to `JWT`, which posts the signed assertion to its fixed
 * `https://oauth2.googleapis.com/token` endpoint. No key file path, home
 * directory, metadata server, environment variable or other credential source
 * is consulted. `transporterOptions.timeout` bounds the token socket.
 *
 * @param {{ clientEmail: string, privateKeyPem: string, refreshTimeoutMs?: number, skewMs?: number }} options
 */
export function createServiceAccountJwt({
  clientEmail,
  privateKeyPem,
  refreshTimeoutMs = DEFAULT_REFRESH_TIMEOUT_MS,
  skewMs = DEFAULT_TOKEN_SKEW_MS,
} = {}) {
  return new JWT({
    email: clientEmail,
    key: privateKeyPem,
    scopes: [FIREBASE_MESSAGING_SCOPE],
    eagerRefreshThresholdMillis: skewMs,
    // One attempt, one socket deadline: the caller's bound is the whole
    // refresh, not the first try of a background retry chain.
    transporterOptions: { timeout: refreshTimeoutMs, retryConfig: { retry: 0 } },
  });
}

/**
 * An FCM access-token provider for `FcmPushAdapter`.
 *
 * The adapter asks on every send; this provider returns a cached token until
 * it is within `skewMs` of expiry, and coalesces concurrent refreshes behind
 * one call. A refresh is bounded by `refreshTimeoutMs` both through the HTTP
 * client and through the race below, so a stalled Google endpoint cannot hold
 * a delivery lease open indefinitely.
 *
 * Failures are thrown as `AccessTokenError` with a fixed code. The adapter
 * turns that into a retryable provider-auth outcome, and the dispatcher
 * reports only a fixed status word.
 *
 * @param {{
 *   clientEmail: string,
 *   privateKeyPem: string,
 *   now?: () => number,
 *   refreshTimeoutMs?: number,
 *   skewMs?: number,
 *   createClient?: (options: {clientEmail: string, privateKeyPem: string, refreshTimeoutMs: number, skewMs: number}) => {authorize: Function},
 * }} options
 */
export function createFirebaseAccessTokenProvider({
  clientEmail,
  privateKeyPem,
  now = Date.now,
  refreshTimeoutMs = DEFAULT_REFRESH_TIMEOUT_MS,
  skewMs = DEFAULT_TOKEN_SKEW_MS,
  createClient = createServiceAccountJwt,
} = {}) {
  if (typeof clientEmail !== 'string' || !isEmail(clientEmail)) {
    throw new AccessTokenError('configuration');
  }
  if (typeof privateKeyPem !== 'string' || privateKeyPem.length === 0) {
    throw new AccessTokenError('configuration');
  }
  if (typeof now !== 'function' || typeof createClient !== 'function') {
    throw new AccessTokenError('configuration');
  }
  if (!Number.isSafeInteger(refreshTimeoutMs) || refreshTimeoutMs <= 0) {
    throw new AccessTokenError('configuration');
  }
  if (!Number.isSafeInteger(skewMs) || skewMs < 0) {
    throw new AccessTokenError('configuration');
  }

  const client = createClient({ clientEmail, privateKeyPem, refreshTimeoutMs, skewMs });
  if (client === null || typeof client !== 'object' || typeof client.authorize !== 'function') {
    throw new AccessTokenError('configuration');
  }

  /** @type {{accessToken: string, expiresAtMs: number} | null} */
  let cached = null;
  /** @type {Promise<{accessToken: string, expiresAtMs: number}> | null} */
  let pending = null;

  async function refresh() {
    let issued;
    try {
      issued = await settleWithin(client.authorize(), refreshTimeoutMs);
    } catch (error) {
      // A timeout already carries the fixed code. Anything else may contain a
      // Google error body or the assertion; neither survives this boundary.
      throw error instanceof AccessTokenError ? error : new AccessTokenError('refresh');
    }

    const accessToken = issued?.access_token;
    const expiresAtMs = issued?.expiry_date;
    if (
      typeof accessToken !== 'string' ||
      accessToken.length < MIN_TOKEN_LENGTH ||
      !Number.isFinite(expiresAtMs) ||
      expiresAtMs <= now()
    ) {
      throw new AccessTokenError('response');
    }
    cached = Object.freeze({ accessToken, expiresAtMs });
    return cached;
  }

  return Object.freeze({
    async getAccessToken() {
      const nowMs = now();
      if (cached !== null && cached.expiresAtMs - nowMs > skewMs) {
        return { accessToken: cached.accessToken, expiresAtMs: cached.expiresAtMs };
      }
      if (pending === null) {
        // Clear before another caller can observe a settled promise, so a
        // failed refresh is retried on the next send instead of being reused.
        pending = refresh().finally(() => {
          pending = null;
        });
      }
      const token = await pending;
      return { accessToken: token.accessToken, expiresAtMs: token.expiresAtMs };
    },
    invalidate(token) {
      if (cached !== null && (token === undefined || cached.accessToken === token)) {
        cached = null;
      }
    },
  });
}

/**
 * Race a promise against a bound. The race attaches handlers to the original
 * promise, so a late rejection after a timeout is never an unhandled one.
 */
function settleWithin(promise, timeoutMs) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new AccessTokenError('timeout')), timeoutMs);
  });
  return Promise.race([Promise.resolve(promise), timeout]).finally(() => clearTimeout(timer));
}

function isEmail(value) {
  return /^[^@\s]+@[^@\s]+$/.test(value);
}
