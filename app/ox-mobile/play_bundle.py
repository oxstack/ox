#!/usr/bin/env python3
"""Deliver and verify an OX Mobile Android App Bundle on a Google Play track.

The publisher only talks to the fixed Play and OAuth hosts below. A service
account JSON supplies the signing key; it is written to a private temporary
file for the single openssl call and removed afterwards. Tokens and response
bodies never reach stdout, stderr or a command line.

`deliver` is idempotent and retry-safe:

* the exact version code already on the track, with the expected version name,
  is reported as delivered and nothing is uploaded;
* a code that is not higher than any code already used by the app is refused,
  so a late retry cannot replace a newer build;
* after committing, a second, independent read of the track must contain the
  exact version code and version name before the command exits successfully.

`verify` makes the same read-only check for a build recorded by CI. It exits 0
only when the exact build is on the track, 2 when the build is permanently
absent or superseded, and 1 while the answer is still unknown.
"""

import argparse
import base64
import http.client
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.parse

API_HOST = "androidpublisher.googleapis.com"
API_PREFIX = "/androidpublisher/v3/applications"
TOKEN_HOST = "oauth2.googleapis.com"
TOKEN_PATH = "/token"
TOKEN_URL = "https://oauth2.googleapis.com/token"
SCOPE = "https://www.googleapis.com/auth/androidpublisher"
GRANT = "urn:ietf:params:oauth:grant-type:jwt-bearer"

APP_ID = re.compile(r"[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)+")
EDIT_ID = re.compile(r"[A-Za-z0-9_-]{1,128}")
TRACK = re.compile(r"[A-Za-z][A-Za-z0-9_.-]{0,63}")
VERSION_CODE = re.compile(r"[1-9][0-9]{0,9}")
VERSION_NAME = re.compile(r"[0-9A-Za-z][0-9A-Za-z._+-]{0,127}")
ACCESS_TOKEN = re.compile(r"[A-Za-z0-9._-]{16,4096}")
SA_EMAIL = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
REASON = re.compile(r"[A-Za-z0-9_.-]{1,64}")
MAX_JSON = 1024 * 1024
MAX_SERVICE_ACCOUNT = 64 * 1024
MAX_UPLOAD = 1024 * 1024 * 1024
MAX_VERSION_CODE = 2_100_000_000


class PlayError(Exception):
    """A fixed diagnostic that is safe to show in a release log."""

    def __init__(self, message, *, status=None, reason=None, retryable=False):
        super().__init__(message)
        self.status = status
        self.reason = reason if reason and REASON.fullmatch(reason) else None
        self.retryable = retryable


class TransportError(PlayError):
    def __init__(self, host):
        super().__init__(f"could not reach {host}", retryable=True)


class ResponseError(PlayError):
    def __init__(self, status, reason=None):
        safe = reason if reason and REASON.fullmatch(reason) else None
        transient = (
            status in (408, 429)
            or status >= 500
            or safe in ("rateLimitExceeded", "backendError", "concurrentEditError")
            or (status == 409 and safe is None)
        )
        super().__init__(
            f"the Play API answered HTTP {status}"
            + (f" ({safe})" if safe else ""),
            status=status,
            reason=safe,
            retryable=transient,
        )


def note(message):
    print(f"play_bundle.py: {message}", file=sys.stderr)


def json_body(raw):
    if len(raw) > MAX_JSON:
        raise PlayError("the Play API reply is too large")
    try:
        value = json.loads(raw)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise PlayError("the Play API replied with invalid JSON") from error
    if not isinstance(value, dict):
        raise PlayError("the Play API reply is not an object")
    return value


def error_reason(raw):
    """Return the first machine-readable Play error reason, or None."""
    try:
        error = json.loads(raw).get("error", {})
    except (UnicodeDecodeError, json.JSONDecodeError, AttributeError):
        return None
    reasons = error.get("errors") if isinstance(error, dict) else None
    if isinstance(reasons, list):
        for item in reasons:
            if isinstance(item, dict) and isinstance(item.get("reason"), str):
                return item["reason"]
    return None


def https_request(host, method, path, headers, body, *, timeout=60):
    """One HTTPS request to a fixed host, with no redirect following."""
    connection = http.client.HTTPSConnection(host, timeout=timeout)
    try:
        connection.request(method, path, body=body, headers=headers)
        response = connection.getresponse()
        payload = response.read(MAX_JSON + 1)
        return response.status, payload
    except (OSError, http.client.HTTPException) as error:
        raise TransportError(host) from error
    finally:
        connection.close()


def service_account(path):
    try:
        with open(path, "rb") as handle:
            raw = handle.read(MAX_SERVICE_ACCOUNT + 1)
    except OSError as error:
        raise PlayError("cannot read the Google Play service account") from error
    if len(raw) > MAX_SERVICE_ACCOUNT:
        raise PlayError("the Google Play service account file is too large")
    try:
        account = json.loads(raw)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise PlayError("the Google Play service account is not valid JSON") from error
    if not isinstance(account, dict):
        raise PlayError("the Google Play service account is not an object")
    email = account.get("client_email")
    key = account.get("private_key")
    token_uri = account.get("token_uri")
    if not isinstance(email, str) or not SA_EMAIL.fullmatch(email):
        raise PlayError("the Google Play service account has no client email")
    if (
        not isinstance(key, str)
        or not key.startswith("-----BEGIN PRIVATE KEY-----")
        or not key.rstrip().endswith("-----END PRIVATE KEY-----")
        or "\0" in key
    ):
        raise PlayError("the Google Play service account has no private key")
    if token_uri != TOKEN_URL:
        raise PlayError("the Google Play service account names another token endpoint")
    return email, key


def b64url(raw):
    return base64.urlsafe_b64encode(raw).rstrip(b"=")


def signed_assertion(email, key, now=None):
    """Return a short-lived RS256 JWT for the Play publisher scope."""
    issued = int(time.time() if now is None else now)
    header = {"alg": "RS256", "typ": "JWT"}
    claims = {"iss": email, "scope": SCOPE, "aud": TOKEN_URL, "iat": issued, "exp": issued + 3600}
    unsigned = b".".join(
        b64url(json.dumps(part, separators=(",", ":")).encode())
        for part in (header, claims)
    )
    if shutil.which("openssl") is None:
        raise PlayError("openssl is unavailable")
    directory = tempfile.mkdtemp(prefix="ox-play-key.")
    try:
        os.chmod(directory, 0o700)
        key_file = os.path.join(directory, "key.pem")
        descriptor = os.open(key_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(descriptor, "w", encoding="ascii") as handle:
            handle.write(key + "\n")
        try:
            signature = subprocess.run(
                ["openssl", "dgst", "-sha256", "-sign", key_file],
                input=unsigned,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                check=True,
                timeout=10,
            ).stdout
        except (OSError, subprocess.SubprocessError) as error:
            raise PlayError("could not sign the Google Play token request") from error
    finally:
        shutil.rmtree(directory, ignore_errors=True)
    return (unsigned + b"." + b64url(signature)).decode("ascii")


def access_token(service_account_path):
    email, key = service_account(service_account_path)
    assertion = signed_assertion(email, key)
    body = urllib.parse.urlencode({"grant_type": GRANT, "assertion": assertion}).encode()
    status, payload = https_request(
        TOKEN_HOST,
        "POST",
        TOKEN_PATH,
        {"Content-Type": "application/x-www-form-urlencoded", "Accept": "application/json"},
        body,
    )
    if status != 200:
        raise ResponseError(status)
    document = json_body(payload)
    token = document.get("access_token")
    expires = document.get("expires_in")
    if isinstance(expires, str) and expires.isdigit():
        expires = int(expires)
    if not isinstance(token, str) or not ACCESS_TOKEN.fullmatch(token):
        raise PlayError("the token endpoint returned no access token")
    if not isinstance(expires, int) or not 0 < expires <= 24 * 60 * 60:
        raise PlayError("the token endpoint returned an unexpected lifetime")
    return token, int(time.time()) + min(expires, 3000)


class Publisher:
    """A Google Play Developer Publishing API v3 client for one app."""

    def __init__(self, service_account_path, app_id):
        if not isinstance(app_id, str) or not APP_ID.fullmatch(app_id):
            raise PlayError("the Android application id is invalid")
        self.app_id = app_id
        self.service_account_path = service_account_path
        self._token = None
        self._expires = 0

    def token(self, refresh=False):
        if refresh or self._token is None or time.time() >= self._expires:
            self._token, self._expires = access_token(self.service_account_path)
        return self._token

    def call(self, method, suffix, body=None, *, upload=None):
        path = f"{API_PREFIX}/{urllib.parse.quote(self.app_id, safe='')}/edits{suffix}"
        headers = {"Authorization": f"Bearer {self.token()}", "Accept": "application/json"}
        payload = None
        if upload is not None:
            path = "/upload" + path
            try:
                size = os.fstat(upload.fileno()).st_size
            except OSError as error:
                raise PlayError("cannot read the app bundle") from error
            if not 0 < size <= MAX_UPLOAD:
                raise PlayError("the app bundle size is not supported")
            headers["Content-Type"] = "application/octet-stream"
            headers["Content-Length"] = str(size)
            payload = upload
        elif body is not None:
            payload = json.dumps(body, separators=(",", ":")).encode()
            headers["Content-Type"] = "application/json"
        status, raw = https_request(API_HOST, method, path, headers, payload)
        if status == 401:
            # A short-lived token can expire between the read and the write.
            if upload is not None:
                upload.seek(0)
            headers["Authorization"] = f"Bearer {self.token(refresh=True)}"
            status, raw = https_request(API_HOST, method, path, headers, payload)
        if status == 404 and method == "GET" and "/tracks/" in suffix:
            return None
        if status < 200 or status >= 300:
            raise ResponseError(status, error_reason(raw))
        if not raw:
            return {}
        return json_body(raw)

    def create_edit(self):
        for attempt in range(3):
            try:
                document = self.call("POST", "")
                edit = document.get("id")
                if not isinstance(edit, str) or not EDIT_ID.fullmatch(edit):
                    raise PlayError("the Play API returned an unusable edit id")
                return edit
            except ResponseError as error:
                if error.reason == "concurrentEditError" and attempt < 2:
                    time.sleep(2 * (attempt + 1))
                    continue
                raise
        raise PlayError("could not open a Play edit")

    def delete_edit(self, edit):
        try:
            self.call("DELETE", f"/{edit}")
        except PlayError as error:
            note(f"could not discard Play edit ({error})")

    def releases(self, releases):
        if not isinstance(releases, list):
            raise PlayError("the Play API returned an unexpected track")
        result = []
        for release in releases:
            if not isinstance(release, dict):
                raise PlayError("the Play API returned an unexpected release")
            codes = release.get("versionCodes", [])
            if not isinstance(codes, list):
                raise PlayError("the Play API returned an unexpected version code")
            normalized = []
            for code in codes:
                if isinstance(code, bool):
                    raise PlayError("the Play API returned an unexpected version code")
                if isinstance(code, int) and code > 0:
                    normalized.append(str(code))
                elif isinstance(code, str) and code.isdigit():
                    normalized.append(code)
                else:
                    raise PlayError("the Play API returned an unexpected version code")
            result.append({
                "name": release.get("name") if isinstance(release.get("name"), str) else "",
                "status": release.get("status") if isinstance(release.get("status"), str) else "",
                "version_codes": normalized,
            })
        return result

    def track(self, edit, track):
        document = self.call("GET", f"/{edit}/tracks/{track}")
        if document is None:
            return []
        return self.releases(document.get("releases", []))

    def read_track(self, track):
        edit = self.create_edit()
        try:
            return self.track(edit, track)
        finally:
            self.delete_edit(edit)

    def read_tracks(self):
        """Return every track's releases, so a code is checked against all."""
        edit = self.create_edit()
        try:
            document = self.call("GET", f"/{edit}/tracks")
            if document is None:
                return {}
            tracks = document.get("tracks", [])
            if not isinstance(tracks, list):
                raise PlayError("the Play API returned an unexpected track list")
            result = {}
            for track in tracks:
                if not isinstance(track, dict):
                    raise PlayError("the Play API returned an unexpected track")
                name = track.get("track")
                if not isinstance(name, str) or not TRACK.fullmatch(name):
                    raise PlayError("the Play API returned an unexpected track name")
                result[name] = self.releases(track.get("releases", []))
            return result
        finally:
            self.delete_edit(edit)

    def upload_bundle(self, edit, bundle):
        try:
            handle = open(bundle, "rb")
        except OSError as error:
            raise PlayError("cannot read the app bundle") from error
        with handle:
            document = self.call("POST", f"/{edit}/bundles?uploadType=media", upload=handle)
        code = document.get("versionCode")
        if isinstance(code, str) and code.isdigit():
            code = int(code)
        if isinstance(code, bool) or not isinstance(code, int) or code <= 0:
            raise PlayError("the Play API did not report the uploaded version code")
        return code

    def set_release(self, edit, track, version_name, version_code):
        body = {
            "track": track,
            "releases": [{
                "name": version_name,
                "versionCodes": [str(version_code)],
                "status": "completed",
            }],
        }
        self.call("PUT", f"/{edit}/tracks/{track}", body=body)

    def commit(self, edit):
        self.call("POST", f"/{edit}:commit")


def code_on_track(releases, version_code, *, active=False):
    wanted = str(version_code)
    for release in releases:
        if wanted in release["version_codes"] and (
            not active or release["status"] in ("completed", "inProgress")
        ):
            return release
    return None


def highest_code(releases):
    return max(
        (int(code) for release in releases for code in release["version_codes"]),
        default=0,
    )


def delivered(publisher, track, version_code, version_name):
    release = code_on_track(publisher.read_track(track), version_code, active=True)
    return release is not None and release["name"] == version_name


def deliver(publisher, bundle, track, version_code, version_name):
    tracks = publisher.read_tracks()
    releases = tracks.get(track, [])
    current = code_on_track(releases, version_code, active=True)
    if current is not None:
        if current["name"] != version_name:
            raise PlayError(
                f"version code {version_code} is already on {track} "
                f"as {current['name'] or 'an unnamed release'}"
            )
        print(f"Version code {version_code} ({version_name}) is already on {track}.")
        return
    newer = max((highest_code(track_releases) for track_releases in tracks.values()), default=0)
    if newer >= version_code:
        raise PlayError(
            f"version code {version_code} is not higher than {newer} already used by the app"
        )

    edit = publisher.create_edit()
    try:
        uploaded = publisher.upload_bundle(edit, bundle)
        if uploaded != version_code:
            raise PlayError(
                f"the uploaded bundle is version code {uploaded}, expected {version_code}"
            )
        publisher.set_release(edit, track, version_name, version_code)
        publisher.commit(edit)
    except BaseException:
        publisher.delete_edit(edit)
        raise
    if not delivered(publisher, track, version_code, version_name):
        raise PlayError(
            f"the committed version code {version_code} is not visible on {track}",
            retryable=True,
        )
    print(f"Delivered version code {version_code} ({version_name}) to {track}.")


def verify(publisher, track, version_code, version_name, uploaded_at=None):
    releases = publisher.read_track(track)
    current = code_on_track(releases, version_code, active=True)
    if current is not None:
        if current["name"] != version_name:
            return "MISMATCH", f"version code {version_code} on {track} is {current['name'] or 'unnamed'}"
        return "DELIVERED", f"version code {version_code} ({version_name}) is on {track}"
    newer = highest_code(releases)
    if newer > version_code:
        return "SUPERSEDED", f"version code {newer} is already on {track}"
    if uploaded_at is not None and time.time() - uploaded_at >= 30 * 60:
        return "MISSING", f"version code {version_code} did not appear on {track} within 30 minutes"
    return "PENDING", f"version code {version_code} is not visible on {track} yet"


def newest_completed(releases):
    """The highest version code in a fully rolled-out release, with its name."""
    best = None
    for release in releases:
        if release["status"] != "completed":
            continue
        for code in release["version_codes"]:
            if best is None or int(code) > best[0]:
                best = (int(code), release["name"])
    return best


def promote(publisher, source, target, *, dry_run=False):
    """Put the newest build of `source` on `target` when `target` is older.

    The build is already on Play, so nothing is uploaded: the target track's
    release is replaced by that version code. A build that `target` has, or an
    older one, is never put back.
    """
    if source == target:
        raise PlayError("the source and target tracks must differ")
    edit = publisher.create_edit()
    try:
        newest = newest_completed(publisher.track(edit, source))
        current = highest_code(publisher.track(edit, target))
        if newest is None:
            print(f"{source} has no completed release to promote.")
            publisher.delete_edit(edit)
            return "NOTHING"
        code, name = newest
        if current >= code:
            print(f"{target} already has version code {current}; {source} has {code}.")
            publisher.delete_edit(edit)
            return "CURRENT"
        if dry_run:
            print(f"Would promote version code {code} ({name}) from {source} to {target}.")
            publisher.delete_edit(edit)
            return "WOULD_PROMOTE"
        publisher.set_release(edit, target, name, code)
        publisher.commit(edit)
    except BaseException:
        publisher.delete_edit(edit)
        raise
    if not delivered(publisher, target, code, name):
        raise PlayError(
            f"the promoted version code {code} is not visible on {target}",
            retryable=True,
        )
    print(f"Promoted version code {code} ({name}) from {source} to {target}.")
    return "PROMOTED"


def version_code_arg(value):
    if not isinstance(value, str) or not VERSION_CODE.fullmatch(value):
        raise argparse.ArgumentTypeError("expected a positive version code")
    code = int(value)
    if code <= 0 or code > MAX_VERSION_CODE:
        raise argparse.ArgumentTypeError("expected a positive version code")
    return code


def positive_epoch(value):
    try:
        epoch = int(value)
    except (TypeError, ValueError):
        raise argparse.ArgumentTypeError("expected a Unix timestamp") from None
    if epoch <= 0:
        raise argparse.ArgumentTypeError("expected a Unix timestamp")
    return epoch


def write_receipt(path, source_sha, version_code, version_name):
    if not isinstance(source_sha, str) or not re.fullmatch(r"[0-9a-f]{40}", source_sha):
        raise PlayError("the source commit is not a full SHA")
    receipt = {
        "sha": source_sha,
        "version_code": version_code,
        "version_name": version_name,
        "uploaded_at": int(time.time()),
    }
    directory = os.path.dirname(os.path.abspath(path))
    try:
        os.makedirs(directory, exist_ok=True)
        descriptor, temporary = tempfile.mkstemp(prefix=".android-submission.", dir=directory)
    except OSError as error:
        raise PlayError("cannot write the delivery receipt") from error
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            json.dump(receipt, handle, separators=(",", ":"))
            handle.write("\n")
        os.replace(temporary, path)
    except BaseException as error:
        try:
            os.unlink(temporary)
        except OSError:
            pass
        if isinstance(error, OSError):
            raise PlayError("cannot write the delivery receipt") from error
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app-id", default="dev.ox.mobile")
    parser.add_argument("--track", default="internal")
    parser.add_argument("--service-account", required=True)
    parser.add_argument("--version-code", type=version_code_arg)
    parser.add_argument("--version-name")
    commands = parser.add_subparsers(dest="command", required=True)
    deliver_parser = commands.add_parser("deliver")
    deliver_parser.add_argument("bundle")
    deliver_parser.add_argument("--receipt")
    deliver_parser.add_argument("--source-sha")
    verify_parser = commands.add_parser("verify")
    verify_parser.add_argument("--uploaded-at", type=positive_epoch)
    verify_parser.add_argument("--json", action="store_true")
    promote_parser = commands.add_parser("promote")
    promote_parser.add_argument("--from", dest="source", default="internal")
    promote_parser.add_argument("--to", dest="target", required=True)
    promote_parser.add_argument("--dry-run", action="store_true")
    commands.add_parser("tracks")
    args = parser.parse_args()
    if args.command == "tracks":
        tracks = ()
    elif args.command == "promote":
        tracks = (args.source, args.target)
    else:
        tracks = (args.track,)
        if args.version_code is None or args.version_name is None:
            print("play_bundle.py: --version-code and --version-name are required.", file=sys.stderr)
            return 2
    if not all(TRACK.fullmatch(track) for track in tracks):
        print("play_bundle.py: the track name is invalid.", file=sys.stderr)
        return 1
    if args.command not in ("promote", "tracks") and not VERSION_NAME.fullmatch(args.version_name):
        print("play_bundle.py: the version name is invalid.", file=sys.stderr)
        return 1
    def timed_out(*_):
        raise TimeoutError()

    signal.signal(signal.SIGALRM, timed_out)
    signal.alarm(600)
    try:
        publisher = Publisher(args.service_account, args.app_id)
        if args.command == "tracks":
            for name, releases in sorted(publisher.read_tracks().items()):
                print(f"{name}: highest version code {highest_code(releases) or 'none'}")
            return 0
        if args.command == "promote":
            promote(publisher, args.source, args.target, dry_run=args.dry_run)
            return 0
        if args.command == "deliver":
            if args.receipt:
                if not args.source_sha:
                    raise PlayError("a delivery receipt needs the source commit")
                write_receipt(args.receipt, args.source_sha, args.version_code, args.version_name)
            deliver(publisher, args.bundle, args.track, args.version_code, args.version_name)
            return 0
        state, message = verify(
            publisher, args.track, args.version_code, args.version_name, args.uploaded_at
        )
        if args.json:
            print(json.dumps({"state": state, "version_code": args.version_code, "message": message}))
        else:
            print(message)
        return 0 if state == "DELIVERED" else 1 if state == "PENDING" else 2
    except PlayError as error:
        if args.command == "verify" and args.json:
            print(json.dumps({"state": "UNAVAILABLE", "version_code": args.version_code, "message": str(error)}))
        print(f"play_bundle.py: {error}", file=sys.stderr)
        return 1 if error.retryable else 2
    except TimeoutError:
        if args.command == "verify" and args.json:
            print(json.dumps({"state": "UNAVAILABLE", "version_code": args.version_code, "message": "timed out"}))
        print("play_bundle.py: the Play API request timed out.", file=sys.stderr)
        return 1
    finally:
        signal.alarm(0)


if __name__ == "__main__":
    sys.exit(main())
