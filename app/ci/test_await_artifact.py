"""Exercise the Intel artifact wait with a simulated Bash clock."""
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("await-artifact.sh").resolve()


class AwaitArtifact(unittest.TestCase):
    def run_wait(self, states, upload_after):
        with tempfile.TemporaryDirectory() as directory:
            return subprocess.run(
                ["bash", "-c", r"""
GITHUB_REPOSITORY=oxstack/ox
GITHUB_RUN_ID=1
states=($2)
upload_after=$3
poll=0
sleep() {
    poll=$((poll + 1))
    SECONDS=$((SECONDS + 60))
    if (( poll > 70 )); then exit 2; fi
}
gh() {
    if [[ $1 == run ]]; then
        (( poll >= upload_after ))
        return
    fi
    local state=${states[$poll]:-missing}
    printf 'failure\tBuild something else\n'
    if [[ $state != missing ]]; then
        printf '%s\tDesktop / Intel build\n' "$state"
    fi
}
source "$1" artifact "$4" 'Intel build'
""", "test", str(SCRIPT), " ".join(states), str(upload_after), str(Path(directory) / "out")],
                capture_output=True, text=True,
            )

    def test_queued_then_slow_build_can_upload_after_45_minutes(self):
        result = self.run_wait(["queued"] * 8 + ["in_progress"] * 51, 59)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_terminal_failure_does_not_wait_for_a_future_download(self):
        result = self.run_wait(["in_progress"] * 49 + ["failure"], 50)
        self.assertEqual(result.returncode, 1)
        self.assertIn("ended (failure)", result.stderr)

    def test_last_download_can_follow_completion_or_a_missed_status(self):
        for state in ["success", "missing"]:
            with self.subTest(state=state):
                result = self.run_wait(["in_progress"] * 50 + [state], 51)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_missing_or_finished_build_cannot_extend_wait_forever(self):
        for state in ["success", "missing"]:
            with self.subTest(state=state):
                result = self.run_wait([state] * 65, 63)
                self.assertEqual(result.returncode, 1)
                self.assertIn("Timed out downloading", result.stderr)
