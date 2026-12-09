#!/usr/bin/env python3
"""Report an uploaded build's processing state and optional internal beta state."""

import base64
from contextlib import contextmanager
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
BETA_ROUTE = "/v1/buildBetaDetails"
BUNDLE_ID = "dev.ox.mobile"
APP_QUERY = {"filter[bundleId]": BUNDLE_ID, "fields[apps]": "bundleId"}
BUILD_NUMBER = re.compile(r"[0-9]{1,20}\.[0-9]{1,10}")
RESOURCE_ID = re.compile(r"[A-Za-z0-9-]{1,128}")
MAX_REPLY = 256 * 1024
PROCESSING_STATES = {"PROCESSING", "FAILED", "INVALID", "VALID"}
INTERNAL_BETA_STATES = {
    "PROCESSING",
    "PROCESSING_EXCEPTION",
    "MISSING_EXPORT_COMPLIANCE",
    "READY_FOR_BETA_TESTING",
    "IN_BETA_TESTING",
    "EXPIRED",
    "IN_EXPORT_COMPLIANCE_REVIEW",
}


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
    # App Store Connect matches filters and field selectors in the scope.
    # Pagination parameters such as limit are ignored.
    scope = f"GET {route}"
    if query:
        scope += "?" + urllib.parse.urlencode(query, safe="[],")
    return _sign_token(key, key_id, issuer, 300, [scope])


def write_token(key, key_id, issuer):
    # Apple supports only GET in the scope claim. A write uses the API key's
    # role and a separate short-lived token minted immediately before the call.
    return _sign_token(key, key_id, issuer, 120, None)


def _sign_token(key, key_id, issuer, lifetime, scope):
    now = int(time.time())
    header = {"alg": "ES256", "kid": key_id, "typ": "JWT"}
    payload = {
        "iss": issuer,
        "iat": now,
        "exp": now + lifetime,
        "aud": "appstoreconnect-v1",
    }
    if scope is not None:
        payload["scope"] = scope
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


def get(route, query, bearer, limit=2):
    # A fixed HTTPS origin and no redirect following keep the bearer token
    # out of other requests, command arguments, and workflow logs.
    connection = http.client.HTTPSConnection(API_HOST, timeout=8)
    try:
        target = route + "?" + urllib.parse.urlencode(query | {"limit": str(limit)})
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


def send(method, route, body, bearer):
    """POST or PATCH one JSON:API document; return the reply's `data`.

    A relationship change answers 204 with no document; that returns None.
    """
    connection = http.client.HTTPSConnection(API_HOST, timeout=8)
    try:
        connection.request(
            method, route, body=json.dumps(body).encode(),
            headers={
                "Authorization": f"Bearer {bearer}",
                "Accept": "application/json",
                "Content-Type": "application/json",
            },
        )
        response = connection.getresponse()
        if response.status not in (200, 201, 204):
            raise LookupResponseError(response.status)
        if response.status == 204:
            return None
        reply = response.read(MAX_REPLY + 1)
        if len(reply) > MAX_REPLY:
            raise ValueError("App Store Connect reply is too large")
        return json.loads(reply)["data"]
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
    if not RESOURCE_ID.fullmatch(application):
        raise ValueError("Unexpected App Store Connect app ID")
    return application


def build_query(application, number):
    return {
        "filter[app]": application,
        "filter[version]": number,
        "fields[builds]": "version,processingState",
    }


def build_processing(number, query, bearer):
    rows = get(BUILD_ROUTE, query, bearer)
    if not rows:
        return "NOT_VISIBLE", None
    if len(rows) != 1 or rows[0]["attributes"]["version"] != number:
        raise ValueError("Could not identify the uploaded OX Mobile build")
    state = rows[0]["attributes"]["processingState"]
    if state not in PROCESSING_STATES:
        raise ValueError("Unexpected build processing state")
    return state, rows[0].get("id")


def internal_beta_query(build):
    if not isinstance(build, str) or not RESOURCE_ID.fullmatch(build):
        raise ValueError("Unexpected App Store Connect build ID")
    return {"filter[build]": build, "fields[buildBetaDetails]": "internalBuildState"}


def internal_beta_state(build, key, key_id, issuer):
    with verification("validating the App Store Connect build ID"):
        query = internal_beta_query(build)
    with verification("signing the read-only internal beta API token"):
        bearer = token(key, key_id, issuer, BETA_ROUTE, query)
    with verification("looking up internal beta status"):
        rows = get(BETA_ROUTE, query, bearer)
        if len(rows) != 1 or rows[0]["type"] != "buildBetaDetails":
            raise ValueError("Could not identify the build beta detail")
        state = rows[0]["attributes"]["internalBuildState"]
        if state not in INTERNAL_BETA_STATES:
            raise ValueError("Unexpected internal beta state")
        return state


@contextmanager
def verification(stage):
    try:
        yield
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


def check(source, key, key_id, issuer, *, by_number=False):
    with verification("reading the build number" if by_number else "reading the signed IPA"):
        if by_number:
            if not BUILD_NUMBER.fullmatch(source):
                raise ValueError("Unexpected OX Mobile build number")
            number = source
        else:
            number = build_number(source)
    with verification("signing the read-only API token"):
        bearer = token(key, key_id, issuer, APP_ROUTE, APP_QUERY)
    with verification("looking up the OX Mobile app"):
        application = app_id(bearer)
    query = build_query(application, number)
    with verification("signing the read-only build API token"):
        bearer = token(key, key_id, issuer, BUILD_ROUTE, query)
    with verification("looking up the uploaded build"):
        deadline = time.monotonic() + 90
        while True:
            state, build = build_processing(number, query, bearer)
            if state in {"FAILED", "INVALID", "VALID"} or time.monotonic() + 15 >= deadline:
                return number, state, build
            time.sleep(15)


def timed_out(*_):
    raise TimeoutError("App Store Connect status check timed out")


def main():
    args = sys.argv[1:]
    if args[:1] == ["--number-from-ipa"] and len(args) == 2:
        print(build_number(args[1]))
        return 0
    machine = args[:1] == ["--json"]
    if machine:
        args = args[1:]
    internal_beta = args[:1] == ["--internal-beta"]
    by_number = internal_beta or args[:1] == ["--build"]
    if by_number:
        args = args[1:]
    if len(args) != 4:
        print(
            "Usage: check-testflight-processing.py "
            "IPA|--build NUMBER|--internal-beta NUMBER KEY KEY_ID ISSUER"
        )
        return 1
    signal.signal(signal.SIGALRM, timed_out)
    signal.alarm(110)
    try:
        number, state, build = check(*args, by_number=by_number)
    except VerificationError as error:
        if machine:
            print(json.dumps({"state": "UNAVAILABLE"}))
        print(f"App Store Connect processing status could not be verified while {error}.", file=sys.stderr if machine else sys.stdout)
        return 1
    except TimeoutError:
        if machine:
            print(json.dumps({"state": "UNAVAILABLE"}))
        print("App Store Connect processing status check timed out.", file=sys.stderr if machine else sys.stdout)
        return 1
    finally:
        signal.alarm(0)
    if machine:
        print(json.dumps({"number": number, "state": state}))
        return int(state in {"FAILED", "INVALID"})
    if state == "NOT_VISIBLE":
        print(f"App Store Connect has not listed OX Mobile build {number} yet.")
    else:
        print(f"App Store Connect processing for OX Mobile build {number} is {state}.")
    if internal_beta and state == "VALID":
        # Let the status read complete even if processing took its full budget.
        signal.alarm(15)
        try:
            beta_state = internal_beta_state(build, *args[1:])
        except VerificationError as error:
            print(f"App Store Connect internal beta status could not be verified while {error}.")
            return 1
        except TimeoutError:
            print("App Store Connect internal beta status check timed out.")
            return 1
        finally:
            signal.alarm(0)
        print(f"App Store Connect internal beta state for OX Mobile build {number} is {beta_state}.")
    return int(state in {"FAILED", "INVALID"})


if __name__ == "__main__":
    sys.exit(main())
