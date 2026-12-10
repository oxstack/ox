#!/usr/bin/env bash
# Build the Oxa revision assigned to this Ox package.
set -euo pipefail
target_dir=${1:?pass the absolute package build directory}
upstream=https://github.com/oxstack/oxa.git
revision=${OX_OXA_REVISION:-}
if [[ -z $revision ]]; then
    ref=$(git ls-remote --exit-code "$upstream" refs/heads/main)
    revision=${ref%%$'\t'*}
fi
[[ $revision =~ ^[a-f0-9]{40}$ ]] || { echo 'Invalid Oxa revision' >&2; exit 1; }
echo "Building oxa-host from $revision"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
source=${OX_OXA_SOURCE_DIR:-"$scratch/git"}
if [[ -z ${OX_OXA_SOURCE_DIR:-} ]]; then
    git init -q "$source"
    git -C "$source" fetch --quiet --depth=1 --no-tags "$upstream" "$revision"
fi
mkdir -p "$scratch/checkout"
git -C "$source" archive "$revision" | tar -xf - -C "$scratch/checkout"
OXA_BUILD_DIR="$target_dir/oxa"
export CARGO_TARGET_DIR="$OXA_BUILD_DIR"
# Resolve the deployed target's normal dependencies. The standalone CLI owns
# terminal UI and direct provider transport, while Ox already supplies both.
dependencies=$(cargo tree --manifest-path "$scratch/checkout/Cargo.toml" --locked \
    --target "${CARGO_BUILD_TARGET:-host-tuple}" -p oxa-host --edges normal --prefix none --format '{p}')
if [[ $dependencies =~ (^|$'\n')(oxa-cli|oxa-tui|reqwest|rustls|tokio)' v' ]]; then
    echo 'The Ox bundle must build Oxa without standalone UI or upstream transport.' >&2
    exit 1
fi
cargo build --manifest-path "$scratch/checkout/Cargo.toml" --release --locked -p oxa-host
release=${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}release
mkdir -p "$target_dir/$release/oxa-licenses"
cp "$OXA_BUILD_DIR/$release/oxa-host" "$target_dir/$release/"
cp "$scratch/checkout"/{LICENSE,NOTICE,LICENSE-TLS.txt} "$target_dir/$release/oxa-licenses/"
printf '%s\n' "$revision" > "$target_dir/$release/oxa-licenses/SOURCE-REVISION"
