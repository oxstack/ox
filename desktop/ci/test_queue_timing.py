import json
import unittest
from unittest.mock import patch

import queue_timing as timing


SCOPE = dict(docs_only=False, full=False, native=False, packages=False, mac_package=False,
             mobile=False, focused=[])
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
        with patch("pr_scope.changed_paths", return_value=["desktop/ci/auto-queue.sh"]) as diff:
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

    def test_percentiles_use_nearest_rank_and_convert_to_minutes(self):
        self.assertEqual(timing.minutes([60, 120, 300]), "2.0/5.0")
