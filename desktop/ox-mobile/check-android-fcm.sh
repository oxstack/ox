#!/usr/bin/env bash
# Static checks for the opt-in Android Firebase pilot.
#
# This needs no network, Gradle or Android SDK. It verifies that the pilot
# keeps Firebase project JSON out of git, that the normal no-config build and
# its emulator check are untouched, and that the configuration guard accepts
# only a plausible google-services.json for dev.ox.mobile.
set -euo pipefail
cd "$(dirname "$0")/../.."

die() {
    printf 'check-android-fcm.sh: %s\n' "$*" >&2
    exit 1
}

mobile=desktop/ox-mobile
pilot="$mobile/android/fcm-pilot"

for script in "$mobile/build-android.sh" "$mobile/build-android-fcm.sh" "$mobile/check-android-fcm.sh"; do
    [[ -x "$script" ]] || die "$script is not executable"
done
bash -n "$mobile/build-android.sh"
bash -n "$mobile/build-android-fcm.sh"
bash -n "$mobile/check-android-fcm.sh"
sh -n "$mobile/android/gpui-mobile-dir.sh"

# Firebase app config and service-account keys stay out of the checkout.
tracked_app_config="$(git ls-files -- '*.json' | grep -E '(^|/)(google-services|service-account[^/]*)\.json$' || true)"
[[ -z "$tracked_app_config" ]] || die "Firebase project configuration is tracked: $tracked_app_config"
working_app_config="$(find . -path ./.git -prune -o -path '*/target' -prune -o -path '*/build' -prune \
    -o -type f \( -name 'google-services.json' -o -name 'service-account*.json' \) -print)"
[[ -z "$working_app_config" ]] || die "Firebase project configuration is in the working tree: $working_app_config"
checked_in_key="$(find . -path ./.git -prune -o -path '*/target' -prune -o -path '*/build' -prune \
    -o -type f \( -name '*.jks' -o -name '*.keystore' \) -print)"
[[ -z "$checked_in_key" ]] || die "a signing key is in the checkout: $checked_in_key"

manifest="$mobile/android/AndroidManifest.xml"
grep -Fq 'package="dev.ox.mobile"' "$manifest" || die "the manifest lost package dev.ox.mobile"
grep -Fq 'android.permission.CAMERA' "$manifest" || die "the manifest lost the camera permission"
grep -Fq 'android.hardware.camera.autofocus' "$manifest" || die "the manifest lost the camera features"
grep -Fq 'android:name="android.app.lib_name" android:value="ox_mobile"' "$manifest" || die "the manifest lost the native library name"
grep -Fq 'dev.ox.mobile.OXQrScannerActivity' "$manifest" || die "the manifest lost the QR scanner activity"
if grep -Fiq 'firebase' "$manifest"; then
    die "the normal manifest must not name Firebase; the pilot merges it from the SDK"
fi

# The normal no-config build and the emulator check stay in place.
grep -Fq 'build-android.sh x86_64-linux-android' .github/workflows/mobile.yml || die "the Android CI build step is missing"
grep -Fq 'OXMobile-debug.apk' .github/workflows/mobile.yml || die "the Android emulator install step is missing"
grep -Fq 'pidof dev.ox.mobile' .github/workflows/mobile.yml || die "the Android launch check is missing"
grep -Fq 'check-android-fcm.sh' .github/workflows/mobile.yml || die "the Firebase static check is not in Android CI"
grep -Fq '"$tools/zipalign" -f -P 16 4' "$mobile/build-android.sh" || die "the normal APK lost 16 KiB zip alignment"
grep -Fq -- '--min-sdk-version 28' "$mobile/build-android.sh" || die "the normal APK lost minSdk 28"
grep -Fq '"$tools/aapt2" link' "$mobile/build-android.sh" || die "the normal APK lost its aapt2 link step"
grep -Fq '"$tools/d8"' "$mobile/build-android.sh" || die "the normal APK lost its d8 step"

# The pilot is pinned and has no runtime Kotlin/Java bridge of its own.
grep -Fq 'com.android.application") version "8.13.2"' "$pilot/build.gradle.kts" || die "AGP is not pinned to 8.13.2"
grep -Fq 'com.google.gms.google-services") version "4.4.4"' "$pilot/build.gradle.kts" || die "google-services is not pinned to 4.4.4"
grep -Fq 'com.google.firebase:firebase-messaging:26.0.2' "$pilot/app/build.gradle.kts" || die "Firebase Messaging is not pinned to 26.0.2"
if grep -Eq 'latest\.(release|integration)' "$pilot"/*.kts "$pilot"/app/*.kts ||
   grep -Eq ':[^"[:space:]]*\+' "$pilot"/*.kts "$pilot"/app/*.kts; then
    die "the pilot must not use dynamic dependency versions"
fi
grep -Fq 'manifest.srcFile("../../AndroidManifest.xml")' "$pilot/app/build.gradle.kts" || die "the pilot must reuse the normal manifest"
grep -Fq 'googleServicesJsonFiles.set' "$pilot/app/build.gradle.kts" || die "the pilot must use the explicit app configuration path"
grep -Fq 'firebase_messaging_auto_init_enabled' "$pilot/app/src/debug/AndroidManifest.xml" || die "automatic Firebase registration must stay off"
pilot_sources="$(find "$pilot" -path '*/build' -prune -o -path '*/.gradle' -prune \
    -o -type f \( -name '*.java' -o -name '*.kt' \) -print)"
if [[ -n "$pilot_sources" ]]; then
    die "the pilot must not add a Java or Kotlin token bridge"
fi

# Exercise the configuration guard with synthetic fixtures.
check_root="$(mktemp -d "${TMPDIR:-/tmp}/ox-android-fcm-check.XXXXXX")"
trap 'rm -rf "$check_root"' EXIT

write_config() {
    local path=$1 package=${2:-dev.ox.mobile}
    cat > "$path" <<JSON
{
  "project_info": {
    "project_number": "123456789012",
    "project_id": "ox-mobile-fcm-fixture",
    "storage_bucket": "ox-mobile-fcm-fixture.appspot.com"
  },
  "client": [
    {
      "client_info": {
        "mobilesdk_app_id": "1:123456789012:android:0123456789abcdef",
        "android_client_info": { "package_name": "$package" }
      },
      "oauth_client": [],
      "api_key": [
        { "current_key": "AIzaSyDummyFixtureKeyForBuildChecksOnly000" }
      ],
      "services": { "appinvite_service": { "other_platform_oauth_client": [] } }
    }
  ],
  "configuration_version": "1"
}
JSON
}

valid="$check_root/google-services.json"
wrong_package="$check_root/wrong-package.json"
service_account="$check_root/service-account.json"
inside="$mobile/target/check-inside/google-services.json"
write_config "$valid"
write_config "$wrong_package" com.example.other
printf '{"type":"service_account","project_id":"fixture","private_key":"fixture"}\n' > "$service_account"
mkdir -p "$(dirname "$inside")"
write_config "$inside"
trap 'rm -rf "$check_root" "$(dirname "$inside")"' EXIT

if env -u OX_FIREBASE_GOOGLE_SERVICES_JSON "$mobile/build-android-fcm.sh" --validate-config \
        >/dev/null 2>"$check_root/missing.err"; then
    die "the pilot accepted a build without an explicit app configuration"
fi
grep -Fq 'OX_FIREBASE_GOOGLE_SERVICES_JSON' "$check_root/missing.err" || die "the missing-config error is not actionable"

valid_out="$(OX_FIREBASE_GOOGLE_SERVICES_JSON="$valid" "$mobile/build-android-fcm.sh" --validate-config)"
grep -Fq 'project ox-mobile-fcm-fixture' <<<"$valid_out" || die "the valid fixture was not accepted"

if OX_FIREBASE_GOOGLE_SERVICES_JSON="$wrong_package" "$mobile/build-android-fcm.sh" --validate-config \
        >/dev/null 2>"$check_root/package.err"; then
    die "the pilot accepted a config for another package"
fi
grep -Fq 'no client entry for package dev.ox.mobile' "$check_root/package.err" || die "the wrong-package error is not actionable"

if OX_FIREBASE_GOOGLE_SERVICES_JSON="$service_account" "$mobile/build-android-fcm.sh" --validate-config \
        >/dev/null 2>"$check_root/account.err"; then
    die "the pilot accepted a service-account key"
fi
grep -Fq 'service-account' "$check_root/account.err" || die "the service-account error is not actionable"

if OX_FIREBASE_GOOGLE_SERVICES_JSON="$inside" "$mobile/build-android-fcm.sh" --validate-config \
        >/dev/null 2>"$check_root/inside.err"; then
    die "the pilot accepted an app configuration inside the checkout"
fi
grep -Fq 'inside the checkout' "$check_root/inside.err" || die "the in-checkout error is not actionable"

printf 'Android Firebase pilot checks passed.\n'
