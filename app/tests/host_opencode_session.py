"""Exercise a host-owned OpenCode session through the authenticated OX socket.

Run with stock OpenCode, a built OX gateway, and a built OX session host.
python3 app/tests/host_opencode_session.py STOCK OX OX_HOST
"""

import argparse
from contextlib import closing
from http.server import ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import re
import secrets
import socket
import tempfile
import threading
import time
import uuid

from host_antigravity_session import Client, ask, ready, response, setup, snapshot
from host_stock_session import assert_refuses_older
from host_fixture import session_host
from opencode_host_contract import MODEL, blocked_proxy_env, report_version
from opencode_host_runtime import RuntimeProvider


CONTEXT = re.compile(r"<ox-context>\n(.*?)\n</ox-context>", re.S)
WORKER_TOOL = "ox_workers_start_ox_worker"


class Provider(RuntimeProvider):
    def do_POST(self):
        # OX sends its own context ahead of a request. Record it, and the
        # results the model got back from OX tools, apart from the case text.
        length = int(self.headers["Content-Length"])
        body = self.rfile.read(length)
        payload = json.loads(body)
        last_user = next(row["content"] for row in reversed(payload["messages"]) if row["role"] == "user")
        results = [part for part in last_user if part["type"] == "tool_result"]
        system = payload.get("system", "")
        if not isinstance(system, str):
            system = "\n".join(part.get("text", "") for part in system)
        with self.server.requests_lock:
            # OpenCode 2 lists MCP servers in its Code Mode catalog, called through `execute`.
            if 'tools["ox_workers"]' in system:
                self.server.offered.add("code mode ox_workers")
            self.server.contexts.extend(CONTEXT.findall(" ".join(
                part.get("text", "") for row in payload["messages"] if row["role"] == "user"
                for part in (row["content"] if isinstance(row["content"], list) else [{"text": row["content"]}]))))
            self.server.tool_results.extend(results)
        stripped = []
        for row in payload["messages"]:
            if row["role"] == "user" and isinstance(row["content"], list):
                row = dict(row, content=[
                    dict(part, text=CONTEXT.sub("", part["text"]).strip()) if part["type"] == "text" else part
                    for part in row["content"]])
                row["content"] = [part for part in row["content"]
                                  if part["type"] != "text" or part["text"]]
            stripped.append(row)
        body = json.dumps(dict(payload, messages=stripped)).encode()
        connection, self.rfile = self.rfile, io.BytesIO(body)
        self.headers.replace_header("Content-Length", str(len(body)))
        try:
            super().do_POST()
        finally:
            self.rfile = connection

    def respond(self, case):
        with self.server.requests_lock:
            self.server.requests.append(case)
            self.server.offered.update(self.tools)
        super().respond(case)

    def stream(self, case, filename):
        if case == "start a worker":
            start = {"runtime": "opencode", "model": MODEL, "mode": "session",
                     "task": "agent worker task", "permission_mode": "read"}
            if "execute" in self.tools:
                return self.tool("execute", {
                    "code": f"return await tools.ox_workers.start_ox_worker({json.dumps(start)})"})
            return self.tool(WORKER_TOOL, start)
        if case.startswith("check worker "):
            job_id = int(case.removeprefix("check worker ").strip())
            if "execute" in self.tools:
                return self.tool("execute", {
                    "code": (
                        f"const byInt = await tools.ox_workers.ox_worker_status({{ job_id: {job_id} }});\n"
                        f"const byStr = await tools.ox_workers.ox_worker_status({{ job_id: {json.dumps(str(job_id))} }});\n"
                        "return { byInt, byStr };"
                    )})
            return self.tool("ox_workers_ox_worker_status", {"job_id": str(job_id)})
        return super().stream(case, filename)


class DesktopClient(Client):
    def __init__(self, endpoint):
        super().__init__(endpoint)
        self.send(type="surface", surface="desktop")

    def open(self, scope, cursor=None):
        self.send(type="subscribe", scope=scope, after=cursor, terminal=True)


def available(client, project):
    client.send(type="local_opencode_available", project=str(project))
    return client.until(lambda frame: frame["type"] == "local_opencode_available")["available"]


def available_without_hello(endpoint, project, scope):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.settimeout(5)
        conn.connect(endpoint)
        with conn.makefile("rb") as frames:
            probe = {"type": "local_opencode_available", "project": str(project)}
            conn.sendall(json.dumps(probe).encode() + b"\n")
            reply = json.loads(frames.readline())
            assert reply["type"] == "local_opencode_available", reply
            subscribe = {"type": "subscribe", "scope": scope, "terminal": True}
            conn.sendall(json.dumps(subscribe).encode() + b"\n")
            rejected = json.loads(frames.readline())
            assert rejected["type"] == "error" and "hello first" in rejected["message"], rejected
            return reply["available"]


def await_result(client, key):
    reply = response(client, key, {"ack", "error"})
    assert reply["type"] == "ack", reply


def request_failure(client, scope, key, action, text, token=None):
    client.act(scope, key, action, token)
    reply = response(client, key, {"error"})
    assert text in reply["message"], reply


def state_with(client, scope, thread, predicate):
    # The server publishes deltas for live changes. Read a current baseline at
    # each checkpoint so this fixture also exercises resubscription.
    deadline = time.monotonic() + 16
    while time.monotonic() < deadline:
        state = snapshot(client, scope)
        if predicate(state["transcripts"].get(thread, {}), state["sessions"]):
            return state
        time.sleep(.08)
    raise AssertionError(state)


def route_worker_switches(pid):
    tasks = Path(f"/proc/{pid}/task")
    if not tasks.is_dir():
        return None
    for task in tasks.iterdir():
        try:
            if (task / "comm").read_text().strip() != "ox-opencode-rou":
                continue
            return int(next(line.split()[-1] for line in (task / "status").read_text().splitlines()
                            if line.startswith("voluntary_ctxt_switches:")))
        except (FileNotFoundError, ProcessLookupError):
            # A thread may exit after readdir, including during the procfs read.
            continue
    return None


def routine(client, op, **fields):
    key = uuid.uuid4().hex
    client.send(type="routine", id=key, request={"op": op, **fields})
    reply = client.until(lambda frame: frame["type"] == "routines" and frame["id"] == key)["response"]
    assert not reply.get("error"), reply
    return reply


def routine_runs(client, definition, count):
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        runs = routine(client, "get", routine=definition["id"])["runs"]
        assert not [run for run in runs if run["status"] in {"failed", "interrupted"}], runs
        completed = [run for run in runs if run["status"] == "completed"]
        if len(completed) == count:
            return completed
        time.sleep(.1)
    raise AssertionError(runs)


def assistant(timeline, text):
    return any(item["role"] == "assistant" and item["text"] == text
               for item in timeline.get("items", []))


def receipt(rows, thread):
    return next((row["detail"]["last_result"] for row in rows
                 if row["id"] == thread and row["detail"].get("last_result")), {})


def outcome(rows, thread):
    return receipt(rows, thread).get("outcome")


def completed(timeline, rows, thread, prompt):
    result = receipt(rows, thread)
    return result.get("outcome") == "completed" and any(
        item["role"] == "user" and item["text"] == prompt and item["turn"] == result["turn"]
        for item in timeline.get("items", []))


def exercise(root, host, ox, stock, provider, network):
    env = setup(root, host, ox)
    # Keep stock’s background plugin install off the public registry while
    # the host, gateway and fixture provider talk over loopback.
    env.update(network)
    project = root / "project"
    (project / "opencode.json").write_text(json.dumps({
        "permission": {"bash": "ask", "question": "allow"},
    }))
    config = root / "codex/codeox.toml"
    provider.key = secrets.token_urlsafe(24)
    provider.requests, provider.requests_lock = [], threading.Lock()
    provider.contexts, provider.tool_results, provider.offered = [], [], set()
    provider.gates = {name: threading.Event() for name in ("reconnect", "cancel stream")}
    config.write_text(
        '[providers.fixture]\n'
        f'base_url = "http://127.0.0.1:{provider.server_port}/v1"\n'
        'wire_api = "anthropic_messages"\nenv_key = "FIXTURE_PROVIDER_KEY"\ndiscovery = false\n'
        f'[[providers.fixture.models]]\nid = "{MODEL.split("/", 1)[1]}"\n'
    )
    env.update(FIXTURE_PROVIDER_KEY=provider.key, LANG="C.UTF-8")
    route = {"project": str(project), "route": {"runtime": "opencode", "billing": {"api": MODEL}}}
    binary = root / "bin/ox-host"
    with (root / "host.log").open("w") as log:
        with session_host(binary, root, env, log) as local, closing(DesktopClient(env["OX_HOST_SOCKET"])) as client:
            assert "local_opencode_available" in client.hello["capabilities"], client.hello
            assert not available_without_hello(env["OX_HOST_SOCKET"], project, route), "An uninstalled runtime was offered"
            client.open(route)
            error = client.until(lambda frame: frame["type"] == "error")
            assert "Install OpenCode on this host" in error["message"], error
            (root / "bin/opencode").symlink_to(stock)
            assert available_without_hello(env["OX_HOST_SOCKET"], project, route)
            assert available(client, project), "The local host did not see the installed executable"
            assert not available(client, root / "missing")
            assert route_worker_switches(local.pid) is None
            assert not (Path(env["OX_HOST_STATE_DIR"]) / "opencode").exists()

        with session_host(binary, root, env, log) as local, closing(DesktopClient(env["OX_HOST_SOCKET"])) as client:
            # An installed OpenCode is a route of the host, offered to every client.
            assert route["route"] in client.hello["routes"], client.hello
            assert all(r["billing"] != "subscription" for r in client.hello["routes"]
                       if r["runtime"] == "opencode"), client.hello
            client.open({"project": str(project), "route": dict(route["route"], billing="subscription")})
            error = client.until(lambda frame: frame["type"] == "error")
            assert "exact OX API alias" in error["message"], error
            ready(client, route)
            # The worker settles after signaling Ready. It must remain blocked
            # during an interval long enough for multiple scheduled refreshes.
            time.sleep(.1)
            idle_switches = route_worker_switches(local.pid)
            if Path("/proc").is_dir():
                assert idle_switches is not None
                time.sleep(.85)
                assert idle_switches == route_worker_switches(local.pid)
            # A client that declared no surface and takes no terminal, as a paired
            # phone does through the bridge, lists the route and opens it.
            with closing(Client(env["OX_HOST_SOCKET"])) as paired:
                assert route["route"] in paired.hello["routes"], paired.hello
                assert "worker_runtime_opencode" in paired.hello["capabilities"], paired.hello
                paired.send(type="discover", id="phone-projects", projects="list")
                directory = paired.until(lambda f: f["type"] == "discovered_end")["directory"]
                assert route["route"] in directory["routes"], directory
                # The readiness probe stays an answer for OX Desktop on this computer.
                assert not available(paired, project)
                paired.open(None)
                assert any(s["scope"] == route for s in
                           paired.until(lambda f: f["type"] == "snapshot")["scopes"])
                assert snapshot(paired, route)["capabilities"] == [
                    "outbox_dedupe",
                    "start",
                    "access",
                    "attach_file",
                    "attach_image",
                    "mention",
                ]
            assert_refuses_older(env["OX_HOST_SOCKET"])

            client.act(route, "new", {"send_text": [None, "reconnect"]})
            opened = response(client, "new", {"opened"})
            assert opened["scope"] == route, opened
            thread = opened["thread"]
            assert str(uuid.UUID(thread)) == thread, opened
            await_result(client, "new")
            state = state_with(client, route, thread, lambda timeline, _: assistant(timeline, "first"))
            assert not provider.gates["reconnect"].is_set()
            assert state["transcripts"][thread]["detail"]["active"] is not None
            assert state["capabilities"] == [
                "outbox_dedupe",
                "start",
                "access",
                "attach_file",
                "attach_image",
                "mention",
            ], state["capabilities"]
            row = next(row for row in state["sessions"] if row["id"] == thread)
            assert set(row["capabilities"]) == {
                "open",
                "prompt_queue",
                "side_chat",
                "fleet",
                "evidence_board",
                "review_guide",
                "execution_planner",
                "memory_freshness",
                "portable_task",
                "outbox_dedupe",
                "access",
                "queue_access",
                "end",
                "stop",
                "move_session",
            }, row
            if idle_switches is not None:
                active_switches = route_worker_switches(local.pid)
                time.sleep(.35)
                assert route_worker_switches(local.pid) > active_switches

            with closing(DesktopClient(env["OX_HOST_SOCKET"])) as second:
                state = snapshot(second, route)
                assert assistant(state["transcripts"][thread], "first"), state
                wrong_route = dict(route, route=dict(route["route"], billing={"api": "other/model"}))
                request_failure(second, wrong_route, "wrong-route", {"stop": thread}, "scope")
                second.act(route, "new", {"send_text": [None, "reconnect"]})
                assert response(second, "new", {"opened"})["thread"] == thread
                await_result(second, "new")
                request_failure(second, route, "new", {"send_text": [None, "wrong"]}, "different")
                provider.gates["reconnect"].set()
                second.until(lambda frame: any(
                    change["kind"] == "append" and change["thread"] == thread and change["text"] == " restored"
                    for change in frame.get("changes", [])))
                state_with(second, route, thread, lambda tl, rows:
                           assistant(tl, "first restored") and outcome(rows, thread) == "completed")
            assert provider.requests.count("reconnect") == 1, provider.requests
            request_failure(client, route, "move", {"terminal": thread}, "unavailable")

            client.act(route, "approval-turn", {"send_text": [thread, "allow"]})
            await_result(client, "approval-turn")
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                state = snapshot(client, route)
                if state["asks"]:
                    break
                time.sleep(.08)
            pending = state["asks"][0]
            assert pending["thread"] == thread and pending["choices"] == ["Allow once", "Allow always", "Reject"], pending
            request_failure(client, route, "wrong-token", {"answer_ask": [pending["id"], 0]}, "already resolved", "wrong")
            assert not (project / "allow.txt").exists()
            client.act(route, "allow-once", {"answer_ask": [pending["id"], 0]}, pending["token"])
            await_result(client, "allow-once")
            state_with(client, route, thread, lambda tl, rows:
                       assistant(tl, "done") and completed(tl, rows, thread, "allow"))
            assert (project / "allow.txt").read_text() == "OK"
            request_failure(client, route, "stale-token", {"answer_ask": [pending["id"], 0]},
                            "already resolved", pending["token"])

            client.act(route, "cancel-turn", {"send_text": [thread, "cancel stream"]})
            await_result(client, "cancel-turn")
            state_with(client, route, thread, lambda tl, _: assistant(tl, "partial"))
            client.act(route, "stop", {"stop": thread})
            await_result(client, "stop")
            provider.gates["cancel stream"].set()
            state_with(client, route, thread, lambda tl, rows:
                       outcome(rows, thread) == "stopped" and not assistant(tl, "partial unwanted tail"))

            # The session is live: the host lists it as a process and ends it. Its
            # history stays and it opens again. Ending the last one closes the route.
            caps = lambda rows: set(next(row for row in rows if row["id"] == thread)["capabilities"])
            state_with(client, route, thread, lambda _, rows: "end" in caps(rows))
            client.send(type="list_processes", id="processes")
            listed = response(client, "processes", {"processes"})["processes"]
            assert [(p["kind"], p["threads"], p["running"]) for p in listed] == [("opencode", [thread], False)], listed
            client.act(route, "end", {"end_session": thread})
            await_result(client, "end")
            client.send(type="list_processes", id="none")
            assert response(client, "none", {"processes"})["processes"] == []
            # The host closed the route with its last session, so a second end has nothing to stop.
            client.act(route, "end-again", {"end_session": thread})
            await_result(client, "end-again")
            ready(client, route)
            client.act(route, "after-end", {"select_thread": thread})
            await_result(client, "after-end")
            state_with(client, route, thread, lambda tl, rows:
                       "end" in caps(rows) and assistant(tl, "first restored"))

            # A session started in YOLO carries rules that outrank the project's
            # "ask", so the same command runs unasked. Read only asks again.
            access = lambda rows, id: next(row for row in rows if row["id"] == id)["detail"]["access"]
            assert access(snapshot(client, route)["sessions"], thread) == "default"
            (project / "allow.txt").unlink()
            policy = Path(env["OX_HOST_STATE_DIR"]) / "host-mode-policy.json"
            policy.write_text(json.dumps("yolo_asks_every_time"))
            client.act(route, "yolo-turn", {"send_text": [None, "allow"]})
            review = client.until(ask)
            assert review["thread"] is None and "Open this session in YOLO" in review["title"], review
            assert not (project / "allow.txt").exists()
            client.act(route, "approve-yolo", {"answer_ask": [review["id"], 0]}, review["token"])
            yolo = response(client, "yolo-turn", {"opened"})["thread"]
            await_result(client, "yolo-turn")
            state = state_with(client, route, yolo, lambda tl, rows: completed(tl, rows, yolo, "allow"))
            assert not state["asks"] and (project / "allow.txt").read_text() == "OK", state["asks"]
            assert access(state["sessions"], yolo) == "yolo", state["sessions"]
            assert state["detail"]["next_access"] == "yolo", state["detail"]
            policy.unlink()
            request_failure(client, route, "bad-mode", {"set_access": [yolo, "plan"]}, "cannot be changed")
            client.act(route, "read-only", {"set_access": [yolo, "read_only"]})
            await_result(client, "read-only")
            state_with(client, route, yolo, lambda _, rows: access(rows, yolo) == "read_only")
            (project / "allow.txt").unlink()
            client.act(route, "asks-again", {"send_text": [yolo, "allow"]})
            await_result(client, "asks-again")
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                state = snapshot(client, route)
                if state["asks"]:
                    break
                time.sleep(.08)
            asked = state["asks"][0]
            assert asked["thread"] == yolo and not (project / "allow.txt").exists(), asked
            assert asked["choices"] == ["Allow once", "Allow always", "Reject"], asked
            client.act(route, "queue-yolo", {"set_access": [yolo, "yolo"]})
            await_result(client, "queue-yolo")
            queued = snapshot(client, route)
            row = next(row for row in queued["sessions"] if row["id"] == yolo)
            assert row["detail"]["access"] == "read_only", row
            assert row["detail"]["queued_access"] == "yolo", row
            assert any(ask["id"] == asked["id"] for ask in queued["asks"]), queued["asks"]

            client.act(route, "reject", {"answer_ask": [asked["id"], asked["choices"].index("Reject")]}, asked["token"])
            await_result(client, "reject")
            state_with(client, route, yolo, lambda _, rows:
                       outcome(rows, yolo) is not None and access(rows, yolo) == "yolo")
            assert not (project / "allow.txt").exists()
            client.act(route, "now-yolo", {"send_text": [yolo, "allow"]})
            await_result(client, "now-yolo")
            state = state_with(client, route, yolo, lambda tl, rows: completed(tl, rows, yolo, "allow"))
            assert not state["asks"] and (project / "allow.txt").read_text() == "OK", state["asks"]
            (project / "allow.txt").unlink()


        with session_host(binary, root, env, log), closing(DesktopClient(env["OX_HOST_SOCKET"])) as client:
            ready(client, route)
            sessions = snapshot(client, route)["sessions"]
            assert {row["id"] for row in sessions} == {thread, yolo}, sessions
            client.act(route, "reopen", {"select_thread": thread})
            await_result(client, "reopen")
            state_with(client, route, thread, lambda tl, _: assistant(tl, "first restored"))
            client.act(route, "continue", {"send_text": [thread, "next"]})
            await_result(client, "continue")
            state_with(client, route, thread, lambda tl, rows:
                       assistant(tl, "fresh") and outcome(rows, thread) == "completed")
            for turn in range(27):
                case = f"history {turn}"
                client.act(route, case, {"send_text": [thread, case]})
                await_result(client, case)
                state_with(client, route, thread, lambda tl, rows:
                           completed(tl, rows, thread, case))
        with session_host(binary, root, env, log), closing(DesktopClient(env["OX_HOST_SOCKET"])) as client:
            ready(client, route)
            client.act(route, "known-recent", {"select_thread": thread})
            await_result(client, "known-recent")
            recent = snapshot(client, route)["transcripts"][thread]
            assert recent["detail"]["older"] and not assistant(recent, "first restored"), recent
            client.act(route, "older", {"load_older": thread})
            await_result(client, "older")
            archive = snapshot(client, route)["transcripts"][thread]
            assert not archive["detail"]["older"] and assistant(archive, "first restored"), archive
            client.act(route, "native-question", {"send_text": [None, "native question"]})
            question_thread = response(client, "native-question", {"opened"})["thread"]
            await_result(client, "native-question")
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                state = snapshot(client, route)
                if state["asks"]:
                    break
                time.sleep(.08)
            question = state["asks"][0]
            assert question["thread"] == question_thread, question
            assert question["questions"][0]["multiSelect"], question
            answers = [["Red, Blue", "Custom, too"], []]
            action = {"answer_open_code_questions": [question["id"], answers]}
            request_failure(client, route, "wrong-question-token", action, "already resolved", "wrong")
            client.act(route, "answer-question", action, question["token"])
            await_result(client, "answer-question")
            state_with(client, route, question_thread, lambda tl, rows:
                       completed(tl, rows, question_thread, "native question"))
            request_failure(client, route, "stale-question-token", action, "already resolved", question["token"])
            # A handoff continues the session in a new OpenCode session, which
            # receives the carried conversation as one block ahead of the request.
            start = {"start_handoff": {
                "source": thread, "runtime": "opencode", "model": MODEL, "mode": "inherit",
                "request": "handoff request", "yolo_confirmed": False}}
            # OpenCode's own default is whatever the project configured, so it
            # is not a mode another session can inherit.
            request_failure(client, route, "handoff-unverified", start, "not verified")
            client.act(route, "handoff-mode", {"set_access": [thread, "workspace"]})
            await_result(client, "handoff-mode")
            state_with(client, route, thread, lambda _, rows: any(
                row["id"] == thread and row["detail"].get("access") == "workspace" for row in rows))
            client.act(route, "handoff", start)
            reply = response(client, "handoff", {"worker_reply", "error"})
            assert reply["type"] == "worker_reply" and not reply.get("error"), reply
            target = reply["result"]["session"]
            assert target not in (thread, yolo, question_thread) and reply["result"]["scope"] == route, reply
            state = state_with(client, route, target, lambda tl, rows:
                               assistant(tl, "done") and outcome(rows, target) == "completed")
            row = next(row for row in state["sessions"] if row["id"] == target)
            assert row["detail"]["origin"]["relation"] == "handoff", row
            assert row["detail"]["origin"]["parent"]["session"] == thread, row
            assert row["detail"]["access"] == "workspace", row
            with provider.requests_lock:
                turn = next(case for case in provider.requests if case.startswith("<ox-handoff>"))
            assert turn.endswith("</ox-handoff>\n\nhandoff request"), turn[-200:]
            assert f"session {thread}" in turn and "history 26" in turn, turn[:400]
            assert "read_ox_thread" in turn, turn[-600:]
            # Every hosted OpenCode session carries the OX tools and the OX context.
            assert "code mode ox_workers" in provider.offered or \
                {"ox_workers_read_ox_thread", WORKER_TOOL, "ox_workers_recall_ox_memory"} <= provider.offered, \
                sorted(provider.offered)
            assert provider.contexts, "OX sent no context to a new OpenCode session"
            # A worker runs on an OpenCode route under the session that started it,
            # in the mode it was given.
            worker_start = {"parent": thread, "runtime": "opencode", "model": MODEL, "mode": "session",
                            "task": "worker task", "permission": "read", "yolo_confirmed": False}
            client.act(route, "worker-without-model", {"start_worker": dict(worker_start, model=None)})
            refused = response(client, "worker-without-model", {"worker_reply", "error"})
            assert "opencode:ALIAS" in (refused.get("message") or refused.get("error") or ""), refused
            client.act(route, "worker", {"start_worker": worker_start})
            reply = response(client, "worker", {"worker_reply", "error"})
            assert reply["type"] == "worker_reply" and not reply.get("error"), reply
            worker = reply["result"]["session"]
            state = state_with(client, route, worker, lambda tl, rows:
                               assistant(tl, "done") and outcome(rows, worker) == "completed")
            row = next(row for row in state["sessions"] if row["id"] == worker)
            assert row["parent"] == thread and row["detail"]["worker"] is True, row
            assert row["detail"]["origin"]["relation"] == "worker", row
            assert row["detail"]["access"] == "read_only", row
            # The model starts a worker with the OX tools. It runs under the
            # session whose turn called the tool, in the mode it asked for.
            with provider.requests_lock:
                prior_results = len(provider.tool_results)
            client.act(route, "agent-worker", {"send_text": [thread, "start a worker"]})
            await_result(client, "agent-worker")
            state = state_with(client, route, thread, lambda tl, rows: any(
                row.get("parent") == thread and row["id"] != worker for row in rows)
                and completed(tl, rows, thread, "start a worker"))
            with provider.requests_lock:
                results = provider.tool_results[prior_results:]
            assert results and not any(result.get("is_error") for result in results), results
            started = next(row for row in state["sessions"] if row.get("parent") == thread and row["id"] != worker)
            state = state_with(client, route, started["id"], lambda tl, rows:
                               assistant(tl, "done") and outcome(rows, started["id"]) == "completed")
            row = next(row for row in state["sessions"] if row["id"] == started["id"])
            assert row["detail"]["worker"] is True and row["detail"]["access"] == "read_only", row
            job_id = row["detail"]["origin"]["job_id"]
            assert isinstance(job_id, int) and 1 <= job_id < 10**14, row
            # Wait for the host's automatic completion notice turn on the parent
            # to settle before asking the parent to query ox_worker_status.
            state_with(client, route, thread, lambda tl, rows: any(
                item["role"] == "user"
                and f"OX worker #{job_id}: completed" in item["text"]
                and item["turn"] == receipt(rows, thread).get("turn")
                for item in tl.get("items", []))
                and outcome(rows, thread) == "completed"
                and tl["detail"].get("active") is None)
            with provider.requests_lock:
                prior_status = len(provider.tool_results)
            client.act(route, "check-worker", {"send_text": [thread, f"check worker {job_id}"]})
            await_result(client, "check-worker")
            state_with(client, route, thread, lambda tl, rows:
                       completed(tl, rows, thread, f"check worker {job_id}"))
            with provider.requests_lock:
                status_results = provider.tool_results[prior_status:]
            assert status_results and not any(r.get("is_error") for r in status_results), status_results
            payload = "".join(str(r.get("content", "")) for r in status_results)
            assert f'"job_id":{job_id}' in payload.replace(" ", "") and '"status":"completed"' in payload.replace(" ", ""), payload
            assert "Error:" not in payload and "Unknown worker job" not in payload, payload
            request_failure(client, route, "handoff-without-model", {"start_handoff": {
                "source": thread, "runtime": "opencode", "model": None, "mode": "inherit",
                "request": "handoff request", "yolo_confirmed": False}}, "opencode:ALIAS")
            # A routine runs on an OpenCode route in the mode it names, and a
            # continuing routine keeps its session.
            definition = routine(client, "save", definition={
                "folder": str(project), "title": "OpenCode digest", "instructions": "Routine digest",
                "continuing": True, "primary": {"route": route["route"], "access": "read_only"},
            })["definitions"][0]
            routine(client, "run", routine=definition["id"])
            lead = routine_runs(client, definition, 1)[0]
            state = state_with(client, route, lead["thread"], lambda tl, rows: assistant(tl, "done"))
            assert access(state["sessions"], lead["thread"]) == "read_only", state["sessions"]
            routine(client, "run", routine=definition["id"])
            assert routine_runs(client, definition, 2)[0]["thread"] == lead["thread"]
        # After a restart nobody has opened the lead, and the routine continues it.
        with session_host(binary, root, env, log), closing(DesktopClient(env["OX_HOST_SOCKET"])) as client:
            ready(client, route)
            routine(client, "run", routine=definition["id"])
            assert all(run["thread"] == lead["thread"] for run in routine_runs(client, definition, 3))
    print("Local OpenCode readiness, scoped API selection, text before native text-end, transcript deltas, receipts, approval, typed questions, Stop, restart and history paging passed")
    if Path("/proc").is_dir():
        print("Verified off route starts no worker and idle worker blocks without scheduled refreshes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("stock", "ox", "host"):
        parser.add_argument(arg, type=Path)
    args = parser.parse_args()
    stock, ox, host = (getattr(args, k).resolve(strict=True) for k in ("stock", "ox", "host"))
    report_version(stock)
    with tempfile.TemporaryDirectory(prefix="ox-host-opencode-") as temp, socket.socket() as blocked, \
            ThreadingHTTPServer(("127.0.0.1", 0), Provider) as provider:
        service = threading.Thread(target=provider.serve_forever, daemon=True)
        service.start()
        try:
            exercise(Path(temp).resolve(), host, ox, stock, provider, blocked_proxy_env(blocked))
        except BaseException:
            log = Path(temp) / "host.log"
            if log.exists():
                print(log.read_text())
            raise
        finally:
            for gate in getattr(provider, "gates", {}).values():
                gate.set()
            provider.shutdown()
            service.join()


if __name__ == "__main__":
    main()
