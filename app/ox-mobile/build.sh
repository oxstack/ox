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
    # The widget, the bridge and the C shim are Swift. Only a Darwin host with
    # the Xcode Swift toolchain can compile them, for the simulator or for the
    # arm64 device. The default build keeps working everywhere else.
    if [[ "$(uname)" != Darwin ]]; then
      echo "OX_LIVE_ACTIVITY=1 needs a Darwin host with the Xcode Swift toolchain." >&2
      exit 2
    fi
    ;;
  *) echo "Set OX_LIVE_ACTIVITY to 0 or 1." >&2; exit 2 ;;
esac

# The generated extension plist states the platform of the target it was
# compiled for, instead of assuming the simulator.
plist_platform=
case "$platform" in
  iphoneos) plist_platform=device ;;
  iphonesimulator) plist_platform=simulator ;;
  *) echo "Unsupported plist platform for $platform" >&2; exit 2 ;;
esac

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$probe_dir/target}"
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
if [[ "$live_activity" == 1 ]]; then
  app="$out/live-activity/OXGPUIProbe.app"
fi
mkdir -p "$app"
# The app-side Rust call site is behind an explicit Cargo feature. Only the
# opt-in simulator build enables it, so the default archive keeps no reference
# to the ActivityKit shim.
features=()
if [[ "$live_activity" == 1 ]]; then
  features=(--features live-activity)
fi
if [[ "${OX_PAIRED_TERMINAL_SMOKE:-0}" == 1 ]]; then
  [[ "$platform" == iphonesimulator ]] || { echo "Paired terminal smoke requires a simulator." >&2; exit 2; }
  features+=(--features paired-terminal-smoke)
fi
cargo rustc --locked -p ox-mobile --lib --profile ios --target "$target" \
  ${features[@]+"${features[@]}"} -- --print native-static-libs 2>&1 |
  tee "$out/build.log"
read -r -a native_libraries <<< "$(sed -n 's/.*note: native-static-libs: //p' "$out/build.log" | awk 'END { print }')"
if (("${#native_libraries[@]}" == 0)); then
  echo "Rust did not report the native library flags" >&2
  exit 1
fi

objects=("$out/ProbeApp.o" "$out/Composer.o" "$out/PushBridge.o" "$out/DraftStorage.o")
archive="$out/ios/libox_mobile.a"
binary="$app/OXGPUIProbe"
triple="$arch-apple-ios$IPHONEOS_DEPLOYMENT_TARGET$suffix"

# The camera adapter uses AVFoundation in the device and simulator apps.
qr_object="$out/QRScanner.o"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c QRScanner.m -o "$qr_object"
objects+=("$qr_object")
native_libraries+=(-framework AVFoundation)
native_libraries+=(-framework LocalAuthentication)
native_libraries+=(-framework UniformTypeIdentifiers -framework PhotosUI -framework ImageIO)

image_picker_object="$out/ImagePicker.o"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c ImagePicker.m -o "$image_picker_object"
objects+=("$image_picker_object")

key_prompt_object="$out/ProviderKeyPrompt.o"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c ProviderKeyPrompt.m -o "$key_prompt_object"
objects+=("$key_prompt_object")

# App Attest proves to the OX relay gate that this is the signed OX app.
app_attest_object="$out/AppAttest.o"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c AppAttest.m -o "$app_attest_object"
objects+=("$app_attest_object")
native_libraries+=(-framework DeviceCheck)

transcript_reader_object="$out/TranscriptReader.o"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c TranscriptReader.m -o "$transcript_reader_object"
objects+=("$transcript_reader_object")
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
  # The iPhone gives the main thread 1008 KiB of usable stack. The simulator
  # gets half of that (512 KiB) by default, so every screen checked in CI keeps
  # a 2x margin. OX_IOS_SIM_STACK overrides it to find where a build breaks;
  # check-ios-launch.sh reads the same variable. The value must be a multiple
  # of the 16 KiB page size.
  simulator_link_flags=(-Xlinker -sectcreate -Xlinker __TEXT -Xlinker __entitlements -Xlinker "$entitlements"
    -Xlinker -stack_size -Xlinker "${OX_IOS_SIM_STACK:-0x80000}")
fi

# Opt-in only: compile the existing app-side ActivityKit bridge and its C shim
# as static libraries. Nothing in the default path links these, and no
# Objective-C code calls them yet; this slice adds the code and its symbols,
# not a runtime call site.
app_bridge_link_flags=()
activity_link_flags=()
if [[ "$live_activity" == 1 ]]; then
  if [[ "$platform" == iphoneos ]]; then
    activity_link_flags=(-Xlinker -no_adhoc_codesign)
  fi
  modules="$out/live-activity/modules"
  # The Swift target is the same triple the Objective-C and Rust steps use: the
  # simulator keeps its -simulator suffix, the arm64 device build has none. The
  # module and static-library directory hangs off this target's own output, so a
  # device build never reuses a simulator archive.
  swift_target="$triple"
  mkdir -p "$modules/module-cache"
  flags=(-parse-as-library -swift-version 6 -sdk "$SDKROOT" -target "$swift_target" \
    -I "$modules" -L "$modules" -module-cache-path "$modules/module-cache")
  xcrun --sdk "$platform" swiftc "${flags[@]}" -emit-library -static -emit-module -module-name OXSessionActivity \
    -emit-module-path "$modules/OXSessionActivity.swiftmodule" \
    -o "$modules/libOXSessionActivity.a" live-activity/Sources/OXSessionActivity/*.swift
  xcrun --sdk "$platform" swiftc "${flags[@]}" -emit-library -static -emit-module -module-name OXSessionLiveActivity \
    -emit-module-path "$modules/OXSessionLiveActivity.swiftmodule" \
    -o "$modules/libOXSessionLiveActivity.a" live-activity/Sources/OXSessionLiveActivity/*.swift
  # Only the C shim, never the standalone fixture app with its @main entry.
  xcrun --sdk "$platform" swiftc "${flags[@]}" -emit-library -static -module-name OXLiveActivityCShim \
    -o "$modules/libOXLiveActivityCShim.a" \
    live-activity/Sources/OXLiveActivityPrototype/OXLiveActivityCShim.swift
  app_bridge_link_flags=(
    -Xlinker -force_load -Xlinker "$modules/libOXLiveActivityCShim.a"
    -Xlinker -force_load -Xlinker "$modules/libOXSessionLiveActivity.a"
    -Xlinker -force_load -Xlinker "$modules/libOXSessionActivity.a"
    -Xlinker -u -Xlinker _ox_live_activity_start
    -Xlinker -u -Xlinker _ox_live_activity_update
    -Xlinker -u -Xlinker _ox_live_activity_update_fleet
    -Xlinker -u -Xlinker _ox_live_activity_remote_show
    -Xlinker -u -Xlinker _ox_live_activity_remote_show_fleet
    -Xlinker -u -Xlinker _ox_live_activity_copy_push_token
    -Xlinker -u -Xlinker _ox_live_activity_end
  )
fi

"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c App.m -o "${objects[0]}"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c Composer.m -o "${objects[1]}"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c PushBridge.m -o "${objects[2]}"
"$compiler" -target "$triple" -isysroot "$SDKROOT" -fobjc-arc -Werror \
  -c DraftStorage.m -o "${objects[3]}"
if [[ "$(uname)" == Darwin ]]; then
  if [[ "$live_activity" == 1 ]]; then
    # Link with the Swift driver so the app binary carries the ActivityKit
    # bridge, the C shim and the Swift runtime they need. -u keeps each shim
    # entry point through -dead_strip while no Objective-C code calls it. The
    # SDK and target are the ones this build selected, so the same command
    # links the simulator app and the arm64 device app.
    xcrun --sdk "$platform" swiftc -target "$triple" -sdk "$SDKROOT" \
      "${objects[@]}" -Xlinker -force_load -Xlinker "$archive" -Xlinker -dead_strip \
      "${native_libraries[@]}" -framework UIKit -framework Foundation -framework QuartzCore -framework UserNotifications \
      ${app_bridge_link_flags[@]+"${app_bridge_link_flags[@]}"} \
      ${activity_link_flags[@]+"${activity_link_flags[@]}"} \
      ${simulator_link_flags[@]+"${simulator_link_flags[@]}"} -o "$binary"
  else
    "$compiler" -target "$triple" -isysroot "$SDKROOT" \
      "${objects[@]}" -Wl,-force_load,"$archive" -Wl,-dead_strip "${native_libraries[@]}" -framework UIKit -framework Foundation -framework QuartzCore -framework UserNotifications \
      ${simulator_link_flags[@]+"${simulator_link_flags[@]}"} -o "$binary"
  fi
else
  sdk_version="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["Version"])' "$SDKROOT/SDKSettings.json")"
  "$OX_SPIKE_DARWIN_LINKER" -arch "$arch" -platform_version "$macho_platform" "$IPHONEOS_DEPLOYMENT_TARGET" "$sdk_version" \
    -syslibroot "$SDKROOT" "${objects[@]}" -force_load "$archive" -dead_strip "${native_libraries[@]}" \
    -framework UIKit -framework Foundation -framework QuartzCore -framework UserNotifications -no_adhoc_codesign -o "$binary"
fi
cp Info.plist "$app/Info.plist"
if [[ "$live_activity" == 1 ]]; then
  extension="$app/PlugIns/OXLiveActivityWidget.appex"
  mkdir -p "$extension"
  # The extension plist declares the platform it was built for and keeps the
  # app's derived identifier and versions, so the same code serves the
  # simulator bundle and the unsigned device bundle.
  python3 live-activity/scripts/extension-info.py --platform "$plist_platform" \
    "$app/Info.plist" live-activity/Support/OXLiveActivityWidget-Info.plist \
    "$extension/Info.plist"
  xcrun --sdk "$platform" swiftc "${flags[@]}" -emit-executable -module-name OXLiveActivityWidget \
    ${activity_link_flags[@]+"${activity_link_flags[@]}"} \
    -lOXSessionActivity -o "$extension/OXLiveActivityWidget" \
    live-activity/Sources/OXLiveActivityWidget/*.swift
fi
if [[ "$(uname)" == Darwin && "$platform" == iphonesimulator ]]; then
  # Ad hoc signing belongs to the simulator bundle alone: it has no profile or
  # identity, and only it embeds the simulator entitlements above. The arm64
  # device package this build can produce stays unsigned for a later signed
  # release path.
  if [[ "$live_activity" == 1 ]]; then
    codesign --force --sign - "$extension"
  fi
  codesign --force --sign - "$app"
fi
printf 'Built %s\n' "$app"
