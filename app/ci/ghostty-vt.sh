#!/bin/sh
# Prepare the static VT library for the Rust target, outside the source tree.
set -eu
host=${1:?Rust host triple required}
target=${2:?Rust target triple required}
output=${3:?Output directory required}
fetch=$(cd "$(dirname "$0")" && pwd)/fetch-verified.sh

ghostty_version=1.0.2
ghostty_release=https://release.files.ghostty.org/libghostty-vt/$ghostty_version
zig_version=0.17.1

mkdir -p "$output"
work=$(mktemp -d "$output/ghostty.XXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"

case "$target" in
    aarch64-apple-darwin | x86_64-apple-darwin)
        artifact=ghostty-vt-$ghostty_version.xcframework.zip
        "$fetch" 15477209ce86ad1c944f217e925c84acf796ecc51aba7a935aaa1a7769890bd6 \
            "$artifact" "$ghostty_release/$artifact"
        unzip -p "$artifact" ghostty-vt.xcframework/macos-arm64_x86_64/libghostty-vt.a \
            > libghostty-vt.a
        ;;
    aarch64-unknown-linux-gnu | x86_64-unknown-linux-gnu)
        zig=$(command -v zig || true)
        if [ -n "$zig" ]; then
            case "$("$zig" version)" in
                0.17.*) ;;
                *) zig= ;;
            esac
        fi
        if [ -z "$zig" ]; then
            case "$host" in
                aarch64-unknown-linux-gnu)
                    zig_arch=aarch64
                    zig_sha=a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795
                    ;;
                x86_64-unknown-linux-gnu)
                    zig_arch=x86_64
                    zig_sha=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a
                    ;;
                *) echo "Install Zig 0.17 on $host to build libghostty-vt for $target." >&2; exit 1 ;;
            esac
            zig_release=zig-$zig_arch-linux-$zig_version
            "$fetch" "$zig_sha" "$zig_release.tar.xz" \
                "https://ziglang.org/download/$zig_version/$zig_release.tar.xz"
            tar -xf "$zig_release.tar.xz"
            zig="$work/$zig_release/zig"
        fi
        "$zig" version
        source=libghostty-vt-$ghostty_version
        "$fetch" 1dcafa8a3357f3a6bbf4f2696e61de611400c5469518716793dfffd35f008b3e \
            "$source.tar.gz" "$ghostty_release/$source.tar.gz"
        "$fetch" c56156dbea82fdf71f13bf0d704cdf4393b6a04208d7f9691e0d7f60c7f9ca4d \
            "$source-deps.tar.gz" "$ghostty_release/$source-deps.tar.gz"
        tar -xzf "$source.tar.gz"
        tar -xzf "$source-deps.tar.gz"
        (
            cd "$source"
            "$zig" build --prefix "$work/install" --system "../$source-deps" \
                -Doptimize=ReleaseFast -Dcpu=baseline "-Dtarget=${target%%-*}-linux-gnu"
        )
        cp "$work/install/lib/libghostty-vt.a" libghostty-vt.a
        ;;
    *) echo "No libghostty-vt build for $target. Set OX_GHOSTTY_VT_LIB_DIR to a compatible static library." >&2; exit 1 ;;
esac

mv libghostty-vt.a "$output/libghostty-vt.a"
