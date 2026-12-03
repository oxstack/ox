# Running the relay in a container

This is the self-operated single-container slice: one relay process, one
SQLite file on a private bind mount, and provider credentials mounted as
read-only files. It adds no server behavior. The entry point is still
`node src/start.js`, so the environment, startup codes, shutdown drain and
at-least-once delivery semantics are the ones in [RUNNING.md](RUNNING.md).

The image has no credentials, no state and no tests. [`.dockerignore`](.dockerignore)
is an allowlist: only `package.json`, `package-lock.json` and `src/` enter the
build context. The dependencies are the locked production set, installed with
`npm ci --omit=dev --ignore-scripts`; a dependency lifecycle script never runs
during a build.

## Image

[`Dockerfile`](Dockerfile) uses the official Node.js 22 LTS image
`node:22.23.5-bookworm-slim` pinned by the digest of its multi-arch OCI index.
The digest was read from Docker Hub's official metadata and the resolved
`linux/amd64` config reported `NODE_VERSION=22.23.5`. The image runs as uid/gid
`10001` (the `oxrelay` user), listens on `0.0.0.0:8080`, and has a TCP
healthcheck against its own listener. The base image's `docker-entrypoint.sh`
is cleared, so Node is PID 1 and receives `SIGTERM` directly.

Build from this directory:

```sh
docker build --tag ox-mobile-push-relay:local .
```

The build needs the npm registry for the locked packages. It needs no secrets.
The pull request workflow builds this image on `ubuntu-24.04`, then runs a
throwaway container to check that the runtime uid is not `0` and that Node is
22. It loads no secrets and pushes to no registry.

## Host layout

Create one state directory and one credentials directory, both owned by the
container uid/gid and not readable by anyone else. The store creates
`relay.sqlite`, `relay.sqlite-wal` and `relay.sqlite-shm` beside the state
path; it never creates the directory.

Run these as root on the Docker host; the relay process itself never runs as
root:

```sh
install -d -m 0700 -o 10001 -g 10001 /srv/ox-push-relay/state
install -d -m 0700 -o 10001 -g 10001 /srv/ox-push-relay/secrets

install -m 0400 -o 10001 -g 10001 hosts.json    /srv/ox-push-relay/secrets/hosts.json
install -m 0400 -o 10001 -g 10001 apns.p8       /srv/ox-push-relay/secrets/apns.p8
install -m 0400 -o 10001 -g 10001 firebase.json /srv/ox-push-relay/secrets/firebase.json
```

Adjust the last two lines to the provider pairs you configured. At least one
pair is required: APNs needs all four APNs values, FCM needs both FCM values.
Leave every value of an unused provider unset; the startup validates each pair
all-or-nothing. Keep only the credential files the relay uses in this
directory; the whole directory is mounted read-only into the container.

The state mode is checked, not repaired. A directory with group or other bits,
such as `0750`, fails startup with `ox-push-relay: startup failed
(config:state_dir_mode)`. A read-only state mount fails with
`config:state_dir_write`. The credential files only need to be readable by uid
`10001`; `0400` owner `10001` is the intended setting. Do not make them
world-readable.

With a rootless engine, container uid `10001` is mapped to a subordinate host
uid. Use the engine's mapping for the owner instead (`podman unshare chown` for
Podman, the `subuid`/`subgid` mapping for rootless Docker); the `0700` and
`0400` modes stay the same.

## Non-secret configuration

The provider ids, team id, topic and paths are not secrets, but they still do
not belong in the image. For the direct `docker run` example, put them in
`/srv/ox-push-relay/relay.env`, mode `0600`. Compose reads the same keys from
`.env` beside `compose.yaml`:

```sh
OX_RELAY_HOSTS_FILE=/run/secrets/hosts.json

# APNs: set all four or none.
OX_RELAY_APNS_KEY_FILE=/run/secrets/apns.p8
OX_RELAY_APNS_KEY_ID=ABCDE12345
OX_RELAY_APNS_TEAM_ID=FGHIJ67890
OX_RELAY_APNS_TOPIC=dev.ox.mobile

# FCM: set both or none.
OX_RELAY_FCM_SERVICE_ACCOUNT_FILE=/run/secrets/firebase.json
OX_RELAY_FCM_PROJECT_ID=ox-mobile
```

Never put a private key, service-account JSON, host credential or provider
token in this file, in an environment variable or in a compose file. The
relay reads each secret from the absolute file path you name and refuses to
start otherwise.

## Hardened run

The image runs without root. The extra flags below remove the capabilities the
relay does not use, make the image read-only and give it exactly one writable
bind mount plus a small `/tmp`.

```sh
docker run -d --name ox-push-relay \
  --restart unless-stopped \
  --user 10001:10001 \
  --read-only \
  --tmpfs /tmp:rw,noexec,nosuid,size=16m \
  --cap-drop ALL \
  --security-opt no-new-privileges:true \
  --pids-limit 256 \
  --stop-timeout 25 \
  -p 127.0.0.1:8080:8080 \
  -v /srv/ox-push-relay/state:/var/lib/ox-push-relay \
  -v /srv/ox-push-relay/secrets:/run/secrets:ro \
  --env-file /srv/ox-push-relay/relay.env \
  ox-mobile-push-relay:local
```

`--stop-timeout 25` is the Docker grace period before `SIGKILL`. It must be
longer than `OX_RELAY_SHUTDOWN_TIMEOUT_MS` (default `15000`, maximum
`120000`). If you raise that setting, raise the grace period too. The relay
stops the listener, finishes the batch it started, and only then closes the
providers and SQLite. If the batch outlives the bound, it exits `1` and leaves
the store open; the delivery stays leased and may be sent again, matching the
at-least-once rule.

The port publish is deliberately loopback-only. Do not publish `8080` on a
public interface; the relay writes plain HTTP and the host credential travels
in `Authorization`.

### Compose

[`compose.yaml`](compose.yaml) is the same run with `read_only`, `cap_drop:
ALL`, `no-new-privileges`, a 25-second stop grace period and the two bind
mounts. It reads provider values from `.env` beside the file:

```sh
cd mobile-push-relay
touch .env && chmod 0600 .env
docker compose build
docker compose up -d
```

The Compose example uses `${OX_RELAY_STATE_DIR:-./state}` and
`${OX_RELAY_CREDENTIALS_DIR:-./secrets}`. Those defaults are relative to
`compose.yaml`, not the `/srv/ox-push-relay` paths above, and both must already
exist with the modes described earlier; `create_host_path: false` makes
Compose fail rather than create a root-owned directory. For the `/srv` layout,
set both paths in the `0600` `.env` file along with the non-secret provider
values, for example:

```sh
OX_RELAY_STATE_DIR=/srv/ox-push-relay/state
OX_RELAY_CREDENTIALS_DIR=/srv/ox-push-relay/secrets

OX_RELAY_APNS_KEY_FILE=/run/secrets/apns.p8
OX_RELAY_APNS_KEY_ID=ABCDE12345
OX_RELAY_APNS_TEAM_ID=FGHIJ67890
OX_RELAY_APNS_TOPIC=dev.ox.mobile
OX_RELAY_FCM_SERVICE_ACCOUNT_FILE=/run/secrets/firebase.json
OX_RELAY_FCM_PROJECT_ID=ox-mobile
```

Never run two relays against the same state directory. The SQLite file is the
single-writer pilot store, not a shared or clustered volume.

## TLS ingress

Terminate TLS in front of the relay and keep the listener reachable only by the
OX hosts it serves. The relay adds no TLS and no request logging. Do not
enable access logs that record headers or bodies at the proxy: the host
credential is in `Authorization` and the provider routing token is in a
request body.

Caddy, with automatic certificates and access logging left at its default
(disabled). The site-level `timeouts` directive accepts only idle controls, so
the read and write bounds belong in the global server block:

```caddyfile
{
    servers :443 {
        timeouts {
            read_header 5s
            read_body 10s
            write 15s
            idle 30s
        }
    }
}

push-relay.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

nginx:

```nginx
server {
    listen 443 ssl;
    http2 on;
    server_name push-relay.example.com;
    server_tokens off;

    ssl_certificate     /etc/letsencrypt/live/push-relay.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/push-relay.example.com/privkey.pem;
    ssl_protocols TLSv1.2 TLSv1.3;

    # The relay's default body bound is 8 KiB.
    client_max_body_size 8k;
    client_header_timeout 5s;
    client_body_timeout 10s;
    access_log off;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_connect_timeout 5s;
        proxy_read_timeout 15s;
        proxy_send_timeout 15s;
    }
}
```

Restrict the ingress to the private network or tailnet that carries the OX
hosts. The relay authenticates hosts, but the TLS endpoint should not be a
public service discovery point.

## Upgrade and backup

### Upgrade

1. Back up the state directory (below) before changing the image.
2. Stop the relay and wait for the process to exit before replacing the image.
   A timed-out shutdown can leave the matching WAL beside the database:

   ```sh
   docker compose stop relay
   ```

3. Build or pull the new image, then start it:

   ```sh
   docker compose build
   docker compose up -d
   ```

This image uses SQLite schema version 4. On first startup, it creates a new
version-4 database or migrates a version-1, version-2 or version-3 database in
one transaction. A database with an unsupported version causes
`ox-push-relay: startup failed (store:schema)`.

To roll back to an image that accepts only an older schema, stop the new image
and restore the pre-upgrade backup using the steps below before starting the
old image. Keep one relay process per state directory during upgrades and
rollbacks.

### Backup and restore

The database holds provider routing tokens; treat every copy as a credential.
Keep backups owned by uid `10001` with mode `0600`, encrypted at rest, and out
of shared storage. A cold backup is the simplest safe procedure:

```sh
docker compose stop relay
backup=/srv/ox-push-relay/backups/relay-$(date +%Y%m%dT%H%M%SZ)
install -d -m 0700 -o 10001 -g 10001 "$backup"
cp -a /srv/ox-push-relay/state/. "$backup"/
docker compose start relay
```

Wait for the container to stop before copying anything. If shutdown timed
out, committed writes can still be in `relay.sqlite-wal`. Keep that file
with the database from the same backup. Copying while the process is running
can capture mismatched files.

To restore, stop the relay and stage a fresh directory owned by uid and gid
`10001` with mode `0700`. Install the backup's `relay.sqlite` and, if it
exists, the matching `relay.sqlite-wal` there with mode `0600` and ownership
`10001:10001`. SQLite recreates `relay.sqlite-shm`. Move the old state
directory aside, put the staged directory at the configured state path, then
recreate the relay container so it mounts the restored directory.

Before starting delivery, account for revocations made since the backup. If
you cannot establish that revoked registrations are absent, start with an
empty state directory and re-enroll devices. See the
[retention rules](README.md#retention) for delivery and registration expiry.

### Health

The image healthcheck only proves the process accepts TCP on `127.0.0.1:8080`.
It does not prove provider reachability, a valid APNs key or a valid FCM
service account. Before accepting registrations, check outbound TLS to
`api.push.apple.com:443`, `fcm.googleapis.com:443` and
`oauth2.googleapis.com:443` from this container's network, then send a test
alert to an opted-in build.

## Not in this slice

There is no registry publishing, no Kubernetes manifest, no certificate
automation inside the image and no credential discovery. The relay still
writes plain HTTP; TLS, authentication of the transport and firewall policy
belong to the ingress. The image contains only the application and its locked
production dependencies.
