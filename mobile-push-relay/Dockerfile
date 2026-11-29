# Official Node.js 22 LTS image from Docker Hub's `library/node` repository.
# The digest is the multi-arch OCI index. On 2026-11-28 Docker Hub resolved
# tag 22.23.5-bookworm-slim to this digest and its linux/amd64 config reported
# NODE_VERSION=22.23.5, so linux/amd64 and linux/arm64 hosts both pull the
# image the tag names. Bump the tag and digest together.
ARG NODE_IMAGE=node:22.23.5-bookworm-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb

# Install only the locked production dependencies. This package has no build
# step, so --ignore-scripts is deliberate: a dependency's lifecycle script
# must not run during an image build.
FROM ${NODE_IMAGE} AS dependencies
ENV NODE_ENV=production
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --omit=dev --ignore-scripts --no-audit --no-fund

# The runtime is the same base image and contains no package-manager cache,
# no tests, no credential files and no store. The state directory is empty;
# the operator mounts it at run time.
FROM ${NODE_IMAGE} AS runtime
ENV NODE_ENV=production \
    OX_RELAY_STATE_DIR=/var/lib/ox-push-relay \
    OX_RELAY_HOST=0.0.0.0 \
    OX_RELAY_PORT=8080
WORKDIR /app

RUN groupadd --gid 10001 oxrelay \
 && useradd --uid 10001 --gid 10001 --no-create-home \
      --home-dir /nonexistent --shell /usr/sbin/nologin oxrelay \
 && install -d -m 0700 -o oxrelay -g oxrelay /var/lib/ox-push-relay \
 && install -d -m 0755 -o root -g root /etc/ox-push-relay

COPY --from=dependencies --chown=root:root /app/node_modules ./node_modules
COPY --chown=root:root package.json package-lock.json ./
COPY --chown=root:root src ./src

USER 10001:10001
EXPOSE 8080

# The image deliberately declares no VOLUME: an anonymous volume would hide a
# missing state mount. Without the explicit mount, --read-only makes startup
# fail with `config:state_dir_write` instead of silently losing state.
STOPSIGNAL SIGTERM

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 CMD ["node", "--input-type=module", "-e", "import net from 'node:net'; const socket = net.connect({ host: '127.0.0.1', port: Number(process.env.OX_RELAY_PORT) || 8080 }); socket.setTimeout(3000); socket.once('connect', () => { socket.destroy(); process.exit(0); }); socket.once('timeout', () => { socket.destroy(); process.exit(1); }); socket.once('error', () => process.exit(1));"]

# Clear the base image's docker-entrypoint.sh and start Node directly: Node is
# PID 1 and handles SIGTERM itself. Do not put a shell or a signal helper in
# front of it, or the relay's bounded drain will not run.
ENTRYPOINT []
CMD ["node", "src/start.js"]
