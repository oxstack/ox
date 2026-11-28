import { InvalidInputError } from './errors.js';

const FIELDS = new Set(['routingToken', 'approvalRef', 'expiresAt']);
// Printable, non-space ASCII. APNs device tokens are hex; FCM registration
// tokens also contain `:` and `-`, both inside this range.
const ROUTING_TOKEN = /^[\x21-\x7E]{8,4096}$/;
// The relay mints this. Base64url keeps it safe in a payload and in logs that
// only ever see the payload, not the token.
const APPROVAL_REF = /^[A-Za-z0-9_-]{16,128}$/;

/**
 * Validate the only input an adapter accepts: where to deliver, which opaque
 * approval, and when delivery stops being useful. Unknown fields are rejected,
 * so no caller-supplied title, body or prompt can reach a provider.
 *
 * @param {unknown} input
 * @returns {{ routingToken: string, approvalRef: string, expiresAtMs: number }}
 */
export function readApprovalRequest(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new InvalidInputError('approval request');
  }
  for (const field of Object.keys(input)) {
    // The field name itself is caller input and is never repeated back.
    if (!FIELDS.has(field)) throw new InvalidInputError('field');
  }

  const { routingToken, approvalRef, expiresAt } = input;
  if (typeof routingToken !== 'string' || !ROUTING_TOKEN.test(routingToken)) {
    throw new InvalidInputError('routingToken');
  }
  if (typeof approvalRef !== 'string' || !APPROVAL_REF.test(approvalRef)) {
    throw new InvalidInputError('approvalRef');
  }

  let expiresAtMs;
  if (expiresAt instanceof Date) {
    expiresAtMs = expiresAt.getTime();
  } else if (typeof expiresAt === 'number') {
    expiresAtMs = expiresAt;
  } else {
    throw new InvalidInputError('expiresAt');
  }
  if (!Number.isSafeInteger(expiresAtMs)) throw new InvalidInputError('expiresAt');

  return Object.freeze({ routingToken, approvalRef, expiresAtMs });
}
