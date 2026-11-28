import http2 from 'node:http2';
import { InvalidInputError, TransportError, safeCode } from '../errors.js';

const AUTHORITY = 'https://api.push.apple.com';
const DEFAULT_TIMEOUT_MS = 10_000;
const MAX_RESPONSE_BYTES = 8192;
const DEVICE_TOKEN = /^[\x21-\x7E]{1,4096}$/;

/**
 * The production APNs transport: HTTPS/HTTP/2 to `api.push.apple.com`.
 *
 * One session is opened lazily and reused for every send. Apple asks clients
 * not to connect and disconnect for each notification; a session is dropped
 * once it closes, errors or receives GOAWAY, and the next send reconnects.
 * `close()` ends it for shutdown.
 *
 * There is no configurable authority: production must always reach Apple, and
 * an override would send the provider token somewhere else. `connect` is
 * injected for tests. Errors carry only a sanitized code, because a raw error
 * or a request URL would contain the device token.
 */
export function createApnsHttp2Transport({
  connect = http2.connect,
  timeoutMs = DEFAULT_TIMEOUT_MS,
  maxResponseBytes = MAX_RESPONSE_BYTES,
} = {}) {
  if (typeof connect !== 'function') throw new InvalidInputError('connect');
  if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) throw new InvalidInputError('timeoutMs');
  if (!Number.isSafeInteger(maxResponseBytes) || maxResponseBytes <= 0) {
    throw new InvalidInputError('maxResponseBytes');
  }

  let session = null;
  let closed = false;

  function drop(value) {
    if (session === value) session = null;
  }

  function acquire() {
    if (closed) throw new TransportError('closed');
    if (session && !session.closed && !session.destroyed) return session;
    const next = connect(AUTHORITY);
    // Registered once per session, so a reused session does not accumulate
    // listeners and a dead one is never handed to the next send.
    next.on('error', () => drop(next));
    next.on('close', () => drop(next));
    next.on('goaway', () => drop(next));
    if (next.connecting) {
      const timer = setTimeout(() => next.destroy(new TransportError('timeout')), timeoutMs);
      timer.unref();
      for (const event of ['connect', 'error', 'close']) {
        next.once(event, () => clearTimeout(timer));
      }
    }
    session = next;
    return next;
  }

  return {
    /** Close the shared session. Later sends fail with `closed`. */
    close() {
      closed = true;
      const current = session;
      session = null;
      if (!current) return;
      try {
        current.close();
      } catch {
        // A session that failed to open has nothing to close.
      }
    },

    async send({ deviceToken, headers, payload, timeoutMs: callTimeoutMs } = {}) {
      if (typeof deviceToken !== 'string' || !DEVICE_TOKEN.test(deviceToken)) {
        throw new InvalidInputError('deviceToken');
      }
      if (!headers || typeof headers !== 'object') throw new InvalidInputError('headers');
      if (typeof payload !== 'string') throw new InvalidInputError('payload');
      const deadline =
        Number.isFinite(callTimeoutMs) && callTimeoutMs > 0 ? callTimeoutMs : timeoutMs;
      const current = acquire();

      return await new Promise((resolve, reject) => {
        let settled = false;
        let status;
        let responseHeaders = {};
        let received = 0;
        const chunks = [];
        let request = null;

        const finish = (settle, value, { destroyStream = false, destroySession = false } = {}) => {
          if (settled) return;
          settled = true;
          clearTimeout(timer);
          current.off('error', onSessionError);
          current.off('close', onSessionClose);
          if (destroyStream && request) {
            try {
              request.destroy();
            } catch {
              // The stream is already gone; the outcome is decided.
            }
          }
          if (destroySession) {
            // A stalled connection is not reused: destroy it rather than wait
            // for a graceful close that would never finish.
            drop(current);
            try {
              current.destroy();
            } catch {
              // Already destroyed.
            }
          }
          settle(value);
        };

        const onSessionError = (error) =>
          finish(reject, new TransportError(safeCode(error?.code)), { destroySession: true });
        const onSessionClose = () =>
          finish(reject, new TransportError('closed'), { destroySession: true });

        // A short event deadline belongs to its stream. Other approvals
        // using the same connection can still have time to complete.
        const timer = setTimeout(
          () => finish(reject, new TransportError('timeout'), { destroyStream: true }),
          deadline,
        );

        current.on('error', onSessionError);
        current.on('close', onSessionClose);

        try {
          request = current.request({
            ':method': 'POST',
            ':path': `/3/device/${encodeURIComponent(deviceToken)}`,
            ...headers,
          });
        } catch (error) {
          finish(reject, new TransportError(safeCode(error?.code)), { destroySession: true });
          return;
        }

        request.on('response', (receivedHeaders) => {
          status = receivedHeaders[':status'];
          responseHeaders = receivedHeaders;
        });
        request.on('data', (chunk) => {
          const room = maxResponseBytes - received;
          if (room <= 0) return;
          const buffer = toBuffer(chunk);
          chunks.push(buffer.length > room ? buffer.subarray(0, room) : buffer);
          received += Math.min(buffer.length, room);
        });
        request.on('error', (error) => {
          finish(reject, new TransportError(safeCode(error?.code)), { destroyStream: true });
        });
        request.on('end', () => {
          if (!Number.isInteger(status) || request.rstCode) {
            finish(reject, new TransportError('closed'));
            return;
          }
          finish(resolve, {
            status,
            headers: responseHeaders,
            bodyText: Buffer.concat(chunks).toString('utf8'),
          });
        });
        request.on('close', () => {
          finish(reject, new TransportError('closed'), { destroyStream: true });
        });
        try {
          request.end(payload);
        } catch (error) {
          finish(reject, new TransportError(safeCode(error?.code)), {
            destroyStream: true,
            destroySession: true,
          });
        }
      });
    },
  };
}

function toBuffer(chunk) {
  return Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
}
