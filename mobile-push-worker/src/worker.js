// OX Mobile push worker: a stateless signer in front of APNs.
//
// The paired OX host holds the phone's routing token and sends it with each
// alert. This worker checks the shape, signs with the publisher's APNs key and
// forwards a fixed alert. It keeps no registration, no queue and no log. The
// one stored value is the provider token in KV, because Apple refuses a key
// whose token is re-minted more often than every 20 minutes and isolates do
// not share memory.
//
// One file, no dependencies: it is uploaded as a single module.

// The lock-screen copy is fixed here per kind, never supplied by the caller.
// It names no command, session, prompt or file.
export const COPY = Object.freeze({
  approval: { title: 'OX needs your approval', body: 'Open OX to review this request.' },
  question: { title: 'OX has a question', body: 'Open OX to answer it.' },
  finished: { title: 'OX finished a session', body: 'Open OX to see the result.' },
  goal_reached: { title: 'OX reached its goal', body: 'Open OX to see the result.' },
  failed: { title: 'An OX session failed', body: 'Open OX to see what happened.' },
});
export const NOTIFICATION_TITLE = COPY.approval.title;
export const NOTIFICATION_BODY = COPY.approval.body;
/**
 * The one notification category this worker may set. It is fixed here, never
 * supplied by the caller, and only an approval may carry it.
 */
const APPROVAL_ACTIONS_CATEGORY = 'OX_APPROVAL_ACTIONS';
/** These wait for an answer in the paired app; a tap looks the request up. */
const ASKS = new Set(['approval', 'question']);
const SESSION_ALERTS = new Set(['finished', 'goal_reached', 'failed']);
// Older hosts use unmarked event references for APNs collapse only.
const SESSION_REF_PREFIX = 's1_';

const APNS_ORIGIN = 'https://api.push.apple.com';
const MAX_BODY_BYTES = 4096;
const REQUEST_TIMEOUT_MS = 10_000;
/** The host's alerts live two minutes; nothing is accepted far past that. */
const MAX_LIFETIME_MS = 10 * 60_000;
/** A Live Activity end is only useful while the activity is still current. */
const MAX_ACTIVITY_LIFETIME_MS = 120_000;
/** The app keeps an ended activity on screen this long, and so does a push. */
const ACTIVITY_DISMISSAL_DELAY_SECONDS = 10;
/** Apple accepts a provider token for an hour and a new one every 20 minutes. */
const JWT_REUSE_MS = 45 * 60_000;
const JWT_KV_TTL_SECONDS = 3600;

const FIELDS = new Set(['provider', 'routingToken', 'eventRef', 'expiresAt', 'pairingHint', 'kind', 'approvalActions']);
const ACTIVITY_END_FIELDS = new Set(['routingToken', 'expiresAt']);
const APNS_TOKEN = /^[0-9a-f]{64,200}$/;
const EVENT_REF = /^[A-Za-z0-9_-]{16,128}$/;
const BASE64URL_32 = /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/;
const TOPIC = /^[A-Za-z0-9.-]{1,155}$/;
const KEY_ID = /^[A-Z0-9]{10}$/;
const LIVE_ACTIVITY_TOPIC_SUFFIX = '.push-type.liveactivity';

// Provider text is untrusted. Only these words may reach a response.
const INVALID_TOKEN_REASONS = new Set(['BadDeviceToken', 'DeviceTokenNotForTopic', 'Unregistered']);
const AUTH_REASONS = new Set([
  'ExpiredProviderToken',
  'InvalidProviderToken',
  'MissingProviderToken',
  'TooManyProviderTokenUpdates',
]);

const memory = { token: undefined, issuedAtMs: 0, keyId: undefined };

export default {
  async fetch(request, env) {
    return handle(request, env);
  },
};

/** `deps` lets a test replace the network and the clock. */
export async function handle(request, env, deps = {}) {
  const now = deps.now ?? Date.now;
  const send = deps.fetch ?? fetch;
  const url = new URL(request.url);
  const activityEnd = url.pathname === '/v2/activity-end';
  if (!activityEnd && url.pathname !== '/v2/push') return reply(404, 'not_found');
  if (request.method !== 'POST') return reply(405, 'method_not_allowed', { allow: 'POST' });

  // Best effort: Cloudflare counts per location and loosely. The hostname's
  // rate limiting rule is the firm limit.
  if (env.RATE_LIMIT) {
    const key = request.headers.get('cf-connecting-ip') ?? 'unknown';
    const { success } = await env.RATE_LIMIT.limit({ key });
    if (!success) return reply(429, 'rate_limited');
  }

  const input = await readBody(request);
  if (activityEnd) return handleActivityEnd(input, env, now, send);

  const alert = readAlert(input);
  if (!alert) return reply(400, 'invalid_request');
  const remainingMs = alert.expiresAt - now();
  if (remainingMs <= 0) return reply(422, 'expired');
  if (remainingMs > MAX_LIFETIME_MS) return reply(400, 'invalid_request');

  const config = readConfig(env);
  if (!config) return reply(503, 'not_configured');

  let jwt;
  try {
    jwt = await providerToken(config, env.TOKENS, now);
  } catch {
    return reply(503, 'provider_auth', {}, 'signing_failed');
  }
  // Reading or signing the token takes time. The alert is not sent once it
  // has expired, and the request may not outlive it either.
  const sendWithinMs = alert.expiresAt - now();
  if (sendWithinMs <= 0) return reply(422, 'expired');

  let response;
  try {
    response = await send(`${APNS_ORIGIN}/3/device/${alert.routingToken}`, {
      method: 'POST',
      headers: {
        authorization: `bearer ${jwt}`,
        'apns-topic': config.topic,
        'apns-push-type': 'alert',
        'apns-priority': '10',
        'apns-expiration': String(Math.ceil(alert.expiresAt / 1000)),
        // A repeat of the same event replaces the alert instead of adding one.
        ...(alert.eventRef.length <= 64 ? { 'apns-collapse-id': alert.eventRef } : {}),
        'content-type': 'application/json',
      },
      body: JSON.stringify(
        buildApnsPayload(alert.eventRef, alert.pairingHint, alert.kind, alert.approvalActions),
      ),
      // Workers accept only 'follow' and 'manual'. A redirect is returned as it
      // is and refused below like any other unexpected answer.
      redirect: 'manual',
      signal: AbortSignal.timeout(Math.min(REQUEST_TIMEOUT_MS, sendWithinMs)),
    });
  } catch {
    return reply(503, 'transient', {}, 'provider_unreachable');
  }

  return providerAnswer(response, config, env);
}

/**
 * Ends the phone's Live Activity through the same relay. The caller supplies
 * only the routing token and a short-lived deadline; the event, content state
 * and dismissal time are fixed here.
 */
async function handleActivityEnd(input, env, now, send) {
  const end = readActivityEnd(input);
  if (!end) return reply(400, 'invalid_request');
  const remainingMs = end.expiresAt - now();
  if (remainingMs <= 0) return reply(422, 'expired');
  if (remainingMs > MAX_ACTIVITY_LIFETIME_MS) return reply(400, 'invalid_request');

  const config = readConfig(env);
  if (!config) return reply(503, 'not_configured');

  let jwt;
  try {
    jwt = await providerToken(config, env.TOKENS, now);
  } catch {
    return reply(503, 'provider_auth', {}, 'signing_failed');
  }
  const sendWithinMs = end.expiresAt - now();
  if (sendWithinMs <= 0) return reply(422, 'expired');

  let response;
  try {
    response = await send(`${APNS_ORIGIN}/3/device/${end.routingToken}`, {
      method: 'POST',
      headers: {
        authorization: `bearer ${jwt}`,
        // A Live Activity has its own topic and push type, derived from the
        // app's fixed bundle id. There is no alert and no collapse id.
        'apns-topic': `${config.topic}${LIVE_ACTIVITY_TOPIC_SUFFIX}`,
        'apns-push-type': 'liveactivity',
        'apns-priority': '10',
        'apns-expiration': String(Math.ceil(end.expiresAt / 1000)),
        'content-type': 'application/json',
      },
      body: JSON.stringify(buildActivityEndPayload(Math.floor(now() / 1000))),
      redirect: 'manual',
      signal: AbortSignal.timeout(Math.min(REQUEST_TIMEOUT_MS, sendWithinMs)),
    });
  } catch {
    return reply(503, 'transient', {}, 'provider_unreachable');
  }

  return providerAnswer(response, config, env);
}

/**
 * The only Live Activity push this worker sends. Apple requires these fields
 * inside `aps`, and the content state must decode as `OXSessionActivitySnapshot`.
 */
export function buildActivityEndPayload(timestampSeconds) {
  return {
    aps: {
      timestamp: timestampSeconds,
      event: 'end',
      'content-state': { phase: 'ended' },
      'dismissal-date': timestampSeconds + ACTIVITY_DISMISSAL_DELAY_SECONDS,
    },
  };
}

/** Maps an APNs answer to the same fixed words for both endpoints. */
async function providerAnswer(response, config, env) {
  if (response.status >= 200 && response.status <= 299) return reply(200, 'delivered');

  const reason = await providerReason(response);
  if (INVALID_TOKEN_REASONS.has(reason)) return reply(410, 'invalid_token', {}, reason);
  if (AUTH_REASONS.has(reason)) {
    // The next push signs again. This one is not retried: a second token
    // inside Apple's rotation interval would be refused as well.
    if (reason === 'ExpiredProviderToken') await forgetProviderToken(config, env.TOKENS);
    return reply(503, 'provider_auth', {}, reason);
  }
  if (response.status === 429 || response.status >= 500) {
    return reply(503, 'transient', {}, 'provider_unavailable');
  }
  return reply(502, 'provider_rejected', {}, 'bad_request');
}

/**
 * The alert copy is fixed. An ask carries its opaque request reference.
 * A marked session reference can be looked up by the paired phone.
 */
export function buildApnsPayload(eventRef, pairingHint, kind = 'approval', approvalActions = false) {
  const { title, body } = COPY[kind];
  const category = approvalActions === true && isActionableApproval(kind, eventRef, pairingHint)
    ? { category: APPROVAL_ACTIONS_CATEGORY }
    : {};
  const sessionRef = SESSION_ALERTS.has(kind) && eventRef.startsWith(SESSION_REF_PREFIX)
    ? eventRef.slice(SESSION_REF_PREFIX.length)
    : '';
  const routedSession = typeof pairingHint === 'string'
    && BASE64URL_32.test(pairingHint)
    && BASE64URL_32.test(sessionRef);
  return {
    aps: { alert: { title, body }, ...category },
    ox: {
      ...(ASKS.has(kind) ? { approval_ref: eventRef } : {}),
      ...(routedSession ? { session_ref: sessionRef } : {}),
      ...(kind === 'approval' ? {} : { kind }),
      ...(pairingHint === undefined ? {} : { pairing_hint: pairingHint }),
    },
  };
}

/** Reads at most the limit: a body without a declared length is cut off there. */
async function readBody(request) {
  const declared = Number(request.headers.get('content-length') ?? '0');
  if (!Number.isFinite(declared) || declared > MAX_BODY_BYTES) return undefined;
  if (!request.body) return undefined;
  const reader = request.body.getReader();
  const bytes = new Uint8Array(MAX_BODY_BYTES);
  let length = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (length + value.byteLength > MAX_BODY_BYTES) {
        await reader.cancel().catch(() => {});
        return undefined;
      }
      bytes.set(value, length);
      length += value.byteLength;
    }
  } catch {
    return undefined;
  }
  if (length === 0) return undefined;
  try {
    return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(0, length)));
  } catch {
    return undefined;
  }
}

function isActionableApproval(kind, eventRef, pairingHint) {
  return kind === 'approval'
    && typeof eventRef === 'string' && BASE64URL_32.test(eventRef)
    && typeof pairingHint === 'string' && BASE64URL_32.test(pairingHint);
}

/** Unknown fields are refused, so no caller text can reach the lock screen. */
function readAlert(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) return undefined;
  for (const field of Object.keys(input)) if (!FIELDS.has(field)) return undefined;
  const {
    provider,
    routingToken,
    eventRef,
    expiresAt,
    pairingHint,
    kind = 'approval',
    approvalActions = false,
  } = input;
  if (provider !== 'apns') return undefined;
  if (typeof routingToken !== 'string' || !APNS_TOKEN.test(routingToken)) return undefined;
  if (typeof eventRef !== 'string' || !EVENT_REF.test(eventRef)) return undefined;
  if (!Number.isSafeInteger(expiresAt)) return undefined;
  if (pairingHint !== undefined && (typeof pairingHint !== 'string' || !BASE64URL_32.test(pairingHint))) {
    return undefined;
  }
  if (typeof kind !== 'string' || !Object.hasOwn(COPY, kind)) return undefined;
  if (typeof approvalActions !== 'boolean') return undefined;
  if (approvalActions && !isActionableApproval(kind, eventRef, pairingHint)) return undefined;
  return { routingToken, eventRef, expiresAt, pairingHint, kind, approvalActions };
}

/** Only the routing token and the deadline: the end itself is not caller text. */
function readActivityEnd(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) return undefined;
  for (const field of Object.keys(input)) if (!ACTIVITY_END_FIELDS.has(field)) return undefined;
  const { routingToken, expiresAt } = input;
  if (typeof routingToken !== 'string' || !APNS_TOKEN.test(routingToken)) return undefined;
  if (!Number.isSafeInteger(expiresAt)) return undefined;
  return { routingToken, expiresAt };
}

function readConfig(env) {
  const { APNS_KEY_P8: key, APNS_KEY_ID: keyId, APNS_TEAM_ID: teamId, APNS_TOPIC: topic } = env;
  if (typeof key !== 'string' || !key.includes('PRIVATE KEY')) return undefined;
  if (typeof keyId !== 'string' || !KEY_ID.test(keyId)) return undefined;
  if (typeof teamId !== 'string' || !KEY_ID.test(teamId)) return undefined;
  if (typeof topic !== 'string' || !TOPIC.test(topic)) return undefined;
  return { key, keyId, teamId, topic };
}

/** One refresh at a time in an isolate: requests that overlap share it. */
const refreshing = new Map();

async function providerToken(config, kv, now) {
  const fresh = (issuedAtMs) => {
    const age = now() - issuedAtMs;
    return age >= 0 && age < JWT_REUSE_MS;
  };
  if (memory.token && memory.keyId === config.keyId && fresh(memory.issuedAtMs)) {
    return memory.token;
  }
  let refresh = refreshing.get(config.keyId);
  if (!refresh) {
    refresh = refreshProviderToken(config, kv, now, fresh).finally(() => {
      refreshing.delete(config.keyId);
    });
    refreshing.set(config.keyId, refresh);
  }
  return refresh;
}

async function refreshProviderToken(config, kv, now, fresh) {
  const stored = kv ? await kv.get(kvKey(config), 'json').catch(() => null) : null;
  if (stored && typeof stored.token === 'string' && fresh(stored.issuedAtMs)) {
    Object.assign(memory, { token: stored.token, issuedAtMs: stored.issuedAtMs, keyId: config.keyId });
    return stored.token;
  }
  const issuedAtMs = now();
  const token = await signProviderToken(config, issuedAtMs);
  Object.assign(memory, { token, issuedAtMs, keyId: config.keyId });
  if (kv) {
    await kv
      .put(kvKey(config), JSON.stringify({ token, issuedAtMs }), { expirationTtl: JWT_KV_TTL_SECONDS })
      .catch(() => {});
  }
  return token;
}

async function forgetProviderToken(config, kv) {
  memory.token = undefined;
  if (kv) await kv.delete(kvKey(config)).catch(() => {});
}

function kvKey(config) {
  return `apns-jwt:${config.keyId}`;
}

export async function signProviderToken({ key, keyId, teamId }, issuedAtMs) {
  const der = Uint8Array.from(
    atob(key.replace(/-----[A-Z ]+-----/g, '').replace(/\s+/g, '')),
    (char) => char.charCodeAt(0),
  );
  const signingKey = await crypto.subtle.importKey(
    'pkcs8',
    der,
    { name: 'ECDSA', namedCurve: 'P-256' },
    false,
    ['sign'],
  );
  const head = base64url(JSON.stringify({ alg: 'ES256', kid: keyId }));
  const claims = base64url(JSON.stringify({ iss: teamId, iat: Math.floor(issuedAtMs / 1000) }));
  const signature = await crypto.subtle.sign(
    { name: 'ECDSA', hash: 'SHA-256' },
    signingKey,
    new TextEncoder().encode(`${head}.${claims}`),
  );
  return `${head}.${claims}.${base64url(new Uint8Array(signature))}`;
}

function base64url(input) {
  const bytes = typeof input === 'string' ? new TextEncoder().encode(input) : input;
  let binary = '';
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

async function providerReason(response) {
  try {
    const parsed = JSON.parse((await response.text()).slice(0, 1024));
    return typeof parsed?.reason === 'string' ? parsed.reason : '';
  } catch {
    return '';
  }
}

function reply(status, word, headers = {}, reason) {
  return new Response(JSON.stringify({ status: word, ...(reason ? { reason } : {}) }), {
    status,
    headers: { 'content-type': 'application/json', 'cache-control': 'no-store', ...headers },
  });
}
