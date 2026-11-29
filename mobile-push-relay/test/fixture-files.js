import { generateKeyPairSync } from 'node:crypto';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { CONFIG_KEYS } from '../src/config.js';
import { generateHostCredential } from '../src/http/host-auth.js';

export const PROJECT_ID = 'ox-relay-test';
export const HOST_ID = 'host-alpha';
export const KEY_ID = 'ABCDE12345';
export const TEAM_ID = 'FGHIJ67890';
export const APNS_TOPIC = 'dev.ox.mobile';

let keys;

/**
 * Throwaway keys generated for this test run. They never touch a file the
 * repository keeps and are never printed.
 */
export function throwawayKeys() {
  keys ??= {
    ec: generateKeyPairSync('ec', { namedCurve: 'P-256' }).privateKey.export({
      type: 'pkcs8',
      format: 'pem',
    }),
    rsa: generateKeyPairSync('rsa', { modulusLength: 2048 }).privateKey.export({
      type: 'pkcs8',
      format: 'pem',
    }),
    weakRsa: generateKeyPairSync('rsa', { modulusLength: 1024 }).privateKey.export({
      type: 'pkcs8',
      format: 'pem',
    }),
  };
  return keys;
}

/** A service account JSON with the fields a real key file carries. */
export function serviceAccountJson(overrides = {}) {
  return {
    type: 'service_account',
    project_id: PROJECT_ID,
    private_key_id: '0'.repeat(40),
    private_key: throwawayKeys().rsa,
    client_email: `relay@${PROJECT_ID}.iam.gserviceaccount.com`,
    client_id: '100000000000000000000',
    auth_uri: 'https://accounts.google.com/o/oauth2/auth',
    token_uri: 'https://oauth2.googleapis.com/token',
    auth_provider_x509_cert_url: 'https://www.googleapis.com/oauth2/v1/certs',
    client_x509_cert_url:
      `https://www.googleapis.com/robot/v1/metadata/x509/relay%40${PROJECT_ID}.iam.gserviceaccount.com`,
    universe_domain: 'googleapis.com',
    ...overrides,
  };
}

/**
 * A temporary set of mounted-style configuration files and the environment
 * that names them. Removed when the test ends.
 */
export function relayFixture(t, { apns = true, fcm = true, hosts } = {}) {
  const root = mkdtempSync(join(tmpdir(), 'ox-relay-fixture-'));
  const stateDir = join(root, 'state');
  mkdirSync(stateDir, { mode: 0o700 });
  chmodSync(stateDir, 0o700);

  const credential = generateHostCredential();
  const hostsFile = join(root, 'hosts.json');
  writeFileSync(
    hostsFile,
    JSON.stringify(hosts ?? [{ hostId: HOST_ID, credentials: [credential] }]),
  );

  const env = {
    [CONFIG_KEYS.STATE_DIR]: stateDir,
    [CONFIG_KEYS.HOSTS_FILE]: hostsFile,
    [CONFIG_KEYS.HOST]: '127.0.0.1',
    [CONFIG_KEYS.PORT]: '0',
  };

  let apnsKeyFile;
  if (apns) {
    apnsKeyFile = join(root, 'apns.p8');
    writeFileSync(apnsKeyFile, throwawayKeys().ec, { mode: 0o600 });
    env[CONFIG_KEYS.APNS_KEY_FILE] = apnsKeyFile;
    env[CONFIG_KEYS.APNS_KEY_ID] = KEY_ID;
    env[CONFIG_KEYS.APNS_TEAM_ID] = TEAM_ID;
    env[CONFIG_KEYS.APNS_TOPIC] = APNS_TOPIC;
  }

  let serviceAccountFile;
  if (fcm) {
    serviceAccountFile = join(root, 'firebase.json');
    writeFileSync(serviceAccountFile, JSON.stringify(serviceAccountJson()), { mode: 0o600 });
    env[CONFIG_KEYS.FCM_SERVICE_ACCOUNT_FILE] = serviceAccountFile;
    env[CONFIG_KEYS.FCM_PROJECT_ID] = PROJECT_ID;
  }

  t.after(() => rmSync(root, { recursive: true, force: true }));

  return {
    root,
    stateDir,
    hostsFile,
    apnsKeyFile,
    serviceAccountFile,
    credential,
    env,
  };
}
