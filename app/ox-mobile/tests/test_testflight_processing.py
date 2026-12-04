import base64
from contextlib import redirect_stdout
import importlib.util
from io import StringIO
import json
from pathlib import Path
import plistlib
import subprocess
import tempfile
import unittest
from unittest.mock import call, patch
from zipfile import ZipFile


SPEC = importlib.util.spec_from_file_location(
    "processing", Path(__file__).resolve().parents[1] / "check-testflight-processing.py"
)
processing = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(processing)

BETA_QUERY = {"filter[build]": "fixture-build", "fields[buildBetaDetails]": "internalBuildState"}
APP_ROW = {"id": "fixture-app", "attributes": {"bundleId": processing.BUNDLE_ID}}
BUILD_ROW = {"id": "fixture-build", "attributes": {"version": "200.2", "processingState": "VALID"}}
BETA_ROW = {"type": "buildBetaDetails", "attributes": {"internalBuildState": "IN_BETA_TESTING"}}
INTERNAL_ARGS = ["check", "--internal-beta", "200.2", "key", "id", "issuer"]
VALID_LINE = "App Store Connect processing for OX Mobile build 200.2 is VALID.\n"


def decode(encoded):
    return base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4))


def der_integer(raw):
    value = raw.lstrip(b"\0") or b"\0"
    if value[0] & 0x80:
        value = b"\0" + value
    return bytes((2, len(value))) + value


class TestFlightProcessingTests(unittest.TestCase):
    def test_machine_result_distinguishes_pending_valid_and_rejected(self):
        for state in ("NOT_VISIBLE", "PROCESSING", "VALID", "FAILED", "INVALID"):
            output = StringIO()
            with (
                self.subTest(state=state),
                redirect_stdout(output),
                patch.object(processing.sys, "argv", ["check", "--json", "--build", "20.1", "key", "id", "issuer"]),
                patch.object(processing, "check", return_value=("20.1", state, None)),
            ):
                self.assertEqual(processing.main(), int(state in {"INVALID", "FAILED"}))
                self.assertEqual(json.loads(output.getvalue()), {"number": "20.1", "state": state})


    def test_scoped_token_uses_raw_es256_signature(self):
        with tempfile.TemporaryDirectory() as folder:
            key = Path(folder) / "key.p8"
            public = Path(folder) / "public.pem"
            signature = Path(folder) / "signature.der"
            subprocess.run(
                ["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", key],
                check=True,
                capture_output=True,
            )
            subprocess.run(
                ["openssl", "pkey", "-in", key, "-pubout", "-out", public],
                check=True,
                capture_output=True,
            )
            head, payload, enc_signature = processing.token(
                key, "fixture-id", "fixture-team", processing.APP_ROUTE, processing.APP_QUERY
            ).split(".")
            claims = json.loads(decode(payload))
            self.assertEqual(json.loads(decode(head))["alg"], "ES256")
            self.assertEqual(claims["aud"], "appstoreconnect-v1")
            self.assertEqual(
                claims["scope"], ["GET /v1/apps?filter[bundleId]=dev.ox.mobile&fields[apps]=bundleId"]
            )
            self.assertEqual(claims["exp"] - claims["iat"], 300)
            raw = decode(enc_signature)
            self.assertEqual(len(raw), 64)
            integers = der_integer(raw[:32]) + der_integer(raw[32:])
            signature.write_bytes(bytes((0x30, len(integers))) + integers)
            subprocess.run(
                ["openssl", "dgst", "-sha256", "-verify", public, "-signature", signature],
                input=f"{head}.{payload}".encode(),
                check=True,
                capture_output=True,
            )
            query = processing.build_query("fixture-app", "200.2")
            _, payload, _ = processing.token(
                key, "fixture-id", "fixture-team", processing.BUILD_ROUTE, query
            ).split(".")
            self.assertEqual(json.loads(decode(payload))["scope"], [
                "GET /v1/builds?filter[app]=fixture-app&filter[version]=200.2"
                "&fields[builds]=version,processingState"
            ])
            _, payload, _ = processing.token(
                key, "fixture-id", "fixture-team", processing.BETA_ROUTE, BETA_QUERY
            ).split(".")
            self.assertEqual(json.loads(decode(payload))["scope"], [
                "GET /v1/buildBetaDetails?filter[build]=fixture-build"
                "&fields[buildBetaDetails]=internalBuildState"
            ])

    def test_reads_build_identity_from_the_signed_archive_layout(self):
        with tempfile.TemporaryDirectory() as folder:
            ipa = Path(folder) / "fixture.ipa"
            with ZipFile(ipa, "w") as archive:
                archive.writestr(
                    "Payload/OXGPUIProbe.app/Info.plist",
                    plistlib.dumps(
                        {"CFBundleIdentifier": "dev.ox.mobile", "CFBundleVersion": "200.2"}
                    ),
                )
            self.assertEqual(processing.build_number(ipa), "200.2")

    def test_matches_the_exact_app_and_build_number(self):
        query = processing.build_query("42", "200.2")
        with patch.object(processing, "get", return_value=[]):
            self.assertEqual(processing.build_processing("200.2", query, "fixture"), ("NOT_VISIBLE", None))
        with patch.object(processing, "get", return_value=[BUILD_ROW]) as get:
            self.assertEqual(processing.build_processing("200.2", query, "fixture"), ("VALID", "fixture-build"))
            route, query, _ = get.call_args.args
            self.assertEqual(route, "/v1/builds")
            self.assertEqual(query["filter[app]"], "42")
            self.assertEqual(query["filter[version]"], "200.2")
            with self.assertRaises(ValueError):
                processing.build_processing("200.3", processing.build_query("42", "200.3"), "fixture")
        with patch.object(processing, "get", return_value=[BUILD_ROW, BUILD_ROW]):
            with self.assertRaises(ValueError):
                processing.build_processing("200.2", query, "fixture")

    def test_each_request_uses_its_own_exact_read_token(self):
        with (
            patch.object(processing, "build_number", return_value="200.2"),
            patch.object(processing, "token", side_effect=["app-token", "build-token"]) as token,
            patch.object(processing, "get", side_effect=[
                [{"id": "fixture-app", "attributes": {"bundleId": processing.BUNDLE_ID}}],
                [{"attributes": {"version": "200.2", "processingState": "VALID"}}],
            ]) as get,
        ):
            self.assertEqual(processing.check("ipa", "key", "id", "issuer"), ("200.2", "VALID", None))
            query = processing.build_query("fixture-app", "200.2")
            self.assertEqual(token.call_args_list, [
                call("key", "id", "issuer", processing.APP_ROUTE, processing.APP_QUERY),
                call("key", "id", "issuer", processing.BUILD_ROUTE, query),
            ])
            self.assertEqual(get.call_args_list, [
                call(processing.APP_ROUTE, processing.APP_QUERY, "app-token"),
                call(processing.BUILD_ROUTE, query, "build-token"),
            ])

    def test_checks_a_previously_uploaded_build_without_an_ipa(self):
        with (
            patch.object(processing.sys, "argv", ["check", "--build", "1463.1", "key", "id", "issuer"]),
            patch.object(processing, "build_number") as archive,
            patch.object(processing, "token", side_effect=["app-token", "build-token"]),
            patch.object(processing, "get", side_effect=[
                [{"id": "fixture-app", "attributes": {"bundleId": processing.BUNDLE_ID}}],
                [{"attributes": {"version": "1463.1", "processingState": "VALID"}}],
            ]) as get,
            redirect_stdout(StringIO()) as out,
        ):
            self.assertEqual(processing.main(), 0)
            self.assertEqual(out.getvalue(), "App Store Connect processing for OX Mobile build 1463.1 is VALID.\n")
            archive.assert_not_called()
            self.assertEqual(get.call_args.args[1]["filter[version]"], "1463.1")

    def test_internal_beta_uses_a_separate_token_for_the_exact_build_after_valid(self):
        with (
            patch.object(processing.sys, "argv", INTERNAL_ARGS),
            patch.object(processing, "build_number") as archive,
            patch.object(processing, "token", side_effect=["app-token", "build-token", "beta-token"]) as token,
            patch.object(processing, "get", side_effect=[
                [APP_ROW], [BUILD_ROW], [BETA_ROW],
            ]) as get,
            redirect_stdout(StringIO()) as out,
        ):
            self.assertEqual(processing.main(), 0)
            self.assertEqual(
                out.getvalue(),
                VALID_LINE + "App Store Connect internal beta state for OX Mobile build 200.2 is IN_BETA_TESTING.\n",
            )
            archive.assert_not_called()
            build_query = processing.build_query("fixture-app", "200.2")
            self.assertEqual(token.call_args_list, [
                call("key", "id", "issuer", processing.APP_ROUTE, processing.APP_QUERY),
                call("key", "id", "issuer", processing.BUILD_ROUTE, build_query),
                call("key", "id", "issuer", processing.BETA_ROUTE, BETA_QUERY),
            ])
            self.assertEqual(get.call_args_list, [
                call(processing.APP_ROUTE, processing.APP_QUERY, "app-token"),
                call(processing.BUILD_ROUTE, build_query, "build-token"),
                call(processing.BETA_ROUTE, BETA_QUERY, "beta-token"),
            ])

    def test_internal_beta_skips_builds_that_are_not_valid(self):
        for state, code in [("NOT_VISIBLE", 0), ("PROCESSING", 0), ("FAILED", 1), ("INVALID", 1)]:
            rows = [] if state == "NOT_VISIBLE" else [{
                "id": "fixture-build", "attributes": {"version": "200.2", "processingState": state},
            }]
            with (
                self.subTest(state=state),
                patch.object(processing.sys, "argv", INTERNAL_ARGS),
                patch.object(processing.time, "monotonic", side_effect=[0, 90]),
                patch.object(processing, "token", side_effect=["app-token", "build-token"]) as token,
                patch.object(processing, "get", side_effect=[[APP_ROW], rows]) as get,
                redirect_stdout(StringIO()) as out,
            ):
                self.assertEqual(processing.main(), code)
                self.assertEqual(token.call_count, 2)
                self.assertEqual(get.call_count, 2)
                self.assertNotIn("internal beta", out.getvalue())

    def test_internal_beta_rejects_an_unacceptable_build_id_without_a_third_request(self):
        for build in (None, 10, "", "bad?filter[build]=other", "fixture/build", "a" * 129):
            with (
                self.subTest(build=build),
                patch.object(processing.sys, "argv", INTERNAL_ARGS),
                patch.object(processing, "token", side_effect=["app-token", "build-token"]) as token,
                patch.object(processing, "get", side_effect=[[APP_ROW], [BUILD_ROW | {"id": build}]]) as get,
                redirect_stdout(StringIO()) as out,
            ):
                self.assertEqual(processing.main(), 1)
                self.assertEqual(
                    out.getvalue(),
                    VALID_LINE + "App Store Connect internal beta status could not be verified while "
                    "validating the App Store Connect build ID.\n",
                )
                self.assertEqual(token.call_count, 2)
                self.assertEqual(get.call_count, 2)

    def test_internal_beta_rejects_invalid_or_missing_status_and_sanitizes_get_failures(self):
        unknown = BETA_ROW | {"attributes": {"internalBuildState": "fixture-private-value"}}
        for reply, suffix in [
            ([], ""),
            ([BETA_ROW, BETA_ROW], ""),
            ([BETA_ROW | {"type": "unexpected"}], ""),
            ([BETA_ROW | {"attributes": {}}], ""),
            ([unknown], ""),
            (processing.LookupResponseError(403), " (HTTP 403)"),
            (TimeoutError("fixture-private-timeout"), " (timed out)"),
        ]:
            with (
                self.subTest(reply=reply),
                patch.object(processing.sys, "argv", INTERNAL_ARGS),
                patch.object(processing, "token", side_effect=["app-token", "build-token", "beta-token"]),
                patch.object(processing, "get", side_effect=[[APP_ROW], [BUILD_ROW], reply]),
                redirect_stdout(StringIO()) as out,
            ):
                self.assertEqual(processing.main(), 1)
                self.assertEqual(
                    out.getvalue(),
                    VALID_LINE + "App Store Connect internal beta status could not be verified while "
                    f"looking up internal beta status{suffix}.\n",
                )

    def test_rejects_invalid_manual_input_before_signing_or_requesting(self):
        for number in ("", "1463", "1463.1.2", "1.2\n", "1.2&filter[app]=other", "9" * 200 + ".1"):
            with (
                self.subTest(number=number),
                patch.object(processing.sys, "argv", ["check", "--build", number, "key", "id", "issuer"]),
                patch.object(processing, "token") as token,
                patch.object(processing, "get") as get,
                redirect_stdout(StringIO()) as out,
            ):
                self.assertEqual(processing.main(), 1)
                self.assertEqual(
                    out.getvalue(),
                    "App Store Connect processing status could not be verified while reading the build number.\n",
                )
                token.assert_not_called()
                get.assert_not_called()

    def test_does_not_follow_a_redirect_with_the_bearer(self):
        with patch.object(processing.http.client, "HTTPSConnection") as connection:
            handle = connection.return_value
            handle.getresponse.return_value.status = 302
            with self.assertRaises(ValueError):
                processing.get(processing.APP_ROUTE, processing.APP_QUERY, "fixture")
            connection.assert_called_once_with("api.appstoreconnect.apple.com", timeout=8)
            handle.request.assert_called_once_with(
                "GET", "/v1/apps?filter%5BbundleId%5D=dev.ox.mobile&fields%5Bapps%5D=bundleId&limit=2",
                headers={"Authorization": "Bearer fixture", "Accept": "application/json"},
            )
            handle.close.assert_called_once()

    def test_reports_only_the_failed_stage_and_http_status(self):
        for app_status, build_status, stage in [
            (403, None, "looking up the OX Mobile app (HTTP 403)"),
            (None, 400, "looking up the uploaded build (HTTP 400)"),
        ]:
            with (
                self.subTest(stage=stage),
                patch.object(processing.sys, "argv", ["check", "ipa", "key", "id", "issuer"]),
                patch.object(processing, "build_number", return_value="200.2"),
                patch.object(processing, "token", return_value="fixture-private-token"),
                patch.object(processing, "get") as get,
                redirect_stdout(StringIO()) as out,
            ):
                if app_status:
                    get.side_effect = processing.LookupResponseError(app_status)
                else:
                    get.side_effect = [
                        [{"id": "fixture-app", "attributes": {"bundleId": processing.BUNDLE_ID}}],
                        processing.LookupResponseError(build_status),
                    ]
                self.assertEqual(processing.main(), 1)
                self.assertEqual(
                    out.getvalue(),
                    f"App Store Connect processing status could not be verified while {stage}.\n",
                )

    def test_reports_a_fixed_message_for_local_errors_and_timeouts(self):
        args = ("fixture-path", "fixture-key", "fixture-id", "fixture-issuer")
        with patch.object(processing, "build_number", side_effect=KeyError("fixture-path")):
            with self.assertRaisesRegex(processing.VerificationError, "^reading the signed IPA$"):
                processing.check(*args)
        with (
            patch.object(processing, "build_number", return_value="200.2"),
            patch.object(processing, "token", side_effect=subprocess.TimeoutExpired("fixture-key", 5)),
            self.assertRaisesRegex(
                processing.VerificationError, r"^signing the read-only API token \(timed out\)$"
            ),
        ):
            processing.check(*args)
