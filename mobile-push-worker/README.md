# OX Mobile push worker

A stateless Cloudflare Worker that sends approval, question and session alerts through APNs. It is the
hosted counterpart of the self-operated [`mobile-push-relay`](../mobile-push-relay):
that one keeps registrations in SQLite and gives each host a credential; this
one keeps nothing about a host or a phone.

```sh
node --test mobile-push-worker/test/*.test.js
```

## What it does

`POST /v2/push` with

```json
{
  "provider": "apns",
  "routingToken": "<hex APNs device token>",
  "eventRef": "<opaque reference, 16-128 base64url characters>",
  "expiresAt": 1800000000000,
  "pairingHint": "<optional, 43 base64url characters>",
  "kind": "<optional: approval, question, finished, goal_reached or failed>",
  "approvalActions": "<optional boolean: approval only>"
}
```

sends that kind's fixed alert to the device; without `kind` it is “OX needs
your approval”. An approval or a question carries the reference as data so a
tap can look the request up; the other kinds only open the app. The hint is
data on all of them. Any other field is refused, so no caller text
reaches a lock screen. Every alert plays the default sound. `expiresAt` is
Unix milliseconds, at most ten minutes ahead. The host sends nine, so a clock
that runs fast is not refused.

`approvalActions: true` is accepted only for an approval (with `kind` omitted
or `"approval"`) whose `eventRef` is a canonical 43-character approval
reference and whose `pairingHint` is the canonical hint above. It adds one
fixed `aps.category` of `OX_APPROVAL_ACTIONS`; the alert copy and reference
fields stay exactly as they are. Absent or `false` sends the payload
unchanged, and no custom category or content is a field. The host requests
this category only for an eligible approval when the paired iPhone has opted
in to notification actions. The phone sends any decision to the paired host.

| Answer | Meaning |
| --- | --- |
| `200 delivered` | Apple accepted the alert. |
| `400 invalid_request` | The body is not the shape above. |
| `410 invalid_token` | Apple no longer knows the device token; drop it. |
| `422 expired` | `expiresAt` has passed. |
| `429 rate_limited` | Too many requests from this address. |
| `502 provider_rejected` | Apple refused the request for another reason. |
| `503 provider_auth`, `transient`, `not_configured` | Nothing was delivered; a later alert may be. |

A `reason` is added only from a fixed list of provider words.

## What it holds

- The APNs key, key id and team id, as Worker secrets.
- One KV entry: the current APNs provider token. Apple refuses a key whose
  token is renewed more often than every 20 minutes, and Worker isolates share
  no memory.

It holds no device token, no host identity and no delivery record, and writes
no log. The routing token is the capability: whoever holds a phone's token can
send that phone the fixed alert. The paired host holds it; the worker sees it
for the length of one request.

## Deploying

`deploy.sh` uploads `src/worker.js` with the Cloudflare API, then sends an
alert to a device token of zeros and requires Apple's `BadDeviceToken`. The
workflow `mobile-push-worker.yml` runs it in the `push-relay` environment on a
push to `main` that changes this directory.

| Name in `push-relay` | Kind | Value |
| --- | --- | --- |
| `CLOUDFLARE_API_TOKEN` | secret | Workers Scripts Write, Workers KV Storage Write, and Workers Routes Write on the zone |
| `CLOUDFLARE_ACCOUNT_ID` | variable | The Cloudflare account id |
| `APNS_KEY_P8`, `APNS_KEY_ID`, `APNS_TEAM_ID` | secrets | An APNs key for the app's bundle id, production environment |
| `OX_PUSH_HOSTNAME`, `CLOUDFLARE_ZONE_ID` | variables, optional | Serve on this hostname in this zone and turn the `workers.dev` address off. Without both, the worker is served on its `workers.dev` address. |

## Rate limit

The worker asks a Workers rate limit binding (60 a minute per address) before
it reads a request. Cloudflare counts that per location and loosely: 200
requests in a minute from one address were all accepted in a test, so it is
not the limit to rely on. The firm limit is a rate limiting rule on the
hostname in the zone's security settings, which Cloudflare applies before the
worker runs. That is why the `workers.dev` address is off once a hostname is
set.
