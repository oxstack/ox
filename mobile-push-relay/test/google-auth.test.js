import assert from 'node:assert/strict';
import test from 'node:test';
import { FcmPushAdapter } from '../src/fcm/adapter.js';
import {
  AccessTokenError,
  createFirebaseAccessTokenProvider,
  createServiceAccountJwt,
  DEFAULT_TOKEN_SKEW_MS,
  FIREBASE_MESSAGING_SCOPE,
  GOOGLE_TOKEN_ENDPOINT,
} from '../src/google-auth.js';
import { PROJECT_ID, throwawayKeys } from './fixture-files.js';

const CLIENT_EMAIL = `relay@${PROJECT_ID}.iam.gserviceaccount.com`;
const ACCESS_TOKEN = `ya29.${'a'.repeat(40)}`;
const NOW = Date.UTC(2026, 10, 28, 12, 0, 0);

function provider({ authorize, now = () => NOW, refreshTimeoutMs = 1_000 } = {}) {
  return createFirebaseAccessTokenProvider({
    clientEmail: CLIENT_EMAIL,
    privateKeyPem: 'unused by the injected client',
    now,
    refreshTimeoutMs,
    createClient: () => ({ authorize }),
  });
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}

test('the default client is scoped to Firebase Messaging only', () => {
  assert.equal(GOOGLE_TOKEN_ENDPOINT, 'https://oauth2.googleapis.com/token');
  assert.equal(
    FIREBASE_MESSAGING_SCOPE,
    'https://www.googleapis.com/auth/firebase.messaging',
  );

  const client = createServiceAccountJwt({
    clientEmail: CLIENT_EMAIL,
    privateKeyPem: throwawayKeys().rsa,
    refreshTimeoutMs: 4_321,
    skewMs: 5_000,
  });
  assert.equal(client.email, CLIENT_EMAIL);
  assert.deepEqual(client.scopes, [FIREBASE_MESSAGING_SCOPE]);
  assert.equal(client.eagerRefreshThresholdMillis, 5_000);
  assert.equal(client.transporter?.defaults?.timeout, 4_321);
  assert.equal(client.transporter?.defaults?.retryConfig?.retry, 0);
});

test('caches a token until it is inside the refresh skew', async () => {
  let now = NOW;
  let calls = 0;
  const instance = provider({
    now: () => now,
    authorize: async () => {
      calls += 1;
      return { access_token: ACCESS_TOKEN, expiry_date: now + 3_600_000 };
    },
  });

  const first = await instance.getAccessToken();
  assert.deepEqual(first, { accessToken: ACCESS_TOKEN, expiresAtMs: NOW + 3_600_000 });
  const second = await instance.getAccessToken();
  assert.deepEqual(second, first);
  assert.equal(calls, 1);

  // Inside DEFAULT_TOKEN_SKEW_MS of expiry, the provider refreshes again.
  now = NOW + 3_600_000 - DEFAULT_TOKEN_SKEW_MS + 1;
  await instance.getAccessToken();
  assert.equal(calls, 2);
});

test('coalesces concurrent refreshes into one call', async () => {
  let calls = 0;
  const pending = deferred();
  const instance = provider({
    authorize: () => {
      calls += 1;
      return pending.promise;
    },
  });

  const first = instance.getAccessToken();
  const second = instance.getAccessToken();
  assert.equal(calls, 1);
  pending.resolve({ access_token: ACCESS_TOKEN, expiry_date: NOW + 3_600_000 });
  assert.deepEqual(await first, await second);
  assert.equal(calls, 1);
});

test('bounds a stalled refresh and reports a fixed timeout code', async () => {
  const instance = provider({
    refreshTimeoutMs: 20,
    authorize: () => new Promise(() => {}),
  });

  await assert.rejects(instance.getAccessToken(), (error) => {
    assert.ok(error instanceof AccessTokenError);
    assert.equal(error.code, 'timeout');
    assert.ok(!error.message.includes(ACCESS_TOKEN));
    return true;
  });
});

test('a late rejection after a timeout is handled, not unhandled', async () => {
  const pending = deferred();
  const instance = provider({ refreshTimeoutMs: 20, authorize: () => pending.promise });

  await assert.rejects(instance.getAccessToken(), (error) => error.code === 'timeout');
  pending.reject(new Error(`late ${ACCESS_TOKEN} {"error":"invalid_grant"}`));
  await new Promise((resolve) => setTimeout(resolve, 30));
});

test('sanitizes refresh errors and retries on the next request', async () => {
  let calls = 0;
  const instance = provider({
    authorize: async () => {
      calls += 1;
      if (calls === 1) {
        throw new Error(`invalid_grant: ${ACCESS_TOKEN} {"error":"invalid_grant"}`);
      }
      return { access_token: ACCESS_TOKEN, expiry_date: NOW + 3_600_000 };
    },
  });

  await assert.rejects(instance.getAccessToken(), (error) => {
    assert.ok(error instanceof AccessTokenError);
    assert.equal(error.code, 'refresh');
    assert.ok(!error.message.includes(ACCESS_TOKEN));
    assert.ok(!error.message.includes('invalid_grant'));
    assert.equal(error.cause, undefined);
    return true;
  });

  const recovered = await instance.getAccessToken();
  assert.equal(recovered.accessToken, ACCESS_TOKEN);
  assert.equal(calls, 2);
});

test('refuses a malformed token response without echoing it', async () => {
  for (const issued of [
    undefined,
    { access_token: 'short', expiry_date: NOW + 3_600_000 },
    { access_token: ACCESS_TOKEN },
    { access_token: ACCESS_TOKEN, expiry_date: NOW },
  ]) {
    const instance = provider({ authorize: async () => issued });
    await assert.rejects(instance.getAccessToken(), (error) => {
      assert.ok(error instanceof AccessTokenError);
      assert.equal(error.code, 'response');
      assert.ok(!error.message.includes(ACCESS_TOKEN));
      return true;
    });
  }
});

test('refuses unusable configuration with a fixed code', () => {
  const base = {
    clientEmail: CLIENT_EMAIL,
    privateKeyPem: 'pem',
    createClient: () => ({ authorize: async () => ({}) }),
  };
  for (const options of [
    { ...base, clientEmail: 'not an email' },
    { ...base, clientEmail: undefined },
    { ...base, privateKeyPem: '' },
    { ...base, privateKeyPem: undefined },
    { ...base, refreshTimeoutMs: 0 },
    { ...base, createClient: () => ({}) },
    { ...base, createClient: null },
  ]) {
    assert.throws(() => createFirebaseAccessTokenProvider(options), (error) => {
      assert.ok(error instanceof AccessTokenError);
      assert.equal(error.code, 'configuration');
      return true;
    });
  }
});

test('exposes the provider shape the FCM adapter accepts', async () => {
  const instance = provider({
    authorize: async () => ({ access_token: ACCESS_TOKEN, expiry_date: NOW + 3_600_000 }),
  });
  assert.equal(typeof instance.getAccessToken, 'function');
  assert.ok(Object.isFrozen(instance));
});

test('the FCM adapter reuses one provider token across sends', async () => {
  let now = NOW;
  let refreshes = 0;
  const accessTokenProvider = provider({
    now: () => now,
    authorize: async () => {
      refreshes += 1;
      return { access_token: ACCESS_TOKEN, expiry_date: now + 3_600_000 };
    },
  });
  const sent = [];
  const adapter = new FcmPushAdapter({
    projectId: PROJECT_ID,
    accessTokenProvider,
    now: () => now,
    transport: {
      async send(spec) {
        sent.push(spec);
        return {
          status: 200,
          headers: {},
          bodyText: JSON.stringify({ name: `projects/${PROJECT_ID}/messages/1` }),
        };
      },
    },
  });

  const request = {
    routingToken: `fcm-${'b'.repeat(40)}`,
    approvalRef: 'AbCdEfGhIjKlMnOpQrStUvWx',
    expiresAt: NOW + 600_000,
  };
  assert.equal((await adapter.send(request)).status, 'delivered');
  now += 30_000;
  assert.equal((await adapter.send(request)).status, 'delivered');

  assert.equal(refreshes, 1);
  assert.equal(sent.length, 2);
  assert.ok(sent.every((spec) => spec.accessToken === ACCESS_TOKEN));
});

test('invalidate drops only the matching cached token and forces a fresh authorize', async () => {
  let now = NOW;
  let refreshes = 0;
  const instance = provider({
    now: () => now,
    authorize: async () => {
      refreshes += 1;
      return { access_token: `${ACCESS_TOKEN}-${refreshes}`, expiry_date: now + 3_600_000 };
    },
  });

  const first = await instance.getAccessToken();
  assert.equal(refreshes, 1);

  // Invalidating a different token leaves the cached one intact.
  instance.invalidate('ya29.other-token');
  const stillCached = await instance.getAccessToken();
  assert.equal(stillCached.accessToken, first.accessToken);
  assert.equal(refreshes, 1);

  // Invalidating the matching token clears the cache so the next call refreshes.
  instance.invalidate(first.accessToken);
  const refreshed = await instance.getAccessToken();
  assert.notEqual(refreshed.accessToken, first.accessToken);
  assert.equal(refreshes, 2);
});

test('the FCM adapter invalidates a rejected OAuth token on 401/403 so retries refresh', async () => {
  let now = NOW;
  let refreshes = 0;
  const accessTokenProvider = provider({
    now: () => now,
    authorize: async () => {
      refreshes += 1;
      return { access_token: `${ACCESS_TOKEN}-${refreshes}`, expiry_date: now + 3_600_000 };
    },
  });
  let attempt = 0;
  const seenTokens = [];
  const adapter = new FcmPushAdapter({
    projectId: PROJECT_ID,
    accessTokenProvider,
    now: () => now,
    transport: {
      async send(spec) {
        attempt += 1;
        seenTokens.push(spec.accessToken);
        if (attempt === 1) {
          return { status: 401, headers: {}, bodyText: '{"error":{"status":"UNAUTHENTICATED"}}' };
        }
        return {
          status: 200,
          headers: {},
          bodyText: JSON.stringify({ name: `projects/${PROJECT_ID}/messages/2` }),
        };
      },
    },
  });

  const request = {
    routingToken: `fcm-${'b'.repeat(40)}`,
    approvalRef: 'AbCdEfGhIjKlMnOpQrStUvWx',
    expiresAt: NOW + 600_000,
  };
  assert.equal((await adapter.send(request)).status, 'provider_auth');
  assert.equal((await adapter.send(request)).status, 'delivered');
  assert.equal(refreshes, 2);
  assert.notEqual(seenTokens[0], seenTokens[1]);
});
