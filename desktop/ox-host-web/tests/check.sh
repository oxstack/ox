#!/usr/bin/env bash
# Linux mobile acceptance uses Chromium and its matching chromedriver; the Rust tests run on macOS too.
# Usage: check.sh [all|native|browser]
#   all (default) runs both groups in the order below for local callers.
#   native runs the Rust host tests and the signed native client integration.
#   browser runs the PWA's JavaScript checks and the headless Chromium phone fixture.
set -euo pipefail
mode=${1:-all}
case "$mode" in
    all|native|browser) ;;
    *)
        echo "usage: $0 [all|native|browser]" >&2
        exit 2
        ;;
esac
root=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$root"
profile=${OX_TEST_CARGO_PROFILE:-dev}
if [[ "$profile" == dev ]]; then profile=debug; fi
harness=$(desktop/ci/test-bin.sh ox_host_web --profile "${OX_TEST_CARGO_PROFILE:-dev}" -p ox-host-web --features server,client --lib)

if [[ "$mode" != browser ]]; then
    # The unit tests, in the package directory, where cargo test runs them.
    (cd desktop/ox-host-web && "$harness")
fi
if [[ "$mode" != native ]]; then
    npx --yes --package typescript@5.9.3 tsc --noEmit --allowJs --checkJs --target es2023 \
        --module esnext --moduleResolution bundler desktop/ox-host-web/assets/{wire,model}.js
    node --test desktop/ox-host-web/tests/*.test.mjs
fi
# Both fixtures use the CLI and the host, including the browser key-copy checks.
export OX_TEST_SETTINGS_OX="${OX_TEST_OX_BIN:-$root/desktop/target/$profile/ox}"
if [[ ! -x "$OX_TEST_SETTINGS_OX" ]]; then
    cargo build --locked --manifest-path Cargo.toml --bin ox --profile "${OX_TEST_CARGO_PROFILE:-dev}"
    export OX_TEST_SETTINGS_OX="$root/target/$profile/ox"
fi
host="${OX_TEST_HOST_BIN:-$root/desktop/target/$profile/ox-host}"
if [[ -z "${OX_TEST_HOST_BIN:-}" ]]; then
    cargo build --locked --manifest-path desktop/Cargo.toml --profile "${OX_TEST_CARGO_PROFILE:-dev}" -p ox-host
fi
# The native Linux key-copy fixture and Chromium's linked-worker fixture
# use the real host test binary with disposable peer transport enabled.
linux_native=false
if [[ "$mode" != browser && "$(uname -s)" == Linux ]]; then
    linux_native=true
fi
if $linux_native || [[ "$mode" != native && -n "${CODEOX_TEST_CODEX_BIN:-}" ]]; then
    OX_TEST_PARENT_HARNESS=$(desktop/ci/test-bin.sh ox-host --profile "${OX_TEST_CARGO_PROFILE:-dev}" -p ox-host --bin ox-host)
    export OX_TEST_PARENT_HARNESS
fi
if [[ "$mode" != native ]]; then
    OX_TEST_HOST_BIN="$host" python3 desktop/ox-host-web/tests/browser.py "$harness"
fi
if [[ "$mode" != browser ]]; then
    set -- "$host" "$OX_TEST_SETTINGS_OX" "$harness"
    if $linux_native; then
        set -- "$@" --key-copy-host "$OX_TEST_PARENT_HARNESS"
    fi
    if [[ -n "${CODEOX_TEST_CODEX_BIN:-}" && -n "${OX_TEST_CLAUDE_BIN:-}" ]]; then
        set -- "$@" --stock "$CODEOX_TEST_CODEX_BIN" "$OX_TEST_CLAUDE_BIN"
    fi
    python3 desktop/ox-host-web/tests/native_client.py "$@"
fi
