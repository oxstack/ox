#!/usr/bin/env bash
# Sign an aligned OX Mobile APK on the machine that holds the release key.
set -euo pipefail
if [[ $# != 2 ]]; then
    echo 'Usage: sign-android-apk.sh OXMobile-unsigned.apk OXMobile.apk' >&2
    exit 2
fi
input="$1"
output="$2"
: "${ANDROID_HOME:?Set ANDROID_HOME to the Android SDK}"
: "${JAVA_HOME:?Set JAVA_HOME to a JDK}"
: "${OX_ANDROID_SIGNING_KEYSTORE:?Set OX_ANDROID_SIGNING_KEYSTORE to the release keystore path}"
: "${OX_ANDROID_SIGNING_ALIAS:?Set OX_ANDROID_SIGNING_ALIAS to the release key alias}"
: "${OX_ANDROID_SIGNING_STORE_PASSWORD:?Set the release keystore password}"
: "${OX_ANDROID_SIGNING_CERT_SHA256:?Set the expected release certificate SHA-256 fingerprint}"
export PATH="$JAVA_HOME/bin:$PATH"
export OX_ANDROID_SIGNING_STORE_PASSWORD
expected="$(printf '%s' "$OX_ANDROID_SIGNING_CERT_SHA256" | tr '[:upper:]' '[:lower:]')"
if [[ ! "$expected" =~ ^[a-f0-9]{64}$ ]]; then
    echo 'The expected certificate fingerprint must contain 64 hexadecimal characters.' >&2
    exit 2
fi
if [[ ! -f "$input" || -d "$output" || "$input" -ef "$output" ]]; then
    echo 'Provide an unsigned APK and a different output file path.' >&2
    exit 2
fi
if [[ "$OX_ANDROID_SIGNING_KEYSTORE" -ef "$output" ]]; then
    echo 'The output path must differ from the release keystore.' >&2
    exit 2
fi

tools=
for candidate in "$ANDROID_HOME"/build-tools/*; do
    if [[ ! -x "$candidate/aapt2" || ! -x "$candidate/apksigner" ||
          ! -x "$candidate/zipalign" ]]; then
        continue
    fi
    zip_help="$("$candidate/zipalign" 2>&1 || true)"
    if [[ "$zip_help" != *'-P <pagesize_kb>'* ]]; then
        continue
    fi
    if ! sign_help="$("$candidate/apksigner" sign --help 2>&1)" ||
       ! verify_help="$("$candidate/apksigner" verify --help 2>&1)"; then
        continue
    fi
    if [[ "$sign_help" == *'--ks-pass'* && "$sign_help" == *'--v4-signing-enabled'* &&
          "$verify_help" == *'--print-certs'* ]]; then
        tools="$candidate"
    fi
done
if [[ -z "$tools" ]]; then
    echo 'Install Android SDK Build Tools with aapt2, apksigner, and zipalign support for 16 KiB pages.' >&2
    exit 1
fi

badging="$("$tools/aapt2" dump badging "$input")"
if ! grep -q "^package: name='dev\.ox\.mobile' " <<< "$badging" ||
   grep -q '^application-debuggable' <<< "$badging"; then
    echo 'The input must be a non-debuggable OX Mobile APK.' >&2
    exit 1
fi
if "$tools/apksigner" verify "$input" >/dev/null 2>&1; then
    echo 'The input APK is already signed.' >&2
    exit 1
fi
"$tools/zipalign" -c -P 16 4 "$input"

stage="$(mktemp "$output.tmp.XXXXXX")"
trap 'rm -f -- "$stage"' EXIT
key_password=()
if [[ -n "${OX_ANDROID_SIGNING_KEY_PASSWORD:-}" ]]; then
    export OX_ANDROID_SIGNING_KEY_PASSWORD
    key_password=(--key-pass env:OX_ANDROID_SIGNING_KEY_PASSWORD)
fi
"$tools/apksigner" sign --ks "$OX_ANDROID_SIGNING_KEYSTORE" \
    --ks-key-alias "$OX_ANDROID_SIGNING_ALIAS" \
    --ks-pass env:OX_ANDROID_SIGNING_STORE_PASSWORD "${key_password[@]}" \
    --v4-signing-enabled false --out "$stage" "$input"
certs="$("$tools/apksigner" verify --print-certs "$stage")"
actual="$(awk '/^Signer #[0-9]+ certificate SHA-256 digest:/ { print $NF }' <<< "$certs")"
if [[ "$actual" != "$expected" ]]; then
    echo 'The signed APK does not match the expected release certificate.' >&2
    exit 1
fi
"$tools/zipalign" -c -P 16 4 "$stage"
mv -- "$stage" "$output"
printf 'Signed %s\n' "$output"
