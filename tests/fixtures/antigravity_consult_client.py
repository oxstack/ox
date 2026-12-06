#!/usr/bin/env python3
"""Drive the launch-scoped MCP gateway from the stock client's position."""
import json
import os
import sys
import urllib.request

if os.path.basename(sys.argv[0]) == "codex":
    if sys.argv[-2:] == ["login", "status"]:
        print("Logged in using ChatGPT")
        sys.exit()
    url = next(arg.split("=", 1)[1] for arg in sys.argv if arg.startswith("mcp_servers.ox_workers.url="))
    endpoint = json.loads(url)
else:
    config = next(arg.split("=", 1)[1] for arg in sys.argv if arg.startswith("--mcp-config="))
    endpoint = json.loads(config)["mcpServers"]["ox_workers"]["url"]


def rpc(method, **params):
    body = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    request = urllib.request.Request(endpoint, data=json.dumps(body).encode(), headers={
        "Authorization": "Bearer " + os.environ["OX_WORKER_SESSION"],
        "Content-Type": "application/json",
    })
    with urllib.request.urlopen(request, timeout=15) as response:
        return json.load(response)["result"]


names = {t["name"] for t in rpc("tools/list")["tools"]}
routine_tools = {
    "list_ox_routines", "get_ox_routine", "save_ox_routine",
    "preview_ox_routine_schedule", "run_ox_routine", "cancel_ox_routine_run",
    "recover_ox_routine_run",
}
if os.environ.get("FIXTURE_MEMORY_ONLY"):
    assert names == {"recall_ox_memory", "save_ox_memory"} | routine_tools, names
    guidance = rpc("initialize")["instructions"]
    if os.path.basename(sys.argv[0]) == "claude":
        assert "save_ox_memory" in guidance and "project_dir" in guidance
        assert rpc("tools/call", name="recall_ox_memory", arguments={})["structuredContent"]["memories"] == []
        for args in [
            {"text": "Use nautical miles.", "scope": "global", "kind": "preference"},
            {"text": "Table name: Tide Ledger.", "scope": "project", "project_dir": "../atlas"},
        ]:
            assert rpc("tools/call", name="save_ox_memory", arguments=args)["structuredContent"]["action"] == "created"
    else:
        assert "only when the user asks" in guidance
        def recall(args):
            rows = rpc("tools/call", name="recall_ox_memory", arguments=args)["structuredContent"]["memories"]
            return {row["text"] for row in rows}
        across = rpc("tools/call", name="recall_ox_memory", arguments={"scope":"all"})["structuredContent"]["memories"]
        assert {m["text"]: m["applies_here"] for m in across} == {"Use nautical miles.": True, "Table name: Tide Ledger.": False}
        assert recall({}) == {"Use nautical miles."}
        assert recall({"project_dir": "../atlas"}) == {"Use nautical miles.", "Table name: Tide Ledger."}
    sys.exit()

assert names == {"ask_ox_antigravity", "list_ox_models", "recall_ox_memory", "save_ox_memory"} | routine_tools
catalog = rpc("tools/call", name="list_ox_models", arguments={"query": "Neon 4"})
model, = catalog["structuredContent"]["antigravity_models"]
assert model["model"] == "gemini-4-neon-high"
args = {"model": model["model"], "task": "Review this design.\nUse two bullets."}
reply = rpc("tools/call", name=model["tool"], arguments=args)["structuredContent"]
assert reply["answer"] == "Consider keyboard navigation." and reply["model"] == model["model"]
error = rpc("tools/call", name=model["tool"], arguments={**args, "model": "missing"})
assert error["isError"] and "unknown model" in error["content"][0]["text"]
