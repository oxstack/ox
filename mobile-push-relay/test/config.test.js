import assert from 'node:assert/strict';
import { chmodSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import {
  ConfigError,
  CONFIG_KEYS,
  DEFAULT_ACCESS_TOKEN_TIMEOUT_MS,
  DEFAULT_SHUTDOWN_TIMEOUT_MS,
  loadRelayConfig,
  STORE_FILE_NAME,
} from '../src/config.js';
import { generateHostCredential } from '../src/http/host-auth.js';
import {
  APNS_TOPIC,
  HOST_ID,
  KEY_ID,
  PROJECT_ID,
  relayFixture,
  serviceAccountJson,
  TEAM_ID,
  throwawayKeys,
} from './fixture-files.js';

function configError(field) {
  return (error) => {
    assert.ok(error instanceof ConfigError);
    assert.equal(error.field, field);
    assert.equal(error.message, `invalid relay configuration: ${field}`);
    return true;
  };
}

test('loads both providers from mounted files', (t) => {
  const fixture = relayFixture(t);
  const config = loadRelayConfig(fixture.env);

  assert.equal(config.host, '127.0.0.1');
  assert.equal(config.port, 0);
  assert.equal(config.stateDir, fixture.stateDir);
  assert.equal(config.storePath, join(fixture.stateDir, STORE_FILE_NAME));
  assert.equal(config.shutdownTimeoutMs, DEFAULT_SHUTDOWN_TIMEOUT_MS);
  assert.equal(config.accessTokenTimeoutMs, DEFAULT_ACCESS_TOKEN_TIMEOUT_MS);
  assert.deepEqual(config.hosts, [
    { hostId: HOST_ID, credentials: [fixture.credential] },
  ]);

  assert.deepEqual(config.apns, {
    privateKeyPem: throwawayKeys().ec,
    keyId: KEY_ID,
    teamId: TEAM_ID,
    topic: APNS_TOPIC,
  });
  assert.deepEqual(config.fcm, {
    projectId: PROJECT_ID,
    clientEmail: `relay@${PROJECT_ID}.iam.gserviceaccount.com`,
    privateKeyPem: throwawayKeys().rsa,
  });
  // Only the fields the adapters need are carried forward.
  assert.deepEqual(Object.keys(config.fcm).sort(), [
    'clientEmail',
    'privateKeyPem',
    'projectId',
  ]);
});

test('reads explicit listener and timeout overrides', (t) => {
  const fixture = relayFixture(t);
  const config = loadRelayConfig({
    ...fixture.env,
    [CONFIG_KEYS.HOST]: '::1',
    [CONFIG_KEYS.PORT]: '18080',
    [CONFIG_KEYS.SHUTDOWN_TIMEOUT_MS]: '2000',
    [CONFIG_KEYS.ACCESS_TOKEN_TIMEOUT_MS]: '3000',
  });
  assert.equal(config.host, '::1');
  assert.equal(config.port, 18_080);
  assert.equal(config.shutdownTimeoutMs, 2_000);
  assert.equal(config.accessTokenTimeoutMs, 3_000);
});

test('initializes only the configured providers', (t) => {
  const apnsOnly = relayFixture(t, { fcm: false });
  const apnsConfig = loadRelayConfig(apnsOnly.env);
  assert.ok(apnsConfig.apns);
  assert.equal(apnsConfig.fcm, null);

  const fcmOnly = relayFixture(t, { apns: false });
  const fcmConfig = loadRelayConfig(fcmOnly.env);
  assert.equal(fcmConfig.apns, null);
  assert.ok(fcmConfig.fcm);
});

test('refuses a relay with no provider', (t) => {
  const fixture = relayFixture(t, { apns: false, fcm: false });
  assert.throws(() => loadRelayConfig(fixture.env), configError('provider'));
});

test('refuses a missing or relative state directory', (t) => {
  const fixture = relayFixture(t);
  assert.throws(
    () => loadRelayConfig({ ...fixture.env, [CONFIG_KEYS.STATE_DIR]: join(fixture.root, 'absent') }),
    configError('state_dir'),
  );
  assert.throws(
    () => loadRelayConfig({ ...fixture.env, [CONFIG_KEYS.STATE_DIR]: 'relative/state' }),
    configError('state_dir'),
  );
});

test('refuses a state directory another local user can read', (t) => {
  const fixture = relayFixture(t);
  chmodSync(fixture.stateDir, 0o755);
  assert.throws(
    () => loadRelayConfig(fixture.env),
    (error) => {
      assert.ok(error instanceof ConfigError);
      assert.equal(error.field, 'state_dir_mode');
      assert.ok(!error.message.includes(fixture.stateDir));
      return true;
    },
  );
});

test(
  'refuses a state directory the relay cannot write',
  { skip: process.getuid?.() === 0 },
  (t) => {
    const fixture = relayFixture(t);
    chmodSync(fixture.stateDir, 0o500);
    assert.throws(() => loadRelayConfig(fixture.env), configError('state_dir_write'));
  },
);

test('refuses a database path that is not a regular file', (t) => {
  const fixture = relayFixture(t);
  mkdirSync(join(fixture.stateDir, STORE_FILE_NAME));
  assert.throws(() => loadRelayConfig(fixture.env), (error) => {
    assert.ok(error instanceof ConfigError);
    assert.equal(error.field, 'state_dir');
    return true;
  });
});

test('refuses a hosts file that is missing, malformed or unsafe', (t) => {
  const fixture = relayFixture(t);
  assert.throws(
    () =>
      loadRelayConfig({
        ...fixture.env,
        [CONFIG_KEYS.HOSTS_FILE]: join(fixture.root, 'absent.json'),
      }),
    configError('hosts_file'),
  );

  writeFileSync(fixture.hostsFile, '{not json');
  assert.throws(() => loadRelayConfig(fixture.env), configError('hosts_file'));

  writeFileSync(
    fixture.hostsFile,
    JSON.stringify([{ hostId: HOST_ID, credentials: [generateHostCredential()], extra: 1 }]),
  );
  assert.throws(() => loadRelayConfig(fixture.env), configError('hosts_file'));

  const shared = generateHostCredential();
  writeFileSync(
    fixture.hostsFile,
    JSON.stringify([
      { hostId: 'host-one', credentials: [shared] },
      { hostId: 'host-two', credentials: [shared] },
    ]),
  );
  assert.throws(() => loadRelayConfig(fixture.env), configError('hosts_file'));
});

test('APNs configuration is all or nothing', (t) => {
  const fixture = relayFixture(t, { fcm: false });
  const partial = { ...fixture.env };
  delete partial[CONFIG_KEYS.APNS_TEAM_ID];
  assert.throws(() => loadRelayConfig(partial), configError('apns_config'));
});

test('APNs validates the key id, team id, topic and key type', (t) => {
  const fixture = relayFixture(t, { fcm: false });
  assert.throws(
    () => loadRelayConfig({ ...fixture.env, [CONFIG_KEYS.APNS_KEY_ID]: 'short' }),
    configError('apns_key_id'),
  );
  assert.throws(
    () => loadRelayConfig({ ...fixture.env, [CONFIG_KEYS.APNS_TEAM_ID]: 'lowercase1' }),
    configError('apns_team_id'),
  );
  assert.throws(
    () => loadRelayConfig({ ...fixture.env, [CONFIG_KEYS.APNS_TOPIC]: 'not a topic' }),
    configError('apns_topic'),
  );

  writeFileSync(fixture.apnsKeyFile, throwawayKeys().rsa);
  assert.throws(
    () => loadRelayConfig(fixture.env),
    (error) => {
      assert.ok(error instanceof ConfigError);
      assert.equal(error.field, 'apns_key_file');
      assert.ok(!error.message.includes('PRIVATE KEY'));
      return true;
    },
  );
});

test('FCM configuration is all or nothing', (t) => {
  const fixture = relayFixture(t, { apns: false });
  const partial = { ...fixture.env };
  delete partial[CONFIG_KEYS.FCM_PROJECT_ID];
  assert.throws(() => loadRelayConfig(partial), configError('fcm_config'));
});

test('FCM refuses a service account for another project', (t) => {
  const fixture = relayFixture(t, { apns: false });
  writeFileSync(
    fixture.serviceAccountFile,
    JSON.stringify(serviceAccountJson({ project_id: 'another-project' })),
  );
  assert.throws(() => loadRelayConfig(fixture.env), configError('fcm_project_id'));
});

test('FCM refuses a service account that is not a dedicated one', (t) => {
  const fixture = relayFixture(t, { apns: false });
  for (const overrides of [
    { type: 'authorized_user' },
    { client_email: 'someone@example.com' },
    { client_email: `relay@another-project.iam.gserviceaccount.com` },
  ]) {
    writeFileSync(fixture.serviceAccountFile, JSON.stringify(serviceAccountJson(overrides)));
    assert.throws(
      () => loadRelayConfig(fixture.env),
      (error) => {
        assert.ok(error instanceof ConfigError);
        assert.ok(['fcm_service_account', 'fcm_project_id'].includes(error.field));
        assert.ok(!error.message.includes('another-project'));
        return true;
      },
    );
  }
});

test('FCM refuses a weak or unusable private key without echoing it', (t) => {
  const fixture = relayFixture(t, { apns: false });
  writeFileSync(
    fixture.serviceAccountFile,
    JSON.stringify(serviceAccountJson({ private_key: throwawayKeys().weakRsa })),
  );
  assert.throws(
    () => loadRelayConfig(fixture.env),
    (error) => {
      assert.ok(error instanceof ConfigError);
      assert.equal(error.field, 'fcm_service_account');
      assert.ok(!error.message.includes('PRIVATE KEY'));
      return true;
    },
  );

  writeFileSync(
    fixture.serviceAccountFile,
    JSON.stringify(serviceAccountJson({ private_key: 'not a pem' })),
  );
  assert.throws(() => loadRelayConfig(fixture.env), configError('fcm_service_account'));
});

test('FCM refuses a token, auth or universe override', (t) => {
  const fixture = relayFixture(t, { apns: false });
  const cases = [
    [{ token_uri: 'https://attacker.example/token' }, 'fcm_token_uri'],
    [{ auth_uri: 'https://attacker.example/auth' }, 'fcm_auth_uri'],
    [{ universe_domain: 'attacker.example' }, 'fcm_universe_domain'],
  ];
  for (const [overrides, field] of cases) {
    writeFileSync(fixture.serviceAccountFile, JSON.stringify(serviceAccountJson(overrides)));
    assert.throws(() => loadRelayConfig(fixture.env), configError(field));
  }
});

test('refuses malformed listener and timeout values', (t) => {
  const fixture = relayFixture(t);
  for (const [name, value, field] of [
    [CONFIG_KEYS.HOST, 'relay.example.com', 'host'],
    [CONFIG_KEYS.PORT, 'eighty', 'port'],
    [CONFIG_KEYS.PORT, '70000', 'port'],
    [CONFIG_KEYS.SHUTDOWN_TIMEOUT_MS, '0', 'shutdown_timeout'],
    [CONFIG_KEYS.ACCESS_TOKEN_TIMEOUT_MS, '999999', 'access_token_timeout'],
  ]) {
    assert.throws(
      () => loadRelayConfig({ ...fixture.env, [name]: value }),
      configError(field),
    );
  }
});

test('config errors never repeat a credential or file content', (t) => {
  const fixture = relayFixture(t);
  writeFileSync(fixture.hostsFile, JSON.stringify([{ hostId: HOST_ID, credentials: ['bad'] }]));
  try {
    loadRelayConfig(fixture.env);
    assert.fail('expected a configuration error');
  } catch (error) {
    assert.ok(error instanceof ConfigError);
    assert.equal(error.field, 'hosts_file');
    assert.ok(!error.message.includes('bad'));
    assert.ok(!error.message.includes(fixture.hostsFile));
    assert.ok(!error.stack.includes(fixture.credential));
    assert.ok(!error.stack.includes('PRIVATE KEY'));
  }
});
