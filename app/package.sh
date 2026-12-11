#!/bin/sh
# Build a matching desktop, session host and relay on the host that will run them.
set -eu
cd "$(dirname "$0")/.."
root=$(pwd)
out="$root/app/dist"
build="${CARGO_TARGET_DIR:-$root/app/target}"
export CARGO_TARGET_DIR="$build"
# Arguments go to this one build. CI passes "-p ox-desk-probe" so the probe
# links the ox-desk-core the package ships; built on its own, cargo resolves
# the shared crates' features differently and compiles ox-desk-core again.
# OX_PACKAGE_PHASE splits the two halves across machines: `build` compiles and
# stops, `assemble` packages binaries already in $build/release. CI builds the
# macOS Intel package on Apple silicon (CARGO_BUILD_TARGET) and assembles and
# tests it on Intel. Unset, this script does both.
phase="${OX_PACKAGE_PHASE:-}"
case "$phase" in ''|build|assemble) ;; *) echo "OX_PACKAGE_PHASE is build or assemble, not $phase." >&2; exit 2 ;; esac
if [ "$phase" != assemble ]; then
    cargo build --release --locked --manifest-path app/Cargo.toml -p ox-desktop -p ox-host "$@"
    cargo build --release --locked --bin ox
    bash app/ci/build-oxa.sh "$build"
fi
if [ "$phase" = build ]; then exit 0; fi
mkdir -p "$out"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cli_version=$("$build/release/ox" --version)
version=${cli_version#ox }
[ "$cli_version" = "ox $version" ] && [ "$("$build/release/ox-desktop" --version)" = "ox-desktop $version" ] || {
    echo 'Cannot package mismatched desktop and CLI versions.' >&2
    exit 1
}
[ "$("$build/release/ox-host" --version)" = "ox-host $version" ] || { echo "Cannot package a mismatched session host." >&2; exit 1; }
case $("$build/release/oxa-host" --version) in
    'oxa-host '*) ;;
    *) echo 'Cannot start the bundled Oxa runtime.' >&2; exit 1 ;;
esac
arch=$(uname -m)
case "$(uname -s)" in
    Darwin)
        bundle="$stage/OX Desktop.app"
        mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
        iconset="$stage/OX.iconset"
        mkdir "$iconset"
        for size in 16 32 128 256 512; do
            for scale in 1 2; do
                suffix=''
                if [ "$scale" -eq 2 ]; then suffix='@2x'; fi
                pixels=$((size * scale))
                sips -s format png -z "$pixels" "$pixels" app/packaging/ox-desktop.png \
                    --out "$iconset/icon_${size}x${size}$suffix.png" >/dev/null
            done
        done
        iconutil -c icns "$iconset" -o "$bundle/Contents/Resources/OX.icns"
        cp app/packaging/Ghostty-LICENSES.txt "$bundle/Contents/Resources/"
        cp -R "$build/release/oxa-licenses" "$bundle/Contents/Resources/"
        cp app/packaging/Info.plist "$bundle/Contents/"
        cp "$build/release/ox-desktop" "$build/release/ox-host" "$build/release/ox" "$build/release/oxa-host" "$bundle/Contents/MacOS/"
        plutil -replace CFBundleShortVersionString -string "${version%%-*}" "$bundle/Contents/Info.plist"
        plutil -replace CFBundleVersion -string "${GITHUB_RUN_NUMBER:-1}" "$bundle/Contents/Info.plist"
        plutil -lint "$bundle/Contents/Info.plist"
        app/ci/macos-sign.sh "$bundle"
        ditto -c -k --keepParent "$bundle" "$out/ox-desktop-macos-$arch.zip"
        ;;
    Linux)
        mkdir "$stage/ox-desktop"
        cp "$build/release/ox-desktop" "$build/release/ox-host" "$build/release/ox" "$build/release/oxa-host" "$stage/ox-desktop/"
        cp app/packaging/dev.ox.desktop.desktop app/packaging/ox-desktop.png "$stage/ox-desktop/"
        cp app/packaging/Ghostty-LICENSES.txt "$stage/ox-desktop/"
        cp -R "$build/release/oxa-licenses" "$stage/ox-desktop/"
        (cd "$stage/ox-desktop" && ldd ./ox-desktop && ldd ./ox-host && ldd ./ox && ldd ./oxa-host) > "$stage/linked"
        if grep -q 'not found' "$stage/linked"; then cat "$stage/linked" >&2; exit 1; fi
        awk '/=>/ {print $1}' "$stage/linked" | LC_ALL=C sort -u > "$stage/ox-desktop/shared-libraries.txt"
        tar -czf "$out/ox-desktop-linux-$arch.tar.gz" -C "$stage" ox-desktop
        ;;
    *) echo 'OX Desktop packages support macOS and Linux.' >&2; exit 1 ;;
esac
case "$(uname -s)" in
    Darwin) file="ox-desktop-macos-$arch.zip"; (cd "$out" && shasum -a 256 "$file" > "$file.sha256") ;;
    Linux) file="ox-desktop-linux-$arch.tar.gz"; (cd "$out" && sha256sum "$file" > "$file.sha256") ;;
esac
