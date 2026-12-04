import {
  FenceCapacityError,
  InvalidInputError,
  StaleOperationError,
  StoreError,
} from '../errors.js';
import { Provider } from '../store/relay-store.js';
import {
  isCanonicalBase64Url32,
  isSessionKind,
  sessionRefSuffix,
} from '../values.js';
import { createHostAuthenticator } from './host-auth.js';

/** Largest accepted request body. A provider token fits far below this. */
export const DEFAULT_MAX_BODY_BYTES = 8 * 1024;
/** Deployments may lower the body bound, never raise it past this ceiling. */
export const MAX_BODY_BYTES_CEILING = 64 * 1024;
/** How far ahead of the relay clock an approval may expire by default. */
export const DEFAULT_MAX_NOTIFICATION_LIFETIME_MS = 10 * 60_000;

const CAPABILITIES_PATH = '/v1/capabilities';
const APPROVAL_ACTIONS_PATH = '/v1/capabilities/approval-actions';

const ROUTES = new Map([
  ['/v1/registrations', Object.freeze(['PUT', 'DELETE'])],
  ['/v1/notifications', Object.freeze(['POST'])],
  [CAPABILITIES_PATH, Object.freeze(['GET'])],
  [APPROVAL_ACTIONS_PATH, Object.freeze(['GET'])],
]);

const REGISTRATION_FIELDS = new Set([
  'installationId',
  'provider',
  'routingToken',
  'approvalActions',
  'version',
  'operationExpiresAt',
]);
const REVOCATION_FIELDS = new Set([
  'installationId',
  'version',
  'operationExpiresAt',
]);
const NOTIFICATION_FIELDS = new Set([
  'installationId',
  'eventRef',
  'expiresAt',
  'kind',
  'registrationVersion',
  'approvalActions',
]);
const DEFAULT_PROVIDERS = Object.freeze([Provider.APNS, Provider.FCM]);

/**
 * The host-facing HTTP contract for the approval relay.
 *
 * This is a request handler, not a server: the deployment owns the listener,
 * the TLS ingress and the store. It authenticates one bearer credential per
 * request from `hosts` (trusted runtime configuration) and takes the opaque
 * host id from that credential only, never from the body. Every response is a
 * small fixed JSON status with `Cache-Control: no-store`; no response carries
 * a credential, a provider token, an identifier belonging to another host or a
 * value copied from the request.
 *
 * The endpoints are:
 *
 * - `PUT /v1/registrations`   `{ installationId, provider, routingToken,
 *                               version?, operationExpiresAt?,
 *                               approvalActions? }`
 * - `DELETE /v1/registrations` `{ installationId, version?,
 *                                operationExpiresAt? }`
 * - `POST /v1/notifications`  `{ installationId, eventRef, expiresAt }` with
 *   an optional `kind` for a typed FCM session alert
 * - `GET /v1/capabilities`    no body
 *
 * Each requires `Authorization: Bearer <credential>`. The registration and
 * notification endpoints also require `Content-Type: application/json`, and
 * their bodies are bounded flat JSON objects with exactly the fields the store
 * takes, minus `hostId`. The capability read takes no body and no request
 * content type.
 *
 * A registration request may carry the ordering envelope: `version` and
 * `operationExpiresAt` together or not at all. A versioned success echoes the
 * version; an unversioned success has the same body as before. An ordering
 * loss is always the fixed `409 {"error":"stale"}` and a full fence set is
 * `429 {"error":"fence_capacity"}`, with `Retry-After` only when a revoke
 * fence will actually age out.
 *
 * An optional boolean `approvalActions` records that the installation can
 * render an approval's action buttons. Omitted or `false` is the legacy alert;
 * `true` needs the ordering envelope, the `fcm` provider and a canonical
 * 32-byte base64url installation id, or the request is `400
 * {"error":"bad_request"}`. The capability never appears in a response.
 *
 * The OX host pairs and authenticates the phone locally. It alone decides when
 * an installation is registered or revoked; this API has no phone-facing
 * pairing, device-token or approval endpoint.
 *
 * @param {object} options
 * @param {import('../store/relay-store.js').RelayStore} options.store
 * @param {Array<{hostId: string, credentials: string[]}>} options.hosts At
 *   least one entry; each host may list several credentials for rotation.
 * @param {ReadonlyArray<'apns'|'fcm'>} [options.providers] The providers this
 *   deployment can deliver. Defaults to both, which keeps a standalone handler
 *   compatible with a configuration that has both adapters. A registration
 *   for any other provider is refused with `422 provider_unavailable` before
 *   the store is touched, and `GET /v1/capabilities` reports `sessionAlerts`
 *   from this same set.
 * @param {number} [options.maxBodyBytes]
 * @param {number} [options.maxNotificationLifetimeMs]
 * @param {() => number} [options.now]
 * @returns {(request: import('node:http').IncomingMessage, response: import('node:http').ServerResponse) => Promise<void>}
 */
export function createHostApi({
  store,
  hosts,
  providers = DEFAULT_PROVIDERS,
  maxBodyBytes = DEFAULT_MAX_BODY_BYTES,
  maxNotificationLifetimeMs = DEFAULT_MAX_NOTIFICATION_LIFETIME_MS,
  now = Date.now,
} = {}) {
  requireStore(store);
  if (typeof now !== 'function') throw new InvalidInputError('now');
  const bodyLimit = readBodyLimit(maxBodyBytes);
  const lifetimeLimit = readPositiveInteger(
    maxNotificationLifetimeMs,
    'maxNotificationLifetimeMs',
  );
  const supportedProviders = readProviders(providers);
  const authenticator = createHostAuthenticator(hosts);

  return async function handleRequest(request, response) {
    try {
      // The request target must be exactly one of the routes: a query string,
      // fragment, trailing slash or absolute-form URI is not the contract.
      const methods = ROUTES.get(request.url);
      if (methods === undefined) {
        reject(request, response, 404, { error: 'not_found' });
        return;
      }

      const hostId = authenticator.authenticate(request.headers.authorization);
      if (hostId === undefined) {
        reject(request, response, 401, { error: 'unauthorized' }, {
          'www-authenticate': 'Bearer',
        });
        return;
      }

      const method = request.method ?? '';
      if (!methods.includes(method)) {
        reject(request, response, 405, { error: 'method_not_allowed' }, {
          allow: methods.join(', '),
        });
        return;
      }

      if (request.url === CAPABILITIES_PATH || request.url === APPROVAL_ACTIONS_PATH) {
        // A deployment-wide read of what this relay can deliver, derived from
        // the same provider set that narrows registration. It needs no request
        // body or content type and answers no host-specific data. Drain any
        // unexpected body so the connection can carry another request.
        request.resume();
        const version = supportedProviders.has(Provider.FCM) ? 1 : 0;
        const body = request.url === APPROVAL_ACTIONS_PATH
          ? { approvalActions: version }
          : { sessionAlerts: version };
        respond(response, 200, body);
        return;
      }

      if (!isJsonContentType(request.headers['content-type'])) {
        reject(request, response, 415, { error: 'unsupported_media_type' });
        return;
      }

      const body = await readBody(request, bodyLimit);
      if (body.status === 'aborted') {
        response.destroy();
        return;
      }
      if (body.status === 'invalid_length') {
        reject(request, response, 400, { error: 'bad_request' });
        return;
      }
      if (body.status === 'too_large') {
        reject(request, response, 413, { error: 'payload_too_large' });
        return;
      }

      let input;
      try {
        input = parseJsonObject(body.text);
      } catch (error) {
        if (!(error instanceof InvalidInputError)) throw error;
        reject(request, response, 400, { error: 'bad_request' });
        return;
      }

      let result;
      try {
        result = await dispatch({
          store,
          hostId,
          method,
          path: request.url,
          input,
          now,
          lifetimeLimit,
          providers: supportedProviders,
        });
      } catch (error) {
        if (error instanceof InvalidInputError) {
          reject(request, response, 400, { error: 'bad_request' });
          return;
        }
        if (error instanceof StaleOperationError) {
          // One fixed answer for every ordering loss: older version, a
          // different operation/provider/token at the same version, an
          // unversioned request on a binding that has ever been versioned, and
          // a register on a final revoked binding. The response says nothing
          // about which one.
          reject(request, response, 409, { error: 'stale' });
          return;
        }
        if (error instanceof FenceCapacityError) {
          const headers =
            error.retryAfterMs === undefined
              ? {}
              : { 'retry-after': retryAfterSeconds(error.retryAfterMs) };
          reject(request, response, 429, { error: 'fence_capacity' }, headers);
          return;
        }
        if (error instanceof StoreError) {
          // The store already reports a sanitized code; the HTTP answer adds
          // nothing from it.
          reject(request, response, 503, { error: 'store_unavailable' });
          return;
        }
        throw error;
      }

      respond(response, result.status, result.body, result.headers);
    } catch {
      // A handler that fails unexpectedly must not take the caller's server
      // down, and must not put the failure or the request into a response.
      if (!response.headersSent) {
        respond(response, 500, { error: 'internal' });
      } else {
        response.destroy();
      }
    }
  };
}

async function dispatch({
  store,
  hostId,
  method,
  path,
  input,
  now,
  lifetimeLimit,
  providers,
}) {
  if (path === '/v1/registrations') {
    return method === 'PUT'
      ? register(store, hostId, input, providers)
      : revoke(store, hostId, input);
  }
  return notify(store, hostId, input, now, lifetimeLimit);
}

async function register(store, hostId, input, providers) {
  rejectUnknown(input, REGISTRATION_FIELDS);
  const installationId = readString(input.installationId);
  const provider = readString(input.provider);
  if (provider !== Provider.APNS && provider !== Provider.FCM) {
    throw new InvalidInputError('provider');
  }
  // The service builds adapters only for the configured providers. Answer
  // before the store sees the request, so no registration exists for a
  // delivery this deployment has no way to send.
  if (!providers.has(provider)) {
    return { status: 422, body: { error: 'provider_unavailable' } };
  }
  const routingToken = readString(input.routingToken);
  const approvalActions = input.approvalActions === undefined
    ? undefined
    : readBoolean(input.approvalActions, 'approvalActions');
  const envelope = readVersionEnvelope(input);
  const request = { hostId, installationId, provider, routingToken };
  if (approvalActions !== undefined) request.approvalActions = approvalActions;
  if (envelope) Object.assign(request, envelope);
  await store.registerInstallation(request);
  const body = { status: 'registered' };
  if (envelope) body.version = envelope.version;
  return { status: 200, body };
}

async function revoke(store, hostId, input) {
  rejectUnknown(input, REVOCATION_FIELDS);
  const installationId = readString(input.installationId);
  const envelope = readVersionEnvelope(input);
  const request = { hostId, installationId };
  if (envelope) Object.assign(request, envelope);
  const result = await store.revokeInstallation(request);
  if (envelope) {
    // A versioned revoke records its tombstone even when there was no binding,
    // so the success is the same whether or not there was something to remove.
    return { status: 200, body: { status: 'revoked', version: envelope.version } };
  }
  return {
    status: 200,
    body: { status: result.status === 'revoked' ? 'revoked' : 'not_registered' },
  };
}

async function notify(store, hostId, input, now, lifetimeLimit) {
  rejectUnknown(input, NOTIFICATION_FIELDS);
  const installationId = readString(input.installationId);
  const eventRef = readString(input.eventRef);
  const expiresAt = readInteger(input.expiresAt);
  const kind = input.kind === undefined ? undefined : readSessionKind(input.kind);
  if (kind !== undefined) {
    // A session alert is rendered only from the FCM adapter's fixed copy. The
    // dispatcher derives the required pairing hint from a canonical
    // installation id, and the adapter reads the canonical `s1_` reference.
    // Refuse an incompatible pair before it consumes an enqueue slot.
    if (sessionRefSuffix(eventRef) === undefined) {
      throw new InvalidInputError('eventRef');
    }
    if (!isCanonicalBase64Url32(installationId)) {
      throw new InvalidInputError('installationId');
    }
  }
  const registrationVersion = input.registrationVersion === undefined
    ? {}
    : { registrationVersion: readPositiveInteger(input.registrationVersion, 'registrationVersion') };
  const approvalActions = input.approvalActions === undefined
    ? false
    : readBoolean(input.approvalActions, 'approvalActions');

  const current = now();
  if (!Number.isSafeInteger(current)) throw new InvalidInputError('now');
  if (expiresAt <= current) {
    return { status: 400, body: { error: 'expired' } };
  }
  // Subtracting avoids overflowing the safe-integer range.
  if (expiresAt - current > lifetimeLimit) {
    return { status: 400, body: { error: 'expiry_too_far' } };
  }

  const result = await store.enqueueDelivery({
    hostId,
    installationId,
    eventRef,
    expiresAt,
    ...(kind === undefined ? {} : { kind }),
    ...(approvalActions === true ? { approvalActions } : {}),
    ...registrationVersion,
  });

  switch (result.status) {
    case 'queued':
      return { status: 202, body: { status: 'queued' } };
    case 'duplicate':
      return { status: 202, body: { status: 'duplicate' } };
    case 'expired':
      return { status: 400, body: { error: 'expired' } };
    case 'not_registered':
      return { status: 404, body: { error: 'not_registered' } };
    case 'revoked':
      return { status: 410, body: { error: 'revoked' } };
    case 'stale_registration':
      return { status: 409, body: { error: 'stale' } };
    case 'kind_unavailable':
      return { status: 422, body: { error: 'kind_unavailable' } };
    case 'rate_limited':
      return {
        status: 429,
        body: { error: 'rate_limited' },
        headers: { 'retry-after': retryAfterSeconds(result.retryAfterMs) },
      };
    default:
      return { status: 500, body: { error: 'internal' } };
  }
}

function respond(response, status, body, headers = {}) {
  const payload = JSON.stringify(body);
  response.statusCode = status;
  response.setHeader('cache-control', 'no-store');
  response.setHeader('content-type', 'application/json; charset=utf-8');
  response.setHeader('content-length', String(Buffer.byteLength(payload)));
  response.setHeader('x-content-type-options', 'nosniff');
  for (const [name, value] of Object.entries(headers)) {
    response.setHeader(name, value);
  }
  response.end(payload);
}

/**
 * Answer without consuming more of the request and without ever reusing this
 * connection. `resume()` discards rather than buffers, so an unread or
 * over-limit body cannot accumulate in memory.
 */
function reject(request, response, status, body, headers = {}) {
  response.setHeader('connection', 'close');
  respond(response, status, body, headers);
  request.resume();
}

function retryAfterSeconds(retryAfterMs) {
  if (!Number.isFinite(retryAfterMs) || retryAfterMs <= 0) return '1';
  return String(Math.max(1, Math.ceil(retryAfterMs / 1000)));
}

function isJsonContentType(value) {
  if (typeof value !== 'string') return false;
  const [mediaType, ...parameters] = value.split(';');
  if (mediaType.trim().toLowerCase() !== 'application/json') return false;
  for (const parameter of parameters) {
    const [name, ...rest] = parameter.split('=');
    if (name.trim().toLowerCase() !== 'charset') return false;
    const charset = rest.join('=').trim().toLowerCase();
    if (charset !== 'utf-8' && charset !== 'utf8') return false;
  }
  return true;
}

/**
 * Read at most `limit` bytes. A declared length over the limit is refused
 * before reading; a streamed body is buffered only up to the limit and then
 * drained and discarded, so the bound also holds for chunked requests.
 */
function readBody(request, limit) {
  return new Promise((resolve) => {
    const declared = request.headers['content-length'];
    if (declared !== undefined) {
      if (typeof declared !== 'string' || !/^[0-9]{1,12}$/.test(declared)) {
        resolve({ status: 'invalid_length' });
        return;
      }
      if (Number(declared) > limit) {
        resolve({ status: 'too_large' });
        return;
      }
    }

    /** @type {Buffer[]} */
    const chunks = [];
    let size = 0;
    let settled = false;

    const finish = (result) => {
      if (settled) return;
      settled = true;
      request.off('data', onData);
      request.off('end', onEnd);
      request.off('aborted', onAborted);
      resolve(result);
    };
    const onData = (chunk) => {
      if (size + chunk.length > limit) {
        // Answer at the first byte past the bound instead of waiting for the
        // client to finish. Drop what was kept; the handler drains the rest
        // without buffering it.
        chunks.length = 0;
        finish({ status: 'too_large' });
        return;
      }
      size += chunk.length;
      chunks.push(chunk);
    };
    const onEnd = () => {
      finish({ status: 'ok', text: decodeUtf8(chunks) });
    };
    const onAborted = () => {
      finish({ status: 'aborted' });
    };
    const onError = () => finish({ status: 'aborted' });

    request.on('data', onData);
    request.on('end', onEnd);
    request.on('aborted', onAborted);
    // Deliberately not removed on settle: a request can emit `aborted` and
    // then `error` (or an error after the response). An `error` event on a
    // stream with no listener is thrown, so this listener stays and `finish`
    // is idempotent.
    request.on('error', onError);
  });
}

function decodeUtf8(chunks) {
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(chunks));
  } catch {
    // Invalid UTF-8 is a bad request, not a server failure.
    return undefined;
  }
}

/**
 * A flat JSON object with scalar values. Duplicate keys are refused because
 * `JSON.parse` would silently keep the last one and two parsers could disagree
 * about the request.
 */
function parseJsonObject(text) {
  if (text === undefined || text.trim() === '') throw new InvalidInputError('body');
  let value;
  try {
    value = JSON.parse(text);
  } catch {
    throw new InvalidInputError('body');
  }
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    throw new InvalidInputError('body');
  }
  if (hasDuplicateKey(text)) throw new InvalidInputError('body');
  return value;
}

function hasDuplicateKey(text) {
  let index = skipWhitespace(text, 0);
  if (text[index] !== '{') return false;
  index = skipWhitespace(text, index + 1);
  if (text[index] === '}') return false;

  const seen = new Set();
  for (;;) {
    const end = endOfString(text, index);
    const key = JSON.parse(text.slice(index, end));
    if (seen.has(key)) return true;
    seen.add(key);
    index = skipWhitespace(text, end); // at ':'
    index = skipWhitespace(text, index + 1); // at the value
    index = skipWhitespace(text, endOfValue(text, index));
    if (text[index] === '}') return false;
    index = skipWhitespace(text, index + 1); // past ','
  }
}

function skipWhitespace(text, index) {
  while (
    index < text.length &&
    (text[index] === ' ' || text[index] === '\t' ||
     text[index] === '\n' || text[index] === '\r')
  ) {
    index += 1;
  }
  return index;
}

/** `index` points at an opening quote; returns the index after the closing one. */
function endOfString(text, index) {
  let cursor = index + 1;
  while (cursor < text.length) {
    if (text[cursor] === '\\') cursor += 2;
    else if (text[cursor] === '"') return cursor + 1;
    else cursor += 1;
  }
  return cursor;
}

/** The input has already parsed as JSON, so this only has to find the end. */
function endOfValue(text, index) {
  const first = text[index];
  if (first === '"') return endOfString(text, index);
  if (first === '{' || first === '[') {
    let depth = 0;
    let cursor = index;
    while (cursor < text.length) {
      const char = text[cursor];
      if (char === '"') {
        cursor = endOfString(text, cursor);
        continue;
      }
      if (char === '{' || char === '[') depth += 1;
      else if (char === '}' || char === ']') {
        depth -= 1;
        if (depth === 0) return cursor + 1;
      }
      cursor += 1;
    }
    return cursor;
  }
  let cursor = index;
  while (cursor < text.length && !',}] \t\n\r'.includes(text[cursor])) {
    cursor += 1;
  }
  return cursor;
}

function rejectUnknown(input, allowed) {
  for (const field of Object.keys(input)) {
    // The field name is caller input and is never repeated back.
    if (!allowed.has(field)) throw new InvalidInputError('field');
  }
}

function readString(value) {
  if (typeof value !== 'string') throw new InvalidInputError('field');
  return value;
}

function readBoolean(value, field) {
  if (typeof value !== 'boolean') throw new InvalidInputError(field);
  return value;
}

function readSessionKind(value) {
  if (!isSessionKind(value)) throw new InvalidInputError('kind');
  return value;
}

/**
 * The optional ordering envelope is all-or-nothing. Types and the positive
 * range are checked here; the store checks the value against its own clock
 * inside the registration write transaction.
 */
function readVersionEnvelope(input) {
  const hasVersion = input.version !== undefined;
  const hasExpiry = input.operationExpiresAt !== undefined;
  if (!hasVersion && !hasExpiry) return undefined;
  if (hasVersion !== hasExpiry) {
    throw new InvalidInputError(hasVersion ? 'operationExpiresAt' : 'version');
  }
  return {
    version: readPositiveInteger(input.version, 'version'),
    operationExpiresAt: readNonNegativeIntegerField(
      input.operationExpiresAt,
      'operationExpiresAt',
    ),
  };
}

function readInteger(value) {
  if (!Number.isSafeInteger(value)) throw new InvalidInputError('field');
  return value;
}

function requireStore(store) {
  for (const method of ['registerInstallation', 'revokeInstallation', 'enqueueDelivery']) {
    if (typeof store?.[method] !== 'function') throw new InvalidInputError('store');
  }
}

function readBodyLimit(value) {
  const limit = readPositiveInteger(value, 'maxBodyBytes');
  if (limit > MAX_BODY_BYTES_CEILING) throw new InvalidInputError('maxBodyBytes');
  return limit;
}

function readProviders(value) {
  if (!Array.isArray(value) || value.length === 0) {
    throw new InvalidInputError('providers');
  }
  const providers = new Set();
  for (const provider of value) {
    if (provider !== Provider.APNS && provider !== Provider.FCM) {
      throw new InvalidInputError('providers');
    }
    providers.add(provider);
  }
  return providers;
}

function readPositiveInteger(value, field) {
  if (!Number.isSafeInteger(value) || value <= 0) throw new InvalidInputError(field);
  return value;
}

function readNonNegativeIntegerField(value, field) {
  if (!Number.isSafeInteger(value) || value < 0) throw new InvalidInputError(field);
  return value;
}
