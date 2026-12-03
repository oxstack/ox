import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import queue_gate_shadow as shadow


class QueueScope(unittest.TestCase):
    def test_queue_script_alone_is_eligible_in_either_workspace(self):
        for root in ("desktop/ci", "app/ci"):
            self.assertEqual(
                shadow.queue_only_dir([f"{root}/auto-queue.sh", f"{root}/test_auto_queue.py"]),
                Path(root),
            )

    def test_empty_unknown_and_mixed_scope_keep_full_ci(self):
        for paths in (
            [], [".github/workflows/auto-queue.yml"], ["desktop/ci/test_auto_queue.py", "Cargo.lock"],
            ["desktop/ci/auto-queue.sh", "app/ci/test_auto_queue.py"],
        ):
            with self.subTest(paths=paths):
                self.assertIsNone(shadow.queue_only_dir(paths))

    def test_diff_checks_checkout_and_does_not_fold_renames(self):
        base, head = "a" * 40, "b" * 40
        with patch(
            "subprocess.check_output",
            side_effect=[head + "\n", b"other file\0app/ci/auto-queue.sh\0"],
        ) as run:
            paths = shadow.changed_paths(base, head)
        self.assertIsNone(shadow.queue_only_dir(paths))
        self.assertIn("--no-renames", run.call_args.args[0])

    def test_invalid_sha_or_wrong_checkout_is_not_a_pass(self):
        with self.assertRaises(ValueError):
            shadow.changed_paths("", "b" * 40)
        with patch("subprocess.check_output", return_value="a" * 40), self.assertRaises(ValueError):
            shadow.changed_paths("a" * 40, "b" * 40)

    def test_missing_script_or_tests_is_not_a_pass(self):
        with tempfile.TemporaryDirectory() as temporary:
            with self.assertRaises(ValueError):
                shadow.run_queue_tests(Path(temporary))

    def test_failed_suite_is_reported_as_error(self):
        with (
            tempfile.TemporaryDirectory() as temporary,
            patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(Path(temporary) / "summary")}),
            patch.object(shadow, "changed_paths", return_value=["app/ci/auto-queue.sh"]),
            patch.object(shadow, "run_queue_tests", side_effect=subprocess.CalledProcessError(1, "tests")),
        ):
            self.assertEqual(shadow.report("a" * 40, "b" * 40), 1)
            self.assertIn("Queue gate shadow: error", Path(os.environ["GITHUB_STEP_SUMMARY"]).read_text())
