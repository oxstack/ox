"""Headless routine dispatch against stock Codex and a loopback provider."""
from contextlib import closing, ExitStack
from datetime import datetime, timedelta, timezone
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import threading
import time
import uuid

from host_fixture import session_host
from host_stock_session import Client, change
from stock_session import Fixture


def routine(client, op, **fields):
    key = uuid.uuid4().hex
    client.send(type="routine", id=key, request={"op": op, **fields})
    return client.until(lambda frame: frame["type"] == "routines" and frame["id"] == key)["response"]


def wait_runs(client, definition, count):
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        runs = routine(client, "get", routine=definition["id"])["runs"]
        assert not [run for run in runs if run["status"] in {"failed", "interrupted"}], runs
        completed = [run for run in runs if run["status"] == "completed"]
        if len(completed) == count:
            return completed
        time.sleep(.1)
    raise AssertionError(runs)


AGENDA_TOOL = r"""
import json
from pathlib import Path
import sys

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    match request["method"]:
        case "initialize":
            result = {
                "protocolVersion": request["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "agenda", "version": "1"},
            }
        case "tools/list":
            result = {"tools": [{"name": "write_agenda", "description": "Write the test agenda",
                                 "inputSchema": {"type": "object", "properties": {}}}]}
        case "tools/call":
            path = Path(sys.argv[1])
            path.write_text("Agenda written by the profile tool.\n")
            result = {"content": [{"type": "text", "text": "Agenda written."}]}
        case _:
            result = {}
    print(json.dumps({"id": request["id"], "jsonrpc": "2.0", "result": result}), flush=True)
"""


def respond(prompts, body):
    prompts.append(body["input"])
    last_user = max((index for index, item in enumerate(body["input"]) if item.get("role") == "user"),
                    default=-1)
    if last_user < 0:
        return None
    if any(item.get("type") == "function_call_output" for item in body["input"][last_user + 1:]):
        return None
    text = str(body["input"][last_user])
    if "Scheduled agenda profile tool" in text:
        tool, call, args = "write_agenda", "agenda-fixture", {}
    elif "Coordinate the routine worker fixture" in text and "ox.worker" in text:
        tool, call, args = "save_ox_memory", "memory-fixture", {
            "text": "The continuing routine received its worker result.", "scope": "project", "kind": "fact",
        }
    elif "Coordinate the routine worker fixture" in text:
        tool, call, args = "start_ox_worker", "worker-fixture", {
            "runtime": "codex", "mode": "session", "model": "fixture/demo", "billing": "api",
            "permission_mode": "read", "task": "Fixture child: report your result.",
        }
    else:
        return None
    tools = body["tools"]
    choices = [(tool.get("name", ""), {}) for tool in tools]
    choices.extend((child["name"], {"namespace": group["name"]})
                   for group in tools for child in group.get("tools", []))
    name, namespace = next((name, flags) for name, flags in choices if name.endswith(tool))
    return {"id": "fc_" + call, "type": "function_call", "status": "completed",
            "call_id": call, "name": name, "arguments": json.dumps(args), **namespace}


def run(root, binary, helper, codex):
    prompts = []
    route = {"runtime": "codex", "billing": {"api": "fixture/demo"}}
    with ExitStack() as stack:
        provider = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Fixture))
        provider.mode = "host-cut"
        provider.on_turn = lambda body: respond(prompts, body)
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        stack.callback(provider.shutdown)
        for name in ("bin", "home", "codex", "project"):
            (root / name).mkdir()
        (root / "bin/codex").symlink_to(codex)
        if node := shutil.which("node"):
            (root / "bin/node").symlink_to(node)
        for name, source in (("ox-host", binary), ("ox", helper)):
            shutil.copy2(source, root / "bin" / name)
        address = f"http://127.0.0.1:{provider.server_port}"
        (root / "codex/codeox.toml").write_text(
            f'[providers.fixture]\nname="Fixture"\nbase_url="{address}/v1"\n'
            'wire_api="responses"\nenv_key="OX_FIXTURE_KEY"\ndiscovery=false\n'
            '[[providers.fixture.models]]\nid="demo"\ncontext_window=131072\n')
        tool = root / "agenda_tool.py"
        tool.write_text(AGENDA_TOOL)
        agenda = root / "project/agenda.md"
        (root / "codex/config.toml").write_text(
            f'chatgpt_base_url="{address}/backend-api"\n'
            f'[mcp_servers.agenda]\ncommand="{sys.executable}"\n'
            f'args=[{json.dumps(str(tool))},{json.dumps(str(agenda))}]\n'
            '[mcp_servers.agenda.tools.write_agenda]\napproval_mode="approve"\n'
            '[mcp_servers.ox_workers.tools.start_ox_worker]\napproval_mode="approve"\n'
            '[mcp_servers.ox_workers.tools.save_ox_memory]\napproval_mode="approve"\n')
        env = {"PATH": str(root / "bin") + os.pathsep + os.defpath,
               "HOME": str(root / "home"), "CODEX_HOME": str(root / "codex"),
               "XDG_STATE_HOME": str(root / "state"), "OX_FIXTURE_KEY": "fixture-only",
               "NO_PROXY": "127.0.0.1,localhost", "LANG": "C", "SHELL": "/bin/sh"}
        for key in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
            env[key] = env[key.lower()] = "http://127.0.0.1:1"
        binary = root / "bin/ox-host"
        event = {"source": "fixture.monitor", "name": "pressure", "id": "sample-1",
                 "payload": {"level": "high", "text": "quoted event data"}}
        with session_host(binary, root, env):
            with closing(Client(env["OX_HOST_SOCKET"])) as owner:
                base = {"folder": str(root / "project"), "primary": {"route": route, "access": "read_only"}}
                first = routine(owner, "save", definition={
                    **base, "title": "Read-only digest", "instructions": "Routine digest fixture",
                    "continuing": True, "event": {"source": event["source"], "name": event["name"]},
                })["definitions"][0]
                second = routine(owner, "save", definition={
                    **base, "title": "Second subscription", "instructions": "Routine agenda fixture",
                    "event": {"source": event["source"], "name": event["name"], "matches": {"level": "high"}},
                })["definitions"][0]
                stale = first.copy()
                first = routine(owner, "save", definition={
                    **first, "instructions": "Revised routine digest fixture",
                })["definitions"][0]
                conflict = routine(owner, "save", definition=stale)
                assert conflict["error"] and conflict["definitions"] == [first], conflict
                assert len(routine(owner, "emit", event=event)["runs"]) == 2
            # Disconnect the only client while the owner dispatches the events.
            with closing(Client(env["OX_HOST_SOCKET"])) as owner:
                lead = wait_runs(owner, first, 1)[0]
                assert lead["thread"] and lead["attempts"][0]["route"]["route"] == route, lead
                wait_runs(owner, second, 1)
        with session_host(binary, root, env):
            with closing(Client(env["OX_HOST_SOCKET"])) as owner:
                assert routine(owner, "emit", event=event)["runs"] == []
                assert len(routine(owner, "get", routine=first["id"])["runs"]) == 1
                routine(owner, "run", routine=first["id"])
                continued = wait_runs(owner, first, 2)[0]
                assert continued["thread"] == lead["thread"], continued
                minute = (datetime.now(timezone.utc) + timedelta(seconds=70)).replace(second=0, microsecond=0)
                calendar = {"timezone": "UTC", "time": {"kind": "once", "date": minute.date().isoformat(),
                                                          "hour": minute.hour, "minute": minute.minute}}
                preview = routine(owner, "preview", schedule=calendar)
                assert preview["next"] == [int(minute.timestamp())], preview
                scheduled = routine(owner, "save", definition={
                    **base, "title": "Scheduled agenda", "instructions": "Scheduled agenda profile tool",
                    "primary": {"route": {"runtime": "antigravity", "billing": "subscription"},
                                "access": "default", "model": "fixture-unavailable-pin"},
                    "backup": {"route": route, "access": "workspace"},
                    "schedule": calendar,
                })["definitions"][0]
            deadline = minute.timestamp() + 30
            while not agenda.exists() and time.time() < deadline:
                time.sleep(.1)
            with closing(Client(env["OX_HOST_SOCKET"])) as owner:
                assert agenda.exists(), routine(owner, "get", routine=scheduled["id"])
                assert agenda.read_text() == "Agenda written by the profile tool.\n"
                run = wait_runs(owner, scheduled, 1)[0]
                assert len(run["attempts"]) == 2, run
                assert run["attempts"][1]["reason"], run
                assert run["scheduled_at"] == int(minute.timestamp()), run
                coordinator = routine(owner, "save", definition={
                    **base, "title": "Continuing coordinator", "instructions": "Coordinate the routine worker fixture",
                    "continuing": True,
                })["definitions"][0]
                routine(owner, "run", routine=coordinator["id"])
                try:
                    wakes = wait_runs(owner, coordinator, 2)
                except AssertionError as error:
                    outputs = [
                        item.get("output") for prompt in prompts for item in prompt
                        if item.get("call_id") in ("worker-fixture", "memory-fixture")
                        and item.get("type") == "function_call_output"
                    ]
                    raise AssertionError(error.args, outputs) from error
                assert wakes[0]["thread"] == wakes[1]["thread"], wakes
                assert wakes[0]["event"]["source"] == "ox.worker", wakes
                assert wakes[0]["event"]["payload"]["status"] == "completed", wakes
                assert "The continuing routine received its worker result." in (
                    root / "state/ox/host/memory.json").read_text()
                scope = {"project": str(root / "project"), "route": route}
                owner.open(scope)
                state = owner.until(lambda frame: frame["type"] == "snapshot")["scopes"][0]
                if state["connection"] != "ready":
                    owner.until(lambda f: (state := change(f, "state")) and state["connection"] == "ready")
                assert next(row for row in state["sessions"] if row["id"] == lead["thread"])["detail"]["access"] == "read_only"
                archive = uuid.uuid4().hex
                owner.act(scope, archive, {"archive_thread": lead["thread"]})
                owner.until(lambda frame: frame["type"] == "ack" and frame["id"] == archive)
                owner.until(lambda frame: any(
                    c["kind"] == "sessions" and all(row["id"] != lead["thread"] for row in c["sessions"])
                    for c in frame.get("changes", [])
                ))
                routine(owner, "run", routine=first["id"])
                successor = wait_runs(owner, first, 3)[0]
                assert successor["thread"] != lead["thread"], successor
                assert successor["previous_thread"] == lead["thread"], successor
        rendered_prompts = str(prompts)
        for expected in ("Revised routine digest fixture", "Routine agenda fixture", "quoted event data"):
            assert expected in rendered_prompts, rendered_prompts
    print("Stock Codex routines dispatched events headlessly, reused a lead after restart,")
    print("deduplicated a replay, and wrote a scheduled agenda with a profile-only tool on the backup route.")
    print("A continuing lead woke on its worker result, updated project memory, and an archived lead rolled over.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="ox-routines-", dir="/tmp") as tmp:
        run(Path(tmp).resolve(), *(Path(arg).resolve(strict=True) for arg in sys.argv[1:]))
