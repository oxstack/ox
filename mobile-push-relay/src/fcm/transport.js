import { InvalidInputError, TransportError, safeCode } from '../errors.js';

const ENDPOINT = 'https://fcm.googleapis.com';
const DEFAULT_TIMEOUT_MS = 10_000;
const MAX_RESPONSE_BYTES = 8192;
const PROJECT_ID = /^[a-z0-9][a-z0-9.:-]{2,127}$/;

/**
 * The production FCM transport: one HTTPS POST to the HTTP v1 send endpoint
 * with a bearer access token.
 *
 * The authority is fixed to `fcm.googleapis.com` and redirects are refused, so
 * the authorization header can never be forwarded to another host. The
 * response body is read through its stream and capped before it is buffered.
 * `fetchImpl` is injected for tests.
 */
export function createFcmHttpTransport({
  fetchImpl = globalThis.fetch,
  timeoutMs = DEFAULT_TIMEOUT_MS,
  maxResponseBytes = MAX_RESPONSE_BYTES,
} = {}) {
  if (typeof fetchImpl !== 'function') throw new InvalidInputError('fetchImpl');
  if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) throw new InvalidInputError('timeoutMs');
  if (!Number.isSafeInteger(maxResponseBytes) || maxResponseBytes <= 0) {
    throw new InvalidInputError('maxResponseBytes');
  }

  return {
    async send({ projectId, accessToken, body, timeoutMs: callTimeoutMs } = {}) {
      if (typeof projectId !== 'string' || !PROJECT_ID.test(projectId)) {
        throw new InvalidInputError('projectId');
      }
      if (typeof accessToken !== 'string' || accessToken.length === 0) {
        throw new InvalidInputError('accessToken');
      }
      if (typeof body !== 'string') throw new InvalidInputError('body');

      const deadline =
        Number.isFinite(callTimeoutMs) && callTimeoutMs > 0 ? callTimeoutMs : timeoutMs;
      const url = `${ENDPOINT}/v1/projects/${encodeURIComponent(projectId)}/messages:send`;

      let response;
      try {
        response = await fetchImpl(url, {
          method: 'POST',
          headers: {
            authorization: `Bearer ${accessToken}`,
            'content-type': 'application/json',
          },
          body,
          redirect: 'error',
          signal: AbortSignal.timeout(deadline),
        });
      } catch (error) {
        const code = transportCode(error);
        throw new TransportError(code);
      }

      const text = await readCappedBody(response, maxResponseBytes);
      const retryAfter = response.headers?.get?.('retry-after');
      return {
        status: response.status,
        headers: retryAfter ? { 'retry-after': retryAfter } : {},
        bodyText: text,
      };
    },
  };
}

function transportCode(error) {
  if (isTimeout(error)) return 'timeout';
  // A refused connection, a TLS failure or a refused redirect all surface as
  // `fetch failed`, with no useful code of their own.
  if (error?.name === 'TypeError') return 'request';
  return safeCode(error?.code);
}

function isTimeout(error) {
  return error?.name === 'TimeoutError' || error?.name === 'AbortError';
}

/**
 * Read at most `limit` bytes of a response body, then stop the download.
 * Reading `response.text()` first would buffer whatever a provider (or
 * something in front of it) sends, however large.
 */
async function readCappedBody(response, limit) {
  const body = response?.body;
  // A `fetch` response always has a stream for a body; a test double may not.
  if (!body || typeof body.getReader !== 'function') return '';

  const reader = body.getReader();
  const chunks = [];
  let received = 0;
  try {
    while (received < limit) {
      const { done, value } = await reader.read();
      if (done) break;
      const buffer = toBuffer(value);
      const room = limit - received;
      chunks.push(buffer.length > room ? buffer.subarray(0, room) : buffer);
      received += Math.min(buffer.length, room);
    }
  } catch (error) {
    await cancel(reader);
    // The abort signal covers the body too; a slow body is a timeout.
    throw new TransportError(isTimeout(error) ? 'timeout' : 'response_body');
  }
  await cancel(reader);
  return Buffer.concat(chunks).toString('utf8');
}

async function cancel(reader) {
  try {
    await reader.cancel();
  } catch {
    // The stream may already be closed or errored; the cap is what matters.
  }
}

function toBuffer(chunk) {
  return Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
}
