from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import candidate_build as candidate

REPO = "oxstack/ox"
SHA = "9" * 40


def run(**changes):
    # Shape read from a real run: gh api repos/oxstack/ox/actions/runs/47120928906
    return {"id": 1, "run_number": 2071, "event": "merge_group", "path": ".github/workflows/ci.yml",
            "head_sha": SHA, "conclusion": "success", "head_repository": {"full_name": REPO},
            "head_branch": f"gh-readonly-queue/main/pr-378-{'a' * 40}", **changes}


class CandidateBuild(unittest.TestCase):
    def test_only_a_green_queue_run_of_ci_on_this_commit_is_trusted(self):
        self.assertTrue(candidate.trusted(run(), REPO, SHA))
        for change in (
            {"event": "pull_request"}, {"event": "push"}, {"path": ".github/workflows/other.yml"},
            {"head_sha": "8" * 40}, {"conclusion": "failure"}, {"conclusion": None},
            {"head_branch": "main"}, {"head_branch": None}, {"head_branch": "feature/gh-readonly-queue/main/x"},
            {"head_repository": {"full_name": "fork/ox"}}, {"head_repository": None},
        ):
            with self.subTest(change=change):
                self.assertFalse(candidate.trusted(run(**change), REPO, SHA))

    def test_the_newest_run_wins_and_untrusted_runs_are_ignored(self):
        runs = {"workflow_runs": [run(id=5, conclusion="failure"), run(id=3), run(id=4), run(id=9, event="push")]}
        with patch("subprocess.check_output", return_value=__import__("json").dumps(runs)):
            self.assertEqual(candidate.candidate_run(REPO, SHA)["id"], 4)
        with patch("subprocess.check_output", return_value='{"workflow_runs": []}'):
            self.assertIsNone(candidate.candidate_run(REPO, SHA))

    def test_release_source_is_the_newest_commit_that_changes_what_dev_ships(self):
        history = "c3 c2\nc2 c1\nc1 c0"
        changes = {("c2", "c3"): ["docs/guide.md"], ("c1", "c2"): ["src/main.rs"], ("c0", "c1"): ["src/update.rs"]}
        with patch.object(candidate, "git", return_value=history), \
                patch.object(candidate, "changed_paths", side_effect=lambda base, head: changes[base, head]):
            self.assertEqual(candidate.release_source("c0", "c3"), "c2")
        with patch.object(candidate, "git", return_value="c3 c2"), \
                patch.object(candidate, "changed_paths", return_value=["docs/guide.md"]):
            self.assertIsNone(candidate.release_source("c2", "c3"))
        with patch.object(candidate, "git", return_value=""):
            self.assertIsNone(candidate.release_source("c3", "c3"))

    def test_versions_order_by_number_not_by_text(self):
        self.assertLess(candidate.order("0.0.1-dev.999"), candidate.order("0.0.1-dev.2143"))
        # The case seen on 2026-12-03: main built 57c3fbd as dev.2145, the queue built its descendant as dev.2143.
        self.assertLess(candidate.order("0.0.1-dev.2143"), candidate.order("0.0.1-dev.2145"))
        self.assertLess(candidate.order("0.0.1-dev.2145"), candidate.order("0.0.2-dev.1"))

    def test_the_published_version_comes_from_the_dev_release_assets(self):
        # Names as gh api repos/oxstack/ox/releases/tags/dev returned them.
        names = "install.sh\nox-0.0.1-dev.2060-x86_64-unknown-linux-gnu\nox-0.0.1-dev.2060-x86_64-unknown-linux-gnu.tar.gz\nox-x86_64-unknown-linux-gnu.tar.gz\n"
        with patch("subprocess.check_output", return_value=names):
            self.assertEqual(candidate.published_version(REPO), "0.0.1-dev.2060")
        with patch("subprocess.check_output", return_value="install.sh\n"):
            self.assertIsNone(candidate.published_version(REPO))

    def test_the_version_is_read_only_when_the_files_agree(self):
        with tempfile.TemporaryDirectory() as temporary:
            files = Path(temporary) / "ox-x86_64-unknown-linux-gnu"
            files.mkdir()
            self.assertIsNone(candidate.built_version(Path(temporary)))
            for name in ("ox-0.2.1-dev.2071-x86_64-unknown-linux-gnu", "ox-x86_64-unknown-linux-gnu.tar.gz",
                         "ox-0.2.1-dev.2071-x86_64-unknown-linux-gnu.tar.gz"):
                (files / name).touch()
            self.assertEqual(candidate.built_version(Path(temporary)), "0.2.1-dev.2071")
            (files / "ox-0.2.1-dev.2072-x86_64-unknown-linux-gnu").touch()
            self.assertIsNone(candidate.built_version(Path(temporary)))


if __name__ == "__main__":
    unittest.main()
