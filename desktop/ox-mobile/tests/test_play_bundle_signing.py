import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from zipfile import ZipFile


SIGNER = Path(__file__).resolve().parents[1] / "sign-android-bundle.sh"


class BundleSigningTests(unittest.TestCase):
    def test_self_signed_upload_key_is_trusted_and_pinned(self):
        java_home = os.environ.get("JAVA_HOME")
        if java_home is None:
            keytool_on_path = shutil.which("keytool")
            self.assertIsNotNone(keytool_on_path, "Install JDK 21 to test Play bundle signing")
            java_home = str(Path(keytool_on_path).resolve().parent.parent)
        keytool = Path(java_home) / "bin" / "keytool"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            keystore = root / "fixture.p12"
            key = [
                keytool, "-keystore", keystore, "-storetype", "PKCS12",
                "-storepass", "local-fixture-password", "-alias", "fixture",
            ]
            subprocess.run(
                [*key, "-genkeypair", "-dname", "CN=OX Play signing fixture",
                 "-keyalg", "RSA", "-validity", "365", "-noprompt"],
                check=True,
                capture_output=True,
            )
            certificate = subprocess.check_output([*key, "-exportcert"])
            fingerprint = hashlib.sha256(certificate).hexdigest()
            source = root / "unsigned.aab"
            with ZipFile(source, "w") as archive:
                for name in (
                    "BundleConfig.pb",
                    "base/manifest/AndroidManifest.xml",
                    "base/dex/classes.dex",
                    "base/lib/arm64-v8a/libox_mobile.so",
                ):
                    archive.writestr(name, b"fixture")
            env = dict(
                os.environ,
                JAVA_HOME=java_home,
                OX_ANDROID_SIGNING_KEYSTORE=str(keystore),
                OX_ANDROID_SIGNING_ALIAS="fixture",
                OX_ANDROID_SIGNING_STORE_PASSWORD="local-fixture-password",
                OX_ANDROID_SIGNING_KEY_PASSWORD="",
                OX_ANDROID_SIGNING_CERT_SHA256="0" * 64,
            )
            output = root / "signed.aab"
            wrong_cert = subprocess.run(
                [SIGNER, source, output], env=env, capture_output=True, text=True,
            )
            self.assertNotEqual(wrong_cert.returncode, 0)
            self.assertIn("does not match the expected release certificate", wrong_cert.stderr)
            self.assertFalse(output.exists())

            env["OX_ANDROID_SIGNING_CERT_SHA256"] = fingerprint
            result = subprocess.run(
                [SIGNER, source, output], env=env, capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            with ZipFile(output) as archive:
                self.assertIn("META-INF/FIXTURE.RSA", archive.namelist())
