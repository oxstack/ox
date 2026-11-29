import { sanitizeReason } from './reasons.js';

/** An invalid argument or configuration value. Never carries the value itself. */
export class InvalidInputError extends Error {
  constructor(field) {
    super(`invalid ${field}`);
    this.name = 'InvalidInputError';
    this.field = field;
  }
}

/**
 * A provider transport failed before a usable HTTP response existed.
 * `code` is a short, sanitized machine code (`timeout`, `ENOTFOUND`, ...).
 * The underlying error is deliberately not attached: it can contain the
 * request URL, which contains the device routing token.
 */
export class TransportError extends Error {
  constructor(code = 'unknown') {
    super(`push transport failed: ${safeCode(code)}`);
    this.name = 'TransportError';
    this.code = safeCode(code);
  }
}

const STORE_ERROR_CODES = new Set(['storage', 'open', 'schema', 'closed']);

/**
 * The durable store could not open, is closed, or has a schema this build does
 * not understand. Like a transport error it carries only a sanitized code, so
 * a database path or a stored token cannot leak through an error message.
 */
export class StoreError extends Error {
  constructor(code = 'storage') {
    const reason = STORE_ERROR_CODES.has(code) ? code : 'storage';
    super(`relay store failed: ${reason}`);
    this.name = 'StoreError';
    this.code = reason;
  }
}

/**
 * A versioned registration operation lost to the ordering fence: it is older
 * than the recorded operation, reuses the recorded version with a different
 * operation, provider or token, arrived without a version for a binding that
 * has ever been versioned, or tried to register a final revoked binding.
 *
 * It carries no field, identifier or token. HTTP reports every case with the
 * same fixed `409 {"error":"stale"}`, so a caller cannot use the answer to
 * enumerate a binding's history.
 */
export class StaleOperationError extends Error {
  constructor() {
    super('stale registration operation');
    this.name = 'StaleOperationError';
  }
}

/**
 * The host already holds the maximum number of registration fences this relay
 * keeps. The operation was not applied. `retryAfterMs` is present only when a
 * revoke fence is expected to become prunable; it is derived from that fence's
 * retention deadline, never from request input, and is absent when no fence
 * is eligible to age out.
 */
export class FenceCapacityError extends Error {
  constructor(retryAfterMs) {
    super('registration fence capacity reached');
    this.name = 'FenceCapacityError';
    this.retryAfterMs =
      Number.isSafeInteger(retryAfterMs) && retryAfterMs > 0
        ? retryAfterMs
        : undefined;
  }
}

const SERVICE_ERROR_CODES = new Set(['listen', 'started', 'stopped']);

/**
 * The relay service could not start, or a lifecycle call came in the wrong
 * order. The code is fixed, so a listen failure never repeats the address and
 * a lifecycle misuse never repeats the state it was in.
 */
export class ServiceError extends Error {
  constructor(code = 'listen') {
    const reason = SERVICE_ERROR_CODES.has(code) ? code : 'listen';
    super(`relay service failed: ${reason}`);
    this.name = 'ServiceError';
    this.code = reason;
  }
}

/** Keep only recognized provider and runtime codes. */
export function safeCode(value) {
  return sanitizeReason(value);
}
