import { NOTIFICATION_BODY, NOTIFICATION_TITLE } from '../copy.js';
import { InvalidInputError, TransportError } from '../errors.js';
import { readApprovalRequest } from '../input.js';
import {
  delivered,
  expired,
  invalidRequest,
  invalidToken,
  providerAuth,
  transient,
} from '../outcome.js';
import { APNS_AUTH_REASONS, APNS_INVALID_TOKEN_REASONS } from '../reasons.js';
import { createApnsJwt } from './jwt.js';

const TOPIC = /^[A-Za-z0-9.-]{1,155}$/;
const MAX_PAYLOAD_BYTES = 4096;
/** Never wait past the moment the alert stops being useful. */
const REQUEST_TIMEOUT_MS = 10_000;

/** The alert copy is fixed. Its data carries the opaque reference and optional hint. */
export function buildApnsPayload(approvalRef, pairingHint) {
  return {
    aps: { alert: { title: NOTIFICATION_TITLE, body: NOTIFICATION_BODY }, sound: 'default' },
    ox: {
      approval_ref: approvalRef,
      ...(pairingHint === undefined ? {} : { pairing_hint: pairingHint }),
    },
  };
}

/**
 * APNs token-based delivery over HTTP/2.
 *
 * Config is explicit: `key` (PKCS#8 PEM of the APNs `.p8`), `keyId`, `teamId`,
 * `topic` (the app's bundle ID), and an injected `transport` that speaks the
 * APNs request shape. Production uses `createApnsHttp2Transport()`, which
 * connects to `api.push.apple.com`.
 */
export class ApnsPushAdapter {
  #topic;
  #transport;
  #jwt;
  #now;

  constructor({ key, keyId, teamId, topic, transport, jwt, now = Date.now } = {}) {
    if (typeof topic !== 'string' || !TOPIC.test(topic)) throw new InvalidInputError('topic');
    if (typeof now !== 'function') throw new InvalidInputError('now');
    if (!transport || typeof transport.send !== 'function') {
      throw new InvalidInputError('transport');
    }
    this.#topic = topic;
    this.#transport = transport;
    this.#now = now;
    this.#jwt = jwt ?? createApnsJwt({ key, keyId, teamId, now });
    if (typeof this.#jwt.getToken !== 'function' || typeof this.#jwt.invalidate !== 'function') {
      throw new InvalidInputError('jwt');
    }
  }

  /**
   * @param {{ routingToken: string, approvalRef: string, expiresAt: Date|number, pairingHint?: string }} request
   */
  async send(request) {
    const parsed = readApprovalRequest(request);
    if (parsed.expiresAtMs <= this.#now()) return expired('apns');

    const payload = JSON.stringify(buildApnsPayload(parsed.approvalRef, parsed.pairingHint));
    if (Buffer.byteLength(payload) > MAX_PAYLOAD_BYTES) {
      return invalidRequest('apns', 'payload_too_large');
    }

    const issued = await this.#jwt.getToken();
    // Minting the token may take a moment; the approval cannot be sent after
    // it has expired, and the request may not outlive it either.
    const nowMs = this.#now();
    if (parsed.expiresAtMs <= nowMs) return expired('apns');
    const timeoutMs = Math.min(REQUEST_TIMEOUT_MS, parsed.expiresAtMs - nowMs);

    const result = await this.#deliver(parsed, issued.token, payload, timeoutMs);
    if (result.error) return transient('apns', result.error.code);

    const { response } = result;
    if (isSuccess(response.status)) return delivered('apns', apnsId(response.headers));

    const reason = responseReason(response.bodyText);
    if (response.status === 403 && reason === 'ExpiredProviderToken') {
      // Standard token rotation: drop the cached token so the next send signs
      // a fresh one. Re-sending now would mint a token inside Apple's
      // 20-minute minimum rotation interval for the same key, which APNs
      // refuses, so the answer is returned instead of retried.
      this.#jwt.invalidate(issued.token);
      return providerAuth('apns', reason);
    }

    return classifyApns(response.status, reason);
  }

  async #deliver(parsed, token, payload, timeoutMs) {
    try {
      const response = await this.#transport.send({
        deviceToken: parsed.routingToken,
        headers: {
          authorization: `bearer ${token}`,
          'apns-topic': this.#topic,
          'apns-push-type': 'alert',
          'apns-expiration': String(Math.ceil(parsed.expiresAtMs / 1000)),
          'apns-priority': '10',
          'content-type': 'application/json',
        },
        payload,
        timeoutMs,
      });
      if (!response || typeof response.status !== 'number') {
        throw new TypeError('APNs transport returned no status');
      }
      return { response };
    } catch (error) {
      if (error instanceof TransportError) return { error };
      throw error;
    }
  }
}

/**
 * Map one APNs response to an outcome. `reason` comes from the response body
 * and is kept only when it is a whitelisted code; every other word is replaced
 * by the fixed code for the HTTP status.
 */
export function classifyApns(status, reason) {
  const known = typeof reason === 'string' ? reason : '';
  if (APNS_INVALID_TOKEN_REASONS.has(known)) return invalidToken('apns', known);
  if (APNS_AUTH_REASONS.has(known)) return providerAuth('apns', known);
  if (status === 429 || (status >= 500 && status <= 599)) {
    return transient('apns', 'provider_unavailable');
  }
  if (status >= 400 && status <= 499) return invalidRequest('apns', 'bad_request');
  return invalidRequest('apns', 'unexpected_status');
}

function isSuccess(status) {
  return status >= 200 && status <= 299;
}

function responseReason(bodyText) {
  if (typeof bodyText !== 'string' || bodyText.length === 0) return '';
  try {
    const parsed = JSON.parse(bodyText);
    return typeof parsed?.reason === 'string' ? parsed.reason : '';
  } catch {
    return '';
  }
}

function apnsId(headers) {
  const value = headers?.['apns-id'];
  return typeof value === 'string' && /^[0-9a-fA-F-]{36}$/.test(value) ? value : undefined;
}
