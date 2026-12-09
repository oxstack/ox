"""linux-deps.sh retries an install from a saved index after a fresh refresh, and only then."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("linux-deps.sh")


class LinuxDeps(unittest.TestCase):
    def run_script(self, *, failures, used):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", str(root)], check=False))
        calls = root / "calls"
        for name, body in (
            ("apt-update.sh", f'echo "update $*" >> {calls}\n'),
            ("sudo", 'exec "$@"\n'),
            ("apt-get", f'echo "install" >> {calls}\n'
                        f'[ "$(grep -c install {calls})" -gt "$FAILURES" ]\n'),
        ):
            (root / name).write_text("#!/bin/sh\n" + body)
            (root / name).chmod(0o755)
        (root / "linux-deps.sh").write_text(SCRIPT.read_text())
        index = root / "index"
        index.mkdir()
        if used:
            (index / "used").touch()
        env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}", FAILURES=str(failures), OX_APT_INDEX=str(index))
        env.pop("OX_CACHE_PACKAGE_DEBS", None)
        done = subprocess.run(["/bin/sh", str(root / "linux-deps.sh"), "sway"], env=env, capture_output=True, text=True)
        return done, calls.read_text().split("\n")[:-1]

    def test_a_passing_install_refreshes_once(self):
        done, calls = self.run_script(failures=0, used=True)
        self.assertEqual((done.returncode, calls), (0, ["update ", "install"]))

    def test_a_failed_install_from_a_saved_index_refreshes_from_the_archive_and_retries(self):
        done, calls = self.run_script(failures=1, used=True)
        self.assertEqual((done.returncode, calls), (0, ["update ", "install", "update --fresh", "install"]))
        self.assertIn("refreshing the index", done.stderr)
        done, calls = self.run_script(failures=2, used=True)
        self.assertNotEqual(done.returncode, 0)
        self.assertEqual(len(calls), 4)

    def test_a_failed_install_from_a_fresh_index_is_not_retried(self):
        done, calls = self.run_script(failures=1, used=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertEqual(calls, ["update ", "install"])

    def test_cached_retry_cleans_up_unreadable_partial_dir_left_by_first_install(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(lambda: subprocess.run(["sh", "-c", f'chmod -R u+rwx "{root}" 2>/dev/null; rm -rf "{root}"'], check=False))
        calls = root / "calls"
        archives = root / "ox-package-debs"
        archives.mkdir()
        (root / "apt_archives.py").write_text(SCRIPT.with_name("apt_archives.py").read_text())
        (root / "linux-deps.sh").write_text(SCRIPT.read_text())
        for name, body in (
            ("apt-update.sh", f'echo "update $*" >> {calls}\n'),
            ("sudo", 'if [ "$1" = rm ]; then chmod -R u+rwx "$4" 2>/dev/null || true; fi\nexec "$@"\n'),
            ("apt-get", f'for arg in "$@"; do\n'
                        f'  if [ "$arg" = "--print-uris" ]; then exit 0; fi\n'
                        f'done\n'
                        f'echo "install" >> {calls}\n'
                        f'mkdir -p "{archives}/partial"\n'
                        f'chmod 000 "{archives}/partial"\n'
                        f'[ "$(grep -c install {calls})" -gt 1 ]\n'),
        ):
            (root / name).write_text("#!/bin/sh\n" + body)
            (root / name).chmod(0o755)
        index = root / "index"
        index.mkdir()
        (index / "used").touch()
        env = dict(
            os.environ,
            PATH=f"{root}:{os.environ['PATH']}",
            OX_APT_INDEX=str(index),
            OX_CACHE_PACKAGE_DEBS="1",
            RUNNER_TEMP=str(root),
        )
        done = subprocess.run(["/bin/sh", str(root / "linux-deps.sh"), "sway"], env=env, capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(calls.read_text().splitlines(), ["update ", "install", "update --fresh", "install"])
