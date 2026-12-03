import { SESSION_COPY } from './copy.js';
import { InvalidInputError } from './errors.js';
import {
  EVENT_REF_PATTERN,
  PROVIDER_TOKEN_PATTERN,
  isCanonicalBase64Url32,
  sessionRefSuffix,
} from './values.js';

const FIELDS = new Set(['routingToken', 'approvalRef', 'expiresAt', 'pairingHint']);
const SESSION_FIELDS = new Set(['routingToken', 'kind', 'eventRef', 'expiresAt', 'pairingHint']);

/**
 * Validate the only input an adapter accepts: where to deliver, which opaque
 * approval, when delivery stops being useful and the optional pairing hint. Unknown fields are rejected,
 * so no caller-supplied title, body or prompt can reach a provider.
 *
 * @param {unknown} input
 * @returns {{
 *   routingToken: string,
 *   approvalRef: string,
 *   expiresAtMs: number,
 *   pairingHint?: string,
 *   approvalActions?: boolean,
 * }}
 */
export function readApprovalRequest(input, { allowApprovalActions = false } = {}) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new InvalidInputError('approval request');
  }
  for (const field of Object.keys(input)) {
    // The field name itself is caller input and is never repeated back.
    if (!FIELDS.has(field) && !(allowApprovalActions && field === 'approvalActions')) {
      throw new InvalidInputError('field');
    }
  }

  const { routingToken, approvalRef, expiresAt, pairingHint, approvalActions } = input;
  if (typeof routingToken !== 'string' || !PROVIDER_TOKEN_PATTERN.test(routingToken)) {
    throw new InvalidInputError('routingToken');
  }
  if (typeof approvalRef !== 'string' || !EVENT_REF_PATTERN.test(approvalRef)) {
    throw new InvalidInputError('approvalRef');
  }
  if (pairingHint !== undefined && !isCanonicalBase64Url32(pairingHint)) {
    throw new InvalidInputError('pairingHint');
  }
  if (Object.hasOwn(input, 'approvalActions') && (
    typeof approvalActions !== 'boolean' ||
    (approvalActions && (!isCanonicalBase64Url32(approvalRef) || pairingHint === undefined))
  )) {
    throw new InvalidInputError('approvalActions');
  }

  return Object.freeze({
    routingToken,
    approvalRef,
    expiresAtMs: readExpiresAtMs(expiresAt),
    ...(pairingHint === undefined ? {} : { pairingHint }),
    ...(approvalActions === true ? { approvalActions } : {}),
  });
}

/**
 * Validate the only input a session adapter accepts: where to deliver, which
 * known session kind, the host-minted `s1_` reference, when delivery stops
 * being useful and the required pairing hint. A session notification carries
 * no approval reference and no caller-supplied copy; unknown fields are
 * rejected before an access token or transport is touched.
 *
 * @param {unknown} input
 * @returns {{
 *   routingToken: string,
 *   kind: 'finished'|'failed'|'goal_reached',
 *   sessionRef: string,
 *   expiresAtMs: number,
 *   pairingHint: string,
 * }}
 */
export function readSessionRequest(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new InvalidInputError('session request');
  }
  for (const field of Object.keys(input)) {
    // The field name itself is caller input and is never repeated back.
    if (!SESSION_FIELDS.has(field)) throw new InvalidInputError('field');
  }

  const { routingToken, kind, eventRef, expiresAt, pairingHint } = input;
  if (typeof routingToken !== 'string' || !PROVIDER_TOKEN_PATTERN.test(routingToken)) {
    throw new InvalidInputError('routingToken');
  }
  if (typeof kind !== 'string' || !Object.hasOwn(SESSION_COPY, kind)) {
    throw new InvalidInputError('kind');
  }
  const sessionRef = sessionRefSuffix(eventRef);
  if (sessionRef === undefined) throw new InvalidInputError('eventRef');
  if (!isCanonicalBase64Url32(pairingHint)) throw new InvalidInputError('pairingHint');

  return Object.freeze({
    routingToken,
    kind,
    sessionRef,
    expiresAtMs: readExpiresAtMs(expiresAt),
    pairingHint,
  });
}

function readExpiresAtMs(expiresAt) {
  let expiresAtMs;
  if (expiresAt instanceof Date) {
    expiresAtMs = expiresAt.getTime();
  } else if (typeof expiresAt === 'number') {
    expiresAtMs = expiresAt;
  } else {
    throw new InvalidInputError('expiresAt');
  }
  if (!Number.isSafeInteger(expiresAtMs)) throw new InvalidInputError('expiresAt');
  return expiresAtMs;
}
