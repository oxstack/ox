/**
 * The only reason codes an outcome may carry.
 *
 * Provider text is untrusted: an APNs `reason` or an FCM `errorCode` could be
 * anything, including a device token or an access token. An adapter keeps a
 * provider word only when it is one of the codes below, and otherwise uses the
 * fixed fallback for the HTTP status. Nothing copied from a response body can
 * reach an outcome, a log or an error.
 */
export const APNS_INVALID_TOKEN_REASONS = new Set([
  'BadDeviceToken',
  'DeviceTokenNotForTopic',
  'Unregistered',
]);

export const APNS_AUTH_REASONS = new Set([
  'ExpiredProviderToken',
  'InvalidProviderToken',
  'MissingProviderToken',
  'TooManyProviderTokenUpdates',
]);

export const FCM_INVALID_TOKEN_REASONS = new Set(['UNREGISTERED', 'INVALID_REGISTRATION']);

export const FCM_AUTH_REASONS = new Set([
  'SENDER_ID_MISMATCH',
  'THIRD_PARTY_AUTH_ERROR',
  'UNAUTHENTICATED',
  'PERMISSION_DENIED',
]);

export const FCM_TRANSIENT_REASONS = new Set([
  'UNAVAILABLE',
  'INTERNAL',
  'QUOTA_EXCEEDED',
  'TOO_MANY_REQUESTS',
]);

/**
 * Codes this package assigns itself, plus the network codes a transport may
 * report. A transport code that is not listed becomes `unknown`.
 */
export const FIXED_REASONS = new Set([
  'expires_at_passed',
  'payload_too_large',
  'bad_request',
  'unexpected_status',
  'provider_unavailable',
  'access_token_unavailable',
  'project_not_found',
  'unauthorized',
  'timeout',
  'closed',
  'unknown',
  'response_body',
  'request',
  'ECONNRESET',
  'ECONNREFUSED',
  'ENOTFOUND',
  'EHOSTUNREACH',
  'ENETUNREACH',
  'EPIPE',
  'ETIMEDOUT',
  'EAI_AGAIN',
  'ERR_HTTP2_STREAM_ERROR',
  'ERR_HTTP2_SESSION_ERROR',
  'ERR_HTTP2_GOAWAY_SESSION',
  'ERR_STREAM_DESTROYED',
  'ERR_STREAM_WRITE_AFTER_END',
  'UND_ERR_CONNECT_TIMEOUT',
  'UND_ERR_SOCKET',
  'UND_ERR_HEADERS_TIMEOUT',
  'UND_ERR_BODY_TIMEOUT',
]);

const KNOWN = new Set([
  ...APNS_INVALID_TOKEN_REASONS,
  ...APNS_AUTH_REASONS,
  ...FCM_INVALID_TOKEN_REASONS,
  ...FCM_AUTH_REASONS,
  ...FCM_TRANSIENT_REASONS,
  ...FIXED_REASONS,
]);

/** Keep a reason only when it is one of the codes above. */
export function sanitizeReason(value, fallback = 'unknown') {
  return typeof value === 'string' && KNOWN.has(value) ? value : fallback;
}
