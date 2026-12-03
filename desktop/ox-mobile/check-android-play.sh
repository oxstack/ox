#!/usr/bin/env bash
# Static checks for the Google Play internal-track delivery path.
#
# Needs no network, SDK, JDK or credentials. The unit tests exercise the
# publisher against fakes; this script keeps the production wiring pointed at
# the fixed Google hosts and the existing release credential variables.
set -euo pipefail
cd "$(dirname "$0")/../.."

die() {
    printf 'check-android-play.sh: %s\n' "$*" >&2
    exit 1
}

mobile=desktop/ox-mobile
for script in "$mobile/play_bundle.py" "$mobile/sign-android-bundle.sh"; do
    [[ -f "$script" ]] || die "$script is missing"
done
[[ -x "$mobile/play_bundle.py" ]] || die "$mobile/play_bundle.py is not executable"
[[ -x "$mobile/sign-android-bundle.sh" ]] || die "$mobile/sign-android-bundle.sh is not executable"
bash -n "$mobile/sign-android-bundle.sh"
python3 - "$mobile/play_bundle.py" "$mobile/tests/test_play_bundle.py" <<'PY'
import pathlib, sys
for name in sys.argv[1:]:
    compile(pathlib.Path(name).read_text(), name, "exec")
PY

# The publisher has one Play host and one OAuth host, both fixed. A URL from
# an environment variable or an argument would send a bearer token elsewhere.
grep -Fq 'API_HOST = "androidpublisher.googleapis.com"' "$mobile/play_bundle.py" ||
    die "the Play API host is not fixed"
grep -Fq 'TOKEN_URL = "https://oauth2.googleapis.com/token"' "$mobile/play_bundle.py" ||
    die "the OAuth token URL is not fixed"
grep -Fq 'token_uri != TOKEN_URL' "$mobile/play_bundle.py" ||
    die "a service account may name another token endpoint"
if grep -Eq 'os\.environ|getenv' "$mobile/play_bundle.py"; then
    die "the publisher must not take a host or credential from the environment"
fi
if grep -Eq 'print\(.*(token|assertion|private_key)' "$mobile/play_bundle.py"; then
    die "the publisher may print a credential"
fi

# The bundle signer reuses the release keystore path and never creates one.
for variable in OX_ANDROID_SIGNING_KEYSTORE OX_ANDROID_SIGNING_ALIAS \
    OX_ANDROID_SIGNING_STORE_PASSWORD OX_ANDROID_SIGNING_CERT_SHA256; do
    grep -Fq "$variable" "$mobile/sign-android-bundle.sh" ||
        die "the bundle signer does not use $variable"
done
if grep -Eq 'keytool[[:space:]]+-genkey|jarsigner[[:space:]]+-genkey' "$mobile/sign-android-bundle.sh"; then
    die "the bundle signer must not create a key"
fi
if grep -Eq 'cp |mv .*keystore|install .*keystore' "$mobile/sign-android-bundle.sh"; then
    die "the bundle signer must not move the keystore"
fi
grep -Fq 'jarsigner' "$mobile/sign-android-bundle.sh" || die "the bundle is not signed with jarsigner"
grep -Fq -- '-verify -strict' "$mobile/sign-android-bundle.sh" || die "the signed bundle is not verified"

# Use the same reserved Play code in the AAB and its publishing request.
grep -Fq 'OX_ANDROID_VERSION_CODE: ${{ inputs.play_code }}' .github/workflows/mobile.yml ||
    die "the bundle does not use the reserved Play version code"
grep -Fxq '          VERSION_CODE: ${{ inputs.play_code }}' .github/workflows/mobile.yml ||
    die "the publisher does not use the reserved Play version code"
if grep -Fq 'OX_ANDROID_VERSION_NAME=0.1.0' .github/workflows/mobile.yml; then
    die "the Android release still pins a private version name"
fi

# No signing key, service account, or built bundle belongs in git.
tracked="$(git ls-files -- '*.jks' '*.keystore' 'service-account*.json' '*.aab' || true)"
[[ -z "$tracked" ]] || die "key material or a built bundle is tracked: $tracked"
