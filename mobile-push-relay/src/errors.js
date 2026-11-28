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

/** Keep a provider or runtime code only when it is a short identifier. */
export function safeCode(value) {
  return typeof value === 'string' && /^[A-Za-z0-9_]{1,32}$/.test(value) ? value : 'unknown';
}
