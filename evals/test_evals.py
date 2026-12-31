"""Deterministic offline tests for the OX MCP evaluation suite (zero network calls)."""

from __future__ import annotations

import copy
import email.message
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from unittest import mock

EVALS_DIR = Path(__file__).resolve().parent
if str(EVALS_DIR) not in sys.path:
    sys.path.insert(0, str(EVALS_DIR))

import run_mcp_evals as harness  # noqa: E402


class _SyntheticHTTPHandler(urllib.request.BaseHandler):
    """In-memory urllib handler driving redirect and HTTP error tests with zero sockets."""

    handler_order = 100

    def __init__(self, responder) -> None:
        self._responder = responder
        self.seen_requests: list[tuple[str, dict[str, str]]] = []

    def http_open(self, req: urllib.request.Request):
        return self._dispatch(req)

    def https_open(self, req: urllib.request.Request):
        return self._dispatch(req)

    def _dispatch(self, req: urllib.request.Request):
        hdrs = {k.lower(): v for k, v in req.header_items()}
        self.seen_requests.append((req.full_url, hdrs))
        status, resp_headers, body_bytes = self._responder(req, hdrs)
        msg = email.message.Message()
        for k, v in resp_headers.items():
            msg[k] = v
        fp = io.BytesIO(body_bytes)
        resp = urllib.response.addinfourl(fp, msg, req.full_url, status)
        resp.msg = "synthetic"
        return resp


class McpEvalsOfflineTests(unittest.TestCase):
    catalog: dict
    tools_by_name: dict[str, dict]
    cases: list[dict]

    @classmethod
    def setUpClass(cls) -> None:
        with (
            mock.patch.object(
                urllib.request,
                "urlopen",
                side_effect=AssertionError("Offline eval tests must never make network calls"),
            ),
            mock.patch.object(
                urllib.request.OpenerDirector,
                "open",
                side_effect=AssertionError("Offline eval tests must never make network calls"),
            ),
        ):
            cls.catalog = harness.load_live_mcp_catalog(allow_offline_build=True)
            cls.tools_by_name = harness.index_tools(cls.catalog)
            cls.cases = harness.load_cases()

    def test_live_schema_catalog_matches_expected_core_and_deferred_toolkits(self) -> None:
        self.assertEqual(self.catalog["server"], "ox_workers")
        self.assertGreaterEqual(len(self.tools_by_name), 34)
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
        for name, tool in self.tools_by_name.items():
            self.assertIsInstance(
                tool.get("keywords"),
                list,
                f"{name} keywords must be exported as a structured JSON array of strings",
            )
            self.assertTrue(all(isinstance(k, str) for k in tool["keywords"]))
        self.assertIn("secret", self.tools_by_name["request_ox_secret"]["keywords"])
        self.assertIn("pr", self.tools_by_name["watch_ox_pr"]["keywords"])
        for deferred_tool in (
            "request_ox_secret",
            "watch_ox_pr",
            "save_ox_routine",
            "open_ox_shell",
            "steer_ox_worker",
        ):
            self.assertIn(deferred_tool, self.tools_by_name)
            self.assertFalse(self.tools_by_name[deferred_tool]["eager_when_deferred"])

    def test_all_cases_and_reference_traces_pass_offline_without_network(self) -> None:
        with mock.patch.object(
            urllib.request.OpenerDirector,
            "open",
            side_effect=AssertionError("Offline eval tests must never make network calls"),
        ):
            errors = harness.validate_cases(self.cases, self.tools_by_name)
            self.assertEqual(errors, [])
            for case in self.cases:
                calls, text = harness.reference_trace_for_case(case)
                score = harness.score_trace(case, calls, text, self.tools_by_name)
                self.assertTrue(score.passed, f"{case['id']} failed: {score.reasons}")

    def test_schema_drift_and_invalid_arguments_are_caught(self) -> None:
        bad_tool_cases = copy.deepcopy(self.cases[:1])
        bad_tool_cases[0]["expected_calls"][0]["tool"] = "nonexistent_ox_tool"
        self.assertTrue(harness.validate_cases(bad_tool_cases, self.tools_by_name))

        # Flat string `keywords` regression is rejected immediately by `index_tools`.
        broken_catalog = {
            "server": "ox_workers",
            "tools": [
                {
                    "name": "request_ox_secret",
                    "keywords": "secret secrets flat string",
                    "inputSchema": {"type": "object"},
                }
            ],
        }
        with self.assertRaises(ValueError):
            harness.index_tools(broken_catalog)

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

        missing_errs = harness.validate_tool_call_arguments(
            "start_ox_worker",
            {"runtime": "codex", "mode": "session"},
            self.tools_by_name,
        )
        self.assertTrue(any("missing required property 'task'" in e for e in missing_errs))

    def test_deferred_unlock_ordering_is_enforced(self) -> None:
        secret_case = next(c for c in self.cases if c["id"] == "secret_request_stripe_key")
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

    def test_cross_origin_and_downgrade_redirects_are_rejected_and_credentials_redacted(self) -> None:
        secret_key = "sk-live-SUPER-SENSITIVE-EVAL-KEY-987654321"
        origin_url = "https://api.example.test/v1/chat/completions"

        # 1. Cross-origin host redirect is rejected BEFORE sending credentials to target.
        for bad_redirect in (
            "https://attacker.example.test/collect",
            "https://api.example.test:8443/v1/chat/completions",
            "http://api.example.test/v1/chat/completions",
        ):
            handler = _SyntheticHTTPHandler(
                lambda req, _h, target=bad_redirect: (
                    302,
                    {"Location": target},
                    b"",
                )
            )
            opener = urllib.request.build_opener(
                handler, harness.SameOriginRedirectHandler(origin_url)
            )
            with self.assertRaises(RuntimeError) as ctx:
                harness._post_json(
                    origin_url,
                    {"Authorization": f"Bearer {secret_key}"},
                    {"model": "test"},
                    timeout=5,
                    opener=opener,
                )
            self.assertIn("Refusing", str(ctx.exception))
            self.assertNotIn(secret_key, str(ctx.exception))
            self.assertEqual(
                len(handler.seen_requests),
                1,
                f"must never connect to cross-origin/downgraded redirect target {bad_redirect}",
            )

        # 2. Same-origin path redirect succeeds cleanly.
        same_origin_handler = _SyntheticHTTPHandler(
            lambda req, _h: (
                (307, {"Location": "/v2/chat/completions"}, b"")
                if req.full_url.endswith("/v1/chat/completions")
                else (200, {"Content-Type": "application/json"}, b'{"ok": true}')
            )
        )
        same_opener = urllib.request.build_opener(
            same_origin_handler, harness.SameOriginRedirectHandler(origin_url)
        )
        res = harness._post_json(
            origin_url,
            {"Authorization": f"Bearer {secret_key}"},
            {"model": "test"},
            timeout=5,
            opener=same_opener,
        )
        self.assertEqual(res, {"ok": True})
        self.assertEqual(len(same_origin_handler.seen_requests), 2)

        # 3. HTTP error body echoing Authorization / x-api-key / raw key and oversized tail
        # is redacted and length-capped!
        echo_body = (
            f"Auth failed for Authorization: Bearer {secret_key} and x-api-key: {secret_key} "
            f"raw={secret_key} " + ("X" * 4000)
        ).encode("utf-8")
        err_handler = _SyntheticHTTPHandler(
            lambda _req, _h: (401, {"Content-Type": "text/plain"}, echo_body)
        )
        err_opener = urllib.request.build_opener(
            err_handler, harness.SameOriginRedirectHandler(origin_url)
        )
        with self.assertRaises(RuntimeError) as err_ctx:
            harness._post_json(
                origin_url,
                {"Authorization": f"Bearer {secret_key}", "x-api-key": secret_key},
                {"model": "test"},
                timeout=5,
                opener=err_opener,
            )
        msg = str(err_ctx.exception)
        self.assertNotIn(secret_key, msg)
        self.assertIn("[REDACTED]", msg)
        self.assertIn("…[truncated]", msg)
        self.assertLessEqual(len(msg), harness.MAX_ERROR_BODY_CHARS + 128)

        # 4. Report sanitization scrubs leaked secrets from assistant text, reasons, and args.
        dirty = harness.CaseScore(
            case_id="c1",
            category="secret_safety",
            passed=False,
            reasons=[f"Header Authorization: Bearer {secret_key} failed"],
            tool_calls=[{"name": "t", "arguments": {"leak": secret_key}}],
            assistant_text=f"Echoed {secret_key}",
        )
        clean = harness.sanitize_case_score(dirty, (secret_key,))
        serialized = json.dumps(clean.__dict__)
        self.assertNotIn(secret_key, serialized)
        self.assertIn("[REDACTED]", serialized)

    def test_offline_catalog_loader_accepts_explicit_schema_and_never_runs_online_cargo(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            schema_file = tmp_path / "schemas.json"
            schema_file.write_text(json.dumps(self.catalog), encoding="utf-8")

            with mock.patch.object(
                subprocess,
                "run",
                side_effect=AssertionError("OX_EVAL_SCHEMA_JSON must not spawn subprocesses"),
            ):
                loaded = harness.load_live_mcp_catalog(schema_json=schema_file)
                self.assertEqual(loaded["server"], "ox_workers")

            # Missing explicit OX_BIN fails immediately with FileNotFoundError.
            with self.assertRaises(FileNotFoundError):
                harness.load_live_mcp_catalog(ox_bin=str(tmp_path / "missing-ox"))

            # Empty CARGO_TARGET_DIR with allow_offline_build=False fails with clear message, never running cargo.
            with (
                mock.patch.dict(
                    os.environ,
                    {"CARGO_TARGET_DIR": str(tmp_path / "empty-target")},
                    clear=False,
                ),
                mock.patch.object(
                    subprocess,
                    "run",
                    side_effect=AssertionError("must not invoke cargo when allow_offline_build=False"),
                ),
            ):
                os.environ.pop("OX_BIN", None)
                os.environ.pop("OX_EVAL_SCHEMA_JSON", None)
                with self.assertRaises(RuntimeError) as ctx:
                    harness.load_live_mcp_catalog(allow_offline_build=False)
                self.assertIn("OX_BIN", str(ctx.exception))

    def test_simulate_search_unlock_matches_production_search_ox_tools_parity(self) -> None:
        prebuilt = harness.resolve_prebuilt_ox_binary()
        if prebuilt is None:
            # Verify deterministic unit parity even if run purely from OX_EVAL_SCHEMA_JSON.
            self.assertIn(
                "request_ox_secret",
                harness.simulate_search_unlock("secrets", self.tools_by_name),
            )
            self.assertIn(
                "watch_ox_pr",
                harness.simulate_search_unlock("pr_watch", self.tools_by_name),
            )
            self.assertIn(
                "request_ox_secret",
                harness.simulate_search_unlock(
                    "secret totallyunknownxyzword", self.tools_by_name
                ),
            )
            return

        # Invoke production `ox --print-mcp-schemas --search <query>` (which runs the exact
        # `filter_catalog_tools_by_query` function backing `Service::search_tools`) and verify
        # 1-for-1 parity with Python's `simulate_search_unlock`!
        queries = [
            "secrets",
            "routines",
            "shells",
            "watches",
            "pr_watch",
            "request_ox_secret",
            "secret totallyunknownxyzword",
            "search_ox_tools",
            "all",
            "*",
            "",
        ]
        for query in queries:
            proc = subprocess.run(
                [str(prebuilt), "--print-mcp-schemas", "--search", query],
                cwd=harness.REPO_ROOT,
                text=True,
                capture_output=True,
                check=True,
            )
            prod_payload = json.loads(proc.stdout)
            prod_unlocked = prod_payload["deferred_unlocked"]
            sim_unlocked = harness.simulate_search_unlock(query, self.tools_by_name)
            self.assertEqual(
                sim_unlocked,
                prod_unlocked,
                f"search parity mismatch for query={query!r}: sim={sim_unlocked} vs prod={prod_unlocked}",
            )


if __name__ == "__main__":
    unittest.main()
