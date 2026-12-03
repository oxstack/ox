#!/usr/bin/env bash
# Sign a Google Play App Bundle on the machine that holds the release key.
#
# This uses the same release keystore, alias and passwords as
# sign-android-apk.sh and never copies, creates or moves key material. Google
# Play App Signing re-signs the APKs served to testers; this key is the upload
# key that authenticates the bundle.
set -euo pipefail
if [[ $# != 2 ]]; then
    echo 'Usage: sign-android-bundle.sh OXMobile-unsigned.aab OXMobile.aab' >&2
    exit 2
fi
input="$1"
output="$2"
: "${JAVA_HOME:?Set JAVA_HOME to a JDK}"
: "${OX_ANDROID_SIGNING_KEYSTORE:?Set OX_ANDROID_SIGNING_KEYSTORE to the release keystore path}"
: "${OX_ANDROID_SIGNING_ALIAS:?Set OX_ANDROID_SIGNING_ALIAS to the release key alias}"
: "${OX_ANDROID_SIGNING_STORE_PASSWORD:?Set the release keystore password}"
: "${OX_ANDROID_SIGNING_CERT_SHA256:?Set the expected release certificate SHA-256 fingerprint}"

jarsigner="$JAVA_HOME/bin/jarsigner"
keytool="$JAVA_HOME/bin/keytool"
for tool in "$jarsigner" "$keytool"; do
    if [[ ! -x "$tool" ]]; then
        echo "Missing $tool. Install JDK 21 or newer." >&2
        exit 1
    fi
done

expected="$(printf '%s' "$OX_ANDROID_SIGNING_CERT_SHA256" | tr '[:upper:]' '[:lower:]')"
if [[ ! "$expected" =~ ^[a-f0-9]{64}$ ]]; then
    echo 'The expected certificate fingerprint must contain 64 hexadecimal characters.' >&2
    exit 2
fi
if [[ ! -f "$input" || -d "$output" || "$input" -ef "$output" ]]; then
    echo 'Provide an unsigned app bundle and a different output file path.' >&2
    exit 2
fi
if [[ "$OX_ANDROID_SIGNING_KEYSTORE" -ef "$output" ]]; then
    echo 'The output path must differ from the release keystore.' >&2
    exit 2
fi
if ! command -v unzip >/dev/null 2>&1; then
    echo 'Missing unzip.' >&2
    exit 1
fi

entries="$(unzip -Z1 "$input")"
for required in BundleConfig.pb base/manifest/AndroidManifest.xml \
    base/dex/classes.dex base/lib/arm64-v8a/libox_mobile.so; do
    if ! grep -Fxq "$required" <<< "$entries"; then
        echo "The app bundle is missing $required." >&2
        exit 1
    fi
done
other_abis="$(awk -F/ '/^base\/lib\// && $3 != "arm64-v8a" { print $3 }' <<< "$entries" | sort -u)"
if [[ -n "$other_abis" ]]; then
    echo "The app bundle contains unexpected ABIs: $other_abis" >&2
    exit 1
fi
if grep -Ei '^META-INF/([^/]+\.(SF|RSA|DSA|EC)|SIG-[^/]+)$' <<< "$entries" >/dev/null; then
    echo 'The input app bundle is already signed.' >&2
    exit 1
fi

stage="$(mktemp "$output.tmp.XXXXXX")"
trap 'rm -f -- "$stage"' EXIT
export OX_ANDROID_SIGNING_STORE_PASSWORD
key_password=()
if [[ -n "${OX_ANDROID_SIGNING_KEY_PASSWORD:-}" ]]; then
    export OX_ANDROID_SIGNING_KEY_PASSWORD
    key_password=(-keypass:env OX_ANDROID_SIGNING_KEY_PASSWORD)
fi
"$jarsigner" -keystore "$OX_ANDROID_SIGNING_KEYSTORE" \
    -storepass:env OX_ANDROID_SIGNING_STORE_PASSWORD "${key_password[@]}" \
    -digestalg SHA-256 \
    -signedjar "$stage" "$input" "$OX_ANDROID_SIGNING_ALIAS"
# Android upload certificates can be self-signed. Verify against the
# selected key in the release keystore, then pin its exact certificate below.
"$jarsigner" -verify -strict -keystore "$OX_ANDROID_SIGNING_KEYSTORE" \
    -storepass:env OX_ANDROID_SIGNING_STORE_PASSWORD "$stage" "$OX_ANDROID_SIGNING_ALIAS" >/dev/null

actual="$("$keytool" -printcert -jarfile "$stage" |
    awk -F'SHA256: ' '/SHA256: / { print $2; exit }' |
    tr -d ':' | tr '[:upper:]' '[:lower:]')"
if [[ "$actual" != "$expected" ]]; then
    echo 'The signed app bundle does not match the expected release certificate.' >&2
    exit 1
fi
mv -- "$stage" "$output"
printf 'Signed %s\n' "$output"
