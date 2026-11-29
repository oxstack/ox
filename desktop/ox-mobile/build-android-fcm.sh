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
  OX_ANDROID_FCM_CACHE              cache root, made absolute (default: target/fcm)
  OX_ANDROID_FCM_GRADLE_USER_HOME   Gradle home, made absolute
                                    (default: target/gradle-user-home)
  OX_ANDROID_FCM_GRADLE_LINES       Gradle minor lines to try when the pinned
                                    AGP's compatibility range is unknown
                                    (default: 6)

The pilot uses an installed Gradle when it can configure the build, otherwise
the newest official stable Gradle release that is at least 24 hours old and
can configure the pinned Android Gradle Plugin. The release an earlier probe
accepted is reused without probing only while it is one of the currently
eligible releases; editing the plugin or a build file probes again.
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
# (itself under /home/oscar/Work here), not /tmp. Both cache roots are made
# absolute, with symlinks resolved, the way build-android.sh makes
# CARGO_TARGET_DIR absolute, so a relative or symlinked OX_ANDROID_FCM_CACHE or
# OX_ANDROID_FCM_GRADLE_USER_HOME reaches Gradle, TMPDIR and the checks below
# as one and the same directory.
cache_root="${OX_ANDROID_FCM_CACHE:-$PWD/target/fcm}"
cache_root="$(mkdir -p "$cache_root" && cd "$cache_root" && pwd -P)"
gradle_tmp="$(mkdir -p "$cache_root/tmp" && cd "$cache_root/tmp" && pwd -P)"
export TMPDIR="$gradle_tmp"
gradle_user_home="${OX_ANDROID_FCM_GRADLE_USER_HOME:-$PWD/target/gradle-user-home}"
gradle_user_home="$(mkdir -p "$gradle_user_home" && cd "$gradle_user_home" && pwd -P)"
export GRADLE_USER_HOME="$gradle_user_home"
# The Gradle launcher parses GRADLE_OPTS as separate arguments with xargs.
printf -v gradle_temp_option '%q' "-Djava.io.tmpdir=$gradle_tmp"
export GRADLE_OPTS="${GRADLE_OPTS:+$GRADLE_OPTS }$gradle_temp_option"

# Rebuild the normal APK first. It proves the no-config path still works and
# leaves the native library that this variant packages.
./build-android.sh "$target"

cargo_target="${CARGO_TARGET_DIR:-$PWD/target}"
cargo_target="$(mkdir -p "$cargo_target" && cd "$cargo_target" && pwd -P)"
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

gradle_args=(
    --no-daemon --console=plain
    --project-dir "$PWD/android/fcm-pilot"
    :app:assembleDebug
    -Pox.abi="$abi"
    -Pox.jniLibsDir="$staging/jniLibs"
    -Pox.assetsDir="$staging/assets"
    -Pox.gpuiJavaDir="$staging/java"
    -Pox.googleServicesJson="$config_abs"
    -Pox.keystore="$keystore"
    -Pox.keystorePassword=android
    -Pox.keyAlias=androiddebugkey
)

# Gradle is not pinned here. An installed Gradle is tried first; otherwise the
# pilot reads Gradle's own release metadata and keeps the newest stable release
# of each minor line (9.5, 8.14, ...) that Gradle built at least 24 hours ago.
# The archive itself must also have been available that long (the HTTP
# Last-Modified of the final response, after the official redirects), its
# published SHA-256 decides whether it is unpacked, and a full dry-run over the
# task graph proves it can configure the pinned Android Gradle Plugin. A newer
# release that cannot configure the plugin is skipped in favour of the newest
# release of the next older line; the plugin is never raised to chase Gradle.
gradle_root="$cache_root/gradle"
mkdir -p "$gradle_root"
release_tool="$PWD/gradle-release.py"
metadata_url=https://services.gradle.org/versions/all
metadata="$gradle_root/versions-all.json"
candidates="$gradle_root/candidates.tsv"
accepted="$gradle_root/accepted"
gradle_min_age_hours=24
gradle_line_limit="${OX_ANDROID_FCM_GRADLE_LINES:-6}"
now="$(date +%s)"
# The pinned plugin, so the walk can skip Gradle lines its published
# compatibility range rules out instead of downloading them first.
agp_version="$(awk -F'"' '/com\.android\.application/ && /version/ { print $4; exit }' \
    android/fcm-pilot/build.gradle.kts)"
[[ "$agp_version" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]] ||
    die "cannot read the pinned Android Gradle Plugin version"

# A probe verdict is a statement about the pinned plugin and these build files,
# so the accepted release is recorded under their digest; editing any of them
# makes the next run probe again.
probe_key="$(python3 "$release_tool" fingerprint \
    --file android/fcm-pilot/build.gradle.kts \
    --file android/fcm-pilot/settings.gradle.kts \
    --file android/fcm-pilot/gradle.properties \
    --file android/fcm-pilot/app/build.gradle.kts)" ||
    die "cannot read the pilot's Gradle build files"

accepted_version() { # the release an earlier probe accepted for these files
    [[ -f "$accepted" ]] || return 0
    awk -F '\t' -v key="$probe_key" '$1 == key { print $2; exit }' "$accepted"
}

remember_accepted() { # VERSION
    printf '%s\t%s\n' "$probe_key" "$1" >"$accepted.tmp"
    mv "$accepted.tmp" "$accepted"
}

fetch() { # URL DEST
    curl --fail --silent --show-error --location --retry 2 --max-redirs 5 \
        --proto '=https' --proto-redir '=https' --tlsv1.2 \
        --connect-timeout 15 -o "$2" "$1"
}

# archive_available URL VERSION: a NEW online archive needs a usable date at
# least 24 hours old. services.gradle.org redirects to GitHub's release storage,
# so only the final response carries Last-Modified; a redirect may not leave
# HTTPS.
archive_available() {
    local url=$1 version=$2 response headers last_modified
    response="$(curl --fail --silent --show-error --location --head --retry 2 \
        --max-redirs 5 --proto '=https' --proto-redir '=https' --tlsv1.2 \
        --connect-timeout 15 --max-time 60 "$url")" || return 1
    headers="$(printf '%s\n' "$response" | tr -d '\r')"
    # Each redirect has its own response block; only the final one speaks for
    # the archive, so a new HTTP status line clears the previous header.
    last_modified="$(awk '
        /^HTTP\// { value = "" }
        tolower($1) == "last-modified:" {
        sub(/^[^:]*:[[:space:]]*/, ""); value = $0
        }
        END { print value }
    ' <<<"$headers")"
    [[ -n "$last_modified" ]] || return 1
    python3 "$release_tool" http-date --now "$now" \
        --min-age-hours "$gradle_min_age_hours" "$last_modified" >/dev/null
}

# install_gradle_distribution VERSION DOWNLOAD_URL PUBLISHED_CHECKSUM
#
# Makes one verified installation available and sets distribution_bin. The
# SHA-256 Gradle publishes next to the archive is checked before anything is
# unpacked, and only a verified unpack replaces this version's directory; a
# working installation is moved aside, not deleted, until its replacement is
# in place. A download that fails is a "not usable" result so the caller can
# try the next line; an integrity failure stops the build.
install_gradle_distribution() {
    local version=$1 download_url=$2 published=$3
    local zip="$gradle_root/gradle-$version-bin.zip"
    local checksum_file="$zip.sha256"
    local target="$gradle_root/gradle-$version"
    local stamp="$target/.ox-verified"
    local unpack="$gradle_root/.unpack-$version.$$"
    local expected="" stamp_digest=""

    distribution_bin=""
    if [[ -s "$checksum_file" ]]; then
        expected="$(python3 "$release_tool" parse-checksum --file "$checksum_file")" ||
            die "the published checksum for Gradle $version is not a SHA-256 digest"
    fi
    if [[ -s "$stamp" ]]; then
        stamp_digest="$(python3 "$release_tool" parse-checksum --file "$stamp")" || stamp_digest=""
    fi
    # The release metadata and the checksum Gradle publishes next to the
    # archive have to agree, and an installation has to match them, before the
    # cached installation may be used. A disagreement is never hidden behind a
    # working copy.
    if [[ -n "$published" && -n "$expected" && "$published" != "$expected" ]]; then
        die "the Gradle release metadata and the published checksum disagree for Gradle $version ($published, $expected); nothing was unpacked"
    fi
    if [[ -n "$published" && -n "$stamp_digest" && "$published" != "$stamp_digest" ]]; then
        die "the cached Gradle $version installation does not match its release metadata checksum ($published, $stamp_digest); nothing was executed"
    fi
    if [[ -x "$target/bin/gradle" && -n "$stamp_digest" ]] &&
        { [[ -z "$expected" && -z "$published" ]] || [[ "$stamp_digest" == "${expected:-$published}" ]]; }; then
        distribution_bin="$target/bin/gradle"
        return 0
    fi

    if [[ ! -s "$zip" ]]; then
        [[ -n "$download_url" ]] || return 1
        command -v curl >/dev/null 2>&1 || die "curl is required to download Gradle $version"
        if ! fetch "$download_url" "$zip.tmp"; then
            rm -f "$zip.tmp"
            printf 'Gradle %s is not downloadable from %s\n' "$version" "$download_url" >&2
            return 1
        fi
        mv "$zip.tmp" "$zip"
    fi
    if [[ ! -s "$checksum_file" ]]; then
        [[ -n "$download_url" ]] || return 1
        command -v curl >/dev/null 2>&1 || die "curl is required to download the Gradle $version checksum"
        if ! fetch "$download_url.sha256" "$checksum_file.tmp"; then
            rm -f "$checksum_file.tmp"
            printf 'The published checksum for Gradle %s is not reachable at %s.sha256\n' "$version" "$download_url" >&2
            return 1
        fi
        mv "$checksum_file.tmp" "$checksum_file"
    fi
    expected="$(python3 "$release_tool" parse-checksum --file "$checksum_file")" ||
        die "the published checksum for Gradle $version is not a SHA-256 digest"
    if [[ -n "$published" && "$published" != "$expected" ]]; then
        die "the Gradle release metadata and the published checksum disagree for Gradle $version ($published, $expected); nothing was unpacked"
    fi
    python3 "$release_tool" verify --file "$zip" --expected "$expected" ||
        die "the Gradle $version archive does not match its published SHA-256; nothing was unpacked or replaced"

    command -v unzip >/dev/null 2>&1 || die "unzip is required to unpack Gradle $version"
    rm -rf "$unpack"
    mkdir -p "$unpack"
    if ! unzip -q "$zip" -d "$unpack"; then
        rm -rf "$unpack"
        printf 'The Gradle %s archive could not be unpacked\n' "$version" >&2
        return 1
    fi
    if [[ ! -x "$unpack/gradle-$version/bin/gradle" ]]; then
        rm -rf "$unpack"
        printf 'The Gradle %s archive holds no gradle executable\n' "$version" >&2
        return 1
    fi
    # Keep a working installation until its verified replacement is in place.
    if [[ -e "$target" ]]; then
        mv "$target" "$unpack/previous"
    fi
    if ! mv "$unpack/gradle-$version" "$target"; then
        if [[ -e "$unpack/previous" ]]; then
            mv "$unpack/previous" "$target"
        fi
        rm -rf "$unpack"
        return 1
    fi
    printf '%s\n' "$expected" >"$stamp"
    rm -rf "$unpack"
    distribution_bin="$target/bin/gradle"
}

# probe_gradle BIN LOG: the capability test for a Gradle installation. A
# configure pass over the whole :app:assembleDebug task graph proves the
# version can read this project and the pinned Android Gradle Plugin; a plain
# --version check does not.
probe_gradle() {
    "$1" "${gradle_args[@]}" --dry-run >"$2" 2>&1
}

gradle_bin=""
distribution_bin=""
if installed_gradle="$(command -v gradle)"; then
    if probe_gradle "$installed_gradle" "$staging/gradle-probe.log"; then
        gradle_bin="$installed_gradle"
        printf 'Using the installed Gradle at %s\n' "$installed_gradle"
    else
        printf 'Installed Gradle could not configure the pilot. See %s\n' "$staging/gradle-probe.log" >&2
    fi
fi

if [[ -z "$gradle_bin" ]]; then
    # Discovery reads the small official metadata every time a managed Gradle
    # is needed. A release accepted earlier only shortcuts the probe while it
    # is still one of the eligible releases, so an old verdict never hides a
    # newer release indefinitely.
    previous="$(accepted_version)"
    [[ "$previous" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]] || previous=""
    : >"$candidates"
    online=false
    if fetch "$metadata_url" "$metadata.tmp" 2>/dev/null; then
        mv "$metadata.tmp" "$metadata"
        python3 "$release_tool" select --now "$now" \
            --min-age-hours "$gradle_min_age_hours" --limit "$gradle_line_limit" \
            --agp-version "$agp_version" --keep-version "$previous" \
            "$metadata" >"$candidates" ||
            die "cannot choose a Gradle release from $metadata"
        [[ -s "$candidates" ]] ||
            die "no official stable Gradle release in $metadata_url was built at least $gradle_min_age_hours hours ago; check the system clock"
        online=true
    else
        rm -f "$metadata.tmp"
        printf 'Could not read %s; using the verified Gradle already in %s\n' "$metadata_url" "$gradle_root" >&2
        {
            if [[ -n "$previous" ]]; then
                printf '%s\n' "$previous"
            fi
            python3 "$release_tool" cached --root "$gradle_root"
        } | awk 'NF && !seen[$0]++' >"$candidates" ||
            die "cannot list the Gradle distributions in $gradle_root"
        [[ -s "$candidates" ]] ||
            die "cannot read $metadata_url and no verified Gradle distribution is cached in $gradle_root; connect to the network or point OX_ANDROID_FCM_CACHE at a cache that holds one"
    fi
    while IFS=$'\t' read -r version download_url published || [[ -n "${version:-}" ]]; do
        [[ -n "${version:-}" ]] || continue
        if [[ "$published" == "-" ]]; then
            published=""
        fi
        if $online; then
            python3 "$release_tool" check-url --url "$download_url" --version "$version" ||
                die "refusing an untrusted Gradle $version distribution URL"
            if [[ ! -s "$gradle_root/gradle-$version-bin.zip" ]] &&
                ! archive_available "$download_url" "$version"; then
                printf 'Skipping Gradle %s: its archive has no usable date at least %s hours old.\n' \
                    "$version" "$gradle_min_age_hours" >&2
                continue
            fi
        fi
        if ! install_gradle_distribution "$version" "${download_url:-}" "$published"; then
            printf 'Skipping Gradle %s: its official distribution is not available.\n' "$version" >&2
            continue
        fi
        if [[ -n "$previous" && "$version" == "$previous" ]]; then
            gradle_bin="$distribution_bin"
            printf 'Using Gradle %s, which an earlier probe accepted for these build files.\n' "$version"
            break
        fi
        probe_log="$gradle_root/probe-$version.log"
        if probe_gradle "$distribution_bin" "$probe_log"; then
            gradle_bin="$distribution_bin"
            remember_accepted "$version"
            printf 'Using Gradle %s from its verified official distribution.\n' "$version"
            break
        fi
        # An incompatible release is not remembered: only one that passed this
        # probe for these build files is, so a transient failure never becomes
        # a lasting rejection.
        printf 'Gradle %s cannot configure the pilot with the pinned Android Gradle Plugin; trying the next older stable line. See %s\n' \
            "$version" "$probe_log" >&2
    done <"$candidates"
    [[ -n "$gradle_bin" ]] ||
        die "no Gradle release could configure the pilot; read the probe logs under $gradle_root"
fi

"$gradle_bin" "${gradle_args[@]}"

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
grep -Fq "dev.ox.mobile.OXImagePickerActivity" <<<"$manifest_tree" || die "the pilot APK lost the image picker activity"
grep -Fq "dev.ox.mobile.OXQrScannerActivity" <<<"$manifest_tree" || die "the pilot APK lost the QR scanner activity"
# The overlay adds the relay's exact click_action to the existing exported GPUI
# activity, beside the launcher filter the base manifest still owns. The
# indentation of `aapt2 dump xmltree` shows which filter belongs to which
# component.
approval_activity="$(
    awk '
        function depth(line) { match(line, /[^ ]/); return RSTART ? RSTART - 1 : 0 }
        function finish() {
            if (block ~ /dev\.gpui\.mobile\.GpuiInputActivity/) {
                if (block ~ /dev\.ox\.mobile\.action\.APPROVAL/) approval = 1
                if (block ~ /android\.intent\.category\.DEFAULT/) default_category = 1
                if (block ~ /android\.intent\.action\.MAIN/) launcher_action = 1
                if (block ~ /android\.intent\.category\.LAUNCHER/) launcher_category = 1
            }
            in_block = 0
        }
        /^[ ]*E: activity \(/ {
            if (in_block) finish()
            in_block = 1
            block = $0 "\n"
            block_depth = depth($0)
            next
        }
        in_block {
            if ($0 ~ /^[ ]*E:/ && depth($0) <= block_depth) { finish(); next }
            block = block $0 "\n"
        }
        END {
            if (in_block) finish()
            if (approval && default_category && launcher_action && launcher_category) print "ok"
        }
    ' <<<"$manifest_tree"
)"
[[ "$approval_activity" == ok ]] ||
    die "the merged manifest does not attach the approval action and DEFAULT category to the existing GPUI activity alongside its launcher filter"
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
installations_methods="$(awk '/Class descriptor/ { fb = ($0 ~ /Lcom\/google\/firebase\/installations\/FirebaseInstallations;/) } fb && /name *:/ { print }' "$dex_dump")"
grep -Eq "name +: 'getId'" <<<"$installations_methods" || die "the packaged FirebaseInstallations has no getId()"
adapter_methods="$(awk '/Class descriptor/ { fb = ($0 ~ /Ldev\/ox\/mobile\/OXCloudMessagingService;/) } fb && /name *:/ { print }' "$dex_dump")"
grep -Eq "name +: 'onRegistered'" <<<"$adapter_methods" || die "the pilot service does not override onRegistered(String)"
grep -Eq "name +: 'nativeOnRegistered'" <<<"$adapter_methods" || die "the pilot service has no Rust registration callback"
grep -Eq "name +: 'nativeOnRegistrationHint'" <<<"$adapter_methods" || die "the pilot service has no untagged hint callback"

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
"$llvm_nm" -D --defined-only "$native_lib" |
    grep -Fq "Java_dev_ox_mobile_OXCloudMessagingService_nativeOnRegistrationHint" ||
    die "the pilot native library has no untagged hint callback"

printf 'Built %s\n' "$final"
printf 'Firebase project: %s\n' "$project_id"
