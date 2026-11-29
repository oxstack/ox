import base64
import importlib.util
import json
from pathlib import Path
import plistlib
import subprocess
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile


SPEC = importlib.util.spec_from_file_location(
    "processing", Path(__file__).resolve().parents[1] / "check-testflight-processing.py"
)
processing = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(processing)


def decode(encoded):
    return base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4))


def der_integer(raw):
    value = raw.lstrip(b"\0") or b"\0"
    if value[0] & 0x80:
        value = b"\0" + value
    return bytes((2, len(value))) + value


class TestFlightProcessingTests(unittest.TestCase):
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
            head, payload, enc_signature = processing.token(key, "fixture-id", "fixture-team").split(".")
            claims = json.loads(decode(payload))
            self.assertEqual(json.loads(decode(head))["alg"], "ES256")
            self.assertEqual(claims["aud"], "appstoreconnect-v1")
            self.assertEqual(claims["scope"], ["GET /v1/apps", "GET /v1/builds"])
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
        with patch.object(processing, "get", return_value=[]):
            self.assertEqual(processing.processing_state("42", "200.2", "fixture"), "NOT_VISIBLE")
        build = {"attributes": {"version": "200.2", "processingState": "VALID"}}
        with patch.object(processing, "get", return_value=[build]) as get:
            self.assertEqual(processing.processing_state("42", "200.2", "fixture"), "VALID")
            route, query, _ = get.call_args.args
            self.assertEqual(route, "/v1/builds")
            self.assertEqual(query["filter[app]"], "42")
            self.assertEqual(query["filter[version]"], "200.2")
            with self.assertRaises(ValueError):
                processing.processing_state("42", "200.3", "fixture")
        with patch.object(processing, "get", return_value=[build, build]):
            with self.assertRaises(ValueError):
                processing.processing_state("42", "200.2", "fixture")


    def test_does_not_follow_a_redirect_with_the_bearer(self):
        with patch.object(processing.http.client, "HTTPSConnection") as connection:
            handle = connection.return_value
            handle.getresponse.return_value.status = 302
            with self.assertRaises(ValueError):
                processing.get("/v1/apps", {"filter[bundleId]": "dev.ox.mobile"}, "fixture")
            connection.assert_called_once_with("api.appstoreconnect.apple.com", timeout=8)
            handle.request.assert_called_once()
            handle.close.assert_called_once()
