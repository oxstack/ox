// Shared shapes for the opaque values the relay carries and the store keeps.

// Printable, non-space ASCII. APNs device tokens are hex; FCM registration
// tokens also contain `:` and `-`, both inside this range.
export const PROVIDER_TOKEN_PATTERN = /^[\x21-\x7E]{8,4096}$/;

// The relay mints this. Base64url keeps it safe in a payload and in logs that
// only ever see the payload, not the token.
export const EVENT_REF_PATTERN = /^[A-Za-z0-9_-]{16,128}$/;

// A host or installation identifier is authenticated and opaque before the
// store sees it. The store accepts bounded printable values, including IDs
// issued before the current paired installation format.
export const OPAQUE_ID_PATTERN = /^[\x21-\x7E]{1,128}$/;

/** An exact, unpadded base64url encoding of 32 bytes. */
export function isCanonicalBase64Url32(value) {
  return typeof value === 'string' && value.length === 43 &&
    Buffer.from(value, 'base64url').toString('base64url') === value;
}

/** A session alert reference is `s1_` plus one canonical 32-byte base64url value. */
export const SESSION_REF_PREFIX = 's1_';

/** The fixed session alert kinds the FCM adapter can render. */
export const SESSION_KINDS = Object.freeze(['finished', 'failed', 'goal_reached']);

/** Whether `value` is one of the fixed session alert kinds. */
export function isSessionKind(value) {
  return typeof value === 'string' && SESSION_KINDS.includes(value);
}

/**
 * The canonical 43-character suffix of a session event reference, or
 * `undefined` when the value is not exactly `s1_` followed by one canonical
 * 32-byte base64url digest.
 */
export function sessionRefSuffix(value) {
  if (typeof value !== 'string' || !value.startsWith(SESSION_REF_PREFIX)) return undefined;
  const suffix = value.slice(SESSION_REF_PREFIX.length);
  return isCanonicalBase64Url32(suffix) ? suffix : undefined;
}
