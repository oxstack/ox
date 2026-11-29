import { ApnsPushAdapter } from './apns/adapter.js';
import { createApnsHttp2Transport } from './apns/transport.js';
import { InvalidInputError } from './errors.js';
import { FcmPushAdapter } from './fcm/adapter.js';
import { createFcmHttpTransport } from './fcm/transport.js';
import { createFirebaseAccessTokenProvider } from './google-auth.js';

/**
 * Build the provider adapters the configuration names, and nothing else.
 *
 * A configuration with APNs only creates no Google client; one with FCM only
 * creates no APNs transport. Both transports connect lazily on their first
 * send, so construction starts no socket. `close()` closes the transports the
 * service no longer needs, is idempotent and never throws; the caller runs it
 * only after `service.stop()` has drained the dispatch loop.
 *
 * The factory parameters exist for tests: a test injects transports and a
 * token provider that never reach the network.
 *
 * @param {object} config A validated configuration from `loadRelayConfig`.
 * @param {{
 *   createApnsTransport?: Function,
 *   createFcmTransport?: Function,
 *   createAccessTokenProvider?: Function,
 *   now?: () => number,
 * }} [options]
 */
export function createProviderAdapters(
  config,
  {
    createApnsTransport = createApnsHttp2Transport,
    createFcmTransport = createFcmHttpTransport,
    createAccessTokenProvider = createFirebaseAccessTokenProvider,
    now = Date.now,
  } = {},
) {
  if (config === null || typeof config !== 'object' || Array.isArray(config)) {
    throw new InvalidInputError('config');
  }
  if (typeof now !== 'function') throw new InvalidInputError('now');

  const adapters = {};
  const closers = [];

  try {
    if (config.apns) {
      const transport = createApnsTransport();
      if (!transport || typeof transport.send !== 'function') {
        throw new InvalidInputError('transport');
      }
      closers.push(() => closeQuietly(transport));
      adapters.apns = new ApnsPushAdapter({
        key: config.apns.privateKeyPem,
        keyId: config.apns.keyId,
        teamId: config.apns.teamId,
        topic: config.apns.topic,
        transport,
        now,
      });
    }

    if (config.fcm) {
      const transport = createFcmTransport();
      if (!transport || typeof transport.send !== 'function') {
        throw new InvalidInputError('transport');
      }
      closers.push(() => closeQuietly(transport));
      const accessTokenProvider = createAccessTokenProvider({
        clientEmail: config.fcm.clientEmail,
        privateKeyPem: config.fcm.privateKeyPem,
        now,
        refreshTimeoutMs: config.accessTokenTimeoutMs,
      });
      if (accessTokenProvider && typeof accessTokenProvider.close === 'function') {
        closers.push(() => closeQuietly(accessTokenProvider));
      }
      adapters.fcm = new FcmPushAdapter({
        projectId: config.fcm.projectId,
        targetField: 'fid',
        accessTokenProvider,
        transport,
        now,
      });
    }
  } catch (error) {
    closeAll(closers);
    throw error;
  }

  if (Object.keys(adapters).length === 0) {
    // `loadRelayConfig` already refuses this; the check keeps a hand-built
    // configuration from constructing a dispatcher with no adapter.
    closeAll(closers);
    throw new InvalidInputError('providers');
  }

  let closed = false;
  return Object.freeze({
    adapters: Object.freeze(adapters),
    close() {
      if (closed) return;
      closed = true;
      closeAll(closers);
    },
  });
}

function closeAll(closers) {
  // Close in reverse creation order, and never let one failure keep another
  // transport (or the store after it) open.
  for (let index = closers.length - 1; index >= 0; index -= 1) {
    try {
      closers[index]();
    } catch {
      // Shutdown continues; a transport that refuses to close is bounded by
      // the process exiting after the shutdown deadline.
    }
  }
}

function closeQuietly(resource) {
  if (typeof resource.close === 'function') resource.close();
}
