# Running the relay

`npm start` runs `src/start.js`: it reads the trusted configuration, opens the
SQLite store, creates only the provider adapters that are configured, binds the
listener, and runs one dispatch loop until `SIGTERM` or `SIGINT`.

## Install

Node 22.13 or newer, then from this directory:

```sh
npm ci --ignore-scripts
```

`google-auth-library` is a runtime dependency pinned in `package-lock.json`.
Nothing is installed globally and no credential is discovered from a home
directory, a metadata server, `GOOGLE_APPLICATION_CREDENTIALS` or any other
convention.

## Mounted files and environment

Every secret is a file at an **absolute path**. Secret values are never read
from an environment variable. Paths are validated before anything is opened:
each file must be a regular, non-empty file under the size cap, and the service
account JSON and APNs key must parse and match the expected type.

| Variable | Required | Meaning |
| --- | --- | --- |
| `OX_RELAY_STATE_DIR` | yes | Existing directory for `relay.sqlite`, mode `0700`, writable by the relay user. The store creates the WAL and SHM files beside it. |
| `OX_RELAY_HOSTS_FILE` | yes | JSON array of the OX hosts allowed to call the API. |
| `OX_RELAY_HOST` | no | Listen address, an IP literal or `localhost`. Default `127.0.0.1`. |
| `OX_RELAY_PORT` | no | Listen port, `0`–`65535`. Default `0` (ephemeral). |
| `OX_RELAY_APNS_KEY_FILE` | APNs | APNs `.p8` private key, PKCS#8 P-256. |
| `OX_RELAY_APNS_KEY_ID` | APNs | 10-character APNs key id. |
| `OX_RELAY_APNS_TEAM_ID` | APNs | 10-character Apple team id. |
| `OX_RELAY_APNS_TOPIC` | APNs | App bundle id, for example `dev.ox.mobile`. |
| `OX_RELAY_FCM_SERVICE_ACCOUNT_FILE` | FCM | One dedicated Firebase service account JSON. |
| `OX_RELAY_FCM_PROJECT_ID` | FCM | Firebase project id; must equal the JSON's `project_id`. |
| `OX_RELAY_SHUTDOWN_TIMEOUT_MS` | no | Bound on `stop()`, `1000`–`120000`. Default `15000`. |
| `OX_RELAY_ACCESS_TOKEN_TIMEOUT_MS` | no | Bound on one FCM token refresh, `1000`–`30000`. Default `10000`. |

The APNs four and the FCM two are each all-or-nothing, and at least one pair is
required. A relay with only APNs creates no Google client; one with only FCM
creates no APNs transport. There are no default live credentials.

### Host credential list

```json
[
  { "hostId": "host-…", "credentials": ["<43-character base64url>"] }
]
```

Mint one credential per host with the helper below and deliver it to that host
out of band. A credential listed under two hosts, an unknown field or a
malformed value fails startup.

```sh
node --input-type=module \
  -e "import { generateHostCredential } from './src/http/host-auth.js'; console.log(generateHostCredential())"
```

### Firebase service account

Use a dedicated service account for this relay, with the Firebase Cloud
Messaging API enabled and permission to send to the project. The JSON must have
`"type": "service_account"`, a `project_id` equal to `OX_RELAY_FCM_PROJECT_ID`,
a `client_email` of the form `name@<project_id>.iam.gserviceaccount.com`, and
an RSA private key of at least 2048 bits. Its `token_uri`, if present, must be
exactly `https://oauth2.googleapis.com/token`; `auth_uri` and
`universe_domain` are checked against Google's standard values when present.
The relay requests only
`https://www.googleapis.com/auth/firebase.messaging` and reuses a cached access
token until it is within a minute of expiry.
The Android pilot registers with Firebase Installation IDs. The process sends
those IDs in the HTTP v1 `fid` field.

## Start

```sh
install -d -m 0700 /var/lib/ox-push-relay

OX_RELAY_STATE_DIR=/var/lib/ox-push-relay \
OX_RELAY_HOSTS_FILE=/etc/ox-push-relay/hosts.json \
OX_RELAY_PORT=8080 \
OX_RELAY_APNS_KEY_FILE=/etc/ox-push-relay/apns.p8 \
OX_RELAY_APNS_KEY_ID=ABCDE12345 \
OX_RELAY_APNS_TEAM_ID=FGHIJ67890 \
OX_RELAY_APNS_TOPIC=dev.ox.mobile \
OX_RELAY_FCM_SERVICE_ACCOUNT_FILE=/etc/ox-push-relay/firebase.json \
OX_RELAY_FCM_PROJECT_ID=ox-mobile \
npm start
```

Stdout carries only fixed lines:

```text
ox-push-relay: listening on 127.0.0.1:8080
ox-push-relay: stopped
```

No token, credential, JSON, provider error body, private key or file path is
printed. A startup failure prints one fixed code and exits `1`, for example
`ox-push-relay: startup failed (config:state_dir_mode)`.

## Stop

`SIGTERM` or `SIGINT` stops the relay through the service lifecycle:

1. The listener closes and idle connections are closed.
2. The dispatch loop finishes the batch it already started and starts no new
   one, bounded by `OX_RELAY_SHUTDOWN_TIMEOUT_MS`.
3. The provider transports close, then the SQLite store closes.

If the loop or a blocked adapter outlives the bound, the process prints
`ox-push-relay: shutdown timed out; leaving the store open`, exits `1`, and
leaves the store untouched. The delivery stays leased; at-least-once delivery
means the next worker may send that approval again.

## Network

The listener writes plain HTTP. Terminate TLS at an ingress in front of the
relay, keep it reachable only by the OX hosts it serves, and do not log request
headers or bodies: a host credential travels in `Authorization` and a provider
routing token travels in a request body. FCM uses the fixed
`https://fcm.googleapis.com` endpoint; APNs uses `api.push.apple.com`. Both
refuse redirects, and every request is bounded by a 10-second timeout.

## Not in this slice

The container packaging is in [Dockerfile](Dockerfile) and
[CONTAINER.md](CONTAINER.md): a non-root image with mounted state and
credential files, and no TLS or credential discovery of its own. There is no
registry publishing or other deployment automation, and no provider send in
local tests. Tests generate throwaway files, use ephemeral loopback ports and
injected mocks.
