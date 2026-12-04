#!/bin/sh
# Run npm for CI's stock-client installs and version lookups.
#
# registry.npmjs.org timed out for about two hours on 2026-12-03 and failed
# four merge candidates that had nothing to do with it. Each failure also
# rebuilt every candidate behind it. When the job restored the downloads main
# saved today or yesterday (.github/actions/stock-client-downloads), npm
# answers from them and asks the registry when downloads are missing or the
# cache cannot resolve an install. A cached `latest` may lag by up to two
# days. Without restored downloads this is plain npm.
set -eu
if [ "${OX_NPM_OFFLINE_FIRST:-}" != 1 ]; then
    exec npm "$@"
fi
if [ "${1:-}" != install ]; then
    exec npm --prefer-offline "$@"
fi

# A resolved version can be newer than the package metadata in the cache.
errors=$(mktemp)
trap 'rm -- "$errors"' EXIT
status=0
npm --prefer-offline "$@" 2>"$errors" || status=$?
if [ "$status" -eq 0 ] || ! grep -Eq '^npm (error|ERR!) code ETARGET[[:space:]]*$' "$errors"; then
    cat "$errors" >&2
    exit "$status"
fi

echo 'npm returned ETARGET while using cached metadata. Refreshing from the registry once.' >&2
# Some callers supply their own --prefer-offline, so turn it off after the
# original arguments. npm still reuses downloaded packages on this attempt.
npm --prefer-online "$@" --prefer-offline=false
