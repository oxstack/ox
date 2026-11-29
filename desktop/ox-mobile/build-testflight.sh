#!/usr/bin/env bash
# Produce an unsigned iPhone app archive on a runner without release secrets.
set -euo pipefail
: "${OX_IOS_BUNDLE_ID:?Set the App Store Connect bundle identifier}"
: "${OX_IOS_BUILD_NUMBER:?Set a unique App Store Connect build number}"
: "${CARGO_TARGET_DIR:?Use an absolute Cargo target directory}"

output="${1:?Usage: build-testflight.sh /absolute/path/to/unsigned.zip}"
probe_dir="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

xcodebuild -version
xcrun --sdk iphoneos --show-sdk-version
"$probe_dir/build.sh" aarch64-apple-ios
target="$CARGO_TARGET_DIR/aarch64-apple-ios"
if [[ "${OX_LIVE_ACTIVITY:-0}" == 1 ]]; then
    target="$target/live-activity"
fi
app="$target/OXGPUIProbe.app"
binary="$app/OXGPUIProbe"

linked_libraries="$(xcrun otool -L "$binary")"
if [[ "$linked_libraries" == *"/CoreBluetooth.framework/"* ]]; then
  echo "The TestFlight binary links CoreBluetooth. Check the gpui-mobile features." >&2
  exit 1
fi
build_version="$(xcrun vtool -show-build "$binary")"
printf '%s\n' "$build_version"
sdk_major="$(awk '$1 == "sdk" { split($2, version, "."); print version[1] }' <<< "$build_version")"
if [[ ! "$sdk_major" =~ ^[0-9]+$ ]] || (( sdk_major < 27 )); then
  echo "The TestFlight binary must be linked with the iOS 27 SDK or later." >&2
  exit 1
fi

# Use OX's existing icon. Passing through JPEG flattens its alpha channel
# before actool compiles the 1024px iPhone icon.
catalog="$work/OX.xcassets"
icons="$catalog/AppIcon.appiconset"
mkdir -p "$icons"
sips -s format jpeg -s formatOptions best "$probe_dir/../packaging/ox-desktop.png" \
  --out "$work/icon.jpg" >/dev/null
sips -s format png "$work/icon.jpg" --out "$icons/icon.png" >/dev/null
printf '%s\n' '{"info":{"author":"xcode","version":1}}' > "$catalog/Contents.json"
printf '%s\n' '{"images":[{"filename":"icon.png","idiom":"universal","platform":"ios","size":"1024x1024"}],"info":{"author":"xcode","version":1}}' \
  > "$icons/Contents.json"
xcrun --sdk iphoneos actool --compile "$app" \
  --platform iphoneos --minimum-deployment-target 17.0 --target-device iphone \
  --product-type com.apple.product-type.application --app-icon AppIcon \
  --output-partial-info-plist "$work/icons.plist" "$catalog"

python3 - "$app/Info.plist" "$work/icons.plist" <<'PY'
import os
import plistlib
import subprocess
import sys
from pathlib import Path


def read(*command):
    return subprocess.check_output(command, text=True).strip()


plist = Path(sys.argv[1])
metadata = plistlib.loads(plist.read_bytes())
metadata.update(plistlib.loads(Path(sys.argv[2]).read_bytes()))
sdk = read("xcrun", "--sdk", "iphoneos", "--show-sdk-version")
sdk_build = read("xcrun", "--sdk", "iphoneos", "--show-sdk-build-version")
xcode, xcode_build = read("xcodebuild", "-version").splitlines()
version = [int(part) for part in xcode.split()[1].split(".")]
major, minor, patch = (version + [0, 0])[:3]
metadata.update(
    BuildMachineOSBuild=read("sw_vers", "-buildVersion"),
    CFBundleDisplayName="OX Mobile",
    CFBundleIdentifier=os.environ["OX_IOS_BUNDLE_ID"],
    CFBundleShortVersionString="0.1.0",
    CFBundleSupportedPlatforms=["iPhoneOS"],
    CFBundleVersion=os.environ["OX_IOS_BUILD_NUMBER"],
    DTPlatformBuild=sdk_build,
    DTPlatformName="iphoneos",
    DTPlatformVersion=sdk,
    DTSDKBuild=sdk_build,
    DTSDKName=f"iphoneos{sdk}",
    DTXcode=f"{major * 100 + minor * 10 + patch:04}",
    DTXcodeBuild=xcode_build.split()[-1],
    # Internal TestFlight uses standard TLS and device signatures. Apple's
    # documentation requirement for these algorithms applies to App Store
    # distribution in France.
    ITSAppUsesNonExemptEncryption=False,
    UIDeviceFamily=[1],
    UIRequiredDeviceCapabilities=sorted(set(metadata["UIRequiredDeviceCapabilities"]) | {"arm64"}),
)
plist.write_bytes(plistlib.dumps(metadata))
PY

if [[ "${OX_LIVE_ACTIVITY:-0}" == 1 ]]; then
    # The app now has its distribution identifier and build version.
    widget="$app/PlugIns/OXLiveActivityWidget.appex"
    test -x "$widget/OXLiveActivityWidget"
    python3 "$probe_dir/live-activity/scripts/extension-info.py" --platform device \
        "$app/Info.plist" "$probe_dir/live-activity/Support/OXLiveActivityWidget-Info.plist" \
        "$widget/Info.plist"
    plutil -lint "$widget/Info.plist"
fi
plutil -lint "$app/Info.plist"
ditto -c -k --keepParent "$app" "$output"
