import unittest
from pathlib import Path

from merge_check import INTEL_LANES, refused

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
        package = "Build matching desktop packages / "
        for lane, lost, names in (
            ("release", LOST, ("Release binaries (macos-aarch64)", "Release binaries (linux-x86_64)")),
            ("desktop-release", job(package + "package (macos-26-intel)", "cancelled"),
             (package + "package (macos-26)", package + "Build macOS Intel on Apple silicon",
              package + "clean-account (ubuntu-24.04)")),
        ):
            self.assertIsNone(self.verdict({lane: "cancelled"}, lost))
            for name in names:
                for conclusion in ("failure", "cancelled", "timed_out"):
                    self.assertEqual(self.verdict({lane: "cancelled"}, lost, job(name, conclusion)), lane)

    def test_an_advisory_failure_in_another_lane_does_not_veto(self):
        latest = job("Stock clients (latest)", "failure")
        self.assertIsNone(self.verdict({"release": "cancelled"}, PASSED, LOST, latest, CHECK))
        # The lane says whether it was advisory.
        self.assertEqual(self.verdict({"release": "cancelled", "verify": "failure"}, LOST, latest), "verify")

    def test_a_lane_without_an_intel_leg_may_not_be_cancelled(self):
        self.assertEqual(self.verdict({"verify": "cancelled"}, LOST), "verify")

    def test_a_full_run_still_needs_its_asset_list(self):
        scope = {**SCOPE, "full": "true"}
        for assets, blocked in (("success", None), ("skipped", "release-assets"), ("failure", "release-assets")):
            full = needs(**{"release": "cancelled", "release-assets": assets})
            full["version"]["outputs"] = scope
            self.assertEqual(refused(full, lambda: [LOST]), blocked)

    def test_the_lanes_begin_as_the_workflow_names_them(self):
        workflow = Path(__file__).parents[2].joinpath(".github/workflows/ci.yml").read_text()
        for lane, prefix in INTEL_LANES.items():
            name = workflow.split(f"\n  {lane}:\n", 1)[1].split("name: ", 1)[1].split("\n", 1)[0]
            self.assertTrue(name.startswith(prefix.removesuffix(" / ")), (lane, name))

    def test_a_failed_lane_is_refused_whatever_intel_did(self):
        self.assertEqual(self.verdict({"release": "failure"}, LOST), "release")

    def test_a_cancelled_lane_without_a_lost_intel_job_is_refused(self):
        self.assertEqual(self.verdict({"native": "cancelled"}, PASSED, CHECK), "native")

    def test_a_lane_that_should_be_skipped_must_be(self):
        self.assertEqual(self.verdict({"mobile": "cancelled"}, LOST), "mobile")


if __name__ == "__main__":
    unittest.main()
