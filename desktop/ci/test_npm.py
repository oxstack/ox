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
        npm.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\nexit "${FAKE_NPM_STATUS:-0}"\n')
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


if __name__ == "__main__":
    unittest.main()
