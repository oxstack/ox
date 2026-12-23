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

mobile=app/ox-mobile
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
grep -Fq 'android.permission.USE_BIOMETRIC' "$manifest" || die "the manifest lost the biometric permission"
grep -Fq 'android.hardware.camera.autofocus' "$manifest" || die "the manifest lost the camera features"
grep -Fq 'android:name="android.app.lib_name" android:value="ox_mobile"' "$manifest" || die "the manifest lost the native library name"
grep -Fq 'dev.ox.mobile.OXQrScannerActivity' "$manifest" || die "the manifest lost the QR scanner activity"
grep -Fq 'dev.ox.mobile.OXDevicePromptActivity' "$manifest" || die "the manifest lost the device authentication activity"
grep -A6 'android:name="dev.ox.mobile.OXDevicePromptActivity"' "$manifest" | grep -Fq 'android:exported="false"' ||
    die "the device authentication activity must not be exported"
if grep -Fiq 'firebase' "$manifest"; then
    die "the normal manifest must not name Firebase; the pilot merges it from the SDK"
fi
if grep -Fq 'POST_NOTIFICATIONS' "$manifest"; then
    die "the normal no-config manifest must keep its existing permission set"
fi
if grep -Fq 'dev.ox.mobile.action.APPROVAL' "$manifest"; then
    die "the normal no-config manifest must not carry the pilot approval action"
fi

# The existing external launcher name is an alias in the pilot. Both entry
# points reach one activity, which accepts a new alert without rebooting GPUI.
pilot_manifest="$pilot/app/src/fcm/AndroidManifest.xml"
python3 - "$pilot_manifest" <<'PYMANIFEST'
import sys
import xml.etree.ElementTree as ET

android = '{http://schemas.android.com/apk/res/android}'
app = ET.parse(sys.argv[1]).getroot().find('application')
activity = next(node for node in app.findall('activity')
                if node.get(android + 'name') == 'dev.ox.mobile.OXAlertActivity')
alias = next(node for node in app.findall('activity-alias')
             if node.get(android + 'name') == 'dev.gpui.mobile.GpuiInputActivity')
assert activity.get(android + 'exported') == 'false'
assert activity.get(android + 'launchMode') == 'singleTop'
assert alias.get(android + 'exported') == 'true'
assert alias.get(android + 'targetActivity') == activity.get(android + 'name')
decision = next(node for node in app.findall('activity')
                if node.get(android + 'name') == 'dev.ox.mobile.OXApprovalActionActivity')
assert decision.get(android + 'exported') == 'false'
assert not decision.findall('intent-filter')
assert all(node.get(android + 'targetActivity') != decision.get(android + 'name')
           for node in app.findall('activity-alias'))
assert any(node.get(android + 'name') == 'android.app.lib_name'
           and node.get(android + 'value') == 'ox_mobile' for node in alias.findall('meta-data'))
filters = {(entry.find('action').get(android + 'name'), entry.find('category').get(android + 'name'))
           for entry in alias.findall('intent-filter')}
assert filters == {('android.intent.action.MAIN', 'android.intent.category.LAUNCHER'),
                   ('dev.ox.mobile.action.APPROVAL', 'android.intent.category.DEFAULT')}
PYMANIFEST

# The normal no-config build and the emulator check stay in place.
grep -Fq 'build-android.sh x86_64-linux-android' .github/workflows/mobile.yml || die "the Android CI build step is missing"
grep -Fq 'OXMobile-debug.apk' .github/workflows/mobile.yml || die "the Android emulator install step is missing"
grep -Fq 'app/ox-mobile/check-android-relaunch.sh' .github/workflows/mobile.yml || die "the Android relaunch check is missing"
bash -n "$mobile/check-android-relaunch.sh" || die "the Android relaunch check has invalid shell syntax"
grep -Fq 'check-android-fcm.sh' .github/workflows/mobile.yml || die "the Firebase static check is not in Android CI"
grep -Fq '"$tools/zipalign" -f -P 16 4' "$mobile/build-android.sh" || die "the normal APK lost 16 KiB zip alignment"
grep -Fq -- '--min-sdk-version 28' "$mobile/build-android.sh" || die "the normal APK lost minSdk 28"
grep -Fq -- '--target-sdk-version 36' "$mobile/build-android.sh" || die "the normal APK lost targetSdk 36"
grep -Eq '^[[:space:]]*targetSdk = 36$' "$pilot/app/build.gradle.kts" || die "the pilot and normal APK must target the same Android SDK"
grep -Fq '"$tools/aapt2" link' "$mobile/build-android.sh" || die "the normal APK lost its aapt2 link step"
grep -Fq '"$tools/d8"' "$mobile/build-android.sh" || die "the normal APK lost its d8 step"

# The pilot is pinned and its runtime bridge uses the installation-ID API only.
grep -Fq 'com.android.application") version "8.13.2"' "$pilot/build.gradle.kts" || die "AGP is not pinned to 8.13.2"
grep -Fq 'com.google.gms.google-services") version "4.4.4"' "$pilot/build.gradle.kts" || die "google-services is not pinned to 4.4.4"
grep -Fq 'com.google.firebase:firebase-messaging:26.0.2' "$pilot/app/build.gradle.kts" || die "Firebase Messaging is not pinned to 26.0.2"
if grep -Eq 'latest\.(release|integration)' "$pilot"/*.kts "$pilot"/app/*.kts ||
   grep -Eq ':[^"[:space:]]*\+' "$pilot"/*.kts "$pilot"/app/*.kts; then
    die "the pilot must not use dynamic dependency versions"
fi
grep -Fq 'manifest.srcFile("../../AndroidManifest.xml")' "$pilot/app/build.gradle.kts" || die "the pilot must reuse the normal manifest"
for variant in debug release; do
    grep -Fq "getByName(\"$variant\").manifest.srcFile(messagingManifest)" "$pilot/app/build.gradle.kts" ||
        die "the $variant pilot must include the same Firebase manifest"
done
grep -Fq 'signingConfig = null' "$pilot/app/build.gradle.kts" ||
    die "the release variant must not have a signing configuration"
grep -Fq 'isDebuggable = false' "$pilot/app/build.gradle.kts" ||
    die "the release variant must not be debuggable"
grep -Fq 'googleServicesJsonFiles.set' "$pilot/app/build.gradle.kts" || die "the pilot must use the explicit app configuration path"
grep -Fq 'java.srcDirs(gpuiJavaDir, "../../java", "../../fcm-pilot/java")' "$pilot/app/build.gradle.kts" || die "the pilot must compile its own Java sources only in the pilot project"
grep -Fq 'firebase_messaging_auto_init_enabled' "$pilot_manifest" || die "automatic Firebase registration must stay off"
grep -Fq 'android:value="false"' "$pilot_manifest" || die "automatic Firebase registration is not false"
grep -Fq 'firebase_messaging_installation_id_enabled' "$pilot_manifest" || die "the installation-ID registration API must be explicitly enabled"
grep -Fq 'android:value="true"' "$pilot_manifest" || die "the installation-ID registration API is not true"
grep -Fq 'POST_NOTIFICATIONS' "$pilot_manifest" || die "the pilot must request the notification permission"
grep -Fq 'com.google.firebase.MESSAGING_EVENT' "$pilot_manifest" || die "the pilot service has no Messaging event filter"

# The bridge is opt-in: the normal script leaves the Cargo feature off, and the
# pilot builds the adapter library only after the no-config APK succeeded.
normal_build="$mobile/build-android.sh"
grep -Fq 'cargo_args=(rustc --locked -p ox-mobile --lib --crate-type cdylib --target "$target")' "$normal_build" || die "the normal build lost its Cargo invocation"
grep -Fq 'if [[ "${OX_ANDROID_FCM_ADAPTER:-0}" == 1 ]]; then' "$normal_build" || die "the adapter switch is not explicitly guarded"
grep -Fq 'OX_ANDROID_FCM_ADAPTER' "$normal_build" || die "the normal build has no explicit adapter switch"
grep -Fq 'OX_ANDROID_NATIVE_ONLY' "$normal_build" || die "the pilot cannot build the adapter library separately"
if grep -Fq 'fcm-pilot' "$normal_build"; then
    die "the normal no-config build must not include the Firebase pilot project"
fi
for source in OxBack.java OxKeyboardInset.java OXQrScanner.java OXQrScannerActivity.java \
    OXDevicePrompt.java OXDevicePromptActivity.java; do
    grep -Fq "android/java/dev/ox/mobile/$source" "$normal_build" || die "the normal build lost $source"
done

# Device-owner authentication is the system prompt only. Its platform bridge
# stays in the shared Java tree so the normal APK and the Firebase pilot use
# the same Activity paired with the same non-exported manifest entry.
device_prompt="$mobile/android/java/dev/ox/mobile/OXDevicePrompt.java"
device_prompt_activity="$mobile/android/java/dev/ox/mobile/OXDevicePromptActivity.java"
for source in "$device_prompt" "$device_prompt_activity"; do
    [[ -f "$source" ]] || die "the Android device authentication bridge is missing $(basename "$source")"
done
grep -Fq 'BiometricManager.Authenticators.BIOMETRIC_STRONG' "$device_prompt_activity" ||
    die "the device prompt lost the strong biometric request"
grep -Fq 'BiometricManager.Authenticators.DEVICE_CREDENTIAL' "$device_prompt_activity" ||
    die "the device prompt lost the device credential request"
grep -Fq 'createConfirmDeviceCredentialIntent' "$device_prompt_activity" ||
    die "the API 28 credential fallback is missing"
grep -Fq 'RESULT_ALLOWED = 0' "$device_prompt" || die "the allowed result code is not zero"
grep -Fq 'nativeResult' "$device_prompt" || die "the one-shot native callback is missing"
grep -Fq 'Unlock the OX host terminal.' "$device_prompt_activity" ||
    die "the terminal operation reason is missing"
grep -Fq 'Send the selected keys to the reviewed host.' "$device_prompt_activity" ||
    die "the key-transfer operation reason is missing"
if grep -Eq 'getSharedPreferences|SharedPreferences|setResult\(' "$device_prompt" "$device_prompt_activity"; then
    die "device authentication must mint no persistent authorization"
fi
grep -Fq 'OX_ANDROID_FCM_ADAPTER=1 OX_ANDROID_NATIVE_ONLY=1 ./build-android.sh "$target"' "$mobile/build-android-fcm.sh" || die "the pilot must build the adapter library explicitly"
grep -Fq 'OX_ANDROID_FCM_ADAPTER=1 OX_ANDROID_NATIVE_ONLY=1 ./build-android.sh "$target" --unsigned' "$mobile/build-android-fcm.sh" ||
    die "the unsigned pilot must build the release Rust adapter without the normal packaging"
grep -Fq ':app:assembleRelease' "$mobile/build-android-fcm.sh" ||
    die "the unsigned pilot must assemble the release variant"
# The Google Play bundle reuses the same native staging and Gradle project.
# A standard bundle keeps Firebase out of the plugin, manifest, dependency and
# source set; only an explicit app configuration selects the FCM bundle.
grep -Fq -- '--bundle' "$mobile/build-android-fcm.sh" || die "--bundle is not accepted"
grep -Fq ':app:bundleRelease' "$mobile/build-android-fcm.sh" ||
    die "the bundle path must use bundleRelease"
grep -Fq 'OXMobile-unsigned.aab' "$mobile/build-android-fcm.sh" ||
    die "the standard bundle artifact is missing"
grep -Fq 'OXMobile-fcm-unsigned.aab' "$mobile/build-android-fcm.sh" ||
    die "the FCM bundle artifact is missing"
grep -Fq 'BundleConfig.pb' "$mobile/build-android-fcm.sh" ||
    die "the bundle validation does not check BundleConfig.pb"
grep -Fq -- '-Pox.fcm="$fcm_enabled"' "$mobile/build-android-fcm.sh" ||
    die "the bundle does not select its Firebase source set explicitly"
grep -Fq 'val fcmEnabled = providers.gradleProperty("ox.fcm").getOrElse("true").toBoolean()' \
    "$pilot/app/build.gradle.kts" || die "the pilot does not default to the existing FCM build"
grep -Fq 'apply(plugin = "com.google.gms.google-services")' "$pilot/app/build.gradle.kts" ||
    die "the FCM plugin is not applied conditionally"
grep -Fq 'if (fcmEnabled) {' "$pilot/app/build.gradle.kts" ||
    die "the Firebase dependency and source set are not conditional"
grep -Fq 'android-fcm = []' "$mobile/Cargo.toml" || die "the adapter Cargo feature is missing"
grep -Fq 'cfg(all(target_os = "android", feature = "android-fcm"))' "$mobile/src/lib.rs" || die "the adapter is not feature gated"
grep -Fq 'capture_launch_intent' "$mobile/src/lib.rs" || die "the launch-intent capture is not wired"

# The Settings opt-in is a separate, feature-gated slice. It keeps the local
# preference bound to one pairing and generation, asks the signed host API for
# an fcm enrollment only after the user opts in, and leaves taps alone.
grep -Fq 'mod android_alerts;' "$mobile/src/lib.rs" || die "the local alert opt-in is not feature gated"
grep -Fq 'android_alerts::initialize' "$mobile/src/lib.rs" || die "the local alert opt-in has no app-private storage"
alerts="$mobile/src/mobile/android_alerts.rs"
[[ -f "$alerts" ]] || die "the Android alert settings screen is missing"
grep -Fq 'approval_routing::read_status' "$alerts" || die "the alert screen does not read the signed host status"
grep -Fq 'native_push_enable' "$alerts" || die "the alert screen cannot enroll this phone"
grep -Fq 'native_push_disable' "$alerts" || die "the alert screen cannot revoke this phone"
grep -Fq '"provider": "fcm"' "$alerts" || die "the alert screen does not enroll the FCM provider"
grep -Fq 'local_pairing_id' "$alerts" || die "the alert opt-in is not bound to the exact pairing"
grep -Fq 'generation' "$alerts" || die "the alert opt-in has no lifecycle generation"
grep -Fq 'notification_permission()' "$alerts" || die "the alert screen cannot read the Android permission"
grep -Fq 'request_notification_permission(operation)' "$alerts" || die "the alert screen cannot request the Android permission"
grep -Fq 'android_fcm::register(operation)' "$alerts" || die "the alert screen never starts explicit registration"
grep -Fq 'android_fcm::unregister(operation)' "$alerts" || die "the alert screen never starts explicit unregistration"
grep -Fq 'next_operation' "$alerts" || die "the alert screen does not allocate operation ids"
grep -Fq 'alert_installation_cleanup.finish(operation)' "$alerts" || die "the alert screen does not correlate shared unregistration completions"
grep -Fq 'Intent::may_unregister(&pairing)' "$alerts" || die "unregistration does not consider other paired hosts"
grep -Fq 'RegistrationHint' "$alerts" || die "the alert screen does not receive the untagged SDK hint"
grep -Fq 'Event::ApprovalRef(_) | Event::SessionAlert(_) => {}' "$alerts" || die "the settings pump must not process alert taps"
grep -Fq 'mod android_alerts;' "$mobile/src/mobile.rs" || die "the alert settings are not compiled into the pilot only"
grep -Fq 'android_alerts_controls' "$mobile/src/mobile.rs" || die "the alert controls are not in host settings"
if grep -Eq 'register\(\)' "$mobile/src/mobile.rs"; then
    die "app start-up must not register for Firebase notifications"
fi
local_alerts="$mobile/src/android_alerts.rs"
grep -Fq 'approval-alerts.record' "$local_alerts" || die "the local opt-in record is missing"
grep -Fq 'MAX_RECORD_BYTES' "$local_alerts" || die "the local opt-in record is not bounded"
grep -Fq 'next_generation' "$local_alerts" || die "the local opt-in generation is missing"
grep -Fq 'self.0 != Some(operation)' "$local_alerts" || die "cleanup completions are not correlated by operation"
grep -Fq 'REVOCATION_RETRIES' "$local_alerts" || die "the host revocation retry budget is missing"
grep -Fq 'valid_pairing' "$local_alerts" || die "the local opt-in does not validate its pairing id"
if grep -Eq 'routing_token|approval_ref|prompt|thread' "$local_alerts"; then
    die "the local opt-in record must carry no token, prompt, thread or approval data"
fi

# The typed Rust adapter owns bounded events, an exact 43-character ref and
# redacted registration IDs. No legacy token API appears.
grep -Fq 'APPROVAL_REF_LEN: usize = 43' "$mobile/src/android_fcm.rs" || die "the approval ref length is not 43"
grep -Fq 'MAX_RECENT_ALERTS: usize = 16' "$mobile/src/android_fcm.rs" || die "the alert ref store is not bounded"
grep -Fq 'MAX_PENDING_EVENTS: usize = 64' "$mobile/src/android_fcm.rs" || die "the event queue is not bounded"
grep -Fq 'RegistrationId(<redacted>)' "$mobile/src/android_fcm.rs" || die "registration IDs are not redacted"
grep -Fq 'ApprovalRef(<redacted>)' "$mobile/src/android_fcm.rs" || die "approval refs are not redacted"
grep -Fq 'SessionAlertRef(<redacted>)' "$mobile/src/android_fcm.rs" || die "session refs are not redacted"
grep -Fq 'Java_dev_ox_mobile_OXNotificationPermission_nativeOnResult' "$mobile/src/android_fcm.rs" || die "the permission result JNI callback is missing"
grep -Fq 'pub fn next_operation()' "$mobile/src/android_fcm.rs" || die "the monotonic operation allocator is missing"
grep -Fq 'RegistrationHint' "$mobile/src/android_fcm.rs" || die "the untagged SDK hint event is missing"
grep -Fq 'operation: operation as u64' "$mobile/src/android_fcm.rs" || die "JNI completions do not carry their operation id"
if grep -Eq 'getToken|onNewToken|deleteToken' "$mobile/src/android_fcm.rs"; then
    die "the Android adapter must use the installation ID API, not a legacy token"
fi

fcm_java="$pilot/java/dev/ox/mobile"
for source in OXCloudMessaging.java OXCloudMessagingService.java \
    OXNotificationPermission.java OXNotificationPermissionActivity.java \
    OXApprovalIntents.java OXApprovalNotice.java OXAlertActivity.java \
    OXApprovalNotification.java OXApprovalActionActivity.java; do
    [[ -f "$fcm_java/$source" ]] || die "the pilot bridge is missing $source"
done
for source in "$fcm_java"/*.java; do
    case "$(basename "$source")" in
        OXCloudMessaging.java|OXCloudMessagingService.java|OXNotificationPermission.java|\
        OXNotificationPermissionActivity.java|OXApprovalIntents.java|OXApprovalNotice.java|\
        OXAlertActivity.java|OXApprovalNotification.java|OXApprovalActionActivity.java) ;;
        *) die "unexpected pilot Java source: $(basename "$source")" ;;
    esac
done
if grep -Eq 'getToken|onNewToken|deleteToken' "$fcm_java"/*.java; then
    die "the pilot Java bridge must use register()/onRegistered(String), not a legacy token"
fi
if grep -Eq 'android\.util\.Log|System\.out|printStackTrace' "$fcm_java"/*.java; then
    die "the pilot Java bridge must not log registration identifiers"
fi
grep -Fq 'FirebaseMessaging.getInstance().register()' "$fcm_java/OXCloudMessaging.java" || die "register() is not called explicitly"
grep -Fq 'FirebaseMessaging.getInstance().unregister()' "$fcm_java/OXCloudMessaging.java" || die "unregister() is not called explicitly"
grep -Fq 'FirebaseInstallations.getInstance().getId()' "$fcm_java/OXCloudMessaging.java" || die "the explicit registration does not read FirebaseInstallations.getId()"
grep -Fq 'void onRegistered(String installationId)' "$fcm_java/OXCloudMessagingService.java" || die "onRegistered(String) is not overridden"
grep -Fq 'nativeOnRegistered(long operation, String installationId)' "$fcm_java/OXCloudMessagingService.java" || die "the registered callback does not carry the operation id"
grep -Fq 'nativeOnRegistrationHint()' "$fcm_java/OXCloudMessagingService.java" || die "the untagged SDK callback is not a hint"
grep -Fq 'nativeOnResult(long operation, int result)' "$fcm_java/OXNotificationPermission.java" || die "the permission result does not carry the operation id"
grep -Fq 'if (message.getNotification() == null)' "$fcm_java/OXCloudMessagingService.java" ||
    die "the pilot must leave FCM tray messages to the SDK"
grep -Fq 'FORMAT = "ox_approval_review_v1"' "$fcm_java/OXApprovalNotification.java" ||
    die "the pilot must recognize the explicit review format"
grep -Fq 'PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_ONE_SHOT' "$fcm_java/OXApprovalNotification.java" ||
    die "a review notification must use an immutable, one-shot intent"
grep -Fq '.setAuthenticationRequired(true)' "$fcm_java/OXApprovalNotification.java" ||
    die "approval buttons must ask Android to authenticate the device owner"
grep -Fq 'keyguard.isDeviceSecure() && !keyguard.isDeviceLocked()' "$fcm_java/OXApprovalActionActivity.java" ||
    die "the decision activity must check the device remains securely unlocked"
grep -Fq 'Build.VERSION_CODES.TIRAMISU' "$fcm_java/OXNotificationPermission.java" || die "the Android 13 permission gate is missing"
grep -Fq 'Manifest.permission.POST_NOTIFICATIONS' "$fcm_java/OXNotificationPermission.java" || die "the notification permission request is missing"
grep -Fq 'requestPermissions' "$fcm_java/OXNotificationPermissionActivity.java" || die "the permission prompt Activity is missing"
grep -Fq 'REQUEST_TIMEOUT_MS' "$fcm_java/OXNotificationPermission.java" || die "the permission request has no bounded completion"
grep -Fq 'EXTRA_TICKET' "$fcm_java/OXNotificationPermission.java" || die "the permission request is not ticket bound"
grep -Fq 'nativeOnResult' "$fcm_java/OXNotificationPermission.java" || die "the permission result callback is missing"
if grep -Fq 'CountDownLatch' "$fcm_java/OXNotificationPermission.java"; then
    die "the permission request must not block a worker thread on the OS prompt"
fi
grep -Fq 'ACTION_APPROVAL = "dev.ox.mobile.action.APPROVAL"' "$fcm_java/OXApprovalIntents.java" || die "the typed approval action is missing"
grep -Fq 'EXTRA_APPROVAL_REF = "approval_ref"' "$fcm_java/OXApprovalIntents.java" || die "the FCM data key is not approval_ref"
grep -Fq 'EXTRA_SESSION_REF = "session_ref"' "$fcm_java/OXApprovalIntents.java" || die "the FCM data key is not session_ref"
grep -Fq 'EXTRA_KIND = "kind"' "$fcm_java/OXApprovalIntents.java" || die "the FCM data key is not kind"
grep -Fq 'EXTRA_PAIRING_HINT = "pairing_hint"' "$fcm_java/OXApprovalIntents.java" || die "the FCM data key is not pairing_hint"
if grep -Fq 'dev.ox.mobile.extra.APPROVAL_REF' "$fcm_java/OXApprovalIntents.java"; then
    die "the pilot intent reader still expects the old custom extra"
fi
[[ "$(grep -Ec 'get[A-Za-z]*Extra\(' "$fcm_java/OXApprovalIntents.java")" == 5 ]] ||
    die "the pilot intent reader must read only the two references, kind and hint"
grep -Fq 'if (hasApproval == hasSession) return new String[0];' "$fcm_java/OXApprovalIntents.java" ||
    die "an approval and a session reference must be mutually exclusive by presence"
grep -Fq 'boolean hasApproval = intent.hasExtra(EXTRA_APPROVAL_REF);' "$fcm_java/OXApprovalIntents.java" ||
    die "the approval extra presence is not checked before its type"
grep -Fq 'boolean hasSession = intent.hasExtra(EXTRA_SESSION_REF);' "$fcm_java/OXApprovalIntents.java" ||
    die "the session extra presence is not checked before its type"
grep -Fq 'if (!approvalKind(kind)) return new String[0];' "$fcm_java/OXApprovalIntents.java" ||
    die "a session kind must not ride an approval reference"
grep -Fq '"finished".equals(kind) || "failed".equals(kind) || "goal_reached".equals(kind)' \
    "$fcm_java/OXApprovalIntents.java" || die "the known session kinds are not enforced"
grep -Fq 'if (!canonical(hint)) return new String[0];' "$fcm_java/OXApprovalIntents.java" ||
    die "a session launch without its exact pairing hint must be refused"
grep -Fq 'MARKER_SESSION = "session"' "$fcm_java/OXApprovalIntents.java" ||
    die "the session launch envelope has no marker"
grep -Fq 'REF_LENGTH = 43' "$fcm_java/OXApprovalIntents.java" || die "the intent ref length is not 43"
grep -Fq 'MAX_STORED = 16' "$fcm_java/OXApprovalIntents.java" || die "the intent ref store is not bounded"
grep -Fq 'ClassCastException' "$fcm_java/OXApprovalIntents.java" || die "a non-String approval extra must be rejected"
grep -Fq 'Base64.getUrlDecoder()' "$fcm_java/OXApprovalIntents.java" || die "the intent ref is not decoded as base64url"
grep -Fq 'withoutPadding()' "$fcm_java/OXApprovalIntents.java" || die "the intent ref is not re-encoded canonically"

# Gradle is discovered from Gradle's own release metadata, verified against
# the published SHA-256 and probed against this project, instead of being
# pinned to one archive. Both cache roots are made absolute, with symlinks
# resolved, before Gradle, TMPDIR or GRADLE_OPTS see them.
release_tool="$mobile/gradle-release.py"
[[ -f "$release_tool" ]] || die "$release_tool is missing"
grep -Fq 'https://services.gradle.org/versions/all' "$mobile/build-android-fcm.sh" ||
    die "the pilot does not read Gradle's release metadata"
grep -Fq '"$release_tool" select --now' "$mobile/build-android-fcm.sh" ||
    die "the pilot does not select a Gradle release from the metadata"
grep -Fq 'archive_available() {' "$mobile/build-android-fcm.sh" ||
    die "the pilot does not check the archive's Last-Modified date"
grep -Fq 'probe_gradle() {' "$mobile/build-android-fcm.sh" ||
    die "the pilot lost its Gradle capability probe"
grep -Fq '[[ -n "$previous" && "$version" == "$previous" ]]' "$mobile/build-android-fcm.sh" ||
    die "the accepted Gradle shortcut is not limited to an eligible release"
if grep -Eq 'gradle-[0-9][^ ]*-bin\.zip' "$mobile/build-android-fcm.sh"; then
    die "the pilot hard-codes a Gradle distribution again"
fi
cache_line="$(grep -Fx 'cache_root="$(mkdir -p "$cache_root" && cd "$cache_root" && pwd -P)"' \
    "$mobile/build-android-fcm.sh")" || die "the pilot cache root is not canonicalized"
grep -Fxq 'gradle_user_home="$(mkdir -p "$gradle_user_home" && cd "$gradle_user_home" && pwd -P)"' \
    "$mobile/build-android-fcm.sh" || die "the Gradle user home is not canonicalized"

# The release metadata checksum is compared before a cached installation can
# be used, so a disagreement cannot be hidden behind a working copy.
published_line="$(grep -Fn 'the Gradle release metadata and the published checksum disagree' \
    "$mobile/build-android-fcm.sh" | cut -d: -f1 | sed -n '1p')"
cached_line="$(grep -Fn 'distribution_bin="$target/bin/gradle"' \
    "$mobile/build-android-fcm.sh" | cut -d: -f1 | sed -n '1p')"
[[ -n "$published_line" && -n "$cached_line" && "$published_line" -lt "$cached_line" ]] ||
    die "a cached Gradle installation is used before its published checksum is compared"

# Exercise the configuration guard with synthetic fixtures.
check_root="$(mktemp -d "${TMPDIR:-/tmp}/ox-android-fcm-check.XXXXXX")"
trap 'rm -rf "$check_root"' EXIT

# A relative or symlinked cache root is created and resolved to one absolute
# directory. Run the assignment from the script itself so this test cannot
# drift from the code the build uses.
(
    cd "$check_root"
    cache_root=relative-cache
    eval "$cache_line"
    [[ "$cache_root" == "$(pwd -P)/relative-cache" ]] || exit 1
    [[ -d "$cache_root" ]] || exit 1
    mkdir -p "$check_root/symlinked"
    ln -s "$check_root/symlinked" "$check_root/link"
    cache_root="$check_root/link/sub"
    eval "$cache_line"
    [[ "$cache_root" == "$(cd "$check_root/symlinked" && pwd -P)/sub" ]] || exit 1
) || die "a relative or symlinked cache root is not made one absolute directory"

# A hosted runner discards the full log. Keep diagnostics useful without
# printing input properties or repository URLs.
probe_reason() {
    printf '%s\n' "$1" 'private-property=fixture-value' >"$check_root/probe.log"
    python3 "$release_tool" probe-failure --file "$check_root/probe.log"
}
[[ "$(probe_reason "Could not resolve plugin. Received status code 503 from server")" == "repository returned HTTP 503" ]] ||
    die "a failed repository request lost its HTTP status"
[[ "$(probe_reason "InternalProblems, a Gradle internal API that was removed in Gradle 9.6.0.")" == "plugin uses a removed Gradle API" ]] ||
    die "a plugin incompatible with the installed Gradle was not identified"
[[ "$(probe_reason "No space left on device")" == "out of disk space" ]] ||
    die "a full runner disk was not identified"
[[ "$(probe_reason "unexpected repository response")" == "unclassified configuration failure" ]] ||
    die "an unrecognised failure should keep the raw Gradle output private"

# Exercise the Gradle release selection with synthetic metadata: the newest
# stable release of each minor line, at least 24 hours old, with release
# candidates, milestones, nightlies, broken releases, missing build times,
# untrusted URLs and missing or malformed checksums all rejected.
gradle_now=1800000000
gradle_fixtures="$mobile/tests/fixtures"
gradle_metadata="$gradle_fixtures/gradle-versions-all.json"
selected="$(python3 "$release_tool" select --now "$gradle_now" "$gradle_metadata" \
    2>"$check_root/select.err")" || die "the Gradle release selection failed on the fixture"
[[ "$(cut -f1 <<<"$selected")" == $'10.0\n9.2.1\n9.1.0\n8.14.3\n8.9.0\n7.6.4' ]] ||
    die "the Gradle release selection did not pick the newest eligible stable release per minor line: $(cut -f1 <<<"$selected" | tr '\n' ' ')"
grep -Fq $'8.14.3\thttps://services.gradle.org/distributions/gradle-8.14.3-bin.zip\tbd71102213493060956ec229d946beee57158dbd89d0e62b91bca0fa2c5f3531' \
    <<<"$selected" || die "the selected Gradle release does not carry its URL and checksum"
grep -Fq $'7.6.4\thttps://services.gradle.org/distributions/gradle-7.6.4-bin.zip\t-' \
    <<<"$selected" || die "a release without a metadata checksum must keep the published .sha256 and no digest"
for reason in 'skipping 9.3.0: younger than the minimum age' \
              'skipping 9.0.0: marked broken in the release metadata' \
              'skipping 8.14.4: no usable buildTime in the release metadata' \
              'skipping 6.9.4: its published checksum is not a SHA-256 digest' \
              'skipping 5.6.4: its distribution URL is not an official gradle.org https URL'; do
    grep -Fq "$reason" "$check_root/select.err" || die "the selection did not report: $reason"
done

# The pinned AGP's published compatibility range narrows the walk: Gradle 9.6
# removed an internal API AGP 8.x uses, and Gradle 8.13 is AGP 8.13's minimum,
# so 10.0, 8.9 and 7.6 are not downloaded first.
agp_selected="$(python3 "$release_tool" select --now "$gradle_now" --agp-version 8.13.2 \
    "$gradle_metadata" 2>"$check_root/agp.err")" || die "the AGP-filtered selection failed"
[[ "$(cut -f1 <<<"$agp_selected" | tr '\n' ' ')" == '9.2.1 9.1.0 8.14.3 ' ]] ||
    die "the AGP compatibility range did not bound the Gradle lines: $(cut -f1 <<<"$agp_selected" | tr '\n' ' ')"
grep -Fq 'AGP 8.13.2 supports the Gradle lines 8.13 through 9.5; skipping 3 other lines' "$check_root/agp.err" ||
    die "the selection did not explain a Gradle line outside the AGP range"
[[ "$(python3 "$release_tool" select --now "$gradle_now" --limit 2 "$gradle_metadata" \
    2>/dev/null | cut -f1 | tr '\n' ' ')" == '10.0 9.2.1 ' ]] ||
    die "--limit does not bound the minor lines the build would try"
[[ "$(python3 "$release_tool" select --now "$gradle_now" --limit 2 --keep-version 8.14.3 \
    "$gradle_metadata" 2>/dev/null | cut -f1 | tr '\n' ' ')" == '10.0 8.14.3 ' ]] ||
    die "--limit dropped the release an earlier probe accepted"
young="$(python3 "$release_tool" select --now "$gradle_now" --min-age-hours 100000 \
    "$gradle_metadata" 2>/dev/null)" || die "the selection failed for old-enough releases"
[[ -z "$young" ]] || die "a release below the minimum age was selected: $young"
if python3 "$release_tool" select --now "$gradle_now" \
        "$gradle_fixtures/gradle-versions-all-undated.json" >"$check_root/undated.out" 2>"$check_root/undated.err"; then
    die "the selection accepted release metadata without usable build times"
fi
grep -Fq 'usable buildTime' "$check_root/undated.err" || die "the undated-metadata failure is not actionable"
if python3 "$release_tool" select --now "$gradle_now" "$gradle_fixtures/does-not-exist.json" \
        >/dev/null 2>&1; then
    die "the selection accepted missing release metadata"
fi

# Untrusted download URLs never become candidates: a foreign host, a line
# break, a file name for another release, a query and plain http all leave
# the selection empty.
python3 "$release_tool" select --now "$gradle_now" --agp-version 8.13.2 \
    "$gradle_fixtures/gradle-versions-all-untrusted.json" \
    >"$check_root/untrusted.out" 2>"$check_root/untrusted.err" ||
    die "the untrusted fixture made the selection fail instead of skipping"
[[ ! -s "$check_root/untrusted.out" ]] || die "an untrusted Gradle URL was selected"
for reason in 'its distribution URL is not an official gradle.org https URL' \
              'its distribution URL contains a line break' \
              'its distribution URL does not name this release'; do
    grep -Fq "$reason" "$check_root/untrusted.err" || die "the selection did not report: $reason"
done
python3 "$release_tool" check-url --url https://services.gradle.org/distributions/gradle-8.14.3-bin.zip \
    --version 8.14.3 || die "the official distribution URL was refused"
if python3 "$release_tool" check-url --url https://services.gradle.org/distributions/gradle-8.14.4-bin.zip \
        --version 8.14.3 2>/dev/null; then
    die "a distribution URL that names another release was accepted"
fi

# The archive's own availability is a second, independent 24-hour gate: the
# HTTP Last-Modified of the final response must be usable and old enough.
old_date='Wed, 21 Oct 2015 07:28:00 GMT'
python3 "$release_tool" http-date --now "$gradle_now" --min-age-hours 24 "$old_date" >/dev/null ||
    die "an old Last-Modified date was refused"
# gradle_now is 2027-01-15 08:00 UTC, so this is the same day, eight hours old.
young_date='Fri, 15 Jan 2027 00:00:00 GMT'
if python3 "$release_tool" http-date --now "$gradle_now" --min-age-hours 24 "$young_date" \
        >/dev/null 2>"$check_root/young.err"; then
    die "a Last-Modified younger than 24 hours was accepted"
fi
grep -Fq 'younger than the minimum age' "$check_root/young.err" || die "the young-date failure is not actionable"
for bad in 'not a date' '' $'Wed, 21 Oct 2015 07:28:00 GMT\n'; do
    if python3 "$release_tool" http-date --now "$gradle_now" --min-age-hours 24 "$bad" >/dev/null 2>&1; then
        die "an unusable Last-Modified was accepted: $bad"
    fi
done

# A probe verdict is filed under a digest of the plugin and build files, so
# the same files give the same digest and any edit gives another one.
fingerprint_one="$(python3 "$release_tool" fingerprint --file "$pilot/build.gradle.kts" \
    --file "$pilot/app/build.gradle.kts")" || die "the build-file fingerprint failed"
[[ "$fingerprint_one" == "$(python3 "$release_tool" fingerprint --file "$pilot/build.gradle.kts" \
    --file "$pilot/app/build.gradle.kts")" ]] || die "the build-file fingerprint is not deterministic"
cp "$pilot/app/build.gradle.kts" "$check_root/app.build.gradle.kts"
printf '\n// fixture edit\n' >>"$check_root/app.build.gradle.kts"
[[ "$fingerprint_one" != "$(python3 "$release_tool" fingerprint --file "$pilot/build.gradle.kts" \
    --file "$check_root/app.build.gradle.kts")" ]] || die "an edited build file kept the probe verdict digest"

# The offline fallback lists what the cache can still verify without a
# network, newest first: an unpacked installation with its verification
# record, or an archive with the published .sha256. A pre-release, an
# unstamped tree and an archive without its checksum are left out.
digest="$(python3 "$release_tool" sha256 --file "$pilot/build.gradle.kts")"
mkdir -p "$check_root/cache/gradle-9.2.1/bin" "$check_root/cache/gradle-8.9.0/bin" \
    "$check_root/cache/gradle-10.0-alpha/bin"
for version in 9.2.1 8.9.0 10.0-alpha; do
    printf '#!/bin/sh\nexit 0\n' >"$check_root/cache/gradle-$version/bin/gradle"
    chmod +x "$check_root/cache/gradle-$version/bin/gradle"
done
printf '%s\n' "$digest" >"$check_root/cache/gradle-9.2.1/.ox-verified"
printf '%s\n' "$digest" >"$check_root/cache/gradle-10.0-alpha/.ox-verified"
printf 'archive\n' >"$check_root/cache/gradle-8.14.3-bin.zip"
printf '%s  gradle-8.14.3-bin.zip\n' "$digest" >"$check_root/cache/gradle-8.14.3-bin.zip.sha256"
printf 'archive\n' >"$check_root/cache/gradle-7.6.4-bin.zip"
[[ "$(python3 "$release_tool" cached --root "$check_root/cache" | tr '\n' ' ')" == '9.2.1 8.14.3 ' ]] ||
    die "the cached release listing is not newest first or accepted an unverified tree"

# The distribution checksum decides whether the archive is unpacked:
# a matching digest and a published .sha256 file are accepted, a modified
# archive and a malformed digest are refused.
archive="$check_root/gradle-8.14.3-bin.zip"
printf 'gradle distribution fixture\n' >"$archive"
digest="$(python3 "$release_tool" sha256 --file "$archive")"
printf '%s  gradle-8.14.3-bin.zip\n' "$digest" >"$archive.sha256"
[[ "$(python3 "$release_tool" parse-checksum --file "$archive.sha256")" == "$digest" ]] ||
    die "the published .sha256 file was not read"
python3 "$release_tool" verify --file "$archive" --expected "$digest" ||
    die "a matching Gradle distribution checksum was refused"
printf 'tampered\n' >>"$archive"
if python3 "$release_tool" verify --file "$archive" --expected "$digest" 2>"$check_root/verify.err"; then
    die "a modified Gradle distribution passed its checksum"
fi
grep -Fq 'checksum mismatch' "$check_root/verify.err" || die "the checksum mismatch is not actionable"
if python3 "$release_tool" verify --file "$archive" --expected 1234 2>/dev/null; then
    die "a malformed expected checksum was accepted"
fi
printf 'no digest here\n' >"$check_root/empty.sha256"
if python3 "$release_tool" parse-checksum --file "$check_root/empty.sha256" >/dev/null 2>&1; then
    die "a checksum file without a digest was accepted"
fi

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

if env -u OX_ANDROID_VERSION_CODE OX_FIREBASE_GOOGLE_SERVICES_JSON="$valid" \
        "$mobile/build-android-fcm.sh" aarch64-linux-android --unsigned \
        >/dev/null 2>"$check_root/version-code.err"; then
    die "the unsigned release accepted a missing version code"
fi
grep -Fq 'OX_ANDROID_VERSION_CODE' "$check_root/version-code.err" ||
    die "the missing release version code error is not actionable"

if env -u OX_ANDROID_VERSION_NAME OX_ANDROID_VERSION_CODE=42 OX_FIREBASE_GOOGLE_SERVICES_JSON="$valid" \
        "$mobile/build-android-fcm.sh" aarch64-linux-android --unsigned \
        >/dev/null 2>"$check_root/version-name.err"; then
    die "the unsigned release accepted a missing version name"
fi
grep -Fq 'OX_ANDROID_VERSION_NAME' "$check_root/version-name.err" ||
    die "the missing release version name error is not actionable"

for version_code in 0 2147483648; do
    if OX_ANDROID_VERSION_CODE="$version_code" OX_ANDROID_VERSION_NAME=fixture \
        OX_FIREBASE_GOOGLE_SERVICES_JSON="$valid" \
        ANDROID_HOME="$check_root/sdk" JAVA_HOME="$check_root/jdk" \
        CARGO_TARGET_DIR="$check_root/target" OX_ANDROID_FCM_CACHE="$check_root/fcm" \
        OX_ANDROID_FCM_GRADLE_USER_HOME="$check_root/gradle" \
        "$mobile/build-android-fcm.sh" aarch64-linux-android --unsigned \
        >/dev/null 2>"$check_root/invalid-version.err"; then
        die "the unsigned release accepted an out-of-range version code"
    fi
    grep -Fq 'The Android version code must be a positive 32-bit integer.' "$check_root/invalid-version.err" ||
        die "the unsigned release did not enforce the normal version code range"
done

printf 'Android Firebase pilot checks passed.\n'
