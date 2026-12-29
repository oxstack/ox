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
/** The host's alerts live nine minutes, which leaves room for clock skew. */
const MAX_LIFETIME_MS = 10 * 60_000;
/** A Live Activity end is only useful while the activity is still current. */
const MAX_ACTIVITY_LIFETIME_MS = 120_000;
/** The app keeps an ended activity on screen this long, and so does a push. */
const ACTIVITY_DISMISSAL_DELAY_SECONDS = 10;
/** An update carries no dismissal; the widget goes stale if it stops arriving. */
const ACTIVITY_STALE_DELAY_SECONDS = 180;
/** Foundation's reference date, 2001-01-01T00:00:00Z, in Unix seconds. */
const FOUNDATION_EPOCH_SECONDS = 978_307_200;
/** Apple accepts a provider token for an hour and a new one every 20 minutes. */
const JWT_REUSE_MS = 45 * 60_000;
const JWT_KV_TTL_SECONDS = 3600;

const FIELDS = new Set(['provider', 'routingToken', 'eventRef', 'expiresAt', 'pairingHint', 'kind', 'approvalActions']);
const ACTIVITY_END_FIELDS = new Set(['routingToken', 'expiresAt']);
const ACTIVITY_UPDATE_FIELDS = new Set(['routingToken', 'expiresAt', 'phase', 'startedAt']);
/** These are the only phases a push may set; an end has its own path. */
const ACTIVITY_UPDATE_PHASES = new Set(['running', 'needs_approval']);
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
  const path = url.pathname;
  const activityKind = path === '/v2/activity-end'
    ? 'end'
    : path === '/v2/activity-update'
      ? 'update'
      : path === '/v2/push'
        ? 'alert'
        : undefined;
  if (!activityKind) return reply(404, 'not_found');
  if (request.method !== 'POST') return reply(405, 'method_not_allowed', { allow: 'POST' });

  // Best effort: Cloudflare counts per location and loosely. The hostname's
  // rate limiting rule is the firm limit.
  if (env.RATE_LIMIT) {
    const key = request.headers.get('cf-connecting-ip') ?? 'unknown';
    const { success } = await env.RATE_LIMIT.limit({ key });
    if (!success) return reply(429, 'rate_limited');
  }

  const input = await readBody(request);
  if (activityKind !== 'alert') return handleActivity(activityKind, input, env, now, send);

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

  return providerAnswer(response, config, env, jwt);
}

/**
 * Ends or updates the phone's Live Activity through the same relay. The caller
 * supplies the routing token, a short-lived deadline and, for an update, one
 * generic phase plus an optional timer anchor. The event, the rest of the
 * content state and the timing are fixed here.
 */
async function handleActivity(kind, input, env, now, send) {
  const update = kind === 'update';
  // An update's timer anchor may not be in the relay's future, so compare it
  // with the wall clock that admits the request.
  const activity = update
    ? readActivityUpdate(input, Math.floor(now() / 1000))
    : readActivityEnd(input);
  if (!activity) return reply(400, 'invalid_request');
  const remainingMs = activity.expiresAt - now();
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
  const sendWithinMs = activity.expiresAt - now();
  if (sendWithinMs <= 0) return reply(422, 'expired');

  const timestampSeconds = Math.floor(now() / 1000);
  const payload = update
    ? buildActivityUpdatePayload(activity.phase, activity.startedAt, timestampSeconds)
    : buildActivityEndPayload(timestampSeconds);
  let response;
  try {
    response = await send(`${APNS_ORIGIN}/3/device/${activity.routingToken}`, {
      method: 'POST',
      headers: {
        authorization: `bearer ${jwt}`,
        // A Live Activity has its own topic and push type, derived from the
        // app's fixed bundle id. There is no alert and no collapse id.
        'apns-topic': `${config.topic}${LIVE_ACTIVITY_TOPIC_SUFFIX}`,
        'apns-push-type': 'liveactivity',
        // An end is the last visible state and is sent at once. A routine
        // phase update stays at Apple's lower priority, which is the normal
        // budget for a Live Activity update.
        'apns-priority': update ? '5' : '10',
        'apns-expiration': String(Math.ceil(activity.expiresAt / 1000)),
        'content-type': 'application/json',
      },
      body: JSON.stringify(payload),
      redirect: 'manual',
      signal: AbortSignal.timeout(Math.min(REQUEST_TIMEOUT_MS, sendWithinMs)),
    });
  } catch {
    return reply(503, 'transient', {}, 'provider_unreachable');
  }

  return providerAnswer(response, config, env, jwt);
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

/**
 * A routine phase update for the activity shown by the app. `phase` is one of
 * the two generic non-ended states, and `startedAt` is the optional Unix
 * second timer anchor carried only by running. Apple's content state is
 * `OXSessionActivitySnapshot`: Swift's default `Date` coding is a number of
 * seconds since Foundation's 2001 reference date, so the anchor is shifted
 * here. There is no alert, identifier, URL, dismissal or push-to-start.
 */
export function buildActivityUpdatePayload(phase, startedAt, timestampSeconds) {
  return {
    aps: {
      timestamp: timestampSeconds,
      event: 'update',
      'content-state': {
        phase,
        ...(startedAt === undefined ? {} : { startedAt: startedAt - FOUNDATION_EPOCH_SECONDS }),
      },
      'stale-date': timestampSeconds + ACTIVITY_STALE_DELAY_SECONDS,
    },
  };
}

/** Maps an APNs answer to the same fixed words for both endpoints. */
async function providerAnswer(response, config, env, jwt) {
  if (response.status >= 200 && response.status <= 299) {
    // Drain or cancel the body so Workers does not keep the subrequest slot open.
    await response.body?.cancel?.().catch(() => {});
    return reply(200, 'delivered');
  }

  const reason = await providerReason(response);
  if (INVALID_TOKEN_REASONS.has(reason)) return reply(410, 'invalid_token', {}, reason);
  if (AUTH_REASONS.has(reason)) {
    // The next push signs again. This one is not retried: a second token
    // inside Apple's rotation interval would be refused as well.
    if (reason === 'ExpiredProviderToken' || reason === 'InvalidProviderToken') {
      await forgetProviderToken(config, env.TOKENS, jwt);
    }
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
    // Without a sound iOS shows the alert silently and does not vibrate. The
    // user turns it off per app in iOS Settings.
    aps: { alert: { title, body }, sound: 'default', ...category },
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

/**
 * Only the routing token, deadline, generic phase and optional timer anchor.
 * Every other field, including any caller text, is refused. `startedAt` is
 * Unix seconds since the epoch, no earlier than Foundation's reference date
 * and no later than the relay's wall clock, and exists only for running.
 */
function readActivityUpdate(input, nowSeconds) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) return undefined;
  for (const field of Object.keys(input)) if (!ACTIVITY_UPDATE_FIELDS.has(field)) return undefined;
  const { routingToken, expiresAt, phase, startedAt } = input;
  if (typeof routingToken !== 'string' || !APNS_TOKEN.test(routingToken)) return undefined;
  if (!Number.isSafeInteger(expiresAt)) return undefined;
  if (typeof phase !== 'string' || !ACTIVITY_UPDATE_PHASES.has(phase)) return undefined;
  if (startedAt !== undefined) {
    if (phase !== 'running') return undefined;
    if (!Number.isSafeInteger(startedAt)) return undefined;
    if (startedAt < FOUNDATION_EPOCH_SECONDS || startedAt > nowSeconds) return undefined;
  }
  return { routingToken, expiresAt, phase, startedAt };
}

function readConfig(env) {
  const { APNS_KEY_P8: key, APNS_KEY_ID: keyId, APNS_TEAM_ID: teamId, APNS_TOPIC: topic } = env;
  if (typeof key !== 'string' || !key.includes('PRIVATE KEY')) return undefined;
  if (typeof keyId !== 'string' || !KEY_ID.test(keyId)) return undefined;
  if (typeof teamId !== 'string' || !KEY_ID.test(teamId)) return undefined;
  if (typeof topic !== 'string' || !TOPIC.test(topic)) return undefined;
  return { key, keyId, teamId, topic };
}

/**
 * Returns a fresh APNs provider token without sharing KV I/O promises across
 * requests: Cloudflare Workers forbids awaiting another request's I/O context.
 * Only plain immutable token state is shared in `memory`; if concurrent cold
 * requests race to sign, only the first winner stores its token in `memory`
 * and KV, and trailing requests adopt that same token before sending to APNs.
 */
async function providerToken(config, kv, now) {
  const fresh = (issuedAtMs) => {
    const age = now() - issuedAtMs;
    return age >= 0 && age < JWT_REUSE_MS;
  };
  if (memory.token && memory.keyId === config.keyId && fresh(memory.issuedAtMs)) {
    return memory.token;
  }

  const stored = kv ? await kv.get(kvKey(config), 'json').catch(() => null) : null;
  if (stored && typeof stored.token === 'string' && fresh(stored.issuedAtMs)) {
    Object.assign(memory, { token: stored.token, issuedAtMs: stored.issuedAtMs, keyId: config.keyId });
    return stored.token;
  }

  // Another request in this isolate may have refreshed while our KV read ran.
  if (memory.token && memory.keyId === config.keyId && fresh(memory.issuedAtMs)) {
    return memory.token;
  }

  const issuedAtMs = now();
  const token = await signProviderToken(config, issuedAtMs);

  // If another concurrent request finished signing first, adopt its token so
  // APNs only ever sees one provider token and KV receives a single write.
  if (memory.token && memory.keyId === config.keyId && fresh(memory.issuedAtMs)) {
    return memory.token;
  }
  Object.assign(memory, { token, issuedAtMs, keyId: config.keyId });
  if (kv) {
    await kv
      .put(kvKey(config), JSON.stringify({ token, issuedAtMs }), { expirationTtl: JWT_KV_TTL_SECONDS })
      .catch(() => {});
  }
  return token;
}

async function forgetProviderToken(config, kv, jwt) {
  if (memory.keyId === config.keyId && jwt !== undefined && memory.token && memory.token !== jwt) {
    return;
  }
  if (memory.keyId === config.keyId && (jwt === undefined || memory.token === jwt)) {
    memory.token = undefined;
  }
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
