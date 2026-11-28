#!/usr/bin/env bash
# Sign the already-built app and package it for App Store Connect.
set -euo pipefail
: "${OX_IOS_BUNDLE_ID:?Set the App Store Connect bundle identifier}"
: "${APPLE_IOS_DISTRIBUTION_P12_BASE64:?Missing iOS distribution .p12}"
: "${APPLE_IOS_DISTRIBUTION_P12_PASSWORD:?Missing iOS distribution .p12 password}"
: "${APPLE_IOS_APP_STORE_PROFILE_BASE64:?Missing App Store Connect provisioning profile}"

unsigned="${1:?Usage: sign-testflight.sh unsigned.zip signed.ipa}"
output="${2:?Specify the signed .ipa output path}"
umask 077
work="$(mktemp -d)"
keychain="$work/ios.keychain-db"
previous_keychains=()
while IFS= read -r existing_keychain; do
    previous_keychains+=("$existing_keychain")
done < <(security list-keychains -d user | sed -E 's/^[[:space:]]*"//; s/"[[:space:]]*$//')
cleanup() {
    security list-keychains -d user -s ${previous_keychains[@]+"${previous_keychains[@]}"} >/dev/null 2>&1 || true
    security delete-keychain "$keychain" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT

import_signing_item() {
    local item="$1" result
    shift
    if result=$(security import "$item" -k "$keychain" "$@" 2>&1); then
        return 0
    fi
    case "$result" in
        *"The specified item already exists in the keychain."*) return 0 ;;
        *) printf '%s\n' "$result" >&2; return 1 ;;
    esac
}

payload="$work/Payload"
mkdir "$payload"
ditto -x -k "$unsigned" "$payload"
app="$payload/OXGPUIProbe.app"
profile="$app/embedded.mobileprovision"
printf '%s' "$APPLE_IOS_APP_STORE_PROFILE_BASE64" | base64 --decode > "$profile"
security cms -D -i "$profile" > "$work/profile.plist"

printf '%s' "$APPLE_IOS_DISTRIBUTION_P12_BASE64" | base64 --decode > "$work/distribution.p12"
# Export just the matching identity for import. A .p12 can include repeated
# certificates or intermediates that cause a duplicate-item import failure.
/usr/bin/openssl pkcs12 -in "$work/distribution.p12" -nodes \
  -passin env:APPLE_IOS_DISTRIBUTION_P12_PASSWORD -out "$work/distribution.pem"

identity="$(python3 - "$app/Info.plist" "$work" <<'PY'
import datetime
import hashlib
import os
import plistlib
import re
import ssl
import subprocess
import sys
from pathlib import Path


bundle = os.environ["OX_IOS_BUNDLE_ID"]
work = Path(sys.argv[2])
app = plistlib.loads(Path(sys.argv[1]).read_bytes())
profile = plistlib.loads((work / "profile.plist").read_bytes())
entitlements = profile["Entitlements"]
if app["CFBundleIdentifier"] != bundle or not any(
    entitlements.get("application-identifier") == f"{prefix}.{bundle}"
    for prefix in profile["ApplicationIdentifierPrefix"]
):
    sys.exit(f"The app and App Store Connect profile must both match {bundle}.")
if (
    profile.get("ProvisionedDevices")
    or profile.get("ProvisionsAllDevices")
    or entitlements.get("get-task-allow")
    or not entitlements.get("beta-reports-active")
):
    sys.exit("Use an App Store Connect distribution profile for TestFlight.")
if profile["ExpirationDate"] <= datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None):
    sys.exit("The App Store Connect profile has expired.")

require_apns = os.environ.get("OX_IOS_REQUIRE_PRODUCTION_APNS", "")
if require_apns not in ("", "0", "1"):
    sys.exit("Set OX_IOS_REQUIRE_PRODUCTION_APNS to 0 or 1.")
keys = ("application-identifier", "com.apple.developer.team-identifier",
        "get-task-allow", "beta-reports-active")
signing_entitlements = {key: entitlements[key] for key in keys if key in entitlements}
if require_apns == "1":
    if entitlements.get("aps-environment") != "production":
        sys.exit("The APNs pilot requires an App Store Connect profile with aps-environment=production.")
    signing_entitlements["aps-environment"] = "production"

def public_key(kind, pem):
    flags = ["-pubout"] if kind == "pkey" else ["-pubkey", "-noout"]
    return subprocess.check_output(["/usr/bin/openssl", kind, *flags], input=pem + b"\n")

bundle_pem = (work / "distribution.pem").read_bytes()
certificates = re.findall(rb"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", bundle_pem, re.S)
keys_by_public_key = {
    public_key("pkey", match[0]): match[0]
    for match in re.finditer(rb"-----BEGIN ([A-Z ]*PRIVATE KEY)-----.*?-----END \1-----", bundle_pem, re.S)
}
if not keys_by_public_key:
    sys.exit("The iOS distribution .p12 contains no private key.")
profile_certificates = set(profile["DeveloperCertificates"])
for certificate in certificates:
    cert_der = ssl.PEM_cert_to_DER_cert(certificate.decode())
    if cert_der not in profile_certificates:
        continue
    key = keys_by_public_key.get(public_key("x509", certificate))
    if key is not None:
        (work / "signing.cert.pem").write_bytes(certificate + b"\n")
        (work / "signing.key.pem").write_bytes(key + b"\n")
        print(hashlib.sha1(cert_der).hexdigest().upper())
        break
else:
    sys.exit("The App Store Connect profile must include a certificate and private key from the .p12.")

(work / "entitlements.plist").write_bytes(plistlib.dumps(signing_entitlements))
PY
)"

password="$(openssl rand -hex 24)"
export OX_TEMP_IOS_P12_PASSWORD="$password"
/usr/bin/openssl pkcs12 -export -inkey "$work/signing.key.pem" -in "$work/signing.cert.pem" \
  -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1 \
  -passout env:OX_TEMP_IOS_P12_PASSWORD -out "$work/identity.p12"
unset OX_TEMP_IOS_P12_PASSWORD
rm -f "$work/distribution.p12" "$work/distribution.pem" "$work/signing.key.pem"

security create-keychain -p "$password" "$keychain"
security set-keychain-settings -lut 1800 "$keychain"
security unlock-keychain -p "$password" "$keychain"
security list-keychains -d user -s "$keychain" ${previous_keychains[@]+"${previous_keychains[@]}"}
echo "Importing the profile's distribution identity."
import_signing_item "$work/identity.p12" -P "$password" -f pkcs12 -T /usr/bin/codesign
rm -f "$work/identity.p12"
curl -fsSL --retry 2 --max-time 30 https://www.apple.com/certificateauthority/AppleWWDRCAG3.cer \
  -o "$work/AppleWWDRCAG3.cer"
echo "Importing Apple's WWDR intermediate certificate."
import_signing_item "$work/AppleWWDRCAG3.cer"
security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" >/dev/null
security find-identity -v -p codesigning "$keychain" > "$work/identities"
if ! grep -qiF "$identity" "$work/identities"; then
    security find-identity -p codesigning "$keychain" > "$work/identities"
    if grep -qiF "$identity" "$work/identities"; then
        echo "macOS found the matching identity but rejected its certificate trust." >&2
        security verify-cert -p codeSign -c "$work/signing.cert.pem" -c "$work/AppleWWDRCAG3.cer" || true
    else
        echo "The .p12 matches the profile, but the macOS keychain did not form a signing identity." >&2
    fi
    exit 1
fi

codesign --force --sign "$identity" --keychain "$keychain" --generate-entitlement-der \
  --entitlements "$work/entitlements.plist" "$app"
codesign --verify --strict --verbose=2 "$app"
if [[ "${OX_IOS_REQUIRE_PRODUCTION_APNS:-}" == 1 ]]; then
    codesign -d --entitlements - --xml "$app" > "$work/signed-entitlements.plist"
    python3 - "$work/signed-entitlements.plist" <<'PY'
import plistlib
import sys
from pathlib import Path

entitlements = plistlib.loads(Path(sys.argv[1]).read_bytes())
if entitlements.get("aps-environment") != "production":
    sys.exit("The signed TestFlight app is missing aps-environment=production.")
print("Verified aps-environment=production in the signed TestFlight app.")
PY
fi
ditto -c -k --keepParent "$payload" "$output"
