#!/usr/bin/env bash
# Build the UIKit host and the Rust mobile client.
set -euo pipefail

cd "$(dirname "$0")"
probe_dir="$PWD"
target="${1:-aarch64-apple-ios-sim}"
case "$target" in
  aarch64-apple-ios) arch=arm64; platform=iphoneos; macho_platform=ios; suffix= ;;
  aarch64-apple-ios-sim) arch=arm64; platform=iphonesimulator; macho_platform=ios-simulator; suffix=-simulator ;;
  x86_64-apple-ios) arch=x86_64; platform=iphonesimulator; macho_platform=ios-simulator; suffix=-simulator ;;
  *) echo "Unsupported Rust target: $target" >&2; exit 2 ;;
esac

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$probe_dir/target}"
export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-0}"
export IPHONEOS_DEPLOYMENT_TARGET=17.0
if [[ "$(uname)" == Darwin ]]; then
  SDKROOT="$(xcrun -sdk "$platform" --show-sdk-path)"
  export SDKROOT
  compiler="$(xcrun -sdk "$platform" --find clang)"
else
  : "${SDKROOT:?Set SDKROOT to an extracted SDK for the requested target}"
  : "${OX_SPIKE_DARWIN_LINKER:?Set OX_SPIKE_DARWIN_LINKER to the xtool ld64.lld binary}"
  export PATH="$probe_dir/cross-bin:$PATH"
  export CC_aarch64_apple_ios=clang AR_aarch64_apple_ios=llvm-ar
  export CC_aarch64_apple_ios_sim=clang AR_aarch64_apple_ios_sim=llvm-ar
  export CC_x86_64_apple_ios=clang AR_x86_64_apple_ios=llvm-ar
  compiler="$(command -v clang)"
fi

out="$CARGO_TARGET_DIR/$target"
app="$out/OXGPUIProbe.app"
mkdir -p "$app"
cargo rustc --locked -p ox-mobile --lib --target "$target" -- --print native-static-libs 2>&1 |
  tee "$out/build.log"
read -r -a native_libraries <<< "$(sed -n 's/.*note: native-static-libs: //p' "$out/build.log" | awk 'END { print }')"
if (("${#native_libraries[@]}" == 0)); then
  echo "Rust did not report the native library flags" >&2
  exit 1
fi

objects=("$out/ProbeApp.o" "$out/Composer.o" "$out/ProviderKeyPrompt.o" "$out/PushBridge.o")
archive="$out/debug/libox_mobile.a"
binary="$app/OXGPUIProbe"
triple="$arch-apple-ios$IPHONEOS_DEPLOYMENT_TARGET$suffix"
simulator_link_flags=()
if [[ "$(uname)" == Darwin && "$platform" == iphonesimulator ]]; then
  # Simulator Keychain reads the app's entitlement section. Use an isolated
  # identifier for this ad hoc simulator build, as there is no team profile.
  entitlements="$out/simulator-entitlements.plist"
  python3 - Info.plist "$entitlements" <<'PY'
import plistlib
import sys
from pathlib import Path

bundle = plistlib.loads(Path(sys.argv[1]).read_bytes())["CFBundleIdentifier"]
Path(sys.argv[2]).write_bytes(plistlib.dumps({"application-identifier": f"OXMOBILECI.{bundle}"}))
PY
  simulator_link_flags=(-Xlinker -sectcreate -Xlinker __TEXT -Xlinker __entitlements -Xlinker "$entitlements")
fi
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c App.m -o "${objects[0]}"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c Composer.m -o "${objects[1]}"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c ProviderKeyPrompt.m -o "${objects[2]}"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c PushBridge.m -o "${objects[3]}"
if [[ "$(uname)" == Darwin ]]; then
  "$compiler" -target "$triple" -isysroot "$SDKROOT" \
    "${objects[@]}" -Wl,-force_load,"$archive" -Wl,-dead_strip "${native_libraries[@]}" -framework UIKit -framework Foundation -framework QuartzCore -framework UserNotifications \
    ${simulator_link_flags[@]+"${simulator_link_flags[@]}"} -o "$binary"
else
  sdk_version="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["Version"])' "$SDKROOT/SDKSettings.json")"
  "$OX_SPIKE_DARWIN_LINKER" -arch "$arch" -platform_version "$macho_platform" "$IPHONEOS_DEPLOYMENT_TARGET" "$sdk_version" \
    -syslibroot "$SDKROOT" "${objects[@]}" -force_load "$archive" -dead_strip "${native_libraries[@]}" \
    -framework UIKit -framework Foundation -framework QuartzCore -framework UserNotifications -no_adhoc_codesign -o "$binary"
fi
cp Info.plist "$app/Info.plist"
if [[ "$(uname)" == Darwin && "$platform" == iphonesimulator ]]; then
  codesign --force --sign - "$app"
fi
printf 'Built %s\n' "$app"
