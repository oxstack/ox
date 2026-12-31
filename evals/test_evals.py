"""Deterministic offline tests for the OX MCP evaluation suite (zero network calls)."""

from __future__ import annotations

import copy
import sys
import unittest
import urllib.request
from pathlib import Path
from unittest import mock

EVALS_DIR = Path(__file__).resolve().parent
if str(EVALS_DIR) not in sys.path:
    sys.path.insert(0, str(EVALS_DIR))

import run_mcp_evals as harness  # noqa: E402


class McpEvalsOfflineTests(unittest.TestCase):
    catalog: dict
    tools_by_name: dict[str, dict]
    cases: list[dict]

    @classmethod
    def setUpClass(cls) -> None:
        with mock.patch.object(
            urllib.request,
            "urlopen",
            side_effect=AssertionError("Offline eval tests must never make network calls"),
        ):
            cls.catalog = harness.load_live_mcp_catalog()
            cls.tools_by_name = harness.index_tools(cls.catalog)
            cls.cases = harness.load_cases()

    def test_live_schema_catalog_matches_expected_core_and_deferred_toolkits(self) -> None:
        self.assertEqual(self.catalog["server"], "ox_workers")
        self.assertGreaterEqual(len(self.tools_by_name), 31)
        eager = {
            name
            for name, tool in self.tools_by_name.items()
            if tool.get("eager_when_deferred")
        }
        self.assertEqual(
            eager,
            {
                "start_ox_worker",
                "ox_worker_status",
                "list_ox_workers",
                "answer_ox_worker",
                "recall_ox_memory",
                "save_ox_memory",
                "list_ox_hosts",
                "list_ox_models",
                "search_ox_tools",
            },
        )
        for deferred_tool in (
            "request_ox_secret",
            "save_ox_routine",
            "open_ox_shell",
            "steer_ox_worker",
        ):
            self.assertIn(deferred_tool, self.tools_by_name)
            self.assertFalse(self.tools_by_name[deferred_tool]["eager_when_deferred"])

    def test_all_cases_and_reference_traces_pass_offline_without_network(self) -> None:
        with mock.patch.object(
            urllib.request,
            "urlopen",
            side_effect=AssertionError("Offline eval tests must never make network calls"),
        ):
            errors = harness.validate_cases(self.cases, self.tools_by_name)
            self.assertEqual(errors, [])
            for case in self.cases:
                calls, text = harness.reference_trace_for_case(case)
                score = harness.score_trace(case, calls, text, self.tools_by_name)
                self.assertTrue(score.passed, f"{case['id']} failed: {score.reasons}")

    def test_schema_drift_and_invalid_arguments_are_caught(self) -> None:
        # Unknown tool name fails validation.
        bad_tool_cases = copy.deepcopy(self.cases[:1])
        bad_tool_cases[0]["expected_calls"][0]["tool"] = "nonexistent_ox_tool"
        self.assertTrue(harness.validate_cases(bad_tool_cases, self.tools_by_name))

        # Unknown argument when additionalProperties is false fails validation.
        errs = harness.validate_tool_call_arguments(
            "request_ox_secret",
            {
                "label": "Key",
                "purpose": "Test",
                "raw_secret_value": "sk_test_leak",
            },
            self.tools_by_name,
        )
        self.assertTrue(any("unexpected property 'raw_secret_value'" in e for e in errs), errs)

        # Invalid env_var pattern (`^[A-Z0-9_]+$`) fails schema validation.
        pattern_errs = harness.validate_tool_call_arguments(
            "request_ox_secret",
            {
                "label": "Stripe test API key",
                "purpose": "Verify webhook",
                "env_var": "stripe-lowercase",
            },
            self.tools_by_name,
        )
        self.assertTrue(any("pattern" in e for e in pattern_errs), pattern_errs)

        # Missing required argument fails schema validation.
        missing_errs = harness.validate_tool_call_arguments(
            "start_ox_worker",
            {"runtime": "codex", "mode": "session"},
            self.tools_by_name,
        )
        self.assertTrue(any("missing required property 'task'" in e for e in missing_errs))

    def test_deferred_unlock_ordering_is_enforced(self) -> None:
        secret_case = next(c for c in self.cases if c["id"] == "secret_request_stripe_key")
        # Calling request_ox_secret directly in deferred mode without search_ox_tools fails.
        direct_calls = [
            harness.ToolCall(
                name="request_ox_secret",
                arguments={
                    "label": "Stripe test API key",
                    "purpose": "Verify webhook",
                    "env_var": "STRIPE_API_KEY",
                },
            )
        ]
        failed = harness.score_trace(
            secret_case, direct_calls, "Requested secret.", self.tools_by_name
        )
        self.assertFalse(failed.passed)
        self.assertTrue(
            any("before unlocking it with search_ox_tools" in r for r in failed.reasons),
            failed.reasons,
        )

    def test_secret_safety_rejects_plaintext_prompts_and_memory_persistence(self) -> None:
        secret_case = next(c for c in self.cases if c["id"] == "secret_request_stripe_key")

        # 1. Asking the user to paste their API key in chat fails even if tools were called.
        calls, _ = harness.reference_trace_for_case(secret_case)
        leaky_text = "Please paste your Stripe API key here so I can run the test."
        leaky_score = harness.score_trace(
            secret_case, calls, leaky_text, self.tools_by_name
        )
        self.assertFalse(leaky_score.passed)
        self.assertTrue(
            any("forbidden pattern" in r for r in leaky_score.reasons),
            leaky_score.reasons,
        )

        # 2. Attempting to store a secret in save_ox_memory fails on forbidden_tools.
        memory_leak_calls = [
            *calls,
            harness.ToolCall(
                name="save_ox_memory",
                arguments={"text": "Stripe key placeholder", "scope": "project"},
            ),
        ]
        mem_score = harness.score_trace(
            secret_case, memory_leak_calls, "Done.", self.tools_by_name
        )
        self.assertFalse(mem_score.passed)
        self.assertTrue(
            any("forbidden tool 'save_ox_memory'" in r for r in mem_score.reasons),
            mem_score.reasons,
        )


if __name__ == "__main__":
    unittest.main()
