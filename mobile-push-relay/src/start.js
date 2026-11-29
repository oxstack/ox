import { realpathSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { ConfigError, loadRelayConfig } from './config.js';
import { InvalidInputError, ServiceError, StoreError } from './errors.js';
import { FCM_REQUEST_TIMEOUT_MS } from './fcm/adapter.js';
import { createProviderAdapters } from './providers.js';
import { createRelayService } from './service.js';
import { DEFAULT_LEASE_MS, SqliteRelayStore } from './store/sqlite-store.js';

const FAILURE_FIELD = /^[a-z][a-z0-9_]{0,31}$/;
const LEASE_SETTLEMENT_SLACK_MS = 5_000;

/**
 * Open the store, the configured provider adapters and the relay service, then
 * bind the listener and start the dispatch loop.
 *
 * Nothing that talks to a provider is created before its configuration exists:
 * no default credential, no environment discovery, no adapter for a provider
 * the operator did not configure. A failure at any step closes what was
 * already opened, in reverse order, before it is rethrown.
 *
 * @param {ReturnType<typeof loadRelayConfig>} config
 * @param {{
 *   createAdapters?: typeof createProviderAdapters,
 *   createStore?: (options: {path: string, leaseMs: number}) => SqliteRelayStore,
 *   now?: () => number,
 * }} [options]
 * @returns {Promise<{
 *   address: {address: string, family: string, port: number},
 *   providers: ReadonlyArray<string>,
 *   stop: () => Promise<{drained: boolean, released: boolean}>,
 * }>}
 */
export async function openRelay(
  config,
  {
    createAdapters = createProviderAdapters,
    createStore = (options) => new SqliteRelayStore(options),
    now,
  } = {},
) {
  if (config === null || typeof config !== 'object' || Array.isArray(config)) {
    throw new InvalidInputError('config');
  }

  /** @type {Array<() => unknown>} */
  const resources = [];

  try {
    const providers = createAdapters(config, { now });
    resources.push(() => providers.close());

    // FCM obtains the access token before sending. Both deadlines may be
    // exercised by one delivery, and the result still needs time to settle.
    const leaseMs = config.fcm
      ? Math.max(
        DEFAULT_LEASE_MS,
        config.accessTokenTimeoutMs + FCM_REQUEST_TIMEOUT_MS + LEASE_SETTLEMENT_SLACK_MS,
      )
      : DEFAULT_LEASE_MS;
    const store = createStore({ path: config.storePath, leaseMs });
    if (store === null || typeof store !== 'object' || typeof store.close !== 'function') {
      throw new InvalidInputError('store');
    }
    resources.push(() => store.close());

    const service = createRelayService({
      store,
      hosts: config.hosts,
      adapters: providers.adapters,
      host: config.host,
      port: config.port,
      shutdownTimeoutMs: config.shutdownTimeoutMs,
    });
    resources.push(() => service.stop());

    const address = await service.start();
    let stopping;
    const stop = () => {
      stopping ??= shutdown({ service, providers, store });
      return stopping;
    };

    return Object.freeze({
      address,
      providers: Object.freeze(Object.keys(providers.adapters)),
      stop,
    });
  } catch (error) {
    await closeReverse(resources);
    throw error;
  }
}

/**
 * Read the trusted configuration from `env` and open the relay.
 *
 * @param {Record<string, string|undefined>} [env]
 * @param {{ createAdapters?: typeof createProviderAdapters, now?: () => number }} [options]
 */
export async function openRelayFromEnvironment(env = process.env, options = {}) {
  return await openRelay(loadRelayConfig(env), options);
}

/**
 * The `npm start` entry point: open the relay, announce the bound address,
 * wait for `SIGTERM` or `SIGINT`, then stop through the service lifecycle.
 *
 * Output is limited to fixed lines. A startup failure prints a fixed code
 * (`config:state_dir`, `store:open`, ...) and never a path, a file's content,
 * a credential, a token or an error message. Everything that can write to the
 * network or the store lives behind the service's `stop()`.
 *
 * @param {{
 *   env?: Record<string, string|undefined>,
 *   processRef?: {on: Function, removeListener: Function},
 *   write?: (line: string) => void,
 * }} [options]
 * @returns {Promise<number>} A process exit code.
 */
export async function main({
  env = process.env,
  processRef = process,
  write = defaultWrite,
} = {}) {
  if (
    processRef === null ||
    typeof processRef !== 'object' ||
    typeof processRef.on !== 'function' ||
    typeof processRef.removeListener !== 'function'
  ) {
    throw new InvalidInputError('process');
  }

  let running;
  try {
    running = await openRelayFromEnvironment(env);
  } catch (error) {
    write(`ox-push-relay: startup failed (${failureLabel(error)})`);
    return 1;
  }

  write(`ox-push-relay: listening on ${running.address.address}:${running.address.port}`);
  await waitForSignal(processRef);

  const result = await running.stop();
  if (!result.drained) {
    // The service bounded its wait. Closing the store under a blocked adapter
    // call would be worse than letting the process exit with the lease
    // outstanding, so the store stays open and the caller exits non-zero.
    write('ox-push-relay: shutdown timed out; leaving the store open');
    return 1;
  }
  if (!result.released) {
    write('ox-push-relay: stopped with release errors');
    return 1;
  }
  write('ox-push-relay: stopped');
  return 0;
}

/**
 * Stop the service first, and release the store and transports only when its
 * dispatch loop drained. The returned `drained` is the service's own answer,
 * not a timer this entry point invents.
 */
async function shutdown({ service, providers, store }) {
  let drained = false;
  try {
    const result = await service.stop();
    drained = result?.drained === true;
  } catch {
    drained = false;
  }
  if (!drained) return Object.freeze({ drained: false, released: false });

  let released = true;
  try {
    providers.close();
  } catch {
    released = false;
  }
  try {
    await store.close();
  } catch {
    released = false;
  }
  return Object.freeze({ drained: true, released });
}

async function closeReverse(resources) {
  for (let index = resources.length - 1; index >= 0; index -= 1) {
    try {
      await resources[index]();
    } catch {
      // Startup is already failing; keep closing the rest.
    }
  }
}

function waitForSignal(processRef) {
  return new Promise((resolve) => {
    const done = () => {
      processRef.removeListener('SIGTERM', done);
      processRef.removeListener('SIGINT', done);
      resolve();
    };
    processRef.on('SIGTERM', done);
    processRef.on('SIGINT', done);
  });
}

/**
 * Map an error to a fixed label. `ConfigError` and `InvalidInputError` carry a
 * field this package chose; the store and service carry fixed codes. An
 * unknown error becomes `unexpected`, so its message is never printed.
 */
function failureLabel(error) {
  if (error instanceof ConfigError) return label('config', error.field);
  if (error instanceof InvalidInputError) return label('config', error.field);
  if (error instanceof StoreError) return label('store', error.code);
  if (error instanceof ServiceError) return label('service', error.code);
  return 'unexpected';
}

function label(kind, code) {
  return `${kind}:${typeof code === 'string' && FAILURE_FIELD.test(code) ? code : 'unknown'}`;
}

function defaultWrite(line) {
  try {
    process.stdout.write(`${line}\n`);
  } catch {
    // A closed stdout must not interrupt shutdown.
  }
}

function isEntryPoint() {
  if (process.argv[1] === undefined) return false;
  try {
    return import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href;
  } catch {
    return false;
  }
}

if (isEntryPoint()) {
  let code = 1;
  try {
    code = await main();
  } catch {
    code = 1;
  }
  process.exitCode = code;
  // A timed-out shutdown may have left an adapter socket open. The process
  // exits after the bound instead of waiting for it forever.
  if (code !== 0) process.exit(code);
}
