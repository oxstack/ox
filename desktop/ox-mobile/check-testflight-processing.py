#!/usr/bin/env python3
"""Report the processing state of the signed build accepted by App Store Connect."""

import base64
import http.client
import json
from pathlib import Path
import plistlib
import re
import signal
import subprocess
import sys
import time
import urllib.parse
from zipfile import BadZipFile, ZipFile

API_HOST = "api.appstoreconnect.apple.com"
APP_ROUTE = "/v1/apps"
BUILD_ROUTE = "/v1/builds"
BUNDLE_ID = "dev.ox.mobile"
APP_QUERY = {"filter[bundleId]": BUNDLE_ID, "fields[apps]": "bundleId"}
BUILD_NUMBER = re.compile(r"[0-9]{1,20}\.[0-9]{1,10}")
MAX_REPLY = 256 * 1024
PROCESSING_STATES = {"PROCESSING", "FAILED", "INVALID", "VALID"}


class LookupResponseError(ValueError):
    def __init__(self, status):
        self.status = status


class VerificationError(ValueError):
    """A fixed diagnostic safe to display in the release log."""


def base64url(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=")


def raw_signature(der):
    # OpenSSL emits a DER sequence of two integers. ES256 uses their
    # concatenation, with each P-256 scalar padded to 32 bytes.
    if len(der) < 8 or der[0] != 0x30 or der[1] != len(der) - 2:
        raise ValueError("Unexpected ES256 signature encoding")
    result = bytearray()
    offset = 2
    for _ in range(2):
        if offset + 2 > len(der) or der[offset] != 2:
            raise ValueError("Unexpected ES256 scalar")
        size = der[offset + 1]
        end = offset + 2 + size
        value = der[offset + 2:end]
        if not 1 <= size <= 33 or end > len(der) or value[0] & 0x80:
            raise ValueError("Unexpected ES256 scalar size")
        result.extend(int.from_bytes(value, "big").to_bytes(32, "big"))
        offset = end
    if offset != len(der):
        raise ValueError("Trailing bytes in ES256 signature")
    return result


def token(key, key_id, issuer, route, query):
    now = int(time.time())
    header = {"alg": "ES256", "kid": key_id, "typ": "JWT"}
    payload = {
        "iss": issuer,
        "iat": now,
        "exp": now + 300,
        "aud": "appstoreconnect-v1",
        # App Store Connect matches filters and field selectors in the scope.
        # Pagination parameters such as limit are ignored.
        "scope": [f"GET {route}?{urllib.parse.urlencode(query, safe='[],')}"],
    }
    unsigned = b".".join(
        base64url(json.dumps(part, separators=(",", ":")).encode())
        for part in (header, payload)
    )
    der = subprocess.run(
        ["/usr/bin/openssl", "dgst", "-sha256", "-sign", key],
        input=unsigned,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        check=True,
        timeout=5,
    ).stdout
    return (unsigned + b"." + base64url(raw_signature(der))).decode("ascii")


def get(route, query, bearer):
    # A fixed HTTPS origin and no redirect following keep the bearer token
    # out of other requests, command arguments, and workflow logs.
    connection = http.client.HTTPSConnection(API_HOST, timeout=8)
    try:
        target = route + "?" + urllib.parse.urlencode(query | {"limit": "2"})
        connection.request(
            "GET", target,
            headers={"Authorization": f"Bearer {bearer}", "Accept": "application/json"},
        )
        response = connection.getresponse()
        if response.status != 200:
            raise LookupResponseError(response.status)
        reply = response.read(MAX_REPLY + 1)
        if len(reply) > MAX_REPLY:
            raise ValueError("App Store Connect status reply is too large")
        result = json.loads(reply)["data"]
        if not isinstance(result, list):
            raise ValueError("Unexpected App Store Connect status reply")
        return result
    finally:
        connection.close()


def build_number(ipa):
    with ZipFile(ipa) as archive:
        info = archive.getinfo("Payload/OXGPUIProbe.app/Info.plist")
        if info.file_size > MAX_REPLY:
            raise ValueError("The signed Info.plist is too large")
        plist = plistlib.loads(archive.read(info))
    number = plist["CFBundleVersion"]
    if plist["CFBundleIdentifier"] != BUNDLE_ID or not BUILD_NUMBER.fullmatch(number):
        raise ValueError("Unexpected OX Mobile build identity")
    return number


def app_id(bearer):
    rows = get(APP_ROUTE, APP_QUERY, bearer)
    if len(rows) != 1 or rows[0]["attributes"]["bundleId"] != BUNDLE_ID:
        raise ValueError("Could not identify the OX Mobile app")
    application = rows[0]["id"]
    if not re.fullmatch(r"[A-Za-z0-9-]{1,128}", application):
        raise ValueError("Unexpected App Store Connect app ID")
    return application


def build_query(application, number):
    return {
        "filter[app]": application,
        "filter[version]": number,
        "fields[builds]": "version,processingState",
    }


def processing_state(number, query, bearer):
    rows = get(BUILD_ROUTE, query, bearer)
    if not rows:
        return "NOT_VISIBLE"
    if len(rows) != 1 or rows[0]["attributes"]["version"] != number:
        raise ValueError("Could not identify the uploaded OX Mobile build")
    state = rows[0]["attributes"]["processingState"]
    if state not in PROCESSING_STATES:
        raise ValueError("Unexpected build processing state")
    return state


def check(source, key, key_id, issuer, *, by_number=False):
    stage = "reading the build number" if by_number else "reading the signed IPA"
    try:
        if by_number:
            if not BUILD_NUMBER.fullmatch(source):
                raise ValueError("Unexpected OX Mobile build number")
            number = source
        else:
            number = build_number(source)
        stage = "signing the read-only API token"
        bearer = token(key, key_id, issuer, APP_ROUTE, APP_QUERY)
        stage = "looking up the OX Mobile app"
        application = app_id(bearer)
        query = build_query(application, number)
        stage = "signing the read-only build API token"
        bearer = token(key, key_id, issuer, BUILD_ROUTE, query)
        stage = "looking up the uploaded build"
        deadline = time.monotonic() + 90
        while True:
            state = processing_state(number, query, bearer)
            if state in {"FAILED", "INVALID", "VALID"} or time.monotonic() + 15 >= deadline:
                return number, state
            time.sleep(15)
    except LookupResponseError as error:
        raise VerificationError(f"{stage} (HTTP {error.status})") from None
    except (TimeoutError, subprocess.TimeoutExpired):
        raise VerificationError(f"{stage} (timed out)") from None
    except (
        OSError,
        ValueError,
        OverflowError,
        TypeError,
        KeyError,
        BadZipFile,
        plistlib.InvalidFileException,
        subprocess.SubprocessError,
        http.client.HTTPException,
    ):
        # Source exceptions may include local paths, response data, or account
        # details. The log contains only the fixed stage and safe HTTP status.
        raise VerificationError(stage) from None


def timed_out(*_):
    raise TimeoutError("App Store Connect status check timed out")


def main():
    args = sys.argv[1:]
    by_number = args[:1] == ["--build"]
    if by_number:
        args = args[1:]
    if len(args) != 4:
        print("Usage: check-testflight-processing.py IPA|--build NUMBER KEY KEY_ID ISSUER")
        return 1
    signal.signal(signal.SIGALRM, timed_out)
    signal.alarm(110)
    try:
        number, state = check(*args, by_number=by_number)
    except VerificationError as error:
        print(f"App Store Connect processing status could not be verified while {error}.")
        return 1
    finally:
        signal.alarm(0)
    if state == "NOT_VISIBLE":
        print(f"App Store Connect has not listed OX Mobile build {number} yet.")
    else:
        print(f"App Store Connect processing for OX Mobile build {number} is {state}.")
    return int(state in {"FAILED", "INVALID"})


if __name__ == "__main__":
    sys.exit(main())
