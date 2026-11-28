# OX Mobile push relay

The approval relay sends a fixed alert to an enrolled phone. The first
transport sends iPhone alerts to APNs. Node 22 or newer runs the local tests.

```sh
node --test mobile-push-relay/test/*.test.js
```

## APNs transport

```js
import { ApnsPushAdapter, createApnsHttp2Transport } from './src/index.js';

const transport = createApnsHttp2Transport();
const apns = new ApnsPushAdapter({
  key: apnsPrivateKeyPem,
  keyId: apnsKeyId,
  teamId: appleTeamId,
  topic: 'dev.ox.mobile',
  transport,
});

await apns.send({ routingToken, approvalRef, expiresAt });
transport.close();
```

An alert carries the fixed text “OX needs your approval” and an opaque
approval reference. The timeout is bounded by the event expiry. The transport
reuses an HTTP/2 connection to Apple and uses an ES256 provider token.
Send results distinguish provider acceptance, invalid device registrations,
credential failures and transient errors.

The relay service still needs durable enrollment and event storage,
deduplication, expiry-aware retries and rate limits. The deployment pilot
needs a dedicated APNs key, an app enabled for push, and a TestFlight
provisioning profile with the production APNs entitlement. Local tests use
throwaway credentials and exercise the wire format without calling Apple.

- [Native approval notifications plan](https://github.com/oxstack/ox/issues/95)
- [Apple APNs token authentication](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns)
