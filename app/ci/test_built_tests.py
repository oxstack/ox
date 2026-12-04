import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("built-tests.py")


def script(path, body):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\n" + body)
    path.chmod(0o755)


def artifact(executable, manifest, test):
    return json.dumps({"reason": "compiler-artifact", "executable": str(executable) if executable else None,
                       "manifest_path": str(manifest), "profile": {"test": test}})


def call(*arguments, cwd):
    return subprocess.run([sys.executable, str(SCRIPT), *map(str, arguments)], cwd=cwd,
                          capture_output=True, text=True, check=False)


class BuiltTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp()).resolve()
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", str(self.root)], check=False))
        deps = self.root / "app/target/x86_64-apple-darwin/release/deps"
        self.package = self.root / "app/one"
        self.package.mkdir(parents=True)
        self.first, self.second, self.binary = deps / "first-1", deps / "second-2", deps.parent / "tool"
        # A test reports where cargo would have started it.
        script(self.first, 'echo "$PWD $CARGO_MANIFEST_DIR" > "$OUT/first"\n')
        script(self.second, 'touch "$OUT/second"; exit "${SECOND:-0}"\n')
        script(self.binary, "exit 9\n")
        manifest = self.package / "Cargo.toml"
        self.listing = self.root / "tests.json"
        self.listing.write_text("\n".join([
            "warning: not json", artifact(None, manifest, False), artifact(self.binary, manifest, False),
            artifact(self.first, manifest, True), artifact(self.second, manifest, True),
            json.dumps({"reason": "build-finished", "success": True})]) + "\n")
        self.out = self.root / "out"
        self.out.mkdir()
        os.environ["OUT"] = str(self.out)
        self.addCleanup(os.environ.pop, "OUT", None)
        self.addCleanup(os.environ.pop, "SECOND", None)

    def test_each_test_runs_in_its_package_and_a_plain_binary_does_not(self):
        done = call("run", self.listing, cwd=self.root)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual((self.out / "first").read_text().split(), [str(self.package)] * 2)
        self.assertTrue((self.out / "second").exists())
        self.assertIn("2 test executables passed", done.stdout)

    def test_a_failing_test_fails_the_run_and_names_the_executable(self):
        os.environ["SECOND"] = "3"
        done = call("run", self.listing, cwd=self.root)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn(f"test failed: {self.second} (exit 3)", done.stderr)

    def test_the_archive_restores_every_executable_at_its_path(self):
        archive = self.root / "tests.tar"
        self.assertEqual(call("pack", self.listing, archive, cwd=self.root).returncode, 0)
        names = subprocess.run(["tar", "-tf", str(archive)], capture_output=True, text=True, check=True).stdout.split()
        self.assertEqual(names, ["app/target/x86_64-apple-darwin/release/deps/first-1",
                                 "app/target/x86_64-apple-darwin/release/deps/second-2",
                                 "app/target/x86_64-apple-darwin/release/tool"])
        other = Path(tempfile.mkdtemp())
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", str(other)], check=False))
        subprocess.run(["tar", "-xf", str(archive), "-C", str(other)], check=True)
        self.assertTrue(os.access(other / names[0], os.X_OK))

    def test_a_listing_without_tests_is_an_error(self):
        self.listing.write_text(artifact(self.binary, self.package / "Cargo.toml", False) + "\n")
        for arguments in (("run", self.listing), ("pack", self.listing, self.root / "t.tar")):
            self.assertNotEqual(call(*arguments, cwd=self.root).returncode, 0)
