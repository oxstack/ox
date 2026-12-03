#!/bin/sh
# Run npm for CI's stock-client installs and version lookups.
#
# registry.npmjs.org timed out for about two hours on 2026-12-03 and failed
# four merge candidates that had nothing to do with it. Each failure also
# rebuilt every candidate behind it. When the job restored the downloads main
# saved today or yesterday (.github/actions/stock-client-downloads), npm
# answers from them and asks the registry only for what they lack. `latest`
# then means the newest release as of that save, never one older than two
# days. Without restored downloads this is plain npm.
set -eu
if [ "${OX_NPM_OFFLINE_FIRST:-}" = 1 ]; then
    set -- --prefer-offline "$@"
fi
exec npm "$@"
