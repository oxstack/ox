import { createPrivateKey } from 'node:crypto';
import { accessSync, constants as fsConstants, lstatSync, readFileSync, statSync } from 'node:fs';
import { isIP } from 'node:net';
import { isAbsolute, join } from 'node:path';
import { DEFAULT_REFRESH_TIMEOUT_MS, GOOGLE_TOKEN_ENDPOINT } from './google-auth.js';
import { createHostAuthenticator } from './http/host-auth.js';

/** Listen on loopback unless the deployment names a private interface. */
export const DEFAULT_HOST = '127.0.0.1';
/** An ephemeral port keeps a local run from colliding with anything. */
export const DEFAULT_PORT = 0;
/** The store creates this file, plus its WAL and SHM siblings, in the state dir. */
export const STORE_FILE_NAME = 'relay.sqlite';
/** How long a shutdown may take before the entry point leaves the store open. */
export const DEFAULT_SHUTDOWN_TIMEOUT_MS = 15_000;
/** How long one Firebase access-token refresh may take. */
export const DEFAULT_ACCESS_TOKEN_TIMEOUT_MS = DEFAULT_REFRESH_TIMEOUT_MS;

const GOOGLE_AUTH_ENDPOINT = 'https://accounts.google.com/o/oauth2/auth';
const GOOGLE_UNIVERSE_DOMAIN = 'googleapis.com';
const MAX_KEY_BYTES = 16 * 1024;
const MAX_HOSTS_BYTES = 64 * 1024;
const MAX_SERVICE_ACCOUNT_BYTES = 64 * 1024;
const MIN_RSA_BITS = 2048;
const KEY_ID = /^[A-Z0-9]{10}$/;
const APNS_TOPIC = /^[A-Za-z0-9.-]{1,155}$/;
const FCM_PROJECT_ID = /^[a-z0-9][a-z0-9.:-]{2,127}$/;
const SERVICE_ACCOUNT_EMAIL =
  /^[a-z0-9][a-z0-9-]{0,62}@[a-z0-9-]{1,62}\.iam\.gserviceaccount\.com$/;
const FIELD_CODE = /^[a-z][a-z0-9_]{0,31}$/;

/** The trusted names this entry point reads. There is no fallback discovery. */
export const CONFIG_KEYS = Object.freeze({
  STATE_DIR: 'OX_RELAY_STATE_DIR',
  HOSTS_FILE: 'OX_RELAY_HOSTS_FILE',
  APNS_KEY_FILE: 'OX_RELAY_APNS_KEY_FILE',
  APNS_KEY_ID: 'OX_RELAY_APNS_KEY_ID',
  APNS_TEAM_ID: 'OX_RELAY_APNS_TEAM_ID',
  APNS_TOPIC: 'OX_RELAY_APNS_TOPIC',
  FCM_SERVICE_ACCOUNT_FILE: 'OX_RELAY_FCM_SERVICE_ACCOUNT_FILE',
  FCM_PROJECT_ID: 'OX_RELAY_FCM_PROJECT_ID',
  HOST: 'OX_RELAY_HOST',
  PORT: 'OX_RELAY_PORT',
  SHUTDOWN_TIMEOUT_MS: 'OX_RELAY_SHUTDOWN_TIMEOUT_MS',
  ACCESS_TOKEN_TIMEOUT_MS: 'OX_RELAY_ACCESS_TOKEN_TIMEOUT_MS',
});

/**
 * A configuration value is missing, malformed or unsafe. The message carries a
 * fixed field code only: never a path, a file's content, a credential or a
 * provider token.
 */
export class ConfigError extends Error {
  constructor(field = 'configuration') {
    const code = FIELD_CODE.test(field) ? field : 'configuration';
    super(`invalid relay configuration: ${code}`);
    this.name = 'ConfigError';
    this.field = code;
  }
}

/**
 * Read the trusted configuration for one relay process.
 *
 * Only the names in `CONFIG_KEYS` are read. Secret material comes from files
 * at absolute paths the operator mounts, never from an inline environment
 * value, and no home directory, metadata server, environment convention or
 * other credential location is searched.
 *
 * @param {Record<string, string|undefined>} [env]
 * @returns {Readonly<{
 *   host: string,
 *   port: number,
 *   stateDir: string,
 *   storePath: string,
 *   shutdownTimeoutMs: number,
 *   accessTokenTimeoutMs: number,
 *   hosts: ReadonlyArray<Readonly<{hostId: string, credentials: ReadonlyArray<string>}>>,
 *   apns: Readonly<{privateKeyPem: string, keyId: string, teamId: string, topic: string}>|null,
 *   fcm: Readonly<{projectId: string, clientEmail: string, privateKeyPem: string}>|null,
 * }>}
 */
export function loadRelayConfig(env = process.env) {
  if (env === null || typeof env !== 'object' || Array.isArray(env)) {
    throw new ConfigError('environment');
  }

  const stateDir = requiredPath(env, CONFIG_KEYS.STATE_DIR, 'state_dir');
  const hostsFile = requiredPath(env, CONFIG_KEYS.HOSTS_FILE, 'hosts_file');
  const host = readListenHost(env);
  const port = readPort(env);
  const shutdownTimeoutMs = readBoundedInteger(
    env,
    CONFIG_KEYS.SHUTDOWN_TIMEOUT_MS,
    DEFAULT_SHUTDOWN_TIMEOUT_MS,
    'shutdown_timeout',
    120_000,
  );
  const accessTokenTimeoutMs = readBoundedInteger(
    env,
    CONFIG_KEYS.ACCESS_TOKEN_TIMEOUT_MS,
    DEFAULT_ACCESS_TOKEN_TIMEOUT_MS,
    'access_token_timeout',
    30_000,
  );
  const storePath = readStateDirectory(stateDir);
  const hosts = readHostsFile(hostsFile);
  const apns = readApnsConfig(env);
  const fcm = readFcmConfig(env);
  // A relay with no provider can never deliver an alert. Refuse it at startup
  // instead of running a process that skips every queued delivery.
  if (apns === null && fcm === null) throw new ConfigError('provider');

  return Object.freeze({
    host,
    port,
    stateDir,
    storePath,
    shutdownTimeoutMs,
    accessTokenTimeoutMs,
    hosts,
    apns,
    fcm,
  });
}

function readEnv(env, name) {
  const value = env[name];
  if (value === undefined || value === '') return undefined;
  if (typeof value !== 'string' || value.includes('\0')) {
    throw new ConfigError('environment');
  }
  return value;
}

function requiredPath(env, name, field) {
  const value = readEnv(env, name);
  if (value === undefined || !isAbsolute(value) || value.includes('\0')) {
    throw new ConfigError(field);
  }
  return value;
}

function readListenHost(env) {
  const value = readEnv(env, CONFIG_KEYS.HOST) ?? DEFAULT_HOST;
  // The listener stays on an address literal (or localhost) so a configuration
  // mistake cannot resolve to a public interface.
  if (isIP(value) === 0 && value !== 'localhost') throw new ConfigError('host');
  return value;
}

function readPort(env) {
  const value = readEnv(env, CONFIG_KEYS.PORT);
  if (value === undefined) return DEFAULT_PORT;
  if (!/^\d{1,5}$/.test(value)) throw new ConfigError('port');
  const port = Number(value);
  if (!Number.isSafeInteger(port) || port > 65_535) throw new ConfigError('port');
  return port;
}

function readBoundedInteger(env, name, fallback, field, max) {
  const value = readEnv(env, name);
  if (value === undefined) return fallback;
  if (!/^\d{1,6}$/.test(value)) throw new ConfigError(field);
  const number = Number(value);
  if (!Number.isSafeInteger(number) || number < 1_000 || number > max) {
    throw new ConfigError(field);
  }
  return number;
}

/**
 * The SQLite file holds provider routing tokens, so its directory is treated
 * as a credential store: it must already exist, belong to a private mode, be
 * writable by this process, and not hold a symlink where the database belongs.
 */
function readStateDirectory(dir) {
  let stats;
  try {
    stats = statSync(dir);
  } catch {
    throw new ConfigError('state_dir');
  }
  if (!stats.isDirectory()) throw new ConfigError('state_dir');
  if ((stats.mode & 0o077) !== 0) throw new ConfigError('state_dir_mode');
  try {
    accessSync(dir, fsConstants.W_OK | fsConstants.X_OK);
  } catch {
    throw new ConfigError('state_dir_write');
  }

  const path = join(dir, STORE_FILE_NAME);
  let file;
  try {
    file = lstatSync(path);
  } catch (error) {
    if (error?.code === 'ENOENT') return path;
    throw new ConfigError('state_dir');
  }
  if (!file.isFile()) throw new ConfigError('state_dir');
  return path;
}

/**
 * Read the host credential list. The file is JSON, and the same validator the
 * HTTP API uses decides whether it is usable: an extra field, a malformed
 * credential or one credential listed under two hosts fails startup.
 */
function readHostsFile(path) {
  const text = readTrustedFile(path, 'hosts_file', MAX_HOSTS_BYTES);
  let parsed;
  try {
    parsed = JSON.parse(text);
  } catch {
    throw new ConfigError('hosts_file');
  }
  try {
    createHostAuthenticator(parsed);
  } catch {
    throw new ConfigError('hosts_file');
  }
  return Object.freeze(
    parsed.map(({ hostId, credentials }) =>
      Object.freeze({ hostId, credentials: Object.freeze([...credentials]) }),
    ),
  );
}

/**
 * APNs configuration is all or nothing: the key file, key id, team id and
 * topic come together, and only a PKCS#8 P-256 key is accepted.
 */
function readApnsConfig(env) {
  const keyFile = readEnv(env, CONFIG_KEYS.APNS_KEY_FILE);
  const keyId = readEnv(env, CONFIG_KEYS.APNS_KEY_ID);
  const teamId = readEnv(env, CONFIG_KEYS.APNS_TEAM_ID);
  const topic = readEnv(env, CONFIG_KEYS.APNS_TOPIC);
  const present = [keyFile, keyId, teamId, topic].filter((value) => value !== undefined).length;
  if (present === 0) return null;
  if (present !== 4) throw new ConfigError('apns_config');
  if (!isAbsolute(keyFile)) throw new ConfigError('apns_key_file');
  if (!KEY_ID.test(keyId)) throw new ConfigError('apns_key_id');
  if (!KEY_ID.test(teamId)) throw new ConfigError('apns_team_id');
  if (!APNS_TOPIC.test(topic)) throw new ConfigError('apns_topic');

  const privateKeyPem = readTrustedFile(keyFile, 'apns_key_file', MAX_KEY_BYTES);
  readPrivateKey(privateKeyPem, 'apns_key_file', 'ec');
  return Object.freeze({ privateKeyPem, keyId, teamId, topic });
}

/**
 * FCM configuration is the project id and one dedicated service account file.
 * The JSON is validated before the auth library sees it, and the endpoints it
 * names are fixed: the library's standard single-service-account path is the
 * only one used, so there is no credential or token-URL discovery.
 */
function readFcmConfig(env) {
  const file = readEnv(env, CONFIG_KEYS.FCM_SERVICE_ACCOUNT_FILE);
  const projectId = readEnv(env, CONFIG_KEYS.FCM_PROJECT_ID);
  if (file === undefined && projectId === undefined) return null;
  if (file === undefined || projectId === undefined) throw new ConfigError('fcm_config');
  if (!isAbsolute(file)) throw new ConfigError('fcm_service_account_file');
  if (!FCM_PROJECT_ID.test(projectId)) throw new ConfigError('fcm_project_id');

  const text = readTrustedFile(file, 'fcm_service_account_file', MAX_SERVICE_ACCOUNT_BYTES);
  let account;
  try {
    account = JSON.parse(text);
  } catch {
    throw new ConfigError('fcm_service_account_file');
  }
  if (account === null || typeof account !== 'object' || Array.isArray(account)) {
    throw new ConfigError('fcm_service_account');
  }
  if (account.type !== 'service_account') throw new ConfigError('fcm_service_account');
  if (typeof account.project_id !== 'string' || account.project_id !== projectId) {
    throw new ConfigError('fcm_project_id');
  }
  if (
    typeof account.client_email !== 'string' ||
    !SERVICE_ACCOUNT_EMAIL.test(account.client_email) ||
    !account.client_email.endsWith(`@${projectId}.iam.gserviceaccount.com`)
  ) {
    throw new ConfigError('fcm_service_account');
  }
  if (typeof account.private_key !== 'string' || account.private_key.length === 0) {
    throw new ConfigError('fcm_service_account');
  }
  if (account.token_uri !== undefined && account.token_uri !== GOOGLE_TOKEN_ENDPOINT) {
    throw new ConfigError('fcm_token_uri');
  }
  if (account.auth_uri !== undefined && account.auth_uri !== GOOGLE_AUTH_ENDPOINT) {
    throw new ConfigError('fcm_auth_uri');
  }
  if (
    account.universe_domain !== undefined &&
    account.universe_domain !== GOOGLE_UNIVERSE_DOMAIN
  ) {
    throw new ConfigError('fcm_universe_domain');
  }

  const key = readPrivateKey(account.private_key, 'fcm_service_account', 'rsa');
  if ((key.asymmetricKeyDetails?.modulusLength ?? 0) < MIN_RSA_BITS) {
    throw new ConfigError('fcm_service_account');
  }
  return Object.freeze({
    projectId,
    clientEmail: account.client_email,
    privateKeyPem: account.private_key,
  });
}

function readPrivateKey(pem, field, type) {
  let key;
  try {
    key = createPrivateKey(pem);
  } catch {
    // A decoder error can repeat the PEM header; keep only the field code.
    throw new ConfigError(field);
  }
  if (key.asymmetricKeyType !== type) throw new ConfigError(field);
  if (type === 'ec' && key.asymmetricKeyDetails?.namedCurve !== 'prime256v1') {
    throw new ConfigError(field);
  }
  return key;
}

function readTrustedFile(path, field, maxBytes) {
  let stats;
  try {
    stats = statSync(path);
  } catch {
    throw new ConfigError(field);
  }
  if (!stats.isFile() || stats.size === 0 || stats.size > maxBytes) {
    throw new ConfigError(field);
  }
  try {
    return readFileSync(path, 'utf8');
  } catch {
    throw new ConfigError(field);
  }
}
