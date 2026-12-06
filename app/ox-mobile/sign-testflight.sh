#!/usr/bin/env bash
# Sign the already-built app and package it for App Store Connect.
set -euo pipefail
: "${OX_IOS_BUNDLE_ID:?Set the App Store Connect bundle identifier}"
: "${APPLE_IOS_DISTRIBUTION_P12_BASE64:?Missing iOS distribution .p12}"
: "${APPLE_IOS_DISTRIBUTION_P12_PASSWORD:?Missing iOS distribution .p12 password}"
: "${APPLE_IOS_APP_STORE_PROFILE_BASE64:?Missing App Store Connect provisioning profile}"

unsigned="${1:?Usage: sign-testflight.sh unsigned.zip signed.ipa}"
output="${2:?Specify the signed .ipa output path}"
script_dir="$(cd "$(dirname "$0")" && pwd)"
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
widget="$app/PlugIns/OXLiveActivityWidget.appex"
has_widget=0
if [[ -e "$widget" || -L "$widget" ]]; then
    has_widget=1
fi
case "${OX_IOS_EXPECT_LIVE_ACTIVITY:-}" in
    '') ;;
    0|1)
        if [[ "$OX_IOS_EXPECT_LIVE_ACTIVITY" != "$has_widget" ]]; then
            echo "The unsigned archive does not match the selected TestFlight Live Activity package." >&2
            exit 1
        fi
        ;;
    *) echo "Set OX_IOS_EXPECT_LIVE_ACTIVITY to 0 or 1." >&2; exit 1 ;;
esac

profile="$app/embedded.mobileprovision"
printf '%s' "$APPLE_IOS_APP_STORE_PROFILE_BASE64" | base64 --decode > "$profile"
security cms -D -i "$profile" > "$work/profile.plist"

widget_info=
if [[ "$has_widget" == 1 ]]; then
    : "${APPLE_IOS_LIVE_ACTIVITY_PROFILE_BASE64:?Missing App Store Connect Live Activity profile}"
    if [[ ! -d "$widget" || -L "$widget" || -L "$app/PlugIns" ]]; then
        echo "The Live Activity widget must be a directory inside the app." >&2
        exit 1
    fi
    widget_profile="$widget/embedded.mobileprovision"
    if [[ -e "$widget_profile" || -L "$widget_profile" ]]; then
        echo "The unsigned Live Activity widget already contains a profile." >&2
        exit 1
    fi
    printf '%s' "$APPLE_IOS_LIVE_ACTIVITY_PROFILE_BASE64" | base64 --decode > "$widget_profile"
    security cms -D -i "$widget_profile" > "$work/widget-profile.plist"
    widget_info="$widget/Info.plist"
fi

printf '%s' "$APPLE_IOS_DISTRIBUTION_P12_BASE64" | base64 --decode > "$work/distribution.p12"
# Export just the matching identity for import. A .p12 can include repeated
# certificates or intermediates that cause a duplicate-item import failure.
/usr/bin/openssl pkcs12 -in "$work/distribution.p12" -nodes \
  -passin env:APPLE_IOS_DISTRIBUTION_P12_PASSWORD -out "$work/distribution.pem"

identity="$(python3 -B - "$app/Info.plist" "$work" "$script_dir" "$widget_info" <<'PY'
import datetime
import hashlib
import os
import plistlib
import re
import ssl
import subprocess
import sys
from pathlib import Path


sys.path.insert(0, sys.argv[3])
from ios_provisioning import (
    APP_ATTEST_KEY,
    apns_entitlement_state,
    app_attest_entitlement_state,
    distribution_entitlements,
    live_activity_signing,
)

bundle = os.environ["OX_IOS_BUNDLE_ID"]
work = Path(sys.argv[2])
app = plistlib.loads(Path(sys.argv[1]).read_bytes())
profile = plistlib.loads((work / "profile.plist").read_bytes())
if app["CFBundleIdentifier"] != bundle:
    sys.exit(f"The app must match the App Store Connect bundle identifier {bundle}.")
entitlements = profile["Entitlements"]
now = datetime.datetime.now(datetime.timezone.utc)
try:
    signing_entitlements = distribution_entitlements(bundle, profile, now)
    profile_certificates = set(profile["DeveloperCertificates"])
    if sys.argv[4]:
        widget = plistlib.loads(Path(sys.argv[4]).read_bytes())
        widget_profile = plistlib.loads((work / "widget-profile.plist").read_bytes())
        widget_entitlements, profile_certificates = live_activity_signing(
            app, widget, profile, widget_profile, now
        )
        (work / "widget-entitlements.plist").write_bytes(plistlib.dumps(widget_entitlements))
except ValueError as error:
    sys.exit(str(error))

require_apns = os.environ.get("OX_IOS_REQUIRE_PRODUCTION_APNS", "")
if require_apns not in ("", "0", "1"):
    sys.exit("Set OX_IOS_REQUIRE_PRODUCTION_APNS to 0 or 1.")
profile_apns_state = apns_entitlement_state(entitlements)
print(f"App Store Connect profile APNs entitlement is {profile_apns_state}.", file=sys.stderr)
if require_apns == "1":
    if profile_apns_state != "production":
        sys.exit("The APNs pilot requires an App Store Connect profile with aps-environment=production.")
    signing_entitlements["aps-environment"] = "production"

# App Attest proves to the OX relay gate that this is the signed OX app.
# TestFlight and App Store builds use the production App Attest environment even
# without the entitlement; the profile carries it once the App ID has the App
# Attest capability, and then the app is signed with it.
require_app_attest = os.environ.get("OX_IOS_REQUIRE_APP_ATTEST", "")
if require_app_attest not in ("", "0", "1"):
    sys.exit("Set OX_IOS_REQUIRE_APP_ATTEST to 0 or 1.")
profile_app_attest_state = app_attest_entitlement_state(entitlements)
print(f"App Store Connect profile App Attest entitlement is {profile_app_attest_state}.", file=sys.stderr)
if profile_app_attest_state == "production":
    signing_entitlements[APP_ATTEST_KEY] = "production"
elif require_app_attest == "1":
    sys.exit("App Attest requires an App Store Connect profile that allows the production environment.")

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

if [[ -n "$widget_info" ]]; then
    codesign --force --sign "$identity" --keychain "$keychain" --generate-entitlement-der \
      --entitlements "$work/widget-entitlements.plist" "$widget"
    codesign --verify --strict --verbose=2 "$widget"
fi
codesign --force --sign "$identity" --keychain "$keychain" --generate-entitlement-der \
  --entitlements "$work/entitlements.plist" "$app"
codesign --verify --strict --verbose=2 "$app"

signed_apns_state=unavailable
signed_app_attest_state=unavailable
# The display command and plist reader can emit app details in diagnostics.
if codesign -d --entitlements - --xml "$app" 2>/dev/null > "$work/signed-entitlements.plist"; then
    signed_states="$(python3 -B - "$work/signed-entitlements.plist" "$script_dir" 2>/dev/null <<'PY'
import plistlib
import sys
from pathlib import Path

sys.path.insert(0, sys.argv[2])
from ios_provisioning import apns_entitlement_state, app_attest_entitlement_state

entitlements = plistlib.loads(Path(sys.argv[1]).read_bytes())
print(apns_entitlement_state(entitlements), app_attest_entitlement_state(entitlements))
PY
)" || signed_states="unavailable unavailable"
    read -r signed_apns_state signed_app_attest_state <<< "$signed_states"
fi
echo "Signed TestFlight app APNs entitlement is ${signed_apns_state}."
echo "Signed TestFlight app App Attest entitlement is ${signed_app_attest_state:-unavailable}."
if [[ "${OX_IOS_REQUIRE_APP_ATTEST:-}" == 1 && "${signed_app_attest_state:-}" != production ]]; then
    echo "The signed TestFlight app is missing com.apple.developer.devicecheck.appattest-environment=production." >&2
    exit 1
fi
if [[ "${OX_IOS_REQUIRE_PRODUCTION_APNS:-}" == 1 ]]; then
    if [[ "$signed_apns_state" != production ]]; then
        echo "The signed TestFlight app is missing aps-environment=production." >&2
        exit 1
    fi
    echo "Verified aps-environment=production in the signed TestFlight app."
fi
ditto -c -k --keepParent "$payload" "$output"
