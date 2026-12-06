import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("fetch-verified.sh")
# A stand-in for curl: serves files from $FAKE_HOST by the URL's last segment and logs each URL.
FAKE_CURL = r"""#!/bin/sh
while [ $# -gt 1 ]; do
    if [ "$1" = --output ]; then output=$2; shift; fi
    shift
done
echo "$1" >> "$FAKE_HOST/requests"
[ -f "$FAKE_HOST/${1##*/}" ] || exit 22
cp "$FAKE_HOST/${1##*/}" "$output"
"""
GOOD = b"the pinned release\n"
SHA = hashlib.sha256(GOOD).hexdigest()


class FetchVerified(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.host = self.root / "host"
        self.host.mkdir()
        (self.host / "good").write_bytes(GOOD)
        (self.host / "tampered").write_bytes(b"something else\n")
        curl = self.root / "bin" / "curl"
        curl.parent.mkdir()
        curl.write_text(FAKE_CURL)
        curl.chmod(0o755)
        self.output = self.root / "out" / "file"
        self.output.parent.mkdir()

    def fetch(self, *urls, sha=SHA, cache=None):
        env = {"PATH": f"{self.root / 'bin'}:{os.environ['PATH']}", "FAKE_HOST": str(self.host)}
        if cache:
            env["OX_DOWNLOAD_CACHE"] = str(cache)
        return subprocess.run([str(SCRIPT), sha, str(self.output), *urls], env=env, text=True, capture_output=True)

    def requests(self):
        log = self.host / "requests"
        return log.read_text().split() if log.exists() else []

    def test_a_matching_download_is_written(self):
        self.assertEqual(self.fetch("https://a.example/good").returncode, 0)
        self.assertEqual(self.output.read_bytes(), GOOD)

    def test_verification_works_with_sha256sum_without_gnu_options(self):
        tool = self.root / "bin" / "sha256sum"
        tool.write_text(
            f"#!{sys.executable}\n"
            "import hashlib, sys\n"
            "if len(sys.argv) != 1: sys.exit(1)\n"
            "print(hashlib.sha256(sys.stdin.buffer.read()).hexdigest(), ' -')\n"
        )
        tool.chmod(0o755)
        result = self.fetch("https://a.example/good")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_bytes(), GOOD)

    def test_a_source_that_fails_or_serves_other_bytes_is_passed_over(self):
        result = self.fetch("https://a.example/missing", "https://a.example/tampered", "https://b.example/good")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_bytes(), GOOD)
        self.assertEqual(len(self.requests()), 3)

    def test_nothing_is_written_or_kept_without_the_digest(self):
        cache = self.root / "cache"
        result = self.fetch("https://a.example/tampered", "https://a.example/missing", cache=cache)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(list(self.output.parent.iterdir()), [])
        self.assertEqual(sorted(path.name for path in cache.iterdir()), ["used"])

    def test_a_kept_copy_needs_no_host(self):
        cache = self.root / "cache"
        self.assertEqual(self.fetch("https://a.example/good", cache=cache).returncode, 0)
        self.assertTrue((cache / "changed").exists())
        self.output.unlink()
        (self.host / "good").unlink()  # The host is gone.
        result = self.fetch("https://a.example/good", cache=cache)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_bytes(), GOOD)
        self.assertEqual(len(self.requests()), 1)
        self.assertEqual((cache / "used").read_text().split(), [SHA, SHA])

    def test_a_kept_copy_with_other_bytes_is_discarded_and_fetched_again(self):
        cache = self.root / "cache"
        cache.mkdir()
        (cache / SHA).write_bytes(b"poisoned\n")
        self.assertEqual(self.fetch("https://a.example/good", cache=cache).returncode, 0)
        self.assertEqual(self.output.read_bytes(), GOOD)
        self.assertEqual((cache / SHA).read_bytes(), GOOD)
        (cache / SHA).write_bytes(b"poisoned\n")
        (self.host / "good").unlink()
        self.output.unlink()
        self.assertEqual(self.fetch("https://a.example/good", cache=cache).returncode, 1)
        self.assertFalse(self.output.exists())
        self.assertFalse((cache / SHA).exists())

    def finish(self, cache):
        report = self.root / "github-output"
        report.write_text("")
        env = {"PATH": os.environ["PATH"], "OX_DOWNLOAD_CACHE": str(cache), "GITHUB_OUTPUT": str(report)}
        self.assertEqual(subprocess.run([str(SCRIPT), "--finish"], env=env).returncode, 0)
        return report.read_text()

    def test_finish_drops_unused_copies_and_reports_a_new_one(self):
        cache = self.root / "cache"
        cache.mkdir()
        self.assertEqual(self.finish(cache), "")  # No download was asked for.
        old = "0" * 64
        (cache / old).write_bytes(b"last month's release\n")
        self.assertEqual(self.fetch("https://a.example/good", cache=cache).returncode, 0)
        self.assertEqual(self.finish(cache), "save=true\n")
        self.assertEqual([path.name for path in cache.iterdir()], [SHA])
        # The same set again: nothing new, nothing to save.
        self.assertEqual(self.fetch("https://a.example/good", cache=cache).returncode, 0)
        self.assertEqual(self.finish(cache), "")
        self.assertEqual([path.name for path in cache.iterdir()], [SHA])

    def test_only_a_sha256_is_accepted(self):
        for sha in ("", "abc", SHA.upper(), SHA + "0", "../" + SHA[3:], SHA[:-1] + "/"):
            with self.subTest(sha=sha):
                self.assertEqual(self.fetch("https://a.example/good", sha=sha).returncode, 2)
        self.assertEqual(self.requests(), [])


if __name__ == "__main__":
    unittest.main()
