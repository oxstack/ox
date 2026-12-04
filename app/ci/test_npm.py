import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("npm.sh")


def run(arguments, **env):
    """Run npm.sh with a stand-in npm that prints its arguments, one per line."""
    with tempfile.TemporaryDirectory() as temporary:
        npm = Path(temporary) / "npm"
        npm.write_text('''#!/bin/sh
printf "%s\\n" "$@"
if [ "$1" = --prefer-online ]; then
    printf '%s' "${FAKE_ONLINE_ERROR:-}" >&2
    exit "${FAKE_ONLINE_STATUS:-0}"
fi
printf '%s' "${FAKE_NPM_ERROR:-}" >&2
exit "${FAKE_NPM_STATUS:-0}"
''')
        npm.chmod(0o755)
        environment = {"PATH": f"{temporary}:{os.environ['PATH']}", **env}
        return subprocess.run([str(SCRIPT), *arguments], env=environment, text=True, capture_output=True)


class StockClientNpm(unittest.TestCase):
    ARGUMENTS = ["install", "--prefix", "a b", "@openai/codex@latest"]

    def test_without_restored_downloads_it_is_plain_npm(self):
        for env in ({}, {"OX_NPM_OFFLINE_FIRST": ""}, {"OX_NPM_OFFLINE_FIRST": "0"}):
            with self.subTest(env=env):
                self.assertEqual(run(self.ARGUMENTS, **env).stdout.splitlines(), self.ARGUMENTS)

    def test_restored_downloads_are_read_before_the_registry(self):
        result = run(self.ARGUMENTS, OX_NPM_OFFLINE_FIRST="1")
        self.assertEqual(result.stdout.splitlines(), ["--prefer-offline", *self.ARGUMENTS])

    def test_a_failed_npm_fails_the_step(self):
        self.assertEqual(run(["view", "x"], OX_NPM_OFFLINE_FIRST="1", FAKE_NPM_STATUS="7").returncode, 7)

    def test_install_refreshes_only_once_after_etarget(self):
        arguments = [*self.ARGUMENTS, "--prefer-offline"]
        result = run(arguments, OX_NPM_OFFLINE_FIRST="1", FAKE_NPM_STATUS="1",
                     FAKE_NPM_ERROR="npm error code ETARGET\n")
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout.splitlines(), [
            "--prefer-offline", *arguments,
            "--prefer-online", *arguments, "--prefer-offline=false",
        ])

    def test_unrelated_install_failure_is_preserved(self):
        error = "npm error code EACCES\n"
        result = run(self.ARGUMENTS, OX_NPM_OFFLINE_FIRST="1", FAKE_NPM_STATUS="7",
                     FAKE_NPM_ERROR=error)
        self.assertEqual(result.returncode, 7)
        self.assertEqual(result.stderr, error)
        self.assertEqual(result.stdout.splitlines(), ["--prefer-offline", *self.ARGUMENTS])

    def test_registry_failure_is_preserved_without_another_retry(self):
        result = run(self.ARGUMENTS, OX_NPM_OFFLINE_FIRST="1", FAKE_NPM_STATUS="1",
                     FAKE_NPM_ERROR="npm ERR! code ETARGET\n", FAKE_ONLINE_STATUS="9",
                     FAKE_ONLINE_ERROR="npm error code E503\n")
        self.assertEqual(result.returncode, 9)
        self.assertTrue(result.stderr.endswith("npm error code E503\n"))
        self.assertEqual(result.stdout.splitlines().count("--prefer-online"), 1)


if __name__ == "__main__":
    unittest.main()
