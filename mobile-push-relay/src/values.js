// Shared shapes for the opaque values the relay carries and the store keeps.

// Printable, non-space ASCII. APNs device tokens are hex; FCM registration
// tokens also contain `:` and `-`, both inside this range.
export const PROVIDER_TOKEN_PATTERN = /^[\x21-\x7E]{8,4096}$/;

// The relay mints this. Base64url keeps it safe in a payload and in logs that
// only ever see the payload, not the token.
export const EVENT_REF_PATTERN = /^[A-Za-z0-9_-]{16,128}$/;

// A host or installation identifier is authenticated and opaque before the
// store sees it. The relay never parses it and never uses it as a secret; it
// only refuses control characters and unbounded values.
export const OPAQUE_ID_PATTERN = /^[\x21-\x7E]{1,128}$/;
