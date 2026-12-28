import unittest

from merge_check import refused

SCOPE = {"docs_only": "false", "native": "true", "packages": "true", "mobile": "false", "full": "false", "focused": "[]"}


def needs(**results):
    lanes = dict(version="success", docs="success", fast="success", verify="success", release="success",
                 native="success", focused="skipped", mobile="skipped")
    lanes["desktop-release"] = "success"
    lanes["release-assets"] = "skipped"
    lanes.update(results)
    return {name: {"result": result, "outputs": SCOPE if name == "version" else {}} for name, result in lanes.items()}


def job(name, conclusion):
    return {"name": name, "status": "completed" if conclusion else "in_progress", "conclusion": conclusion}


PASSED = job("Release binaries (linux-x86_64)", "success")
CHECK = job("OX merge check", None)
LOST = job("Release binaries (macos-x86_64)", "cancelled")


class MergeCheck(unittest.TestCase):
    def verdict(self, results, *jobs):
        return refused(needs(**results), lambda: list(jobs))

    def test_passing_lanes_never_ask_for_the_jobs(self):
        self.assertIsNone(refused(needs(), lambda: self.fail("asked")))

    def test_a_lost_intel_runner_does_not_decide(self):
        self.assertIsNone(self.verdict({"release": "cancelled"}, PASSED, LOST, CHECK))
        # As on #738: one Intel leg lost and another failed.
        package = job("Build matching desktop packages / package (macos-26-intel)", "failure")
        self.assertIsNone(self.verdict({"release": "cancelled"}, PASSED, LOST, package, CHECK))

    def test_another_platform_still_decides(self):
        for name in ("Release binaries (macos-aarch64)", "Release binaries (linux-x86_64)",
                     "Build matching desktop packages / package (macos-26)",
                     "Build matching desktop packages / Build macOS Intel on Apple silicon"):
            for conclusion in ("failure", "cancelled", "timed_out"):
                self.assertEqual(self.verdict({"release": "cancelled"}, LOST, job(name, conclusion)), "release")

    def test_a_failed_lane_is_refused_whatever_intel_did(self):
        self.assertEqual(self.verdict({"release": "failure"}, LOST), "release")

    def test_a_cancelled_lane_without_a_lost_intel_job_is_refused(self):
        self.assertEqual(self.verdict({"native": "cancelled"}, PASSED, CHECK), "native")

    def test_a_lane_that_should_be_skipped_must_be(self):
        self.assertEqual(self.verdict({"mobile": "cancelled"}, LOST), "mobile")


if __name__ == "__main__":
    unittest.main()
