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

# Opt-in only: embed the experimental Live Activity extension in the real app.
# The default build and every release path stay unchanged.
live_activity="${OX_LIVE_ACTIVITY:-0}"
case "$live_activity" in
  0) ;;
  1)
    if [[ "$(uname)" != Darwin || "$platform" != iphonesimulator ]]; then
      echo "OX_LIVE_ACTIVITY=1 is supported only for a Darwin simulator build." >&2
      exit 2
    fi
    ;;
  *) echo "Set OX_LIVE_ACTIVITY to 0 or 1." >&2; exit 2 ;;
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
extension="$app/PlugIns/OXLiveActivityWidget.appex"
# This output directory is reused between builds. Drop anything a previous
# opt-in build embedded so a default build is always the plain app bundle.
rm -rf "$extension" "$out/live-activity"
rmdir "$app/PlugIns" 2>/dev/null || true
mkdir -p "$app"
# Restore the plain plist before any build step, so even a default build that
# fails later cannot keep a previous opt-in's Live Activities flag.
cp Info.plist "$app/Info.plist"
cargo rustc --locked -p ox-mobile --lib --target "$target" -- --print native-static-libs 2>&1 |
  tee "$out/build.log"
read -r -a native_libraries <<< "$(sed -n 's/.*note: native-static-libs: //p' "$out/build.log" | awk 'END { print }')"
if (("${#native_libraries[@]}" == 0)); then
  echo "Rust did not report the native library flags" >&2
  exit 1
fi

object="$out/ProbeApp.o"
push_object="$out/PushBridge.o"
archive="$out/debug/libox_mobile.a"
binary="$app/OXGPUIProbe"
triple="$arch-apple-ios$IPHONEOS_DEPLOYMENT_TARGET$suffix"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c App.m -o "$object"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c PushBridge.m -o "$push_object"
if [[ "$(uname)" == Darwin ]]; then
  "$compiler" -target "$triple" -isysroot "$SDKROOT" \
    "$object" "$push_object" -Wl,-force_load,"$archive" -Wl,-dead_strip "${native_libraries[@]}" -framework UIKit -framework Foundation -framework QuartzCore -framework UserNotifications \
    -o "$binary"
else
  sdk_version="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["Version"])' "$SDKROOT/SDKSettings.json")"
  "$OX_SPIKE_DARWIN_LINKER" -arch "$arch" -platform_version "$macho_platform" "$IPHONEOS_DEPLOYMENT_TARGET" "$sdk_version" \
    -syslibroot "$SDKROOT" "$object" "$push_object" -force_load "$archive" -dead_strip "${native_libraries[@]}" \
    -framework UIKit -framework Foundation -framework QuartzCore -framework UserNotifications -no_adhoc_codesign -o "$binary"
fi
if [[ "$live_activity" == 1 ]]; then
  sdk="$(xcrun --sdk iphonesimulator --show-sdk-path)"
  modules="$out/live-activity/modules"
  swift_target="$arch-apple-ios$IPHONEOS_DEPLOYMENT_TARGET-simulator"
  mkdir -p "$modules/module-cache" "$extension"
  # The app must opt in to Live Activities for the system to discover the
  # embedded widget; this is written to the built plist only.
  plist_set_bool() {
    /usr/libexec/PlistBuddy -c "Add :$1 bool $2" "$app/Info.plist" 2>/dev/null ||
      /usr/libexec/PlistBuddy -c "Set :$1 $2" "$app/Info.plist"
  }
  plist_set_bool NSSupportsLiveActivities true
  plist_set_bool NSSupportsLiveActivitiesFrequentUpdates false
  python3 live-activity/scripts/extension-info.py \
    "$app/Info.plist" live-activity/Support/OXLiveActivityWidget-Info.plist \
    "$extension/Info.plist"
  flags=(-parse-as-library -swift-version 6 -sdk "$sdk" -target "$swift_target" \
    -I "$modules" -L "$modules" -module-cache-path "$modules/module-cache")
  xcrun swiftc "${flags[@]}" -emit-library -static -emit-module -module-name OXSessionActivity \
    -emit-module-path "$modules/OXSessionActivity.swiftmodule" \
    -o "$modules/libOXSessionActivity.a" live-activity/Sources/OXSessionActivity/*.swift
  xcrun swiftc "${flags[@]}" -emit-executable -module-name OXLiveActivityWidget \
    -lOXSessionActivity -o "$extension/OXLiveActivityWidget" \
    live-activity/Sources/OXLiveActivityWidget/*.swift
fi
if [[ "$(uname)" == Darwin && "$platform" == iphonesimulator ]]; then
  if [[ "$live_activity" == 1 ]]; then
    codesign --force --sign - "$extension"
  fi
  codesign --force --sign - "$app"
fi
printf 'Built %s\n' "$app"
