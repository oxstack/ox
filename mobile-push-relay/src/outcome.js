import { sanitizeReason } from './reasons.js';

/** The only results an adapter returns. Provider errors never throw. */
export const Status = Object.freeze({
  DELIVERED: 'delivered',
  EXPIRED: 'expired',
  INVALID_TOKEN: 'invalid_token',
  PROVIDER_AUTH: 'provider_auth',
  INVALID_REQUEST: 'invalid_request',
  TRANSIENT: 'transient',
});

function outcome(provider, status, extra = {}) {
  return Object.freeze({ provider, status, ...extra });
}

export function delivered(provider, messageId) {
  return outcome(provider, Status.DELIVERED, messageId ? { messageId } : {});
}

export function expired(provider) {
  return outcome(provider, Status.EXPIRED, { reason: 'expires_at_passed' });
}

export function invalidToken(provider, reason) {
  return outcome(provider, Status.INVALID_TOKEN, { reason: sanitizeReason(reason) });
}

export function providerAuth(provider, reason) {
  return outcome(provider, Status.PROVIDER_AUTH, { reason: sanitizeReason(reason) });
}

export function invalidRequest(provider, reason) {
  return outcome(provider, Status.INVALID_REQUEST, { reason: sanitizeReason(reason) });
}

export function transient(provider, reason, retryAfterMs) {
  const extra = { reason: sanitizeReason(reason) };
  if (Number.isFinite(retryAfterMs) && retryAfterMs > 0) extra.retryAfterMs = retryAfterMs;
  return outcome(provider, Status.TRANSIENT, extra);
}
