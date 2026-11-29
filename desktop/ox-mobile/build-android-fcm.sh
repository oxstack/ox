#!/usr/bin/env bash
# Build the opt-in Android Firebase pilot APK.
#
# The normal no-config APK still comes from build-android.sh. This variant adds
# the official Firebase Messaging SDK and a separately configured Firebase
# Android app. The project JSON never lives in the checkout: the caller passes
# its path in OX_FIREBASE_GOOGLE_SERVICES_JSON.
set -euo pipefail
invocation_dir="$PWD"
cd "$(dirname "$0")"

usage() {
    cat <<'EOF'
usage: build-android-fcm.sh [--validate-config] [target]

  target      x86_64-linux-android (default) or aarch64-linux-android
  --validate-config  check OX_FIREBASE_GOOGLE_SERVICES_JSON and exit

Environment:
  OX_FIREBASE_GOOGLE_SERVICES_JSON  pilot google-services.json, outside this
                                    checkout (required)
  ANDROID_HOME, JAVA_HOME           Android SDK and JDK 21 or newer
  OX_ANDROID_FCM_CACHE              cache root (default: target/fcm)
EOF
}

die() {
    printf 'build-android-fcm.sh: %s\n' "$*" >&2
    exit 1
}

validate_only=false
target=x86_64-linux-android
target_set=false
for arg in "$@"; do
    case "$arg" in
        --validate-config) validate_only=true ;;
        -h|--help) usage; exit 0 ;;
        -*)
            usage >&2
            die "unknown option: $arg"
            ;;
        *)
            $target_set && die "only one target may be given"
            target=$arg
            target_set=true
            ;;
    esac
done

config="${OX_FIREBASE_GOOGLE_SERVICES_JSON:-}"
[[ -n "$config" ]] || die "set OX_FIREBASE_GOOGLE_SERVICES_JSON to the pilot's google-services.json (kept outside this checkout)"
[[ "$config" = /* ]] || config="$invocation_dir/$config"
[[ -f "$config" ]] || die "OX_FIREBASE_GOOGLE_SERVICES_JSON is not a file: $config"

# Keep the Firebase project configuration out of the git checkout. Resolve
# symlinks too, so an in-tree link to an outside file is still refused.
repo_root="$(git rev-parse --show-toplevel)" || die "cannot find the checkout root with git"
config_dir="$(cd "$(dirname "$config")" && pwd)" || die "cannot read the directory of $config"
config_lexical="$config_dir/$(basename "$config")"
config_abs="$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$config_dir/$(basename "$config")")"
for candidate in "$config_lexical" "$config_abs"; do
    case "$candidate" in
        "$repo_root"/*)
            die "refusing a Firebase app configuration inside the checkout ($repo_root); keep project JSON out of git"
            ;;
    esac
done

# Validate the Firebase Android app configuration without leaking values. A
# service-account key is rejected: it is not an app config and never belongs
# with the phone build.
project_id="$(python3 - "$config_abs" <<'PY'
import json
import sys


def fail(message):
    raise SystemExit(f"invalid Firebase app configuration: {message}")


path = sys.argv[1]
try:
    with open(path, encoding="utf-8") as handle:
        doc = json.load(handle)
except OSError as exc:
    fail(f"cannot read the file ({exc.strerror})")
except ValueError:
    fail("the file is not valid JSON")

if not isinstance(doc, dict):
    fail("the top level must be an object")
if doc.get("type") == "service_account":
    fail("this is a Google service-account key; pass the Android app's google-services.json")


def reject_key_material(value):
    if isinstance(value, dict):
        for key, child in value.items():
            if key in ("private_key", "private_key_id"):
                fail("the file contains service-account key material")
            reject_key_material(child)
    elif isinstance(value, list):
        for child in value:
            reject_key_material(child)


reject_key_material(doc)

info = doc.get("project_info")
if not isinstance(info, dict):
    fail("missing project_info")
for field in ("project_number", "project_id"):
    value = info.get(field)
    if not isinstance(value, str) or not value.strip():
        fail(f"missing project_info/{field}")

clients = doc.get("client")
if not isinstance(clients, list):
    fail("missing client array")

def package_name(client):
    try:
        return client["client_info"]["android_client_info"]["package_name"]
    except (KeyError, TypeError):
        return None


matches = [client for client in clients if package_name(client) == "dev.ox.mobile"]
if not matches:
    fail("no client entry for package dev.ox.mobile")

client = matches[0]
app_id = client.get("client_info", {}).get("mobilesdk_app_id")
if not isinstance(app_id, str) or not app_id.strip():
    fail("client is missing client_info/mobilesdk_app_id")

api_keys = client.get("api_key")
if not isinstance(api_keys, list) or not any(
    isinstance(entry, dict)
    and isinstance(entry.get("current_key"), str)
    and entry["current_key"].strip()
    for entry in api_keys
):
    fail("client is missing api_key/current_key")

print(info["project_id"])
PY
)" || exit 1

printf 'Validated Firebase app configuration for project %s (package dev.ox.mobile).\n' "$project_id"

if $validate_only; then
    exit 0
fi

case "$target" in
    x86_64-linux-android) abi=x86_64 ;;
    aarch64-linux-android) abi=arm64-v8a ;;
    *) die "Unsupported Android target: $target" ;;
esac

: "${ANDROID_HOME:?Set ANDROID_HOME to the Android SDK}"
: "${JAVA_HOME:?Set JAVA_HOME to a JDK}"
export PATH="$JAVA_HOME/bin:$PATH"

# Gradle, its caches and the staging area stay under the checkout's target/
# (itself under /home/oscar/Work here), not /tmp.
cache_root="${OX_ANDROID_FCM_CACHE:-$PWD/target/fcm}"
gradle_tmp="$cache_root/tmp"
mkdir -p "$gradle_tmp"
export TMPDIR="$gradle_tmp"
export GRADLE_USER_HOME="${OX_ANDROID_FCM_GRADLE_USER_HOME:-$PWD/target/gradle-user-home}"
mkdir -p "$GRADLE_USER_HOME"
export GRADLE_OPTS="${GRADLE_OPTS:-} -Djava.io.tmpdir=$gradle_tmp"

# Rebuild the normal APK first. It proves the no-config path still works and
# leaves the native library that this variant packages.
./build-android.sh "$target"

cargo_target="${CARGO_TARGET_DIR:-$PWD/target}"
cargo_target="$(mkdir -p "$cargo_target" && cd "$cargo_target" && pwd)"
out="$cargo_target/$target"
keystore="$cargo_target/ox-android-debug.jks"
# Rebuild only the native library with the opt-in adapter. This deliberately
# leaves the normal APK above untouched and does not enable the feature for
# any later no-config build.
OX_ANDROID_FCM_ADAPTER=1 OX_ANDROID_NATIVE_ONLY=1 ./build-android.sh "$target"
native_lib="$out/debug/libox_mobile.so"
[[ -f "$native_lib" ]] || die "expected the native library at $native_lib"
[[ -f "$keystore" ]] || die "expected the debug key at $keystore"

gpui_dir="$(android/gpui-mobile-dir.sh "$target")"
staging="$cache_root/staging/$target"
rm -rf "$staging"
mkdir -p "$staging/jniLibs/$abi" "$staging/assets/fonts" "$staging/java/dev/gpui/mobile"
cp "$native_lib" "$staging/jniLibs/$abi/libox_mobile.so"
cp "$gpui_dir/example/android/gradle/app/src/main/assets/fonts/NotoColorEmoji.ttf" "$staging/assets/fonts/"
cp android/NotoColorEmoji-LICENSE.txt "$staging/assets/fonts/"
# The normal build compiles only these three framework-only GPUI hosts. The
# gpui-mobile example tree also contains AndroidX-dependent activities that
# this app does not ship.
gpui_java="$gpui_dir/example/android/gradle/app/src/main/java/dev/gpui/mobile"
for name in GpuiInputActivity.java GpuiClipboard.java GpuiPathPicker.java; do
    cp "$gpui_java/$name" "$staging/java/dev/gpui/mobile/"
done

gradle_version=8.14.3
gradle_sha256=bd71102213493060956ec229d946beee57158dbd89d0e62b91bca0fa2c5f3531

verify_sha256() {
    local expected=$1 file=$2 actual
    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$file" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
        actual="$(shasum -a 256 "$file" | awk '{print $1}')"
    else
        die "sha256sum or shasum is required to verify the Gradle distribution"
    fi
    [[ "$actual" == "$expected" ]] || die "Gradle distribution checksum mismatch: expected $expected, got $actual"
}

gradle_bin=""
if command -v gradle >/dev/null 2>&1; then
    installed="$(gradle --version 2>/dev/null | awk '$1 == "Gradle" { print $2; exit }' || true)"
    if [[ "$installed" == "$gradle_version" ]]; then
        gradle_bin="$(command -v gradle)"
    fi
fi
if [[ -z "$gradle_bin" ]]; then
    gradle_root="$cache_root/gradle"
    zip="$gradle_root/gradle-$gradle_version-bin.zip"
    gradle_bin="$gradle_root/gradle-$gradle_version/bin/gradle"
    if [[ ! -x "$gradle_bin" ]]; then
        mkdir -p "$gradle_root"
        if [[ ! -f "$zip" ]]; then
            command -v curl >/dev/null 2>&1 || die "curl is required to download Gradle $gradle_version"
            curl --fail --location --proto '=https' --tlsv1.2 \
                --output "$zip.tmp" \
                "https://services.gradle.org/distributions/gradle-$gradle_version-bin.zip"
            mv "$zip.tmp" "$zip"
        fi
        verify_sha256 "$gradle_sha256" "$zip"
        rm -rf "$gradle_root/gradle-$gradle_version"
        unzip -q "$zip" -d "$gradle_root"
    fi
fi

"$gradle_bin" --no-daemon --console=plain \
    --project-dir "$PWD/android/fcm-pilot" \
    :app:assembleDebug \
    -Pox.abi="$abi" \
    -Pox.jniLibsDir="$staging/jniLibs" \
    -Pox.assetsDir="$staging/assets" \
    -Pox.gpuiJavaDir="$staging/java" \
    -Pox.googleServicesJson="$config_abs" \
    -Pox.keystore="$keystore" \
    -Pox.keystorePassword=android \
    -Pox.keyAlias=androiddebugkey

built="$PWD/android/fcm-pilot/app/build/outputs/apk/debug/app-debug.apk"
[[ -f "$built" ]] || die "Gradle did not produce $built"
final="$out/OXMobile-fcm-debug.apk"
cp "$built" "$final"

tools="$ANDROID_HOME/build-tools/36.0.0"
android_jar="$ANDROID_HOME/platforms/android-36/android.jar"
[[ -f "$android_jar" ]] || die "missing $android_jar"

"$tools/apksigner" verify "$final" >/dev/null || die "the pilot APK signature does not verify"
badging="$("$tools/aapt2" dump badging "$final")"
grep -Fq "package: name='dev.ox.mobile'" <<<"$badging" || die "the pilot APK does not keep package dev.ox.mobile"
grep -Fq "native-code: '$abi'" <<<"$badging" || die "the pilot APK does not contain only $abi"
grep -Fq "uses-permission: name='android.permission.CAMERA'" <<<"$badging" || die "the pilot APK lost the camera permission"
"$tools/zipalign" -c -P 16 4 "$final" || die "the pilot APK is not 16 KiB aligned"

apk_entries="$(unzip -Z1 "$final")"
other_abis="$(awk -F/ -v want="$abi" '/^lib\// && $2 != want { print $2 }' <<<"$apk_entries" | sort -u)"
[[ -z "$other_abis" ]] || die "the pilot APK contains unexpected ABIs: $other_abis"
grep -Fxq "lib/$abi/libox_mobile.so" <<<"$apk_entries" || die "the pilot APK is missing the Rust library"
grep -Fxq "assets/fonts/NotoColorEmoji.ttf" <<<"$apk_entries" || die "the pilot APK is missing the emoji font"
grep -Fxq "assets/fonts/NotoColorEmoji-LICENSE.txt" <<<"$apk_entries" || die "the pilot APK is missing the emoji font license"

manifest_tree="$("$tools/aapt2" dump xmltree --file AndroidManifest.xml "$final")"
grep -Fq "com.google.firebase.messaging.FirebaseMessagingService" <<<"$manifest_tree" || die "the merged manifest has no Firebase messaging service"
grep -Fq "com.google.firebase.provider.FirebaseInitProvider" <<<"$manifest_tree" || die "the merged manifest has no Firebase init provider"
grep -Fq "firebase_messaging_auto_init_enabled" <<<"$manifest_tree" || die "automatic Firebase Messaging registration was not disabled"
grep -Fq "firebase_messaging_installation_id_enabled" <<<"$manifest_tree" || die "the installation-ID registration API was not enabled"
grep -Fq "dev.ox.mobile.OXCloudMessagingService" <<<"$manifest_tree" || die "the pilot has no Firebase messaging service callback"
grep -Fq "dev.ox.mobile.OXNotificationPermissionActivity" <<<"$manifest_tree" || die "the pilot has no notification permission activity"
grep -Fq "dev.ox.mobile.OXQrScannerActivity" <<<"$manifest_tree" || die "the pilot APK lost the QR scanner activity"
grep -Fq "uses-permission: name='android.permission.POST_NOTIFICATIONS'" <<<"$badging" || die "the pilot APK lost the notification permission"
resources="$("$tools/aapt2" dump resources "$final")"
grep -Fq "string/google_app_id" <<<"$resources" || die "the pilot APK has no generated Firebase app id"
dex_dump="$cache_root/dexdump-$target.txt"
"$tools/dexdump" -d "$final" >"$dex_dump"
grep -Fq "Class descriptor  : 'Lcom/google/firebase/messaging/FirebaseMessaging;'" "$dex_dump" || die "the pilot APK has no FirebaseMessaging class"
grep -Fq "Class descriptor  : 'Lcom/google/firebase/messaging/FirebaseMessagingService;'" "$dex_dump" || die "the pilot APK has no FirebaseMessagingService class"
grep -Fq "Class descriptor  : 'Ldev/ox/mobile/OXCloudMessagingService;'" "$dex_dump" || die "the pilot APK has no OX Cloud Messaging service"
firebase_methods="$(awk '/Class descriptor/ { fb = ($0 ~ /Lcom\/google\/firebase\/messaging\/FirebaseMessaging;/) } fb && /name *:/ { print }' "$dex_dump")"
grep -Eq "name +: 'register'" <<<"$firebase_methods" || die "the packaged FirebaseMessaging has no register()"
grep -Eq "name +: 'unregister'" <<<"$firebase_methods" || die "the packaged FirebaseMessaging has no unregister()"
service_methods="$(awk '/Class descriptor/ { fb = ($0 ~ /Lcom\/google\/firebase\/messaging\/FirebaseMessagingService;/) } fb && /name *:/ { print }' "$dex_dump")"
grep -Eq "name +: 'onRegistered'" <<<"$service_methods" || die "the packaged FirebaseMessagingService has no onRegistered(String)"
adapter_methods="$(awk '/Class descriptor/ { fb = ($0 ~ /Ldev\/ox\/mobile\/OXCloudMessagingService;/) } fb && /name *:/ { print }' "$dex_dump")"
grep -Eq "name +: 'onRegistered'" <<<"$adapter_methods" || die "the pilot service does not override onRegistered(String)"
grep -Eq "name +: 'nativeOnRegistered'" <<<"$adapter_methods" || die "the pilot service has no Rust registration callback"

ndk="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/29.0.14206865}"
llvm_readelf=""
for candidate in "$ndk"/toolchains/llvm/prebuilt/*/bin/llvm-readelf; do
    if [[ -x "$candidate" ]]; then
        llvm_readelf=$candidate
        break
    fi
done
[[ -x "$llvm_readelf" ]] || die "missing llvm-readelf under $ndk"
load_aligns="$("$llvm_readelf" -lW "$native_lib" | awk '/LOAD/ { print $NF }' | sort -u)"
[[ "$load_aligns" == "0x4000" ]] || die "native library LOAD alignment is $load_aligns, expected 0x4000"
llvm_nm="${llvm_readelf%llvm-readelf}llvm-nm"
[[ -x "$llvm_nm" ]] || die "missing llvm-nm under $ndk"
"$llvm_nm" -D --defined-only "$native_lib" |
    grep -Fq "Java_dev_ox_mobile_OXCloudMessagingService_nativeOnRegistered" ||
    die "the pilot native library has no registration callback"
"$llvm_nm" -D --defined-only "$native_lib" |
    grep -Fq "Java_dev_ox_mobile_OXCloudMessagingService_nativeOnUnregistered" ||
    die "the pilot native library has no unregistration callback"

printf 'Built %s\n' "$final"
printf 'Firebase project: %s\n' "$project_id"
