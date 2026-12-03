import { NOTIFICATION_BODY, NOTIFICATION_TITLE, SESSION_COPY } from '../copy.js';
import { InvalidInputError, TransportError } from '../errors.js';
import { readApprovalRequest, readSessionRequest } from '../input.js';
import { delivered, expired, invalidRequest, invalidToken, providerAuth, transient } from '../outcome.js';
import {
  FCM_AUTH_REASONS,
  FCM_INVALID_TOKEN_REASONS,
  FCM_TRANSIENT_REASONS,
} from '../reasons.js';
import { sessionRefSuffix } from '../values.js';

const PROJECT_ID = /^[a-z0-9][a-z0-9.:-]{2,127}$/;
const MAX_PAYLOAD_BYTES = 4096;
/** FCM's maximum `android.ttl`. */
const MAX_TTL_SECONDS = 2_419_200;
/** Ask for a token that is still valid after normal request latency. */
const ACCESS_TOKEN_SKEW_MS = 60_000;
/** Never wait past the moment the alert stops being useful. */
export const FCM_REQUEST_TIMEOUT_MS = 10_000;
/** The tap action the pilot APK registers for every FCM alert. */
const CLICK_ACTION = 'dev.ox.mobile.action.APPROVAL';

const KNOWN_WORDS = new Set([
  ...FCM_INVALID_TOKEN_REASONS,
  ...FCM_AUTH_REASONS,
  ...FCM_TRANSIENT_REASONS,
]);

/** The alert copy is fixed. Its data carries the opaque reference and optional hint. */
export function buildFcmMessage({ routingToken, approvalRef, pairingHint, ttlSeconds, targetField = 'token' }) {
  return {
    message: {
      [targetField === 'fid' ? 'fid' : 'token']: routingToken,
      notification: { title: NOTIFICATION_TITLE, body: NOTIFICATION_BODY },
      data: {
        approval_ref: approvalRef,
        ...(pairingHint === undefined ? {} : { pairing_hint: pairingHint }),
      },
      android: {
        priority: 'high',
        ttl: `${ttlSeconds}s`,
        notification: {
          click_action: CLICK_ACTION,
          proxy: 'DENY',
        },
      },
    },
  };
}

/**
 * The session copy is fixed per known kind. Its data names the kind, the
 * reference suffix a tap looks up and the required pairing hint. It carries no
 * approval reference and nothing supplied by the host.
 */
export function buildFcmSessionMessage({
  routingToken,
  kind,
  eventRef,
  sessionRef,
  pairingHint,
  ttlSeconds,
  targetField = 'token',
}) {
  const { title, body } = SESSION_COPY[kind];
  // `eventRef` is the host's full `s1_` reference; `sessionRef` is the checked
  // suffix the adapter already extracted.
  const ref = sessionRef ?? sessionRefSuffix(eventRef) ?? eventRef;
  return {
    message: {
      [targetField === 'fid' ? 'fid' : 'token']: routingToken,
      notification: { title, body },
      data: { kind, session_ref: ref, pairing_hint: pairingHint },
      android: {
        priority: 'high',
        ttl: `${ttlSeconds}s`,
        notification: {
          click_action: CLICK_ACTION,
          proxy: 'DENY',
        },
      },
    },
  };
}

/**
 * FCM HTTP v1 delivery.
 *
 * Config is explicit: `projectId`, an injected `accessTokenProvider`, and an
 * injected `transport`. Use `targetField: 'fid'` for a project whose clients
 * register with Firebase Installation IDs. The default is `token` for
 * senders with legacy FCM registration tokens. The access token provider returns
 * `{ accessToken, expiresAtMs }` (or a bare string); the server wires Google's
 * official auth library to it later. The adapter asks on every send and keeps
 * no token cache, so the provider owns refresh and caching.
 */
export class FcmPushAdapter {
  #projectId;
  #targetField;
  #accessTokenProvider;
  #transport;
  #now;

  constructor({ projectId, accessTokenProvider, transport, targetField = 'token', now = Date.now } = {}) {
    if (typeof projectId !== 'string' || !PROJECT_ID.test(projectId)) {
      throw new InvalidInputError('projectId');
    }
    if (
      typeof accessTokenProvider !== 'function' &&
      typeof accessTokenProvider?.getAccessToken !== 'function'
    ) {
      throw new InvalidInputError('accessTokenProvider');
    }
    if (!transport || typeof transport.send !== 'function') {
      throw new InvalidInputError('transport');
    }
    if (targetField !== 'token' && targetField !== 'fid') {
      throw new InvalidInputError('targetField');
    }
    if (typeof now !== 'function') throw new InvalidInputError('now');
    this.#projectId = projectId;
    this.#targetField = targetField;
    this.#accessTokenProvider = accessTokenProvider;
    this.#transport = transport;
    this.#now = now;
  }

  /**
   * @param {{ routingToken: string, approvalRef: string, expiresAt: Date|number, pairingHint?: string }} request
   */
  async send(request) {
    // An explicitly typed request is a session alert; the approval path stays
    // exactly the request shape the dispatcher sends today.
    if (isSessionRequest(request)) return this.sendSession(request);
    const parsed = readApprovalRequest(request);
    return this.#deliver({
      expiresAtMs: parsed.expiresAtMs,
      message: {
        routingToken: parsed.routingToken,
        approvalRef: parsed.approvalRef,
        pairingHint: parsed.pairingHint,
        targetField: this.#targetField,
      },
      build: buildFcmMessage,
    });
  }

  /**
   * Deliver one explicitly typed finished, failed or goal_reached session
   * alert. The request is validated before an access token is fetched or a
   * transport is called, and the same expiry, size and response handling as
   * an approval applies.
   *
   * @param {{
   *   routingToken: string,
   *   kind: 'finished'|'failed'|'goal_reached',
   *   eventRef: string,
   *   expiresAt: Date|number,
   *   pairingHint: string,
   * }} request
   */
  async sendSession(request) {
    const parsed = readSessionRequest(request);
    return this.#deliver({
      expiresAtMs: parsed.expiresAtMs,
      message: {
        routingToken: parsed.routingToken,
        kind: parsed.kind,
        sessionRef: parsed.sessionRef,
        pairingHint: parsed.pairingHint,
        targetField: this.#targetField,
      },
      build: buildFcmSessionMessage,
    });
  }

  async #deliver({ expiresAtMs, message, build }) {
    if (expiresAtMs <= this.#now()) return expired('fcm');

    // The ttl string only shrinks with the real value, so this probe is an
    // upper bound: an oversized payload is refused before a credential is
    // fetched for a send that could never happen.
    const upperBound = JSON.stringify(build({ ...message, ttlSeconds: MAX_TTL_SECONDS }));
    if (Buffer.byteLength(upperBound) > MAX_PAYLOAD_BYTES) {
      return invalidRequest('fcm', 'payload_too_large');
    }

    const accessToken = await this.#resolveAccessToken(this.#now());
    if (!accessToken) return providerAuth('fcm', 'access_token_unavailable');

    // Getting an access token can mean a network refresh, so the expiry is
    // checked again before anything is sent or timed.
    const nowMs = this.#now();
    if (expiresAtMs <= nowMs) return expired('fcm');

    const ttlSeconds = Math.min(MAX_TTL_SECONDS, Math.floor((expiresAtMs - nowMs) / 1000));
    const body = JSON.stringify(build({ ...message, ttlSeconds }));

    const timeoutMs = Math.min(FCM_REQUEST_TIMEOUT_MS, expiresAtMs - nowMs);

    let response;
    try {
      response = await this.#transport.send({
        projectId: this.#projectId,
        accessToken,
        body,
        timeoutMs,
      });
    } catch (error) {
      if (error instanceof TransportError) return transient('fcm', error.code);
      throw error;
    }
    if (!response || typeof response.status !== 'number') {
      throw new TypeError('FCM transport returned no status');
    }

    if (response.status >= 200 && response.status <= 299) {
      return delivered('fcm', fcmMessageId(response.bodyText));
    }

    const error = parseFcmError(response.bodyText);
    return classifyFcm(response.status, error, retryAfterMs(response.headers));
  }

  async #resolveAccessToken(nowMs) {
    let issued;
    try {
      issued =
        typeof this.#accessTokenProvider === 'function'
          ? await this.#accessTokenProvider()
          : await this.#accessTokenProvider.getAccessToken();
    } catch {
      return null;
    }
    const accessToken = typeof issued === 'string' ? issued : issued?.accessToken;
    const expiresAtMs = typeof issued === 'object' && issued !== null ? issued.expiresAtMs : undefined;
    if (typeof accessToken !== 'string' || accessToken.length < 8) return null;
    if (expiresAtMs !== undefined) {
      if (!Number.isFinite(expiresAtMs) || expiresAtMs <= nowMs + ACCESS_TOKEN_SKEW_MS) return null;
    }
    return accessToken;
  }
}

function isSessionRequest(input) {
  return input !== null && typeof input === 'object' && !Array.isArray(input) &&
    Object.hasOwn(input, 'kind');
}

/**
 * Map one FCM HTTP v1 error to an outcome. Only the `status` and `errorCode`
 * identifiers are read; `message` is inspected for the registration-token
 * wording and then discarded, never copied to an outcome.
 */
export function classifyFcm(status, error, retryAfter) {
  const errorCode = error?.errorCode ?? '';
  const statusWord = error?.status ?? '';
  // Only a whitelisted word is kept; an unknown `errorCode` or `status` is
  // replaced by the fixed code for the HTTP status below.
  const word = [errorCode, statusWord].find((candidate) => KNOWN_WORDS.has(candidate)) ?? '';

  if (FCM_INVALID_TOKEN_REASONS.has(word)) return invalidToken('fcm', word);
  if (FCM_AUTH_REASONS.has(word)) return providerAuth('fcm', word);
  if (FCM_TRANSIENT_REASONS.has(word)) return transient('fcm', word, retryAfter);

  if (error?.registrationTokenInvalid) return invalidToken('fcm', 'INVALID_REGISTRATION');
  if (status === 404) {
    return providerAuth('fcm', 'project_not_found');
  }
  if (status === 401 || status === 403) {
    return providerAuth('fcm', 'unauthorized');
  }
  if (status === 429 || (status >= 500 && status <= 599)) {
    return transient('fcm', 'provider_unavailable', retryAfter);
  }
  if (status >= 400 && status <= 499) return invalidRequest('fcm', 'bad_request');
  return invalidRequest('fcm', 'unexpected_status');
}

function parseFcmError(bodyText) {
  if (typeof bodyText !== 'string' || bodyText.length === 0) return null;
  let parsed;
  try {
    parsed = JSON.parse(bodyText);
  } catch {
    return null;
  }
  const error = parsed?.error;
  if (!error || typeof error !== 'object') return null;

  let errorCode = '';
  if (Array.isArray(error.details)) {
    for (const detail of error.details) {
      if (typeof detail?.errorCode === 'string') {
        errorCode = detail.errorCode;
        break;
      }
    }
  }
  const message = typeof error.message === 'string' ? error.message : '';
  return {
    status: typeof error.status === 'string' ? error.status : '',
    errorCode: /^[A-Z0-9_]{1,64}$/.test(errorCode) ? errorCode : '',
    // Read only to classify; the text itself never leaves this function.
    registrationTokenInvalid: /registration[\s_-]?token|device[\s_-]?token/i.test(message),
  };
}

function fcmMessageId(bodyText) {
  if (typeof bodyText !== 'string' || bodyText.length === 0) return undefined;
  try {
    const name = JSON.parse(bodyText)?.name;
    // Only the documented message name is kept, so a successful response
    // cannot smuggle arbitrary text into an outcome.
    return typeof name === 'string' &&
      /^projects\/[A-Za-z0-9:._-]{1,128}\/messages\/[A-Za-z0-9:%._-]{1,128}$/.test(name)
      ? name
      : undefined;
  } catch {
    return undefined;
  }
}

function retryAfterMs(headers) {
  const value = headers?.['retry-after'];
  if (typeof value !== 'string' || !/^\d{1,6}$/.test(value)) return undefined;
  return Number(value) * 1000;
}
