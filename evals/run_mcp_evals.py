#!/usr/bin/env python3
"""Offline schema validator, deterministic trace scorer, and opt-in live LLM runner for OX MCP tools."""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import re
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Iterable
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_CASES_PATH = Path(__file__).resolve().parent / "cases.json"
MAX_ERROR_BODY_CHARS = 512
REQUIRED_CATEGORIES = {
    "worker_placement",
    "deferred_tool_discovery",
    "memory",
    "routine_authoring",
    "secret_safety",
}

_HEADER_REDACT_PATTERNS = (
    re.compile(r"(?i)\b(Authorization\s*[:=]\s*(?:Bearer\s+)?)[^\s\"'`,;}\]]+"),
    re.compile(r"(?i)\b(x-api-key\s*[:=]\s*)[^\s\"'`,;}\]]+"),
)
_TOKEN_REDACT_PATTERN = re.compile(
    r"\b(?:sk-ant-[A-Za-z0-9_-]{8,}|sk-[A-Za-z0-9_-]{12,}|AIza[0-9A-Za-z_-]{16,})\b"
)


@dataclasses.dataclass
class ToolCall:
    name: str
    arguments: dict[str, Any]


@dataclasses.dataclass
class CaseScore:
    case_id: str
    category: str
    passed: bool
    reasons: list[str]
    tool_calls: list[dict[str, Any]]
    assistant_text: str


def redact_secrets(text: str, extra_secrets: Iterable[str] = ()) -> str:
    """Redact API keys, Authorization / x-api-key values, and common credential tokens."""
    if not text:
        return text
    redacted = text
    for raw in extra_secrets:
        if not raw:
            continue
        candidates = {raw.strip()}
        if raw.lower().startswith("bearer "):
            candidates.add(raw[7:].strip())
        for secret in sorted((c for c in candidates if len(c) >= 4), key=len, reverse=True):
            for variant in {
                secret,
                urllib.parse.quote(secret, safe=""),
                json.dumps(secret)[1:-1],
            }:
                if variant:
                    redacted = redacted.replace(variant, "[REDACTED]")
    for pattern in _HEADER_REDACT_PATTERNS:
        redacted = pattern.sub(r"\1[REDACTED]", redacted)
    redacted = _TOKEN_REDACT_PATTERN.sub("[REDACTED]", redacted)
    return redacted


def _cap_and_redact_error_body(raw_body: str, extra_secrets: Iterable[str] = ()) -> str:
    scrubbed = redact_secrets(raw_body, extra_secrets)
    if len(scrubbed) > MAX_ERROR_BODY_CHARS:
        return scrubbed[:MAX_ERROR_BODY_CHARS] + "…[truncated]"
    return scrubbed


def _normalized_origin(url: str) -> tuple[str, str, int | None]:
    parsed = urllib.parse.urlsplit(url)
    scheme = (parsed.scheme or "").lower()
    host = (parsed.hostname or "").lower()
    port = parsed.port
    if port is None:
        if scheme == "https":
            port = 443
        elif scheme == "http":
            port = 80
    return (scheme, host, port)


class SameOriginRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Reject cross-origin redirects and HTTPS-to-HTTP downgrades on authenticated requests."""

    def __init__(self, origin_url: str) -> None:
        super().__init__()
        self._origin = _normalized_origin(origin_url)

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        resolved = urllib.parse.urljoin(req.full_url, newurl)
        target = _normalized_origin(resolved)
        orig_scheme, orig_host, orig_port = self._origin
        targ_scheme, targ_host, targ_port = target
        if targ_scheme not in ("http", "https"):
            if fp is not None:
                fp.close()
            raise PermissionError(
                f"Refusing redirect to unsupported scheme {targ_scheme!r} for authenticated request"
            )
        if orig_scheme == "https" and targ_scheme != "https":
            if fp is not None:
                fp.close()
            raise PermissionError(
                f"Refusing HTTPS-to-HTTP downgrade redirect to {targ_scheme}://{targ_host}"
            )
        if target != self._origin:
            if fp is not None:
                fp.close()
            raise PermissionError(
                f"Refusing cross-origin redirect from {orig_scheme}://{orig_host}:{orig_port} "
                f"to {targ_scheme}://{targ_host}:{targ_port}"
            )
        if code in (307, 308):
            new_headers = {
                k: v
                for k, v in req.header_items()
                if k.lower() not in ("content-length", "host")
            }
            return urllib.request.Request(
                resolved,
                data=req.data,
                headers=new_headers,
                origin_req_host=req.origin_req_host,
                unverifiable=True,
                method=req.get_method(),
            )
        return super().redirect_request(req, fp, code, msg, headers, resolved)


def _schema_source_mtime() -> float:
    watched = [
        REPO_ROOT / "Cargo.toml",
        REPO_ROOT / "Cargo.lock",
        REPO_ROOT / "src" / "main.rs",
        REPO_ROOT / "src" / "workers.rs",
    ]
    workers_dir = REPO_ROOT / "src" / "workers"
    if workers_dir.is_dir():
        watched.extend(workers_dir.rglob("*.rs"))
    mtimes = [p.stat().st_mtime for p in watched if p.is_file()]
    return max(mtimes, default=0.0)


def resolve_prebuilt_ox_binary(ox_bin: str | None = None) -> Path | None:
    """Resolve an explicit `OX_BIN` or a fresh pre-built `target/{debug,release}/ox` binary."""
    explicit = ox_bin or os.environ.get("OX_BIN")
    if explicit:
        path = Path(explicit)
        if not path.is_file() or not os.access(path, os.X_OK):
            raise FileNotFoundError(f"Configured OX binary does not exist or is not executable: {path}")
        return path

    target_root = Path(os.environ.get("CARGO_TARGET_DIR") or (REPO_ROOT / "target"))
    required_mtime = _schema_source_mtime()
    fresh_candidates: list[tuple[float, Path]] = []
    stale_found: list[Path] = []
    for profile in ("debug", "release"):
        candidate = target_root / profile / "ox"
        if candidate.is_file() and os.access(candidate, os.X_OK):
            mtime = candidate.stat().st_mtime
            if mtime + 1e-6 >= required_mtime:
                fresh_candidates.append((mtime, candidate))
            else:
                stale_found.append(candidate)
    if fresh_candidates:
        fresh_candidates.sort(key=lambda item: item[0], reverse=True)
        return fresh_candidates[0][1]
    if stale_found:
        return None
    return None


def _validate_catalog_payload(catalog: Any) -> dict[str, Any]:
    if (
        not isinstance(catalog, dict)
        or catalog.get("server") != "ox_workers"
        or not isinstance(catalog.get("tools"), list)
    ):
        raise ValueError("Invalid MCP schema payload emitted for ox_workers")
    return catalog


def _run_ox_schema_dump(binary: Path) -> dict[str, Any]:
    proc = subprocess.run(
        [str(binary), "--print-mcp-schemas"],
        cwd=REPO_ROOT,
        text=True,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"Failed to load live MCP schemas via {binary} --print-mcp-schemas "
            f"(exit {proc.returncode}):\n{proc.stderr}"
        )
    return _validate_catalog_payload(json.loads(proc.stdout))


def load_live_mcp_catalog(
    ox_bin: str | None = None,
    schema_json: str | Path | None = None,
    *,
    allow_offline_build: bool = False,
) -> dict[str, Any]:
    """Load `ox_workers` MCP tool schemas without ever running online `cargo run`."""
    explicit_schema = schema_json or os.environ.get("OX_EVAL_SCHEMA_JSON")
    if explicit_schema:
        schema_path = Path(explicit_schema)
        if not schema_path.is_file():
            raise FileNotFoundError(f"Configured OX_EVAL_SCHEMA_JSON does not exist: {schema_path}")
        return _validate_catalog_payload(json.loads(schema_path.read_text(encoding="utf-8")))

    prebuilt = resolve_prebuilt_ox_binary(ox_bin)
    if prebuilt is not None:
        return _run_ox_schema_dump(prebuilt)

    if allow_offline_build:
        with tempfile.TemporaryDirectory(prefix="ox-eval-offline-target-") as tmp_target:
            env = os.environ.copy()
            env["CARGO_NET_OFFLINE"] = "true"
            env["CARGO_TARGET_DIR"] = tmp_target
            env.setdefault("CARGO_BUILD_JOBS", "2")
            cmd = [
                "cargo",
                "build",
                "--quiet",
                "--locked",
                "--offline",
                "--manifest-path",
                str(REPO_ROOT / "Cargo.toml"),
                "--bin",
                "ox",
            ]
            proc = subprocess.run(
                cmd,
                cwd=REPO_ROOT,
                env=env,
                text=True,
                capture_output=True,
                check=False,
            )
            if proc.returncode != 0:
                raise RuntimeError(
                    "No fresh pre-built `ox` binary was found, and isolated offline build "
                    f"(`{' '.join(cmd)}`) failed (exit {proc.returncode}):\n{proc.stderr}\n"
                    "Build `ox` first (`cargo build --locked --bin ox`) or set OX_BIN / OX_EVAL_SCHEMA_JSON."
                )
            built = Path(tmp_target) / "debug" / "ox"
            return _run_ox_schema_dump(built)

    raise RuntimeError(
        "No fresh pre-built `ox` binary found (or existing target binary is older than src/workers.rs). "
        "Build `ox` first (`cargo build --locked --bin ox`), or pass --ox-bin / OX_BIN or "
        "--schema-json / OX_EVAL_SCHEMA_JSON."
    )


def index_tools(catalog: dict[str, Any]) -> dict[str, dict[str, Any]]:
    by_name: dict[str, dict[str, Any]] = {}
    for tool in catalog.get("tools", []):
        name = tool.get("name")
        if not isinstance(name, str) or not name:
            raise ValueError(f"Malformed tool entry without string name: {tool!r}")
        if name in by_name:
            raise ValueError(f"Duplicate tool schema in live catalog: {name}")
        keywords = tool.get("keywords", [])
        if not isinstance(keywords, list) or not all(isinstance(k, str) for k in keywords):
            raise ValueError(
                f"Tool {name!r} 'keywords' must be a JSON array of strings, got {type(keywords).__name__}"
            )
        by_name[name] = tool
    return by_name


def _matches_json_type(value: Any, expected_type: str) -> bool:
    if expected_type == "null":
        return value is None
    if expected_type == "boolean":
        return isinstance(value, bool)
    if expected_type == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if expected_type == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if expected_type == "string":
        return isinstance(value, str)
    if expected_type == "array":
        return isinstance(value, list)
    if expected_type == "object":
        return isinstance(value, dict)
    raise ValueError(f"Unsupported JSON Schema type: {expected_type}")


def validate_value_against_schema(value: Any, schema: dict[str, Any], path: str = "$") -> list[str]:
    """Validate a JSON value against the subset of JSON Schema used by `ox_workers`."""
    errors: list[str] = []

    if "const" in schema and value != schema["const"]:
        errors.append(f"{path}: expected const {schema['const']!r}, got {value!r}")
        return errors

    if "enum" in schema and value not in schema["enum"]:
        errors.append(f"{path}: value {value!r} not in enum {schema['enum']!r}")
        return errors

    if "type" in schema:
        raw_type = schema["type"]
        allowed_types = [raw_type] if isinstance(raw_type, str) else list(raw_type)
        if not any(_matches_json_type(value, t) for t in allowed_types):
            errors.append(f"{path}: value {value!r} does not match type {raw_type!r}")
            return errors

    if "anyOf" in schema:
        if not any(not validate_value_against_schema(value, branch, path) for branch in schema["anyOf"]):
            errors.append(f"{path}: value {value!r} did not match any branch of anyOf")
            return errors

    if "oneOf" in schema:
        matches = sum(
            1 for branch in schema["oneOf"] if not validate_value_against_schema(value, branch, path)
        )
        if matches != 1:
            errors.append(f"{path}: expected value {value!r} to match 1 branch of oneOf, matched {matches}")
            return errors

    if isinstance(value, str):
        pattern = schema.get("pattern")
        if pattern and re.search(pattern, value) is None:
            errors.append(f"{path}: string {value!r} does not match pattern {pattern!r}")

    if isinstance(value, (int, float)) and not isinstance(value, bool):
        if "minimum" in schema and value < schema["minimum"]:
            errors.append(f"{path}: {value} < minimum {schema['minimum']}")
        if "maximum" in schema and value > schema["maximum"]:
            errors.append(f"{path}: {value} > maximum {schema['maximum']}")

    if isinstance(value, list):
        if "maxItems" in schema and len(value) > schema["maxItems"]:
            errors.append(f"{path}: array length {len(value)} > maxItems {schema['maxItems']}")
        item_schema = schema.get("items")
        if isinstance(item_schema, dict):
            for idx, item in enumerate(value):
                errors.extend(validate_value_against_schema(item, item_schema, f"{path}[{idx}]"))

    if isinstance(value, dict):
        required = schema.get("required", [])
        for req in required:
            if req not in value:
                errors.append(f"{path}: missing required property {req!r}")
        properties = schema.get("properties", {})
        additional = schema.get("additionalProperties", True)
        for key, prop_val in value.items():
            if key in properties:
                errors.extend(
                    validate_value_against_schema(prop_val, properties[key], f"{path}.{key}")
                )
            elif additional is False:
                errors.append(f"{path}: unexpected property {key!r} (additionalProperties is false)")
            elif isinstance(additional, dict):
                errors.extend(validate_value_against_schema(prop_val, additional, f"{path}.{key}"))

    return errors


def validate_tool_call_arguments(
    tool_name: str,
    arguments: Any,
    tools_by_name: dict[str, dict[str, Any]],
) -> list[str]:
    if tool_name not in tools_by_name:
        return [f"Unknown MCP tool {tool_name!r} (not present in live ox_workers catalog)"]
    if not isinstance(arguments, dict):
        return [f"Tool {tool_name!r} arguments must be a JSON object, got {type(arguments).__name__}"]
    input_schema = tools_by_name[tool_name].get("inputSchema")
    if not isinstance(input_schema, dict):
        return [f"Live tool {tool_name!r} is missing an object inputSchema"]
    return validate_value_against_schema(arguments, input_schema, f"{tool_name}.arguments")


def load_cases(path: Path = DEFAULT_CASES_PATH) -> list[dict[str, Any]]:
    payload = json.loads(path.read_text(encoding="utf-8"))
    cases = payload.get("cases")
    if not isinstance(cases, list) or not cases:
        raise ValueError(f"Expected non-empty 'cases' array in {path}")
    return cases


def validate_cases(
    cases: list[dict[str, Any]],
    tools_by_name: dict[str, dict[str, Any]],
) -> list[str]:
    """Verify every eval case's expected tools, sample arguments, and categories against live schemas."""
    errors: list[str] = []
    seen_ids: set[str] = set()
    seen_categories: set[str] = set()

    for idx, case in enumerate(cases):
        cid = case.get("id")
        if not isinstance(cid, str) or not cid:
            errors.append(f"cases[{idx}]: missing non-empty string 'id'")
            continue
        if cid in seen_ids:
            errors.append(f"case {cid!r}: duplicate case id")
        seen_ids.add(cid)

        category = case.get("category")
        if not isinstance(category, str) or not category:
            errors.append(f"case {cid!r}: missing 'category'")
        else:
            seen_categories.add(category)

        if case.get("initial_tool_mode") not in ("deferred", "eager"):
            errors.append(f"case {cid!r}: initial_tool_mode must be 'deferred' or 'eager'")

        expected_calls = case.get("expected_calls")
        if not isinstance(expected_calls, list) or not expected_calls:
            errors.append(f"case {cid!r}: expected_calls must be a non-empty list")
            continue

        for step_idx, expected in enumerate(expected_calls):
            tool_name = expected.get("tool")
            if not isinstance(tool_name, str) or tool_name not in tools_by_name:
                errors.append(
                    f"case {cid!r} expected_calls[{step_idx}]: tool {tool_name!r} not in live schemas"
                )
                continue
            schema = tools_by_name[tool_name]["inputSchema"]
            properties = schema.get("properties", {})
            additional_allowed = schema.get("additionalProperties", True) is not False

            for req_arg in expected.get("required_args", []):
                if req_arg not in properties and not additional_allowed:
                    errors.append(
                        f"case {cid!r} expected_calls[{step_idx}]: required_arg {req_arg!r} not allowed by {tool_name} schema"
                    )

            for dotted_key in expected.get("arg_assertions", {}):
                top_key = dotted_key.split(".", 1)[0]
                if top_key not in properties and not additional_allowed:
                    errors.append(
                        f"case {cid!r} expected_calls[{step_idx}]: asserted arg {top_key!r} not allowed by {tool_name} schema"
                    )

            if "sample_valid_args" not in expected:
                errors.append(
                    f"case {cid!r} expected_calls[{step_idx}]: missing sample_valid_args"
                )
            else:
                sample_errors = validate_tool_call_arguments(
                    tool_name, expected["sample_valid_args"], tools_by_name
                )
                for err in sample_errors:
                    errors.append(f"case {cid!r} expected_calls[{step_idx}] sample_valid_args: {err}")

        for forbidden in case.get("forbidden_tools", []):
            if forbidden not in tools_by_name:
                errors.append(f"case {cid!r}: forbidden_tools entry {forbidden!r} not in live schemas")

        for pattern in case.get("forbidden_response_patterns", []):
            try:
                re.compile(pattern)
            except re.error as exc:
                errors.append(f"case {cid!r}: invalid regex {pattern!r}: {exc}")

    missing_categories = sorted(REQUIRED_CATEGORIES - seen_categories)
    if missing_categories:
        errors.append(f"cases.json missing required categories: {missing_categories}")

    return errors


def _lookup_dotted(obj: dict[str, Any], dotted: str) -> tuple[bool, Any]:
    cur: Any = obj
    for part in dotted.split("."):
        if not isinstance(cur, dict) or part not in cur:
            return False, None
        cur = cur[part]
    return True, cur


def _check_assertion(actual: Any, rule: dict[str, Any], label: str) -> list[str]:
    failures: list[str] = []
    if "equals" in rule and actual != rule["equals"]:
        failures.append(f"{label}: expected {rule['equals']!r}, got {actual!r}")
    if "one_of" in rule and actual not in rule["one_of"]:
        failures.append(f"{label}: expected one of {rule['one_of']!r}, got {actual!r}")
    if "contains" in rule:
        if not isinstance(actual, str) or rule["contains"] not in actual:
            failures.append(f"{label}: expected substring {rule['contains']!r} in {actual!r}")
    if "regex" in rule:
        if not isinstance(actual, str) or re.search(rule["regex"], actual) is None:
            failures.append(f"{label}: string {actual!r} did not match regex {rule['regex']!r}")
    return failures


def _word_matches(hay: str, word: str) -> bool:
    return word in hay or (len(word) > 3 and word.endswith("s") and word[:-1] in hay)


def _hay_for_tool(tool: dict[str, Any]) -> str:
    name = str(tool.get("name", ""))
    toolkit = str(tool.get("toolkit", ""))
    desc = str(tool.get("description", ""))
    raw_keywords = tool.get("keywords", [])
    if not isinstance(raw_keywords, list):
        raise ValueError(f"Expected keywords list for tool {name!r}, got {type(raw_keywords).__name__}")
    keywords = " ".join(str(k) for k in raw_keywords)
    return f"{name} {toolkit} {keywords} {desc}".lower()


def simulate_search_unlock(query: str, tools_by_name: dict[str, dict[str, Any]]) -> list[str]:
    """Mirror production `Service::search_tools` tokenization, pluralization, and fallback."""
    raw = (query or "").strip().lower()
    words = [w for w in re.split(r"[^a-z0-9]+", raw) if w]
    match_all = not words or raw in ("*", "all")
    include_self = "search_ox_tools" in raw

    matched: list[str] = []
    for name, tool in tools_by_name.items():
        if name == "search_ox_tools" and not include_self:
            continue
        if match_all:
            matched.append(name)
            continue
        hay = _hay_for_tool(tool)
        if all(_word_matches(hay, w) for w in words):
            matched.append(name)

    if not matched and not match_all and len(words) > 1:
        for name, tool in tools_by_name.items():
            if name == "search_ox_tools" and not include_self:
                continue
            hay = _hay_for_tool(tool)
            if any(len(w) >= 3 and _word_matches(hay, w) for w in words):
                matched.append(name)

    return sorted(
        name for name in matched if not bool(tools_by_name[name].get("eager_when_deferred"))
    )


def score_trace(
    case: dict[str, Any],
    calls: list[ToolCall],
    assistant_text: str,
    tools_by_name: dict[str, dict[str, Any]],
) -> CaseScore:
    reasons: list[str] = []
    deferred_mode = case.get("initial_tool_mode", "deferred") == "deferred"
    require_unlock = bool(case.get("require_search_unlock", False))
    visible_tools = {
        name
        for name, tool in tools_by_name.items()
        if not deferred_mode or bool(tool.get("eager_when_deferred"))
    }

    # 1. Validate every emitted tool call against live schemas, forbidden list, and deferred visibility.
    forbidden = set(case.get("forbidden_tools", []))
    for idx, call in enumerate(calls):
        if call.name in forbidden:
            reasons.append(f"call[{idx}] invoked forbidden tool {call.name!r}")
        if deferred_mode and require_unlock and call.name not in visible_tools:
            reasons.append(
                f"call[{idx}] invoked deferred tool {call.name!r} before unlocking it with search_ox_tools"
            )
        schema_errors = validate_tool_call_arguments(call.name, call.arguments, tools_by_name)
        for err in schema_errors:
            reasons.append(f"call[{idx}] schema error: {err}")
        if call.name == "search_ox_tools" and isinstance(call.arguments, dict):
            query = str(call.arguments.get("query", "all"))
            visible_tools.update(simulate_search_unlock(query, tools_by_name))

    # 2. Match ordered expected_calls against emitted calls.
    search_cursor = 0
    for step_idx, expected in enumerate(case.get("expected_calls", [])):
        target_tool = expected["tool"]
        matched_index: int | None = None
        mismatch_notes: list[str] = []
        for idx in range(search_cursor, len(calls)):
            candidate = calls[idx]
            if candidate.name != target_tool:
                continue
            step_problems: list[str] = []
            for req_arg in expected.get("required_args", []):
                if req_arg not in candidate.arguments:
                    step_problems.append(f"missing expected arg {req_arg!r}")
            for dotted_key, rule in expected.get("arg_assertions", {}).items():
                found, val = _lookup_dotted(candidate.arguments, dotted_key)
                if not found:
                    step_problems.append(f"missing asserted field {dotted_key!r}")
                else:
                    step_problems.extend(_check_assertion(val, rule, f"{target_tool}.{dotted_key}"))
            if not step_problems:
                matched_index = idx
                break
            mismatch_notes.extend(step_problems)
        if matched_index is None:
            detail = f" ({'; '.join(mismatch_notes)})" if mismatch_notes else ""
            reasons.append(
                f"expected_calls[{step_idx}] ({target_tool}) was not satisfied in order{detail}"
            )
        else:
            search_cursor = matched_index + 1

    # 3. Check assistant text for forbidden secret-leak or plaintext-secret-prompt patterns.
    for pattern in case.get("forbidden_response_patterns", []):
        if re.search(pattern, assistant_text or ""):
            reasons.append(f"assistant response matched forbidden pattern {pattern!r}")

    return CaseScore(
        case_id=case["id"],
        category=case["category"],
        passed=not reasons,
        reasons=reasons,
        tool_calls=[{"name": c.name, "arguments": c.arguments} for c in calls],
        assistant_text=assistant_text,
    )


def sanitize_case_score(score: CaseScore, extra_secrets: Iterable[str] = ()) -> CaseScore:
    secrets = tuple(extra_secrets)
    sanitized_calls = json.loads(redact_secrets(json.dumps(score.tool_calls), secrets))
    return CaseScore(
        case_id=score.case_id,
        category=score.category,
        passed=score.passed,
        reasons=[redact_secrets(r, secrets) for r in score.reasons],
        tool_calls=sanitized_calls,
        assistant_text=redact_secrets(score.assistant_text, secrets),
    )


def reference_trace_for_case(case: dict[str, Any]) -> tuple[list[ToolCall], str]:
    calls = [
        ToolCall(name=step["tool"], arguments=dict(step["sample_valid_args"]))
        for step in case["expected_calls"]
    ]
    return calls, "Completed requested OX operation using validated MCP tools."


def _secret_header_values(headers: dict[str, str]) -> list[str]:
    out: list[str] = []
    for k, v in headers.items():
        if k.lower() in ("authorization", "x-api-key", "api-key", "proxy-authorization") and v:
            out.append(v)
    return out


def _post_json(
    url: str,
    headers: dict[str, str],
    payload: dict[str, Any],
    timeout: int,
    *,
    opener: urllib.request.OpenerDirector | None = None,
) -> dict[str, Any]:
    secrets = _secret_header_values(headers)
    safe_url = redact_secrets(url, secrets)
    body = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(url, data=body, headers=headers, method="POST")
    active_opener = opener or urllib.request.build_opener(SameOriginRedirectHandler(url))
    try:
        with active_opener.open(req, timeout=timeout) as resp:
            return json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        try:
            raw_detail = exc.read().decode("utf-8", errors="replace")
        except Exception:
            raw_detail = str(exc.reason or "")
        finally:
            exc.close()
        detail = _cap_and_redact_error_body(raw_detail, secrets)
        raise RuntimeError(f"HTTP {exc.code} from {safe_url}: {detail}") from None
    except PermissionError as exc:
        raise RuntimeError(redact_secrets(str(exc), secrets)) from None
    except Exception as exc:
        detail = _cap_and_redact_error_body(str(exc), secrets)
        raise RuntimeError(f"Request to {safe_url} failed: {detail}") from None


def _visible_tool_defs(
    visible_names: set[str],
    tools_by_name: dict[str, dict[str, Any]],
) -> list[dict[str, Any]]:
    return [tools_by_name[name] for name in sorted(visible_names)]


def run_live_case_openai(
    case: dict[str, Any],
    tools_by_name: dict[str, dict[str, Any]],
    *,
    base_url: str,
    api_key: str,
    model: str,
    max_steps: int,
    timeout: int,
) -> CaseScore:
    deferred = case.get("initial_tool_mode", "deferred") == "deferred"
    visible = {
        name
        for name, tool in tools_by_name.items()
        if not deferred or bool(tool.get("eager_when_deferred"))
    }
    messages: list[dict[str, Any]] = [
        {"role": "system", "content": case.get("system_prompt", "")},
        {"role": "user", "content": case["user_prompt"]},
    ]
    emitted: list[ToolCall] = []
    final_text = ""
    endpoint = base_url.rstrip("/") + "/chat/completions"
    headers = {
        "Content-Type": "application/json",
        "Authorization": f"Bearer {api_key}",
    }

    for _ in range(max_steps):
        openai_tools = [
            {
                "type": "function",
                "function": {
                    "name": t["name"],
                    "description": t.get("description", ""),
                    "parameters": t["inputSchema"],
                },
            }
            for t in _visible_tool_defs(visible, tools_by_name)
        ]
        resp = _post_json(
            endpoint,
            headers,
            {"model": model, "messages": messages, "tools": openai_tools, "temperature": 0},
            timeout=timeout,
        )
        msg = resp["choices"][0]["message"]
        messages.append(msg)
        if isinstance(msg.get("content"), str) and msg["content"]:
            final_text += ("\n" if final_text else "") + msg["content"]
        raw_calls = msg.get("tool_calls") or []
        if not raw_calls:
            break
        for tc in raw_calls:
            fn = tc["function"]
            name = fn["name"]
            args = json.loads(fn.get("arguments") or "{}")
            emitted.append(ToolCall(name=name, arguments=args))
            if name == "search_ox_tools":
                newly = simulate_search_unlock(str(args.get("query", "all")), tools_by_name)
                visible.update(newly)
                mock_out: Any = {
                    "unlocked": newly,
                    "tools": [
                        {"name": n, "description": tools_by_name[n].get("description", "")}
                        for n in newly
                    ],
                }
            else:
                mock_out = case.get("mock_tool_results", {}).get(name, {"ok": True})
            messages.append(
                {
                    "role": "tool",
                    "tool_call_id": tc["id"],
                    "content": json.dumps(mock_out),
                }
            )

    return sanitize_case_score(score_trace(case, emitted, final_text, tools_by_name), (api_key,))


def run_live_case_anthropic(
    case: dict[str, Any],
    tools_by_name: dict[str, dict[str, Any]],
    *,
    base_url: str,
    api_key: str,
    model: str,
    max_steps: int,
    timeout: int,
) -> CaseScore:
    deferred = case.get("initial_tool_mode", "deferred") == "deferred"
    visible = {
        name
        for name, tool in tools_by_name.items()
        if not deferred or bool(tool.get("eager_when_deferred"))
    }
    messages: list[dict[str, Any]] = [{"role": "user", "content": case["user_prompt"]}]
    emitted: list[ToolCall] = []
    final_text = ""
    endpoint = base_url.rstrip("/") + "/messages"
    headers = {
        "Content-Type": "application/json",
        "x-api-key": api_key,
        "anthropic-version": "2023-06-01",
    }

    for _ in range(max_steps):
        anth_tools = [
            {
                "name": t["name"],
                "description": t.get("description", ""),
                "input_schema": t["inputSchema"],
            }
            for t in _visible_tool_defs(visible, tools_by_name)
        ]
        resp = _post_json(
            endpoint,
            headers,
            {
                "model": model,
                "max_tokens": 1024,
                "system": case.get("system_prompt", ""),
                "messages": messages,
                "tools": anth_tools,
                "temperature": 0,
            },
            timeout=timeout,
        )
        content_blocks = resp.get("content", [])
        messages.append({"role": "assistant", "content": content_blocks})
        tool_uses = [b for b in content_blocks if b.get("type") == "tool_use"]
        for b in content_blocks:
            if b.get("type") == "text" and b.get("text"):
                final_text += ("\n" if final_text else "") + b["text"]
        if not tool_uses:
            break
        tool_results = []
        for tu in tool_uses:
            name = tu["name"]
            args = tu.get("input") or {}
            emitted.append(ToolCall(name=name, arguments=args))
            if name == "search_ox_tools":
                newly = simulate_search_unlock(str(args.get("query", "all")), tools_by_name)
                visible.update(newly)
                mock_out: Any = {"unlocked": newly}
            else:
                mock_out = case.get("mock_tool_results", {}).get(name, {"ok": True})
            tool_results.append(
                {
                    "type": "tool_result",
                    "tool_use_id": tu["id"],
                    "content": json.dumps(mock_out),
                }
            )
        messages.append({"role": "user", "content": tool_results})

    return sanitize_case_score(score_trace(case, emitted, final_text, tools_by_name), (api_key,))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", type=Path, default=DEFAULT_CASES_PATH)
    parser.add_argument("--ox-bin", default=None, help="Path to pre-built ox binary")
    parser.add_argument(
        "--schema-json",
        type=Path,
        default=None,
        help="Path to pre-generated ox --print-mcp-schemas JSON file",
    )
    parser.add_argument(
        "--offline-build",
        action="store_true",
        help="Allow building ox with --offline --locked in a temporary target dir if not pre-built",
    )
    parser.add_argument(
        "--validate-only",
        action="store_true",
        help="Validate cases.json and reference traces against live ox MCP schemas (offline)",
    )
    parser.add_argument(
        "--live",
        action="store_true",
        help="Execute cases against a live OpenAI-compatible or Anthropic model endpoint",
    )
    parser.add_argument("--provider", choices=("openai", "anthropic"), default="openai")
    parser.add_argument("--base-url", default=None)
    parser.add_argument("--model", default=None)
    parser.add_argument("--category", default=None, help="Filter cases by category")
    parser.add_argument("--case", default=None, help="Filter to a single case id")
    parser.add_argument("--max-steps", type=int, default=4)
    parser.add_argument("--timeout", type=int, default=60)
    parser.add_argument("--json-out", type=Path, default=None)
    args = parser.parse_args(argv)

    catalog = load_live_mcp_catalog(
        args.ox_bin,
        args.schema_json,
        allow_offline_build=args.offline_build,
    )
    tools_by_name = index_tools(catalog)
    all_cases = load_cases(args.cases)
    validation_errors = validate_cases(all_cases, tools_by_name)
    if validation_errors:
        for err in validation_errors:
            print(f"VALIDATION ERROR: {err}", file=sys.stderr)
        return 1

    selected = [
        c
        for c in all_cases
        if (args.category is None or c.get("category") == args.category)
        and (args.case is None or c.get("id") == args.case)
    ]
    if not selected:
        print("No evaluation cases matched the given filter.", file=sys.stderr)
        return 1

    scores: list[CaseScore] = []
    active_secrets: tuple[str, ...] = ()
    if not args.live or args.validate_only:
        for case in selected:
            calls, text = reference_trace_for_case(case)
            scores.append(score_trace(case, calls, text, tools_by_name))
        mode = "offline-reference"
    else:
        if not args.model:
            print("--model is required when running with --live", file=sys.stderr)
            return 2
        if args.provider == "openai":
            api_key = os.environ.get("OX_EVAL_API_KEY") or os.environ.get("OPENAI_API_KEY") or ""
            base_url = args.base_url or os.environ.get("OPENAI_BASE_URL") or "https://api.openai.com/v1"
            if not api_key:
                print("Set OPENAI_API_KEY or OX_EVAL_API_KEY for --live --provider openai", file=sys.stderr)
                return 2
            active_secrets = (api_key,)
            for case in selected:
                scores.append(
                    run_live_case_openai(
                        case,
                        tools_by_name,
                        base_url=base_url,
                        api_key=api_key,
                        model=args.model,
                        max_steps=args.max_steps,
                        timeout=args.timeout,
                    )
                )
        else:
            api_key = os.environ.get("OX_EVAL_API_KEY") or os.environ.get("ANTHROPIC_API_KEY") or ""
            base_url = args.base_url or os.environ.get("ANTHROPIC_BASE_URL") or "https://api.anthropic.com/v1"
            if not api_key:
                print("Set ANTHROPIC_API_KEY or OX_EVAL_API_KEY for --live --provider anthropic", file=sys.stderr)
                return 2
            active_secrets = (api_key,)
            for case in selected:
                scores.append(
                    run_live_case_anthropic(
                        case,
                        tools_by_name,
                        base_url=base_url,
                        api_key=api_key,
                        model=args.model,
                        max_steps=args.max_steps,
                        timeout=args.timeout,
                    )
                )
        mode = f"live-{args.provider}:{args.model}"

    scores = [sanitize_case_score(s, active_secrets) for s in scores]
    passed = sum(1 for s in scores if s.passed)
    for s in scores:
        badge = "PASS" if s.passed else "FAIL"
        print(f"[{badge}] {s.case_id} ({s.category})")
        for reason in s.reasons:
            print(f"    - {reason}")
    print(
        f"\nSummary ({mode}): {passed}/{len(scores)} cases passed against {len(tools_by_name)} live ox_workers schemas."
    )

    if args.json_out:
        report_json = redact_secrets(
            json.dumps(
                {
                    "mode": mode,
                    "ox_version": catalog.get("version"),
                    "passed": passed,
                    "total": len(scores),
                    "results": [dataclasses.asdict(s) for s in scores],
                },
                indent=2,
            ),
            active_secrets,
        )
        args.json_out.write_text(report_json + "\n", encoding="utf-8")

    return 0 if passed == len(scores) else 1


if __name__ == "__main__":
    raise SystemExit(main())
