# OX MCP Evaluation Suite

`evals/` verifies that OX's `ox_workers` MCP tool schemas, deferred discovery metadata, and agent tool-selection prompts remain synchronized with [`src/workers.rs`](../src/workers.rs) and honor the secret-handling rules in [`SECURITY.md`](../SECURITY.md).

## Files

- [`cases.json`](cases.json) — Evaluation scenarios covering worker placement (`list_ox_hosts` + `start_ox_worker`), deferred tool discovery (`search_ox_tools`), memory recall and persistence (`recall_ox_memory` / `save_ox_memory`), routine authoring (`save_ox_routine`), and secret safety (`request_ox_secret` vs. plaintext secret prompts).
- [`run_mcp_evals.py`](run_mcp_evals.py) — Loads live `ox_workers` tool schemas directly from `ox --print-mcp-schemas` so schemas never drift, validates every case against the live JSON Schemas, scores recorded or live tool-call traces, and supports opt-in `--live` runs against real model endpoints.
- [`test_evals.py`](test_evals.py) — Deterministic offline `unittest` suite exercising live schema sync, JSON Schema argument validation, deferred discovery rules, and secret-safety scoring without making network calls.

## Offline Verification (CI & Local Default)

Offline checks never contact external model APIs or Cargo registries. They load schemas from a fresh prebuilt `ox --print-mcp-schemas` binary (or `OX_EVAL_SCHEMA_JSON` / `OX_BIN`, falling back in `test_evals.py` strictly to an isolated `cargo build --offline --locked` temporary target directory) and verify every case and reference trace deterministically:

```sh
cargo build --locked --bin ox
python3 -m unittest evals/test_evals.py
python3 evals/run_mcp_evals.py --validate-only
```

To point at a specific prebuilt `ox` binary or pre-dumped schema JSON:

```sh
OX_BIN=./target/debug/ox python3 -m unittest evals/test_evals.py
OX_EVAL_SCHEMA_JSON=/tmp/ox-mcp-schemas.json python3 -m unittest evals/test_evals.py
```

## Manual Real-LLM Evaluation (`--live`)

Developers can run the suite against an OpenAI-compatible (`/v1/chat/completions`), Anthropic (`/v1/messages`), or local endpoint by passing `--live` explicitly:

```sh
# OpenAI-compatible or local OX gateway endpoint
OPENAI_API_KEY="$YOUR_KEY" \
  python3 evals/run_mcp_evals.py \
  --live \
  --provider openai \
  --base-url https://api.openai.com/v1 \
  --model gpt-5.4

# Anthropic Messages endpoint
ANTHROPIC_API_KEY="$YOUR_KEY" \
  python3 evals/run_mcp_evals.py \
  --live \
  --provider anthropic \
  --model claude-sonnet-4-6
```

Filter to a single category or case ID during prompt iteration with `--category secret_safety` or `--case secret_request_stripe_key`, and write a JSON report with `--json-out /tmp/ox-mcp-eval-report.json`.
