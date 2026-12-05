#!/usr/bin/env bash
# Linux mobile acceptance uses Chromium and its matching chromedriver; the Rust tests run on macOS too.
# Usage: check.sh [all|native]
#   native (and all, the default) runs the Rust host tests and the signed
#   native client integration over the host key.
set -euo pipefail
mode=${1:-all}
case "$mode" in
    all|native) ;;
    *)
        echo "usage: $0 [all|native]" >&2
        exit 2
        ;;
esac
root=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$root"
profile=${OX_TEST_CARGO_PROFILE:-dev}
if [[ "$profile" == dev ]]; then profile=debug; fi

harness=$(app/ci/test-bin.sh ox_host_web --profile "${OX_TEST_CARGO_PROFILE:-dev}" -p ox-host-web --features server,client --lib)
# The unit tests, in the package directory, where cargo test runs them.
(cd app/ox-host-web && "$harness")
# The native client integration uses the CLI and the host.
export OX_TEST_SETTINGS_OX="${OX_TEST_OX_BIN:-$root/app/target/$profile/ox}"
if [[ ! -x "$OX_TEST_SETTINGS_OX" ]]; then
    cargo build --locked --manifest-path Cargo.toml --bin ox --profile "${OX_TEST_CARGO_PROFILE:-dev}"
    export OX_TEST_SETTINGS_OX="$root/target/$profile/ox"
fi
host="${OX_TEST_HOST_BIN:-$root/app/target/$profile/ox-host}"
if [[ -z "${OX_TEST_HOST_BIN:-}" ]]; then
    cargo build --locked --manifest-path app/Cargo.toml --profile "${OX_TEST_CARGO_PROFILE:-dev}" -p ox-host
fi
# The native Linux key-copy fixture uses the real host test binary with
# disposable peer transport enabled.
linux_native=false
if [[ "$(uname -s)" == Linux ]]; then
    linux_native=true
fi
if $linux_native; then
    OX_TEST_PARENT_HARNESS=$(app/ci/test-bin.sh ox-host --profile "${OX_TEST_CARGO_PROFILE:-dev}" -p ox-host --bin ox-host)
    export OX_TEST_PARENT_HARNESS
fi
set -- "$host" "$OX_TEST_SETTINGS_OX" "$harness"
if $linux_native; then
    set -- "$@" --key-copy-host "$OX_TEST_PARENT_HARNESS"
fi
if [[ -n "${CODEOX_TEST_CODEX_BIN:-}" && -n "${OX_TEST_CLAUDE_BIN:-}" ]]; then
    set -- "$@" --stock "$CODEOX_TEST_CODEX_BIN" "$OX_TEST_CLAUDE_BIN"
fi
python3 app/ox-host-web/tests/native_client.py "$@"
