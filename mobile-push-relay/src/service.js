import { createServer } from 'node:http';
import { PushDispatcher } from './dispatch.js';
import { InvalidInputError, ServiceError } from './errors.js';
import { createHostApi } from './http/host-api.js';

/** Listen on loopback unless the deployment names a private interface. */
export const DEFAULT_HOST = '127.0.0.1';
/** An ephemeral port keeps parallel tests and local runs from colliding. */
export const DEFAULT_PORT = 0;
/** The client must finish sending headers in this time. */
export const DEFAULT_HEADERS_TIMEOUT_MS = 5_000;
/** The client must finish sending the whole request in this time. */
export const DEFAULT_REQUEST_TIMEOUT_MS = 10_000;
/** An idle keep-alive connection is closed after this time. */
export const DEFAULT_KEEP_ALIVE_TIMEOUT_MS = 5_000;
/** How long an empty store waits before the next claim. */
export const DEFAULT_IDLE_DELAY_MS = 500;
/** First wait after a batch failure; it doubles from there. */
export const DEFAULT_MIN_BACKOFF_MS = 1_000;
/** The failure backoff never grows past this. */
export const DEFAULT_MAX_BACKOFF_MS = 30_000;
/**
 * One delivery per batch. The dispatcher drains a whole batch even after a
 * stop begins, so a batch of one keeps shutdown bounded by one provider call.
 */
export const DEFAULT_BATCH_LIMIT = 1;
/**
 * How long `stop()` waits for the current batch and the listener. The provider
 * adapters bound one request at 10 seconds, so the default leaves slack for
 * the settlement write without waiting for a blocked adapter forever.
 */
export const DEFAULT_SHUTDOWN_TIMEOUT_MS = 15_000;

const MAX_BATCH_LIMIT = 100;
const MAX_CONNECTIONS_CHECK_INTERVAL_MS = 1_000;

/**
 * A small lifecycle around the host HTTP API and the push dispatcher.
 *
 * The deployment injects everything that talks to the outside world:
 *
 * - `store`: an open `RelayStore`; the service never opens or closes it.
 * - `hosts`: the trusted credential configuration for `createHostApi`.
 * - `adapters`: the provider adapters for `PushDispatcher`. Their keys are the
 *   only providers the host API accepts registrations for.
 *
 * The service owns one HTTP listener and one dispatch loop. It starts no
 * timer when idle beyond the loop's bounded sleep, creates no socket before
 * `start()`, and writes no logs. The caller keeps ownership of the store and
 * the adapters, including their `close()` methods and their shutdown order.
 *
 * The listener speaks plain HTTP. A deployment terminates TLS at an ingress
 * in front of it, never exposes the plaintext port, and keeps the relay
 * reachable only by the OX hosts it serves. Keep that ingress from logging
 * request headers or bodies: a credential travels in `Authorization` and a
 * provider routing token travels in a body.
 *
 * `start()` resolves with the bound address. `stop()` closes the listener,
 * wakes the loop, and waits at most `shutdownTimeoutMs` for the current batch
 * and for active connections. It resolves with `{ drained: true }` when the
 * batch and all HTTP handlers finished. A timed-out stop returns
 * `{ drained: false }`. A caller must wait for outstanding work to settle
 * before closing the store, or let the process exit. An abandoned delivery
 * lease can be reclaimed after its expiry, so the next worker may send again.
 *
 * @param {object} options
 * @param {import('./store/relay-store.js').RelayStore} options.store
 * @param {Array<{hostId: string, credentials: string[]}>} options.hosts
 * @param {Record<string, {send: Function}>} options.adapters
 * @param {string} [options.host]
 * @param {number} [options.port]
 * @param {number} [options.maxBodyBytes]
 * @param {number} [options.maxNotificationLifetimeMs]
 * @param {() => number} [options.now]
 * @param {number} [options.headersTimeoutMs]
 * @param {number} [options.requestTimeoutMs]
 * @param {number} [options.keepAliveTimeoutMs]
 * @param {number} [options.idleDelayMs]
 * @param {number} [options.minBackoffMs]
 * @param {number} [options.maxBackoffMs]
 * @param {number} [options.batchLimit]
 * @param {number} [options.shutdownTimeoutMs]
 */
export function createRelayService({
  store,
  hosts,
  adapters,
  host = DEFAULT_HOST,
  port = DEFAULT_PORT,
  maxBodyBytes,
  maxNotificationLifetimeMs,
  now,
  headersTimeoutMs = DEFAULT_HEADERS_TIMEOUT_MS,
  requestTimeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
  keepAliveTimeoutMs = DEFAULT_KEEP_ALIVE_TIMEOUT_MS,
  idleDelayMs = DEFAULT_IDLE_DELAY_MS,
  minBackoffMs = DEFAULT_MIN_BACKOFF_MS,
  maxBackoffMs = DEFAULT_MAX_BACKOFF_MS,
  batchLimit = DEFAULT_BATCH_LIMIT,
  shutdownTimeoutMs = DEFAULT_SHUTDOWN_TIMEOUT_MS,
} = {}) {
  return new RelayService({
    store,
    hosts,
    adapters,
    host,
    port,
    maxBodyBytes,
    maxNotificationLifetimeMs,
    now,
    headersTimeoutMs,
    requestTimeoutMs,
    keepAliveTimeoutMs,
    idleDelayMs,
    minBackoffMs,
    maxBackoffMs,
    batchLimit,
    shutdownTimeoutMs,
  });
}

class RelayService {
  #dispatcher;
  #server;
  #host;
  #port;
  #headersTimeoutMs;
  #requestTimeoutMs;
  #keepAliveTimeoutMs;
  #idleDelayMs;
  #minBackoffMs;
  #maxBackoffMs;
  #batchLimit;
  #shutdownTimeoutMs;

  #state = 'created';
  #stopping = false;
  #startPromise;
  #stopPromise;
  #loopPromise;
  #inFlight = false;
  #requests = new Set();
  #sleepTimer;
  #wakeSleep;
  #wakeRequested = false;

  #batches = 0;
  #workerErrors = 0;
  #deliveryErrors = 0;
  #deliverySkips = 0;
  #serverErrors = 0;

  constructor({
    store,
    hosts,
    adapters,
    host,
    port,
    maxBodyBytes,
    maxNotificationLifetimeMs,
    now,
    headersTimeoutMs,
    requestTimeoutMs,
    keepAliveTimeoutMs,
    idleDelayMs,
    minBackoffMs,
    maxBackoffMs,
    batchLimit,
    shutdownTimeoutMs,
  }) {
    this.#host = readHost(host);
    this.#port = readPort(port);
    this.#headersTimeoutMs = positiveInteger(headersTimeoutMs, 'headersTimeoutMs');
    this.#requestTimeoutMs = positiveInteger(requestTimeoutMs, 'requestTimeoutMs');
    this.#keepAliveTimeoutMs = positiveInteger(keepAliveTimeoutMs, 'keepAliveTimeoutMs');
    if (this.#headersTimeoutMs > this.#requestTimeoutMs) {
      throw new InvalidInputError('headersTimeoutMs');
    }
    this.#idleDelayMs = nonNegativeInteger(idleDelayMs, 'idleDelayMs');
    this.#minBackoffMs = positiveInteger(minBackoffMs, 'minBackoffMs');
    this.#maxBackoffMs = positiveInteger(maxBackoffMs, 'maxBackoffMs');
    if (this.#minBackoffMs > this.#maxBackoffMs) {
      throw new InvalidInputError('maxBackoffMs');
    }
    this.#batchLimit = positiveInteger(batchLimit, 'batchLimit');
    if (this.#batchLimit > MAX_BATCH_LIMIT) throw new InvalidInputError('batchLimit');
    this.#shutdownTimeoutMs = positiveInteger(shutdownTimeoutMs, 'shutdownTimeoutMs');

    // Both constructors validate their dependencies before the service exists,
    // so a bad store, credential list or adapter fails at create time instead
    // of on the first request or the first claim.
    this.#dispatcher = new PushDispatcher({ store, adapters });
    const handle = createHostApi({
      store,
      hosts,
      // An APNs-only or FCM-only deployment answers a registration for the
      // missing provider with a fixed `provider_unavailable` instead of
      // storing a delivery no adapter can send.
      providers: this.#dispatcher.providers(),
      maxBodyBytes,
      maxNotificationLifetimeMs,
      now,
    });

    this.#server = createServer((request, response) => {
      if (this.#stopping) {
        response.statusCode = 503;
        response.setHeader('connection', 'close');
        response.end();
        return;
      }
      // `createHostApi` answers its own failures. This only keeps a broken
      // handler promise from becoming an unhandled rejection, and it never
      // writes the failure anywhere.
      const isEnqueue = request.method === 'POST' && request.url === '/v1/notifications';
      const handler = handle(request, response)
        .then(() => {
          if (isEnqueue && response.statusCode === 202) this.#wakeSleeper();
        })
        .catch(() => response.destroy());
      this.#requests.add(handler);
      const settled = () => this.#requests.delete(handler);
      void handler.then(settled, settled);
    });
    this.#server.headersTimeout = this.#headersTimeoutMs;
    this.#server.requestTimeout = this.#requestTimeoutMs;
    this.#server.keepAliveTimeout = this.#keepAliveTimeoutMs;
    // Node checks header and request timeouts on this interval. Its 30-second
    // default would let a 5-second bound slip by up to 25 seconds.
    this.#server.connectionsCheckingInterval = Math.min(
      MAX_CONNECTIONS_CHECK_INTERVAL_MS,
      this.#headersTimeoutMs,
    );
    // A server 'error' with no listener would crash the process. Count it
    // instead; a listen failure still reaches `start()` through its own
    // listener and becomes a fixed `ServiceError`.
    this.#server.on('error', () => {
      this.#serverErrors += 1;
    });
  }

  /**
   * Bind the listener and start the one dispatch loop.
   *
   * @returns {Promise<{ address: string, family: string, port: number }>}
   */
  start() {
    if (this.#state !== 'created') {
      return Promise.reject(
        new ServiceError(this.#state === 'stopped' ? 'stopped' : 'started'),
      );
    }
    this.#state = 'starting';
    this.#startPromise = this.#doStart();
    return this.#startPromise;
  }

  /**
   * Close the listener and stop taking work. Idempotent: every call returns
   * the same promise. Valid after a failed start and before a start.
   *
   * @returns {Promise<{ drained: boolean }>}
   */
  stop() {
    this.#stopPromise ??= this.#doStop();
    return this.#stopPromise;
  }

  /**
   * The bound TCP address while the listener is open, or `null` before start
   * and after stop.
   *
   * @returns {{ address: string, family: string, port: number } | null}
   */
  address() {
    if (this.#state !== 'running' && this.#state !== 'stopping') return null;
    const address = this.#server.address();
    if (address === null || typeof address === 'string') return null;
    return Object.freeze({
      address: address.address,
      family: address.family,
      port: address.port,
    });
  }

  /**
   * Fixed lifecycle counters for an operator that cannot read a log. No
   * counter carries an identifier, a token or an error message.
   *
   * @returns {{ state: string, batches: number, workerErrors: number, deliveryErrors: number, deliverySkips: number, serverErrors: number, inFlight: boolean }}
   */
  stats() {
    return Object.freeze({
      state: this.#state,
      batches: this.#batches,
      workerErrors: this.#workerErrors,
      deliveryErrors: this.#deliveryErrors,
      deliverySkips: this.#deliverySkips,
      serverErrors: this.#serverErrors,
      inFlight: this.#inFlight || this.#requests.size !== 0,
    });
  }

  async #doStart() {
    try {
      await new Promise((resolve, reject) => {
        const onListenError = (error) => {
          this.#server.off('error', onListenError);
          reject(error);
        };
        this.#server.once('error', onListenError);
        this.#server.listen(this.#port, this.#host, () => {
          this.#server.off('error', onListenError);
          resolve();
        });
      });
    } catch {
      await closeServer(this.#server);
      this.#state = 'stopped';
      throw new ServiceError('listen');
    }

    this.#state = 'running';
    const address = this.address();
    if (address === null) {
      this.#state = 'stopped';
      await closeServer(this.#server);
      throw new ServiceError('listen');
    }
    if (this.#stopping) {
      // `stop()` came in while the listen attempt was in progress. It may have
      // returned already, so close the late listener and never start a loop.
      this.#state = 'stopped';
      await closeServer(this.#server);
      throw new ServiceError('stopped');
    }

    this.#loopPromise = this.#runLoop();
    // The loop contains its own catches. This guard covers a defect outside
    // them and keeps an abandoned promise from becoming an unhandled one.
    void this.#loopPromise.catch(() => {
      this.#workerErrors += 1;
    });
    return address;
  }

  async #doStop() {
    if (this.#state === 'starting') {
      this.#stopping = true;
      const started = await settleWithin(this.#startPromise, this.#shutdownTimeoutMs);
      if (!started) {
        // The listen attempt outlived the bound. `#doStart` sees `stopping`
        // when it returns and closes the late listener without a loop.
        void this.#startPromise.catch(() => {});
        this.#state = 'stopped';
        return Object.freeze({ drained: true });
      }
    }

    if (this.#state === 'created' || this.#state === 'stopped') {
      this.#state = 'stopped';
      return Object.freeze({ drained: true });
    }

    this.#state = 'stopping';
    this.#stopping = true;
    this.#wakeSleeper();

    const deadline = Date.now() + this.#shutdownTimeoutMs;
    this.#server.closeIdleConnections();
    const serverClosed = closeServer(this.#server);

    // No new handler or batch starts after `stopping`. Closing a socket does
    // not cancel a store operation that the handler has already started.
    const drained = await settleWithin(
      Promise.allSettled([this.#loopPromise, ...this.#requests]),
      this.#shutdownTimeoutMs,
    );

    let closed = await settleWithin(
      serverClosed,
      Math.max(0, deadline - Date.now()),
    );
    if (!closed) {
      this.#server.closeAllConnections();
      closed = await settleWithin(
        serverClosed,
        Math.max(1, Math.min(MAX_CONNECTIONS_CHECK_INTERVAL_MS, this.#shutdownTimeoutMs)),
      );
    }

    this.#state = 'stopped';
    return Object.freeze({ drained });
  }

  /**
   * One loop, one `dispatchBatch` at a time. An empty store sleeps for
   * `idleDelayMs`; a failed batch doubles its wait up to `maxBackoffMs`.
   * Every failure is a counter, never a log line or an exception from this
   * promise.
   */
  async #runLoop() {
    let failures = 0;
    try {
      while (!this.#stopping) {
        let delayMs = 0;
        let result;
        this.#inFlight = true;
        try {
          result = await this.#dispatcher.dispatchBatch({ limit: this.#batchLimit });
          this.#batches += 1;
        } catch {
          this.#workerErrors += 1;
          failures += 1;
          delayMs = backoffDelay(failures, this.#minBackoffMs, this.#maxBackoffMs);
        } finally {
          this.#inFlight = false;
        }

        if (!this.#stopping && result !== undefined) {
          if (result.errors > 0 || result.skipped > 0) {
            this.#deliveryErrors += result.errors;
            this.#deliverySkips += result.skipped;
            failures += 1;
            delayMs = backoffDelay(failures, this.#minBackoffMs, this.#maxBackoffMs);
          } else {
            failures = 0;
            if (result.claimed === 0) {
              if (this.#wakeRequested) {
                this.#wakeRequested = false;
                delayMs = 0;
              } else {
                delayMs = this.#idleDelayMs;
              }
            } else {
              this.#wakeRequested = false;
            }
          }
        }

        // An immediate SQLite claim may settle without giving HTTP callbacks
        // a turn. Even a zero delay schedules the next batch through a timer.
        if (!this.#stopping) await this.#sleep(delayMs);
      }
    } catch {
      // The loop itself must not take the process down or write anything.
      this.#workerErrors += 1;
    }
  }

  #sleep(ms) {
    return new Promise((resolve) => {
      const done = () => {
        if (this.#sleepTimer !== undefined) {
          clearTimeout(this.#sleepTimer);
          this.#sleepTimer = undefined;
        }
        this.#wakeSleep = undefined;
        resolve();
      };
      this.#sleepTimer = setTimeout(done, ms);
      this.#wakeSleep = done;
    });
  }

  #wakeSleeper() {
    this.#wakeRequested = true;
    const wake = this.#wakeSleep;
    if (wake !== undefined) {
      this.#wakeRequested = false;
      wake();
    }
  }
}

function backoffDelay(failures, minMs, maxMs) {
  const exponent = Math.min(Math.max(failures - 1, 0), 30);
  return Math.min(maxMs, minMs * 2 ** exponent);
}

/**
 * Resolve `true` when `promise` settles, `false` when `timeoutMs` passes
 * first. The race settles either way, so a late failure is never unhandled.
 */
function settleWithin(promise, timeoutMs) {
  let timer;
  const settled = Promise.resolve(promise).then(
    () => true,
    () => true,
  );
  const timeout = new Promise((resolve) => {
    timer = setTimeout(() => resolve(false), timeoutMs);
  });
  return Promise.race([settled, timeout]).finally(() => clearTimeout(timer));
}

function closeServer(server) {
  return new Promise((resolve) => {
    let finished = false;
    const finish = () => {
      if (finished) return;
      finished = true;
      resolve();
    };
    try {
      server.close(() => finish());
    } catch {
      finish();
    }
    server.closeIdleConnections?.();
  });
}

function readHost(value) {
  if (typeof value !== 'string' || value.length === 0 || value.includes('\0')) {
    throw new InvalidInputError('host');
  }
  return value;
}

function readPort(value) {
  if (!Number.isSafeInteger(value) || value < 0 || value > 65_535) {
    throw new InvalidInputError('port');
  }
  return value;
}

function positiveInteger(value, field) {
  if (!Number.isSafeInteger(value) || value <= 0) throw new InvalidInputError(field);
  return value;
}

function nonNegativeInteger(value, field) {
  if (!Number.isSafeInteger(value) || value < 0) throw new InvalidInputError(field);
  return value;
}
