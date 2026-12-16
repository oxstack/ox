# OX relay gate

A Cloudflare Worker that tells the OX iroh relay which endpoint ids to admit.
`iroh-relay` asks it about every endpoint that connects, after checking that
the client owns the key. The source is public, so the gate relies on no secret
shipped in a client. An id is admitted in one of five ways.

- OX and OXE can explicitly enroll their own Iroh endpoint keys for 30 days,
  without a phone. This keeps routine use of Iroh's public relays separate from
  traffic that opts in to Helsinki. Enrollment is public to clients that make
  this request and prove they own the endpoint key.

- A phone proves with [Apple App Attest](https://developer.apple.com/documentation/devicecheck/validating-apps-that-connect-to-your-server)
  that it runs the signed OX app, then vouches for endpoint ids: its own and
  its hosts'. Those are admitted for 30 days.
- A host that opens a pairing signs a request with its endpoint key and is
  admitted for 15 minutes. That covers the first pairing, before any phone can
  vouch for the host. A device that redeems an invitation does the same for
  its own key, so it can reach a host that uses this relay.
- The relay's operator vouches with the operator token for endpoint ids: an
  OX host given the token (`ox host relay set`) vouches for its own key and
  for the keys of its paired devices and linked hosts. Those are admitted for
  30 days. This covers Desktop, Android and hosts, which App Attest does not.
- An endpoint admitted by a phone, the operator or such an endpoint vouches
  with its own key for the endpoints it works with: an OX host for its
  devices, the key it dials with and the worker hosts it links to. Those are
  admitted until the signer's own admission ends, so a chain such as
  iPhone → host → worker host lasts as long as the phone's vouch at its root
  and no longer. An endpoint admitted by a pairing alone cannot vouch.

```sh
node --test relay-gate/test/*.test.js
```

## What it does

Every route is a `POST`. Bodies and answers are JSON, except the relay hook.
A field that is not listed is refused. `endpointId` is 64 lowercase hex
characters, times are Unix milliseconds, and `keyId`, `attestation` and
`assertion` are padded base64 as Apple's API returns them.

### `/v1/admit`: the relay's question

`iroh-relay` sends `Authorization: Bearer <RELAY_HOOK_TOKEN>` and
`X-Iroh-Endpoint-Id: <endpointId>`. The answer is `200` with the text `true`
while the id has an admission, and `200` with the text `false` otherwise. The
relay admits only on `true`, so any failure of the gate denies. This route has
no rate limit.

The matching `iroh-relay` configuration:

```toml
access = { http = { url = "https://<gate host>/v1/admit", bearer_token = "<token>" } }
```

The token can instead be given to the relay in `IROH_RELAY_HTTP_BEARER_TOKEN`.

### `/v1/pairing`: a host admits itself

```json
{ "endpointId": "<hex>", "issuedAt": 1800000000000, "signature": "<base64url>" }
```

`signature` is the Ed25519 signature by the endpoint key over the UTF-8 bytes
of `ox-relay-gate/pairing/1\n<endpointId>\n<issuedAt>`. `issuedAt` may be five
minutes either side of the gate's clock. The id is admitted until 15 minutes
from now; a longer admission it already has is kept. The answer is
`{ "status": "admitted", "admittedUntil": <ms> }`.

### `/v1/enroll` for OX and OXE

```json
{ "app": "oxe", "endpointId": "<hex>", "issuedAt": 1800000000000, "signature": "<base64url>" }
```

Use `app` equal to `ox` or `oxe`. Sign the UTF-8 bytes
`ox-relay-gate/enroll/1\n<app>\n<endpointId>\n<issuedAt>` with the corresponding
Iroh endpoint key and encode the signature as unpadded base64url. The timestamp
may be five minutes either side of the gate's clock. The request admits only
the signing key, until 30 days from `issuedAt`. Retrying the same request
keeps the same expiry. An enrolled endpoint can use the existing endpoint
vouch route for peers. Standard clients that merely connect to the relay
still need a grant.

An OXE service should keep its endpoint key across restarts, call this route
before using Helsinki and renew before the grant expires. It needs no operator
token or native OX app. OX hosts configured to use Helsinki enroll when remote
access by host key is enabled. Updated OX apps redeeming a branded invitation
enroll when the host advertises the OX gate. Older clients and gates continue
to use the existing pairing route.

Deploy the relay gate from `main` using the manual **Relay gate** workflow
before testing production enrollment. The existing relay binary and hook
configuration already support this gate response.

### `/v1/operator/vouch`: the operator admits endpoint ids

```json
{ "endpointIds": ["<hex>", "..."] }
```

Sent with `Authorization: Bearer <OPERATOR_TOKEN>`, compared like the hook
token. `endpointIds` holds one to 64 distinct ids. Each is admitted until 30
days from now; a longer admission is kept. The answer is
`{ "status": "admitted", "admittedUntil": <ms> }`. Without the secret the
route answers `503 not_configured`.

### `/v1/endpoint/vouch`: an admitted endpoint vouches for others

```json
{ "endpointId": "<hex>", "issuedAt": 1800000000000, "endpointIds": ["<hex>", "..."], "signature": "<base64url>" }
```

`signature` is the Ed25519 signature by `endpointId`'s key over the UTF-8
bytes of `ox-relay-gate/endpoint-vouch/1\n<endpointId>\n<issuedAt>\n<endpointIds joined with ",">`.
`issuedAt` may be five minutes either side of the gate's clock, and
`endpointIds` holds one to 64 distinct ids. The signer must hold a live
admission from a phone's vouch, an operator vouch or an endpoint vouch; one
from a pairing alone does not count (`403 not_admitted`). Each id is then
admitted until the end of that admission: never later, and a longer
admission it already has is kept. The answer is
`{ "status": "admitted", "admittedUntil": <ms> }` with that end.

### `/v1/endpoint/status`: how long an endpoint is admitted

```json
{ "endpointId": "<hex>", "issuedAt": 1800000000000, "signature": "<base64url>" }
```

Signed like a pairing, over `ox-relay-gate/status/1\n<endpointId>\n<issuedAt>`,
so only the key's owner learns its admission. The answer is
`{ "status": "admitted", "admittedUntil": <ms>, "source": "<source>" }` or
`{ "status": "not_admitted", "admittedUntil": null }`. `source` is where the
admission that lasts longest came from: `phone`, `operator`, `endpoint` or
`pairing`. Self-enrollment is reported as `endpoint` with an additional
`"enrolled": true` field. An OX host asks this to decide whether to use the relay and
whether it may vouch.

### `/v1/attest/challenge`

Takes no body and answers `{ "challenge": "<32 random bytes, base64url>" }`.
A challenge is good for five minutes and for one registration or one vouch.

### `/v1/attest/register`: a phone registers its App Attest key

```json
{ "platform": "ios", "keyId": "<base64>", "attestation": "<base64>", "challenge": "<base64url>" }
```

The app calls `attestKey` with `clientDataHash` set to the SHA-256 of the 32
decoded challenge bytes. The gate follows Apple's steps: the certificate chain
leads to the Apple App Attestation Root CA and is within its dates, the
credential certificate carries the nonce, the key id is the hash of the
attested key, the app id is one of `APPLE_APP_IDS`, the counter is zero, the
key is a production key, and the credential id is the key id. The answer is
`{ "status": "registered" }`.

### `/v1/vouch`: a registered phone admits endpoint ids

```json
{
  "platform": "ios",
  "keyId": "<base64>",
  "assertion": "<base64>",
  "challenge": "<base64url>",
  "endpointIds": ["<hex>", "..."]
}
```

`endpointIds` holds one to eight distinct ids. The app calls
`generateAssertion` with `clientDataHash` set to the SHA-256 of the UTF-8 bytes
of `ox-relay-gate/vouch/1\n<challenge>\n<endpointIds joined with ",">`. The
gate checks the signature with the registered key, the app id, that the
counter is higher than the last one, and that the challenge is unused. Each id
is then admitted until 30 days from now. The answer is
`{ "status": "admitted", "admittedUntil": <ms> }`.

### Answers

| Answer | Meaning |
| --- | --- |
| `200 admitted`, `registered` | Done. |
| `400 invalid_request` | The request is not the shape above. |
| `401 unauthorized` | The hook or operator token is missing or wrong, or a pairing, endpoint vouch or status signature does not verify. |
| `403 attestation_rejected`, `assertion_rejected` | Apple's checks failed. `reason` names the check. |
| `403 not_admitted` | The signer of an endpoint vouch holds no admission from a phone, the operator or an endpoint vouch. |
| `404 not_found`, `405 method_not_allowed` | Another path or method. |
| `409 unknown_key` | The key id is not registered; register again. |
| `422 expired` | The pairing, endpoint vouch or status time is too far from now, or the challenge is unknown, used or older than five minutes. |
| `429 rate_limited` | Too many requests from this address, pairings for this id, or vouches from this key or endpoint. |
| `501 not_supported` | `"platform": "android"`. Play Integrity comes later. |
| `503 busy` | 200 hosts are already admitted by a pairing alone; a place frees within 15 minutes. |
| `503 not_configured`, `unavailable` | Nothing was changed; a later request may succeed. |

`reason` is one fixed word: `format`, `chain`, `validity`, `nonce`, `key_id`,
`app_id`, `counter`, `environment`, `credential_id` or `signature`. No answer
repeats text from the request.

## What it holds

One SQLite-backed Durable Object holds all of it, so an admission is visible
to the relay's next question from any location:

- Admitted endpoint ids, each with the time its admission ends and, per
  source (`phone`, `operator`, `endpoint`, `pairing`), the time that source's
  admission ends. A gate from before endpoint vouches stored only the end; it
  is read as a pairing when the id holds a pairing place that lasts as long,
  and as a phone's vouch otherwise, so nothing needs migrating.
- The times of each endpoint's endpoint vouches in the last day.
- Attested key ids, each with its public key, its counter, the times of its
  vouches in the last day and the time it was last used. A key unused for 180
  days is forgotten.
- Challenges, for five minutes.
- The times of each endpoint id's pairing admissions in the last day.
- Which endpoint ids are admitted by a pairing alone right now.

An expired entry never counts, and an alarm deletes expired entries every 15
minutes while anything is stored. The hook token and the operator token are Worker secrets. The gate
stores no address and writes no log; Cloudflare's rate limiter counts requests
per address. It stores whether a phone, the operator, an endpoint or a pairing admitted an id, but not which key or which endpoint vouched for it, and it does not
keep Apple's attestation receipt.

## Limits

- Five pairing admissions per endpoint id in any 24 hours.
- 200 hosts admitted by a pairing alone at one time. Anyone can make a key
  and sign with it, so this bounds what the relay carries for keys no phone
  has vouched for. When it is full a new host gets `503 busy`.
- Five pairing requests a minute per address, through a second rate limit
  binding.
- 30 vouches per attested key in any 24 hours, of up to eight ids each.
- Up to 64 ids per operator vouch. Operator vouches have no daily count: the
  token is the operator's.
- 50 endpoint vouches per signing endpoint in any 24 hours, of up to 64 ids
  each. A refused one does not count.
- 60 requests a minute per address on every route but the hook, through a
  Workers rate limit binding. Cloudflare counts that per location and loosely.
  The firm limit is a rate limiting rule on the hostname, as for the
  [push worker](../mobile-push-worker/README.md#rate-limit). Exclude
  `/v1/admit` from that rule: all its requests come from the relay.
- A request body of at most 16 kB.

## Deploying

Deploy from `main` with **Run workflow** on the Relay gate workflow, which runs
`deploy.sh` in the `push-relay` environment; nothing deploys it on a push.
`deploy.sh` uploads `src/worker.js` with the
Cloudflare API, declares the Durable Object binding `GATE` and, on the first
upload, the migration that creates the SQLite-backed class `RelayGate`. It then
asks the deployed gate for a challenge and requires the hook to answer `false`
for an id of zeros and `401` without the token, and the operator route to
answer `401` without its token. It needs `curl` and `jq`.

```sh
RELAY_HOOK_TOKEN="$(openssl rand -base64 32)" \
OPERATOR_TOKEN="$(openssl rand -base64 32)" \
CLOUDFLARE_API_TOKEN=... CLOUDFLARE_ACCOUNT_ID=... \
APPLE_APP_IDS=TEAMID1234.dev.ox.mobile \
relay-gate/deploy.sh
```

| Name | Kind | Value |
| --- | --- | --- |
| `CLOUDFLARE_API_TOKEN` | secret | Workers Scripts Write, and Workers Routes Write on the zone when a hostname is set |
| `CLOUDFLARE_ACCOUNT_ID` | variable | The Cloudflare account id |
| `RELAY_HOOK_TOKEN` | secret | The bearer token the relay sends to `/v1/admit` |
| `OPERATOR_TOKEN` | secret, `OX_RELAY_OPERATOR_TOKEN` in the workflow | The bearer token OX hosts send to `/v1/operator/vouch`; give the same value to `ox host relay set` |
| `APPLE_APP_IDS` | variable | The allowed app ids, `TEAMID.bundle.id`, comma separated, at most eight |
| `ALLOW_DEVELOPMENT_ATTEST` | variable, optional | `true` also accepts keys from App Attest's development environment. Leave it unset in production. |
| `OX_RELAY_GATE_HOSTNAME`, `CLOUDFLARE_ZONE_ID` | variables, optional | Serve on this hostname in this zone and turn the `workers.dev` address off. Without both, the gate is served on its `workers.dev` address. |
| `OX_RELAY_GATE_ZONE_ID` | variable, optional | The zone of `OX_RELAY_GATE_HOSTNAME` when it differs from `CLOUDFLARE_ZONE_ID`, which the push worker in the same environment uses. |
| `OX_RELAY_GATE_NAME` | variable, optional | The Worker's name. The default is `ox-relay-gate`. |

The workflow `relay-gate.yml` runs the tests and checks the script's syntax on every change, and deploys only when run by hand on `main`.
It deploys nothing.

## What is verified

The tests run attestation and assertion checks for real against a certificate
chain they generate, and run the attestation check against the sample in
Apple's [attestation object validation guide](https://developer.apple.com/documentation/devicecheck/attestation-object-validation-guide)
with the embedded Apple root.

Not verified:

- No attestation or assertion from an OX build on a real device has been
  checked. Apple publishes no sample assertion, so that path has only run
  against assertions the tests sign themselves.
- The Worker has not been deployed. `deploy.sh`, the Durable Object binding,
  its migration and the alarm have not run on Cloudflare. The tests use an
  in-memory stand-in for the object's storage.
- The gate has not answered a running `iroh-relay`.

Not checked by the gate:

- Apple's guide now also lists the `apple_validation_category_01` and
  `apple_bundle_version_01` values in the authenticator data's extensions.
  The gate does not read them.
- Certificate revocation, and Apple's receipt and fraud metric.
