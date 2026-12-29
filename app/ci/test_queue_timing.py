import json
import unittest
from unittest.mock import patch

import queue_timing as timing


SCOPE = dict(docs_only=False, full=False, native=False, packages=False, mac_package=False,
             mobile=False, corrections=True, focused=[])
HEAD = "a" * 40
BASE = "b" * 40


def job(name, conclusion="success", minute=12):
    return {"name": name, "conclusion": conclusion, "completed_at": f"2026-12-03T00:{minute:02}:00Z"}


def actual(gate="success", extra=()):
    return [job(name) for name in timing.scoped_jobs(SCOPE)] + [
        job("OX merge check", gate, minute=55), *extra,
    ]


class QueueTiming(unittest.TestCase):
    def test_same_sha_scope_observation_is_read(self):
        record = json.dumps(dict(head=HEAD, base=BASE, scope=SCOPE))
        self.assertEqual(timing.observation("timestamp OX_QUEUE_SHADOW " + record, HEAD), SCOPE)
        self.assertIsNone(timing.observation("timestamp OX_QUEUE_SHADOW " + record, BASE))
        self.assertIsNone(timing.observation(("OX_QUEUE_SHADOW " + record + "\n") * 2, HEAD))

    def test_historical_scope_reuses_the_exact_logged_base(self):
        with patch("pr_scope.changed_paths", return_value=["app/ci/auto-queue.sh"]) as diff:
            result = timing.observation(f"timestamp SCOPE_BASE: {BASE}\n timestamp FULL_CI: false\n", HEAD)
        self.assertIsNotNone(result)
        self.assertFalse(result["full"])
        diff.assert_called_once_with(BASE, HEAD)

    def test_scoped_green_against_full_failure_is_a_miss(self):
        failed = "Build matching desktop packages / package (macos-26-intel)"
        self.assertEqual(timing.compare_scope(actual("failure", [job(failed, "failure")]), SCOPE),
                         ("miss", [failed], None))

    def test_optional_failure_does_not_count_as_required_gate_failure(self):
        optional = job("Optional experiment", "failure")
        self.assertEqual(timing.compare_scope(actual("success", [optional]), SCOPE)[0],
                         "full green with omitted failures")

    def test_a_scope_from_before_the_correction_lane_does_not_expect_it(self):
        older = {key: value for key, value in SCOPE.items() if key != "corrections"}
        self.assertFalse(timing.scoped_jobs(older) & timing.CORRECTIONS)
        self.assertTrue(timing.CORRECTIONS <= timing.scoped_jobs(SCOPE))

    def test_missing_focused_lane_is_not_evidence(self):
        scope = dict(SCOPE, focused=["macos-26"])
        self.assertEqual(timing.compare_scope(actual(), scope),
                         ("missing scoped jobs", ["Desktop application tests (macos-26)"], None))

    def test_green_pairs_measure_difference_between_actual_timestamps(self):
        self.assertEqual(timing.compare_scope(actual(), SCOPE), ("both green", [], 43 * 60))
        self.assertEqual(timing.compare_scope(actual("cancelled"), SCOPE)[0], "full verdict unavailable")

    def test_required_failure_is_not_a_counterfactual_pass(self):
        jobs = actual("failure")
        next(j for j in jobs if j["name"] == "Release binaries (linux-x86_64)")["conclusion"] = "failure"
        self.assertEqual(timing.compare_scope(jobs, SCOPE)[0], "scoped not green")

    def test_a_lost_intel_runner_does_not_make_a_scoped_run_red(self):
        scope = dict(SCOPE, native=True)
        name = "Native process and host tests (macos-26-intel)"
        self.assertIn(name, timing.scoped_jobs(scope))
        natives = [job(f"Native process and host tests ({runner})", "success")
                   for runner in ("ubuntu-24.04-arm", "macos-26")]
        for conclusion, verdict in (("failure", "both green"), ("timed_out", "both green"),
                                    ("cancelled", "scoped not green")):
            jobs = actual("success", natives + [job(name, conclusion)])
            self.assertEqual(timing.compare_scope(jobs, scope)[0], verdict, conclusion)

    def test_a_failed_latest_client_job_does_not_hide_a_miss(self):
        def with_latest(conclusion, gate, extra=()):
            return [dict(row, conclusion=conclusion) if row["name"] in timing.OPTIONAL else row
                    for row in actual(gate, extra)]
        self.assertTrue(timing.OPTIONAL <= timing.scoped_jobs(SCOPE))
        omitted = job("Release binaries (macos-x86_64)", "failure")
        self.assertEqual(timing.compare_scope(with_latest("failure", "failure", [omitted]), SCOPE)[:2],
                         ("miss", [omitted["name"]]))
        self.assertEqual(timing.compare_scope(with_latest("failure", "success"), SCOPE)[0], "both green")
        self.assertEqual(timing.compare_scope(with_latest("cancelled", "success"), SCOPE)[0], "scoped not green")
        required = [dict(row, conclusion="failure") if row["name"] == "Stock clients (baseline)" else row
                    for row in actual("failure")]
        self.assertEqual(timing.compare_scope(required, SCOPE)[0], "scoped not green")

    def test_failures_are_named_by_job_and_first_failed_step(self):
        def run(number, conclusion):
            return {"head_branch": f"gh-readonly-queue/main/pr-{number}-{HEAD}", "conclusion": conclusion}
        apt = dict(job("package (ubuntu-24.04-arm)", "failure"), steps=[
            {"name": "Install Rust", "conclusion": "success"},
            {"name": "Install Linux development libraries", "conclusion": "failure"},
            {"name": "Later step", "conclusion": "failure"},
        ])
        gate = job("OX merge check", "failure")
        samples = [
            (run(7, "failure"), [apt, gate], None),
            (run(7, "success"), [job("package (ubuntu-24.04-arm)")], None),
            (run(8, "failure"), [dict(job("package (macos-26-intel)", "timed_out"), steps=[]), gate], None),
            (run(9, "failure"), [], None),
            ({"head_branch": "main", "conclusion": "success"}, [], None),
        ]
        runs_per_pr, failed, causes = timing.replacements(samples)
        self.assertEqual(runs_per_pr, {2: 1, 1: 2})
        self.assertEqual(failed, 3)
        self.assertEqual(causes, {
            "package (ubuntu-24.04-arm) / Install Linux development libraries": 1,
            "package (macos-26-intel) / no failed step reported": 1,
            "no failed job reported": 1,
        })

    def test_percentiles_use_nearest_rank_and_convert_to_minutes(self):
        self.assertEqual(timing.minutes([60, 120, 300]), "2.0/5.0")
