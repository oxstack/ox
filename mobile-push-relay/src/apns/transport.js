import http2 from 'node:http2';
import { InvalidInputError, TransportError, safeCode } from '../errors.js';

const AUTHORITY = 'https://api.push.apple.com';
const DEFAULT_TIMEOUT_MS = 10_000;
const DEFAULT_PING_TIMEOUT_MS = 5_000;
const DEFAULT_IDLE_PING_MS = 60_000;
const TCP_KEEP_ALIVE_DELAY_MS = 60_000;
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
  pingTimeoutMs = DEFAULT_PING_TIMEOUT_MS,
  idlePingMs = DEFAULT_IDLE_PING_MS,
  now = Date.now,
  maxResponseBytes = MAX_RESPONSE_BYTES,
} = {}) {
  if (typeof connect !== 'function') throw new InvalidInputError('connect');
  if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) throw new InvalidInputError('timeoutMs');
  if (!Number.isFinite(pingTimeoutMs) || pingTimeoutMs <= 0) {
    throw new InvalidInputError('pingTimeoutMs');
  }
  if (!Number.isFinite(idlePingMs) || idlePingMs <= 0) throw new InvalidInputError('idlePingMs');
  if (typeof now !== 'function') throw new InvalidInputError('now');
  if (!Number.isSafeInteger(maxResponseBytes) || maxResponseBytes <= 0) {
    throw new InvalidInputError('maxResponseBytes');
  }

  let session = null;
  let sessionMeta = null;
  let closed = false;

  function drop(value) {
    if (session === value) {
      session = null;
      sessionMeta = null;
    }
  }

  function destroySession(value) {
    drop(value);
    try {
      value.destroy();
    } catch {
      // Already destroyed.
    }
  }

  function probeSession(target, meta, boundMs) {
    if (typeof target.ping !== 'function') return Promise.resolve(true);
    if (target.closed || target.destroyed) return Promise.resolve(false);
    if (meta.probe) return meta.probe;
    const probeMs = Math.max(1, Math.min(pingTimeoutMs, boundMs));
    meta.probe = new Promise((resolve) => {
      let settled = false;
      const done = (ok) => {
        if (settled) return;
        settled = true;
        clearTimeout(pingTimer);
        target.off('close', onGone);
        target.off('error', onGone);
        meta.probe = null;
        if (ok) {
          meta.lastActivityAt = now();
          resolve(true);
        } else {
          destroySession(target);
          resolve(false);
        }
      };
      const onGone = () => done(false);
      const pingTimer = setTimeout(() => done(false), probeMs);
      pingTimer.unref?.();
      target.once('close', onGone);
      target.once('error', onGone);
      try {
        target.ping((error) => done(!error));
      } catch {
        done(false);
      }
    });
    return meta.probe;
  }

  function enableKeepAlive(target) {
    try {
      target.socket?.setKeepAlive?.(true, TCP_KEEP_ALIVE_DELAY_MS);
    } catch {
      // Best-effort socket tuning.
    }
  }

  function acquire() {
    if (closed) throw new TransportError('closed');
    if (session && !session.closed && !session.destroyed) {
      return { current: session, meta: sessionMeta };
    }
    const next = connect(AUTHORITY);
    const meta = { lastActivityAt: now(), probe: null };
    enableKeepAlive(next);
    next.once('connect', () => {
      meta.lastActivityAt = now();
      enableKeepAlive(next);
    });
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
    sessionMeta = meta;
    return { current: next, meta };
  }

  function needsProbe(current, meta) {
    return (
      typeof current.ping === 'function' &&
      !current.connecting &&
      (meta.probe !== null || now() - meta.lastActivityAt >= idlePingMs)
    );
  }

  return {
    /** Close the shared session. Later sends fail with `closed`. */
    close() {
      closed = true;
      const current = session;
      session = null;
      sessionMeta = null;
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
      const startedAt = now();
      let { current, meta } = acquire();
      if (needsProbe(current, meta)) {
        const probeRemaining = deadline - Math.max(0, now() - startedAt);
        if (probeRemaining <= 0) throw new TransportError('timeout');
        const healthy = await waitWithin(
          probeSession(current, meta, deadline),
          probeRemaining,
        );
        if (healthy === 'timeout') throw new TransportError('timeout');
        if (!healthy) {
          ({ current, meta } = acquire());
        }
      }
      const remaining = deadline - Math.max(0, now() - startedAt);
      if (remaining <= 0) throw new TransportError('timeout');

      return await new Promise((resolve, reject) => {
        let settled = false;
        let status;
        let responseHeaders = {};
        let received = 0;
        const chunks = [];
        let request = null;

        const finish = (
          settle,
          value,
          { destroyStream = false, destroySession: dropWhole = false, probe = false } = {},
        ) => {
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
          if (dropWhole) {
            // A stalled connection is not reused: destroy it rather than wait
            // for a graceful close that would never finish.
            destroySession(current);
          } else if (probe) {
            // Check whether the underlying HTTP/2 connection is half-open so
            // subsequent retries open a fresh session instead of hanging again.
            void probeSession(current, meta, deadline);
          }
          settle(value);
        };

        const onSessionError = (error) =>
          finish(reject, new TransportError(safeCode(error?.code)), { destroySession: true });
        const onSessionClose = () =>
          finish(reject, new TransportError('closed'), { destroySession: true });

        // A short event deadline belongs to its stream. Other approvals
        // using the same connection can still have time to complete; a
        // background PING checks whether the shared session itself went dark.
        const timer = setTimeout(
          () => finish(reject, new TransportError('timeout'), { destroyStream: true, probe: true }),
          remaining,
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
          meta.lastActivityAt = now();
          status = receivedHeaders[':status'];
          responseHeaders = receivedHeaders;
        });
        request.on('data', (chunk) => {
          meta.lastActivityAt = now();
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
          meta.lastActivityAt = now();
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

/**
 * Bound one caller's wait on a shared probe without cancelling the probe
 * itself, while keeping the event loop alive for the caller's deadline.
 */
function waitWithin(promise, timeoutMs) {
  let timer;
  const timeout = new Promise((resolve) => {
    timer = setTimeout(() => resolve('timeout'), timeoutMs);
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}
