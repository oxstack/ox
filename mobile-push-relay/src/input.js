import { InvalidInputError } from './errors.js';
import { EVENT_REF_PATTERN, PROVIDER_TOKEN_PATTERN } from './values.js';

const FIELDS = new Set(['routingToken', 'approvalRef', 'expiresAt']);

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
  if (typeof routingToken !== 'string' || !PROVIDER_TOKEN_PATTERN.test(routingToken)) {
    throw new InvalidInputError('routingToken');
  }
  if (typeof approvalRef !== 'string' || !EVENT_REF_PATTERN.test(approvalRef)) {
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
