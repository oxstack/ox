import { createHash, randomBytes } from 'node:crypto';
import { InvalidInputError } from '../errors.js';
import { OPAQUE_ID_PATTERN } from '../values.js';

const CREDENTIAL_BYTES = 32;
const CREDENTIAL_PATTERN = /^[A-Za-z0-9_-]{43}$/;
const BEARER_PATTERN = /^Bearer ([A-Za-z0-9_-]{43})$/i;
const ENTRY_FIELDS = new Set(['hostId', 'credentials']);

/**
 * Mint one host credential: 32 random bytes, base64url encoded (43 characters).
 * Provisioned out of band and given to one OX host only.
 */
export function generateHostCredential() {
  return randomBytes(CREDENTIAL_BYTES).toString('base64url');
}

/**
 * Build the bearer-credential index for the relay.
 *
 * `hosts` is trusted runtime configuration, for example:
 *
 *   [
 *     { hostId: 'host-…', credentials: [current, previous] },
 *   ]
 *
 * Every host may hold several credentials so a deployment can rotate one in
 * before it retires the old one. The relay indexes SHA-256 digests only: the
 * raw credentials are not retained after this call. A credential that appears
 * under two different host ids is a configuration error, because it would let
 * one credential act for two identities. Repeating a credential inside one
 * host's list is harmless and collapsed.
 *
 * The returned `authenticate(value)` accepts an `Authorization` header value
 * and returns the host id, or `undefined` for anything missing, malformed or
 * unknown. The caller answers every such failure the same way.
 */
export function createHostAuthenticator(hosts) {
  if (!Array.isArray(hosts)) throw new InvalidInputError('hosts');
  // A relay with no provisioned host cannot serve anyone; fail the deployment
  // at startup instead of answering 401 to every request.
  if (hosts.length === 0) throw new InvalidInputError('hosts');

  /** @type {Map<string, string>} SHA-256 hex digest to opaque host id. */
  const digests = new Map();

  for (const entry of hosts) {
    if (entry === null || typeof entry !== 'object' || Array.isArray(entry)) {
      throw new InvalidInputError('hosts');
    }
    for (const field of Object.keys(entry)) {
      if (!ENTRY_FIELDS.has(field)) throw new InvalidInputError('hosts');
    }

    const { hostId, credentials } = entry;
    if (typeof hostId !== 'string' || !OPAQUE_ID_PATTERN.test(hostId)) {
      throw new InvalidInputError('hosts');
    }
    if (!Array.isArray(credentials) || credentials.length === 0) {
      throw new InvalidInputError('hosts');
    }

    for (const credential of credentials) {
      if (!isCredential(credential)) throw new InvalidInputError('hosts');
      const digest = digestOf(credential);
      const existing = digests.get(digest);
      if (existing !== undefined && existing !== hostId) {
        throw new InvalidInputError('hosts');
      }
      digests.set(digest, hostId);
    }
  }

  return Object.freeze({
    /**
     * @param {unknown} authorization The `Authorization` header value.
     * @returns {string|undefined} The opaque host id, or undefined.
     */
    authenticate(authorization) {
      if (typeof authorization !== 'string') return undefined;
      const match = BEARER_PATTERN.exec(authorization);
      if (!match) return undefined;
      return digests.get(digestOf(match[1]));
    },
  });
}

function isCredential(value) {
  if (typeof value !== 'string' || !CREDENTIAL_PATTERN.test(value)) return false;
  const bytes = Buffer.from(value, 'base64url');
  // A 43-character base64url string always decodes to 32 bytes, but the final
  // character can carry non-zero padding bits. Require the canonical form so a
  // provisioning mistake fails here instead of producing an unusable secret.
  return bytes.length === CREDENTIAL_BYTES && bytes.toString('base64url') === value;
}

function digestOf(credential) {
  // The credential carries 256 random bits, so an unsalted digest is not
  // guessable or steerable by a caller: indexing by it does not need a
  // constant-time comparison against every entry.
  return createHash('sha256').update(credential, 'utf8').digest('hex');
}
