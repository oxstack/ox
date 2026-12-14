#!/usr/bin/env python3
"""Offline ACP v1 peer for the Antigravity session host test."""
import json
import os
from pathlib import Path
import subprocess
import sys
from contextlib import contextmanager


SESSION = "fixture-antigravity-session"
FORK_SESSION = "fixture-antigravity-fork"
WORKER_SESSION = "fixture-antigravity-worker"
PLAN = "Review the workspace before editing"
FIRST_REPLY = "The plan is ready for review."
REOPEN_REPLY = "Continuing the same Antigravity session."
mode = "default"
model = "fixture-gemini-a"
effort = "high"
active_session = SESSION
prompt_id = None
permission_id = None
first_rejection = None
cancelled = False
job_id = None

MCP_MEMORY = "Antigravity fixture memory survives a reopened session."


@contextmanager
def worker_mcp(config):
    env = dict(os.environ, **{row["name"]: row["value"] for row in config["env"]})
    with subprocess.Popen([config["command"], *config["args"]], env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as helper:
        def call(method, **params):
            helper.stdin.write(json.dumps(dict(jsonrpc="2.0", id=1, method=method,
                                              params=params)) + "\n")
            helper.stdin.flush()
            reply = json.loads(helper.stdout.readline())
            assert reply.get("id") == 1 and "error" not in reply, reply
            return reply["result"]

        init = call("initialize", protocolVersion="2025-11-25")
        assert init["serverInfo"]["name"] == "ox_workers"
        assert "list_ox_hosts" in init["instructions"] and "placement" in init["instructions"]
        names = {tool["name"] for tool in call("tools/list")["tools"]}
        assert {"list_ox_hosts", "start_ox_worker", "recall_ox_memory", "save_ox_memory"} <= names
        yield call
        helper.stdin.close()
        assert helper.wait(timeout=5) == 0


def send(**frame):
    print(json.dumps(dict(jsonrpc="2.0", **frame)), flush=True)


def reply(key, **result):
    send(id=key, result=result)


def update(update_type, **fields):
    send(method="session/update", params={"sessionId": active_session,
         "update": dict(sessionUpdate=update_type, **fields)})


def chunk(role, text, key):
    update(f"{role}_message_chunk", messageId=key, content={"type": "text", "text": text})


def config_options():
    return [
        {"type": "select", "id": "mode", "name": "Mode", "category": "mode", "currentValue": mode,
         "options": [{"value": value, "name": name} for value, name in
                     (("default", "Default"), ("auto", "Auto"), ("plan", "Plan"), ("accept-edits", "Accept edits"))]},
        {"type": "select", "id": "model", "name": "Model", "category": "model", "currentValue": model,
         "options": [{"value": "fixture-gemini-a", "name": "Fixture Gemini A"},
                     {"value": "fixture-gemini-b", "name": "Fixture Gemini B"}]},
        {"type": "select", "id": "thought_level", "name": "Thinking Level", "category": "thought_level",
         "currentValue": effort,
         "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}, {"value": "xhigh", "name": "Extra"}]},
    ]


def legacy_models():
    return {
        "currentModelId": f"{model}-{effort}",
        "availableModels": [
            {"modelId": "fixture-gemini-a-high", "name": "Fixture Gemini A (High)"},
            {"modelId": "fixture-gemini-b-high", "name": "Fixture Gemini B (High)"},
            {"modelId": "fixture-gemini-b-xhigh", "name": "Fixture Gemini B (XHigh)"},
        ],
    }


def ask(key):
    tool = {"toolCallId": key, "title": "Review fixture command", "kind": "execute",
            "status": "pending"}
    update("tool_call", **tool)
    if key == "approve-first":
        tool["rawInput"] = {"CommandLine": "sudo id", "Cwd": os.getcwd()}
    options = [{"optionId": "allow-once", "kind": "allow_once", "name": "Allow once"},
               {"optionId": "reject-once", "kind": "reject_once", "name": "Reject once"}]
    send(id=key, method="session/request_permission",
         params={"sessionId": active_session, "toolCall": tool, "options": options})


# This program is installed in the fixture's private bin directory.
root = Path(__file__).resolve().parent.parent
with (root / "agy-errors").open("a") as errors:
    os.dup2(errors.fileno(), sys.stderr.fileno())
assert "GEMINI_API_KEY" not in os.environ
assert "ANTIGRAVITY_FIXTURE_API_KEY" not in os.environ
assert "OX_HOST_LIFETIME_SOCKET" not in os.environ
assert "OX_HOST_HELPER_TOKEN" not in os.environ
assert os.environ["AGY_CLI_DISABLE_AUTO_UPDATE"] == "true"
expect_yolo = (root / "expect-yolo").exists()
expected_args = ["acp"]
if expect_yolo:
    expected_args.append("--dangerously-skip-permissions")
assert sys.argv[1:] == expected_args, sys.argv
log_path = root / "agy.jsonl"
saved_prompt = root / "agy-prompt"
for line in sys.stdin:
    frame = json.loads(line)
    with log_path.open("a") as log:
        logged = json.loads(line)
        for server in logged.get("params", {}).get("mcpServers", []):
            server.pop("env", None)
        log.write(json.dumps(logged) + "\n")
    key = frame.get("id")
    method = frame.get("method")
    params = frame.get("params", {})
    if method in ("session/new", "session/load", "session/resume", "session/fork"):
        [worker_gateway] = params["mcpServers"]
        assert worker_gateway["name"] == "ox_workers"
        assert {entry["name"] for entry in worker_gateway["env"]} == {
            "OX_HOST_LIFETIME_SOCKET", "OX_HOST_HELPER_TOKEN"}
        assert Path(worker_gateway["command"]).resolve() == (root / "bin/ox").resolve()
        assert params["cwd"] == os.getcwd()
    if method == "initialize":
        assert params["protocolVersion"] == 1, params
        assert params["clientInfo"]["name"] == "ox", params
        agent_caps = {
            "loadSession": True,
            "sessionCapabilities": {"resume": {}, "load": {}, "fork": {}},
            "promptCapabilities": {"embeddedContext": True, "image": not (root / "text-only").exists()},
        }
        if (root / "system-prompt-append").exists():
            agent_caps["_meta"] = {"antigravity": {"systemPrompt": {"append": True}, "autoReview": True}}
        reply(key, protocolVersion=1, agentInfo={"name": "Antigravity ACP Server", "version": "1.5.25"},
              agentCapabilities=agent_caps,
              authMethods=[{"id": "oauth-personal", "name": "Log in with Google"}])
    elif method == "session/new":
        if (root / "signed-out").exists():
            send(id=key, error={"code": -32000, "message": "Authentication required"})
        else:
            if (root / "worker-session").exists():
                active_session = WORKER_SESSION
            reply(key, sessionId=active_session, configOptions=config_options(), models=legacy_models())
            update("available_commands_update", availableCommands=[
                {"name": "goal", "description": "Run until the goal is finished"},
                {"name": "compact", "description": "Compact the session context"},
            ])
    elif method == "session/fork":
        assert params["sessionId"] == SESSION, params["sessionId"]
        active_session = FORK_SESSION
        reply(key, sessionId=FORK_SESSION, configOptions=config_options(), models=legacy_models())
    elif method == "session/load":
        assert params["sessionId"] == SESSION, params["sessionId"]
        mode = "accept-edits"
        model = "fixture-gemini-b"
        chunk("user", saved_prompt.read_text(), "user-original")
        chunk("agent", FIRST_REPLY, "agent-original")
        reply(key, configOptions=config_options(), models=legacy_models())
    elif method == "session/resume":
        assert params["sessionId"] == SESSION, params["sessionId"]
        mode = "accept-edits"
        model = "fixture-gemini-b"
        reply(key, sessionId=SESSION, configOptions=config_options(), models=legacy_models())
    elif method == "session/set_config_option":
        assert params["sessionId"] == active_session, params
        if params["configId"] == "mode":
            assert params["value"] in ("default", "auto", "plan", "accept-edits"), params
            mode = params["value"]
        elif params["configId"] == "thought_level":
            assert params["value"] in ("low", "high", "xhigh"), params
            effort = params["value"]
        else:
            val = params["value"]
            if val == "fixture-gemini-b-xhigh":
                model, effort = "fixture-gemini-b", "xhigh"
            elif val == "fixture-gemini-b-high":
                model, effort = "fixture-gemini-b", "high"
            else:
                assert val in ("fixture-gemini-a", "fixture-gemini-b"), params
                model = val
        reply(key, configOptions=config_options(), models=legacy_models())
    elif method == "session/prompt":
        assert params["sessionId"] == active_session, params
        prompt = params["prompt"]
        assert all(p["type"] in ("resource", "text", "image") for p in prompt), params
        text = next((p["text"] for p in prompt if p["type"] == "text"), "")
        if any(p["type"] == "image" for p in prompt):
            assert not (root / "text-only").exists()

        if text.startswith("/goal "):
            assert mode == "plan", f"expected read worker in plan mode, got {mode}"
            assert model == "fixture-gemini-b" and effort == "xhigh", (model, effort)
            chunk("agent", "Antigravity goal worker finished.", "worker-goal-reply")
            reply(key, stopReason="end_turn")
        elif "Routine backup failover fixture" in text:
            assert mode == "accept-edits", f"expected backup routine in accept-edits mode, got {mode}"
            assert model == "fixture-gemini-b" and effort == "xhigh", (model, effort)
            chunk("agent", "Antigravity backup routine finished.", "routine-backup-reply")
            reply(key, stopReason="end_turn")
        elif text.startswith("<ox-handoff>"):
            assert mode == "plan", "the plan must be applied before the first prompt"
            with worker_mcp(worker_gateway) as call:
                hosts = call("tools/call", name="list_ox_hosts", arguments={},
                             _meta={"threadId": "untrusted-other-session"})
                assert not hosts.get("isError"), hosts
                assert any(host.get("parent_host") for host in hosts["structuredContent"]["hosts"]), hosts
                saved = call("tools/call", name="save_ox_memory", arguments={
                    "text": MCP_MEMORY, "scope": "host", "kind": "fact", "pin": False})
                assert not saved.get("isError"), saved
            saved_prompt.write_text(text)
            update("plan", entries=[{"content": PLAN, "priority": "high", "status": "in_progress"}])
            chunk("agent", "The plan is ", "agent-original")
            chunk("agent", "ready for review.", "agent-original")
            prompt_id, permission_id = key, "approve-first"
            ask(permission_id)
        elif text.startswith("Attached files on this host:\n"):
            uploaded = Path(json.loads(text.splitlines()[1]))
            assert uploaded.name == "Review notes.pdf"
            assert uploaded.read_bytes() == b"%PDF-1.7\nfixture"
            assert not uploaded.is_relative_to(Path.cwd())
            chunk("agent", "Read Review notes.pdf", "document-read")
            reply(key, stopReason="end_turn")
        elif text == "Start one OX worker":
            with worker_mcp(worker_gateway) as call:
                delegated = call("tools/call", name="delegate_to_ox_model", arguments={
                    "model": "fixture/fixture-model", "task": "Check the host API key."})
                assert not delegated.get("isError"), delegated
                assert delegated["structuredContent"]["answer"] == "The host API key worked.", delegated
                started = call("tools/call", name="start_ox_worker", arguments={
                    "runtime": "claude", "mode": "session", "permission_mode": "read",
                    "host": "parent", "task": "Report the fixture result."})
                assert not started.get("isError"), started
                job_id = started["structuredContent"]["job_id"]
                assert isinstance(job_id, int) and 1 <= job_id < 10**14, started
                # Both integer and decimal string job_id forms work over Antigravity MCP.
                for raw_job_id in (job_id, str(job_id)):
                    st = call("tools/call", name="ox_worker_status", arguments={"job_id": raw_job_id})
                    assert not st.get("isError"), st
                    assert st["structuredContent"]["job_id"] == job_id, st
            chunk("agent", "Started the fixture worker.", "worker-started")
            # Keep the lead working until its worker steers the same ACP turn.
            prompt_id = key
        elif text.startswith(f"OX worker #{job_id}: completed"):
            assert prompt_id is not None and key != prompt_id
            chunk("agent", "Received the fixture worker result.", "worker-completed")
            reply(key, stopReason="end_turn")
            reply(prompt_id, stopReason="end_turn")
            prompt_id = None
        elif text == "Start permission mode test":
            saved_prompt.write_text(text)
            chunk("agent", FIRST_REPLY, "agent-original")
            reply(key, stopReason="end_turn")
        elif text == "Verify reopened YOLO":
            assert expect_yolo and model == "fixture-gemini-b" and effort == "xhigh"
            chunk("agent", "Verified YOLO after reopening", "verified-yolo")
            reply(key, stopReason="end_turn")
        elif text == "Verify reopened Plan":
            assert not expect_yolo and mode == "plan"
            chunk("agent", "Verified Plan after reopening", "verified-plan")
            reply(key, stopReason="end_turn")
        elif text == "Start the steering test":
            prompt_id = key
            chunk("agent", "Working", "before-steer")
        elif text == "Steer while working":
            assert prompt_id is not None
            reply(prompt_id, stopReason="end_turn")
            prompt_id, permission_id = key, "after-steer"
            chunk("agent", "Steered", "after-steer")
            ask(permission_id)
        elif text == "Rejected steer":
            assert permission_id == "after-steer"
            send(id=key, error={"code": -32602, "message": "Fixture rejected the steer"})
        elif text == "Reject the first text":
            first_rejection = key
        elif text == "Reject the second text":
            assert first_rejection is not None
            for rejected in (first_rejection, key):
                send(id=rejected, error={"code": -32602, "message": "Fixture rejected text"})
            first_rejection = None
        elif text == "Another steer":
            assert permission_id == "after-steer"
            reply(key, stopReason="end_turn")
            chunk("agent", "Still working", "second-steer")
        elif text == "Cancel this turn":
            assert model == "fixture-gemini-b", model
            prompt_id, permission_id = key, "approve-second"
            ask(permission_id)
        elif text == "Continue after reopening":
            assert mode == "plan", "the fixed host policy must be applied before the resumed prompt"
            with worker_mcp(worker_gateway) as call:
                recalled = call("tools/call", name="recall_ox_memory", arguments={
                    "query": MCP_MEMORY, "scope": "host"})
                assert not recalled.get("isError"), recalled
                assert MCP_MEMORY in [m["text"] for m in recalled["structuredContent"]["memories"]]
            chunk("agent", REOPEN_REPLY, "agent-continuation")
            reply(key, stopReason="end_turn")
        elif text in ("Start in explicit YOLO", "Start with system prompt", ""):
            if text == "Start in explicit YOLO":
                assert expect_yolo, expected_args
            chunk("agent", "YOLO fixture response", str(key))
            reply(key, stopReason="end_turn")
        else:
            raise AssertionError(f"Unexpected prompt {text!r}")
    elif method == "session/cancel":
        assert "id" not in frame and params == {"sessionId": SESSION}, frame
        assert permission_id == "approve-second", permission_id
        cancelled = True
    elif method is None and key == permission_id and permission_id is not None:
        if permission_id in ("approve-first", "after-steer"):
            assert frame["result"] == {"outcome": {"outcome": "selected", "optionId": "reject-once"}}, frame
            reply(prompt_id, stopReason="end_turn")
        else:
            assert cancelled and frame["result"] == {"outcome": {"outcome": "cancelled"}}, frame
            reply(prompt_id, stopReason="cancelled")
        prompt_id = permission_id = None
    else:
        raise AssertionError(f"Unexpected ACP frame {frame!r}")
