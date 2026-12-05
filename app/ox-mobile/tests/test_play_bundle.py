import base64
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    "play_bundle", Path(__file__).resolve().parents[1] / "play_bundle.py"
)
play = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(play)


def decode(value):
    return base64.urlsafe_b64decode(value + "=" * (-len(value) % 4))


class FakePublisher:
    def __init__(self, releases=None, uploaded_code=None):
        self.track_state = list(releases or [])
        self.uploaded_code = uploaded_code
        self.calls = []

    def read_track(self, track):
        self.calls.append(("read", track))
        return [dict(release) for release in self.track_state]

    def read_tracks(self):
        self.calls.append(("read-all",))
        return {"internal": [dict(release) for release in self.track_state]}

    def create_edit(self):
        self.calls.append(("create",))
        return "edit-1"

    def delete_edit(self, edit):
        self.calls.append(("delete", edit))

    def upload_bundle(self, edit, bundle):
        self.calls.append(("upload", edit, bundle))
        return self.uploaded_code

    def set_release(self, edit, track, version_name, version_code):
        self.calls.append(("track", edit, track, version_name, version_code))

    def commit(self, edit):
        self.calls.append(("commit", edit))
        for call in reversed(self.calls[:-1]):
            if call[0] == "track":
                self.track_state = [{
                    "name": call[3],
                    "status": "completed",
                    "version_codes": [str(call[4])],
                }]
                return
        self.fail("commit without a track update")


def release(name, *codes):
    return {"name": name, "status": "completed", "version_codes": [str(code) for code in codes]}


class DeliveryTests(unittest.TestCase):
    def test_the_exact_build_already_on_the_track_is_not_uploaded_again(self):
        publisher = FakePublisher([release("1.2.3-dev.40", 40001)], uploaded_code=40002)
        with patch("builtins.print"):
            play.deliver(publisher, "bundle.aab", "internal", 40001, "1.2.3-dev.40")
        self.assertEqual(publisher.calls, [("read-all",)])

    def test_retry_after_play_commits_but_the_response_and_receipt_are_lost(self):
        class LostResponse(FakePublisher):
            def commit(self, edit):
                super().commit(edit)
                raise play.TransportError(play.API_HOST)

        publisher = LostResponse(uploaded_code=40001)
        with self.assertRaises(play.TransportError):
            play.deliver(publisher, "bundle.aab", "internal", 40001, "1.2.3-dev.40")
        with patch("builtins.print"):
            play.deliver(publisher, "rebuilt.aab", "internal", 40001, "1.2.3-dev.40")
        self.assertEqual([call[0] for call in publisher.calls].count("upload"), 1)
        self.assertEqual(publisher.calls[-1], ("read-all",))

    def test_a_code_already_on_the_track_under_another_name_is_refused(self):
        publisher = FakePublisher([release("1.2.3-dev.39", 40001)], uploaded_code=40001)
        with self.assertRaisesRegex(play.PlayError, "1.2.3-dev.39"):
            play.deliver(publisher, "bundle.aab", "internal", 40001, "1.2.3-dev.40")
        self.assertEqual(publisher.calls, [("read-all",)])

    def test_a_late_retry_cannot_replace_a_newer_build(self):
        publisher = FakePublisher([release("1.2.4-dev.41", 41001)], uploaded_code=40002)
        with self.assertRaisesRegex(play.PlayError, "not higher than 41001"):
            play.deliver(publisher, "bundle.aab", "internal", 40002, "1.2.3-dev.40")
        self.assertEqual(publisher.calls, [("read-all",)])

    def test_a_higher_code_on_another_track_also_blocks_a_late_build(self):
        class MultiTrack(FakePublisher):
            def read_tracks(self):
                self.calls.append(("read-all",))
                return {"internal": [], "production": [release("1.0.0", 41001)]}

        publisher = MultiTrack(uploaded_code=40002)
        with self.assertRaisesRegex(play.PlayError, "not higher than 41001"):
            play.deliver(publisher, "bundle.aab", "internal", 40002, "1.2.3-dev.40")
        self.assertEqual(publisher.calls, [("read-all",)])

    def test_upload_commit_and_a_second_read_must_show_the_exact_build(self):
        publisher = FakePublisher(uploaded_code=40001)
        with patch("builtins.print"):
            play.deliver(publisher, "bundle.aab", "internal", 40001, "1.2.3-dev.40")
        self.assertEqual(publisher.calls, [
            ("read-all",),
            ("create",),
            ("upload", "edit-1", "bundle.aab"),
            ("track", "edit-1", "internal", "1.2.3-dev.40", 40001),
            ("commit", "edit-1"),
            ("read", "internal"),
        ])

    def test_a_bundle_that_reports_another_version_code_is_a_rejection(self):
        publisher = FakePublisher(uploaded_code=40002)
        with self.assertRaisesRegex(play.PlayError, "version code 40002"):
            play.deliver(publisher, "bundle.aab", "internal", 40001, "1.2.3-dev.40")
        self.assertEqual(publisher.calls, [
            ("read-all",),
            ("create",),
            ("upload", "edit-1", "bundle.aab"),
            ("delete", "edit-1"),
        ])

    def test_a_committed_edit_that_is_not_visible_is_retryable(self):
        class Hidden(FakePublisher):
            def commit(self, edit):
                self.calls.append(("commit", edit))

        publisher = Hidden(uploaded_code=40001)
        with self.assertRaises(play.PlayError) as raised:
            play.deliver(publisher, "bundle.aab", "internal", 40001, "1.2.3-dev.40")
        self.assertTrue(raised.exception.retryable)
        self.assertEqual(publisher.calls[-1], ("read", "internal"))

    def test_a_draft_or_halted_release_does_not_count_as_delivered(self):
        draft = {"name": "1.2.3-dev.40", "status": "draft", "version_codes": ["40001"]}
        publisher = FakePublisher([draft], uploaded_code=40001)
        with self.assertRaisesRegex(play.PlayError, "not higher than 40001"):
            play.deliver(publisher, "bundle.aab", "internal", 40001, "1.2.3-dev.40")
        self.assertEqual(play.verify(FakePublisher([draft]), "internal", 40001, "1.2.3-dev.40")[0],
                         "PENDING")


class Tracks(FakePublisher):
    """Two tracks read through one edit; a commit replaces the target's release."""

    def __init__(self, source, target):
        super().__init__()
        self.state = {"internal": list(source), "alpha": list(target)}

    def track(self, edit, track):
        self.calls.append(("read", edit, track))
        return [dict(release) for release in self.state.get(track, [])]

    def read_track(self, track):
        self.calls.append(("read", track))
        return [dict(release) for release in self.state.get(track, [])]

    def commit(self, edit):
        self.calls.append(("commit", edit))
        for call in reversed(self.calls[:-1]):
            if call[0] == "track":
                self.state[call[2]] = [{"name": call[3], "status": "completed", "version_codes": [str(call[4])]}]
                return


class PromotionTests(unittest.TestCase):
    def promote(self, publisher, **options):
        with patch("builtins.print"):
            return play.promote(publisher, "internal", "alpha", **options)

    def test_the_newest_internal_build_replaces_an_older_tester_build(self):
        publisher = Tracks([release("1.2.4-dev.41", 41001), release("1.2.3-dev.40", 40001)],
                           [release("1.2.3-dev.39", 39001)])
        self.assertEqual(self.promote(publisher), "PROMOTED")
        self.assertIn(("track", "edit-1", "alpha", "1.2.4-dev.41", 41001), publisher.calls)
        self.assertEqual(publisher.state["alpha"][0]["version_codes"], ["41001"])
        self.assertNotIn("upload", [call[0] for call in publisher.calls])

    def test_nothing_changes_when_the_testers_have_that_build_or_a_newer_one(self):
        for target in ([release("1.2.4-dev.41", 41001)], [release("1.2.5-dev.42", 42001)]):
            publisher = Tracks([release("1.2.4-dev.41", 41001)], target)
            self.assertEqual(self.promote(publisher), "CURRENT")
            self.assertNotIn("commit", [call[0] for call in publisher.calls])
            self.assertIn(("delete", "edit-1"), publisher.calls)

    def test_only_a_completed_internal_release_is_promoted(self):
        draft = {"name": "1.2.5-dev.42", "status": "draft", "version_codes": ["42001"]}
        publisher = Tracks([draft, release("1.2.4-dev.41", 41001)], [])
        self.assertEqual(self.promote(publisher), "PROMOTED")
        self.assertEqual(publisher.state["alpha"][0]["version_codes"], ["41001"])
        self.assertEqual(self.promote(Tracks([draft], [])), "NOTHING")

    def test_a_dry_run_reads_and_discards_the_edit(self):
        publisher = Tracks([release("1.2.4-dev.41", 41001)], [])
        self.assertEqual(self.promote(publisher, dry_run=True), "WOULD_PROMOTE")
        self.assertEqual([call[0] for call in publisher.calls], ["create", "read", "read", "delete"])

    def test_a_promotion_that_is_not_visible_afterwards_is_retryable(self):
        class Hidden(Tracks):
            def read_track(self, track):
                return []

        with self.assertRaises(play.PlayError) as raised:
            self.promote(Hidden([release("1.2.4-dev.41", 41001)], []))
        self.assertTrue(raised.exception.retryable)

    def test_a_track_cannot_be_promoted_onto_itself(self):
        with self.assertRaises(play.PlayError):
            play.promote(Tracks([], []), "internal", "internal")

    def test_promote_needs_no_version_but_deliver_still_does(self):
        script = Path(play.__file__)
        missing = subprocess.run(
            [sys.executable, str(script), "--service-account", "/nonexistent", "--track", "internal",
             "verify"], capture_output=True, text=True)
        self.assertEqual(missing.returncode, 2)
        self.assertIn("--version-code and --version-name are required", missing.stderr)
        bad = subprocess.run(
            [sys.executable, str(script), "--service-account", "/nonexistent", "promote", "--to", "a b"],
            capture_output=True, text=True)
        self.assertEqual(bad.returncode, 1)
        self.assertIn("track name is invalid", bad.stderr)


class VerificationTests(unittest.TestCase):
    def setUp(self):
        self.track = [release("1.2.3-dev.40", 40001)]

    def state(self, code, name, uploaded_at=None):
        return play.verify(FakePublisher(self.track), "internal", code, name, uploaded_at)[0]

    def test_verify_distinguishes_every_outcome(self):
        self.assertEqual(self.state(40001, "1.2.3-dev.40"), "DELIVERED")
        self.assertEqual(self.state(40001, "1.2.3-dev.41"), "MISMATCH")
        self.assertEqual(self.state(40000, "1.2.3-dev.39"), "SUPERSEDED")
        self.assertEqual(self.state(40002, "1.2.3-dev.42"), "PENDING")
        with patch.object(play.time, "time", return_value=2_000):
            self.assertEqual(self.state(40002, "1.2.3-dev.42", 1), "MISSING")

    def test_an_empty_track_has_no_highest_code(self):
        self.assertEqual(play.highest_code([]), 0)
        self.assertIsNone(play.code_on_track([], 1))


class SafetyTests(unittest.TestCase):
    def test_the_transport_uses_one_connection_and_a_bounded_read(self):
        calls = []

        class Response:
            status = 200

            def read(self, size):
                calls.append(("read", size))
                return b'{"ok":true}'

        class Connection:
            def __init__(self, host, timeout):
                calls.append(("connect", host, timeout))

            def request(self, method, path, body, headers):
                calls.append(("request", method, path, body, headers))

            def getresponse(self):
                return Response()

            def close(self):
                calls.append(("close",))

        with patch.object(play.http.client, "HTTPSConnection", Connection):
            self.assertEqual(
                play.https_request("androidpublisher.googleapis.com", "GET", "/x", {"A": "b"}, None),
                (200, b'{"ok":true}'),
            )
        self.assertEqual(calls[0], ("connect", "androidpublisher.googleapis.com", 60))
        self.assertEqual(calls[1], ("request", "GET", "/x", None, {"A": "b"}))
        self.assertEqual(calls[2], ("read", play.MAX_JSON + 1))
        self.assertEqual(calls[3], ("close",))

    def test_a_broken_connection_is_retryable(self):
        class Broken:
            def __init__(self, host, timeout):
                pass

            def request(self, *args, **kwargs):
                raise ConnectionResetError()

            def close(self):
                pass

        with patch.object(play.http.client, "HTTPSConnection", Broken):
            with self.assertRaises(play.TransportError) as raised:
                play.https_request("androidpublisher.googleapis.com", "GET", "/x", {}, None)
        self.assertTrue(raised.exception.retryable)

    def test_publisher_uses_the_fixed_api_path_for_every_edit_operation(self):
        calls = []

        def fake(host, method, path, headers, body, timeout=60):
            calls.append((host, method, path, headers.get("Content-Type")))
            if path.endswith("/edits"):
                return 200, b'{"id":"123"}'
            if "/bundles?uploadType=media" in path:
                return 200, b'{"versionCode":40001}'
            return 200, b"{}"

        with tempfile.TemporaryDirectory() as folder:
            bundle = Path(folder) / "bundle.aab"
            bundle.write_bytes(b"fixture bundle")
            publisher = play.Publisher("unused", "dev.ox.mobile")
            publisher._token = "fixture-token-000000"
            publisher._expires = time.time() + 600
            with patch.object(play, "https_request", side_effect=fake):
                edit = publisher.create_edit()
                self.assertEqual(publisher.upload_bundle(edit, bundle), 40001)
                publisher.set_release(edit, "internal", "1.2.3-dev.40", 40001)
                publisher.commit(edit)
                publisher.delete_edit(edit)
        self.assertEqual([call[0] for call in calls], [play.API_HOST] * 5)
        prefix = f"{play.API_PREFIX}/dev.ox.mobile/edits"
        self.assertEqual([call[2] for call in calls], [
            prefix,
            "/upload/androidpublisher/v3/applications/dev.ox.mobile/edits/123/bundles?uploadType=media",
            f"{prefix}/123/tracks/internal",
            f"{prefix}/123:commit",
            f"{prefix}/123",
        ])

    def test_track_listing_reads_every_track_through_one_edit(self):
        calls = []

        def fake(host, method, path, headers, body, timeout=60):
            calls.append((method, path))
            if path.endswith("/edits"):
                return 200, b'{"id":"123"}'
            if path.endswith("/tracks"):
                return 200, b'{"tracks":[{"track":"internal","releases":[]}]}'
            return 200, b"{}"

        publisher = play.Publisher("unused", "dev.ox.mobile")
        publisher._token = "fixture-token-000000"
        publisher._expires = time.time() + 600
        with patch.object(play, "https_request", side_effect=fake):
            self.assertEqual(publisher.read_tracks(), {"internal": []})
        prefix = f"{play.API_PREFIX}/dev.ox.mobile/edits"
        self.assertEqual(calls, [
            ("POST", prefix),
            ("GET", f"{prefix}/123/tracks"),
            ("DELETE", f"{prefix}/123"),
        ])

    def test_the_signed_assertion_is_verifiable_rs256(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            key = root / "key.pem"
            public = root / "public.pem"
            signature = root / "signature.bin"
            subprocess.run(
                ["openssl", "genrsa", "-out", str(key), "2048"],
                check=True,
                capture_output=True,
            )
            subprocess.run(
                ["openssl", "rsa", "-in", str(key), "-pubout", "-out", str(public)],
                check=True,
                capture_output=True,
            )
            token = play.signed_assertion("play@example.iam.gserviceaccount.com", key.read_text(), now=1000)
            head, payload, encoded = token.split(".")
            self.assertEqual(json.loads(decode(head)), {"alg": "RS256", "typ": "JWT"})
            claims = json.loads(decode(payload))
            self.assertEqual(claims["iss"], "play@example.iam.gserviceaccount.com")
            self.assertEqual(claims["aud"], play.TOKEN_URL)
            self.assertEqual(claims["scope"], play.SCOPE)
            self.assertEqual(claims["exp"] - claims["iat"], 3600)
            signature.write_bytes(decode(encoded))
            unsigned = root / "unsigned"
            unsigned.write_text(f"{head}.{payload}")
            subprocess.run(
                ["openssl", "dgst", "-sha256", "-verify", str(public),
                 "-signature", str(signature), str(unsigned)],
                check=True,
                capture_output=True,
            )

    def test_a_service_account_must_use_the_fixed_token_endpoint(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "account.json"
            path.write_text(json.dumps({
                "client_email": "play@example.iam.gserviceaccount.com",
                "private_key": "-----BEGIN PRIVATE KEY-----\nfixture\n-----END PRIVATE KEY-----\n",
                "token_uri": "https://example.invalid/token",
            }))
            with self.assertRaisesRegex(play.PlayError, "token endpoint"):
                play.service_account(path)

    def test_an_invalid_application_id_is_refused(self):
        for app_id in ("", "dev", "dev.ox.mobile/../other", "dev..mobile"):
            with self.subTest(app_id=app_id), self.assertRaises(play.PlayError):
                play.Publisher("account.json", app_id)

    def test_http_failures_are_retryable_only_when_they_can_succeed_later(self):
        self.assertFalse(play.ResponseError(400, "invalidValue").retryable)
        self.assertFalse(play.ResponseError(403, "permissionsError").retryable)
        self.assertFalse(play.ResponseError(409, "versionCodeAlreadyUsed").retryable)
        self.assertTrue(play.ResponseError(409, "concurrentEditError").retryable)
        self.assertTrue(play.ResponseError(409).retryable)
        self.assertTrue(play.ResponseError(429).retryable)
        self.assertTrue(play.ResponseError(503).retryable)
        self.assertEqual(play.error_reason(
            b'{"error":{"errors":[{"reason":"versionCodeAlreadyUsed"}]}}'
        ), "versionCodeAlreadyUsed")

    def test_version_code_arguments_reject_zero_and_non_digits(self):
        for value in ("0", "-1", "1.5", " 1", "99999999999", "2100000001"):
            with self.subTest(value=value), self.assertRaises(Exception):
                play.version_code_arg(value)
        self.assertEqual(play.version_code_arg("40001"), 40001)

    def test_the_delivery_receipt_names_the_exact_build_without_a_secret(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "receipt" / "android-submission.json"
            with patch.object(play.time, "time", return_value=2_000):
                play.write_receipt(path, "a" * 40, 40001, "1.2.3-dev.40")
            self.assertEqual(json.loads(path.read_text()), {
                "sha": "a" * 40,
                "version_code": 40001,
                "version_name": "1.2.3-dev.40",
                "uploaded_at": 2_000,
            })
            with self.assertRaises(play.PlayError):
                play.write_receipt(path, "HEAD", 40001, "1.2.3-dev.40")


if __name__ == "__main__":
    unittest.main()
