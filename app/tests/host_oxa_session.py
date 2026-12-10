"""Run a bundled Oxa tool turn and reopen it through the actual host launcher."""
import argparse
import collections
import json
import os
from pathlib import Path
import queue
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Provider(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def setup(self):
        super().setup()
        self.connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    @staticmethod
    def tool(call_id, name, args):
        return {
            "role": "assistant",
            "tool_calls": [{
                "index": 0, "id": call_id, "type": "function",
                "function": {"name": name, "arguments": json.dumps(args)},
            }],
        }

    def log_message(self, *_):
        pass

    def do_GET(self):
        self.server.errors.put("unexpected startup model discovery")
        self.send_error(404)

    def do_POST(self):
        try:
            assert self.path == "/v1/chat/completions", self.path
            assert self.headers["Authorization"] == self.server.expected_auth, self.headers
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert body["model"] == "fixture-model", body["model"]
            assert body["stream"] is True
            assert body.get("reasoning_effort") == self.server.expected_effort, body
            assert "temperature" not in body, body
            self.server.requests.put((time.monotonic(), body))
            messages = body["messages"]
            last = messages[-1]
            if last["role"] == "user" and last["content"].splitlines()[0] == "exhausted credits":
                payload = json.dumps({"error": {
                    "type": "insufficient_quota",
                    "code": "credit_balance_exhausted",
                    "message": "The API account has no remaining credits.",
                }}).encode()
                self.send_response(429)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
                return
            if last["role"] == "user" and last["content"].splitlines()[0] == "hold for stop":
                self.server.finish_hold.wait(timeout=15)
                self.close_connection = True
                return
            if last["role"] == "user" and last["content"].splitlines()[0] == "read the fixture":
                delta = self.tool("read-fixture", "read", {"path": "fixture.txt"})
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "read both files":
                delta = self.tool("read-batch", "read_many", {"paths": ["fixture.txt", "second.txt"]})
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "edit both files":
                delta = self.tool("edit-batch", "edit_many", {"files": [
                    {"path": "fixture.txt", "edits": [{"oldText": "sandbox tool fixture", "newText": "ready"}]},
                    {"path": "second.txt", "edits": [{"oldText": "second fixture", "newText": "verified"}]},
                ]})
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "reject an invalid batch":
                delta = self.tool("bad-batch", "edit_many", {"files": [
                    {"path": "fixture.txt", "edits": [{"oldText": "ready", "newText": "unexpected"}]},
                    {"path": "second.txt", "edits": [{"oldText": "not in this file", "newText": "unexpected"}]},
                ]})
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "verify in workspace":
                delta = self.tool("workspace-check", "bash", {"command": (
                    'test "$(cat fixture.txt)" = ready && test "$(cat second.txt)" = verified '
                    '&& ! cat ../home/private.txt >/dev/null && ! touch ../home/outside '
                    '&& printf "checks passed"'
                )})
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "preserve test exit":
                delta = self.tool("pipeline", "bash", {"command": "false | cat"})
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "edit and verify":
                delta = self.tool("write-fixture", "write", {"path": "written.txt", "content": "write succeeded\n"})
                finish = "tool_calls"
            elif last.get("tool_call_id") == "write-fixture":
                delta = self.tool("verify-fixture", "bash", {
                    "command": 'test "$(cat written.txt)" = "write succeeded" && printf "verified write"',
                })
                finish = "tool_calls"
            else:
                if last.get("tool_call_id") == "read-fixture":
                    assert "sandbox tool fixture" in last["content"], last
                if last.get("tool_call_id") == "verify-fixture":
                    assert "verified write" in last["content"], last
                if last.get("tool_call_id") == "read-batch":
                    assert "sandbox tool fixture" in last["content"] and "second fixture" in last["content"], last
                if last.get("tool_call_id") == "workspace-check":
                    assert "checks passed" in last["content"], last
                if last.get("tool_call_id") == "bad-batch":
                    assert "No files changed." in last["content"], last
                delta = {"role": "assistant", "content": "fixture done"}
                finish = "stop"
            chunks = [
                {"choices": [{"index": 0, "delta": delta, "finish_reason": None}]},
                {"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]},
                {"choices": [], "usage": {"prompt_tokens": 500, "completion_tokens": 8, "total_tokens": 508}},
            ]
            payload = b"".join(b"data: " + json.dumps(chunk).encode() + b"\n\n" for chunk in chunks)
            payload += b"data: [DONE]\n\n"
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            self.wfile.flush()
        except (AssertionError, KeyError, ValueError) as error:
            self.server.errors.put(repr(error))
            self.send_error(400)


class Session:
    def __init__(self, bundle, project, env, launch):
        self.inbox = queue.Queue()
        self.started_at = time.monotonic()
        self.process = subprocess.Popen(
            [bundle / "ox-host", "--oxa-stdio-v1"],
            cwd=project, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            text=True, bufsize=1,
        )
        threading.Thread(target=self.read, daemon=True).start()
        self.send(launch)

    def read(self):
        for line in self.process.stdout:
            event = json.loads(line)
            event["_received_at"] = time.monotonic()
            self.inbox.put(event)
        self.inbox.put(None)

    def send(self, record):
        self.process.stdin.write(json.dumps(record) + "\n")
        self.process.stdin.flush()

    def receive(self, predicate):
        while True:
            event = self.inbox.get(timeout=15)
            assert event is not None, f"Oxa pipe closed (status {self.process.poll()})"
            if predicate(event):
                return event

    def close(self):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
            raise
        finally:
            self.process.stdout.close()


def run(bundle, samples, require_workspace_shell):
    metrics = collections.defaultdict(list)
    with tempfile.TemporaryDirectory(prefix="ox-oxa-fixture-") as work:
        with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as provider:
            provider.errors = queue.Queue()
            provider.requests = queue.Queue()
            provider.finish_hold = threading.Event()
            provider.expected_auth = "Bearer fixture-key"
            provider.expected_effort = "high"
            thread = threading.Thread(target=provider.serve_forever, daemon=True)
            thread.start()
            try:
                exercise(bundle, Path(work).resolve(), provider, samples, metrics, require_workspace_shell)
                assert provider.errors.empty(), list(provider.errors.queue)
                assert provider.requests.empty(), list(provider.requests.queue)
            finally:
                provider.shutdown()
                thread.join()
    size = (bundle / "oxa-host").stat().st_size
    print(f"oxa-host installed bytes={size}")
    for name, timings in metrics.items():
        p95 = sorted(timings)[max(0, (95 * len(timings) + 99) // 100 - 1)]
        print(f"{name} n={len(timings)} p50={statistics.median(timings):.1f}ms p95={p95:.1f}ms")


def exercise(bundle, root, provider, samples, metrics, require_workspace_shell):
    home, codex, project, state = (root / name for name in ("home", "codex", "project", "state"))
    for path in (home, codex, project, state):
        path.mkdir(mode=0o700)
    (project / "fixture.txt").write_text("sandbox tool fixture\n")
    (project / "second.txt").write_text("second fixture\n")
    (home / "private.txt").write_text("private fixture\n")
    config = codex / "codeox.toml"
    config.write_text(f'''
[providers.fixture]
base_url = "http://127.0.0.1:{provider.server_port}/v1"
wire_api = "chat_completions"
env_key = "OX_FIXTURE_KEY"
discovery = false
chat_reasoning_effort = "forward"

[[providers.fixture.models]]
id = "fixture-model"
reasoning_efforts = ["low", "high"]
default_reasoning_effort = "high"
reasoning_mandatory = true
''')
    config.chmod(0o600)
    env = dict(os.environ, HOME=str(home), CODEX_HOME=str(codex), OX_FIXTURE_KEY="fixture-key",
               OXA_SYSTEM_SKILLS_DIR="")
    launch = {"protocol": 1, "stateDir": str(state), "sessionId": "fixture-session",
              "model": "fixture/fixture-model", "access": "read"}

    def start():
        child = Session(bundle, project, env, launch)
        event = child.receive(lambda event: event["type"] == "host_ready")
        metrics["spawn_to_ready"].append(1000 * (event["_received_at"] - child.started_at))
        assert event["sessionId"] == launch["sessionId"] and event["access"] == launch["access"], event
        child.ready = event
        assert provider.requests.empty(), "startup contacted the provider"
        return child

    def turn(child, message, label, tools=()):
        before = time.monotonic()
        child.send({"id": label, "type": "prompt", "message": message})
        try:
            first_at, body = provider.requests.get(timeout=10)
        except queue.Empty as error:
            raise AssertionError((message, list(child.inbox.queue), list(provider.errors.queue))) from error
        assert body["messages"][-1]["content"].splitlines()[0] == message
        metrics[f"{label}_submit_to_provider"].append(1000 * (first_at - before))
        if label == "cold":
            metrics["cold_spawn_to_provider"].append(1000 * (first_at - child.started_at))
        if label == "first":
            assert len(body["messages"][-1]["content"].splitlines()) > 1, "lost the runtime environment note"
        for expected in tools:
            name, failed = (expected, False) if isinstance(expected, str) else expected
            tool = child.receive(lambda event: event["type"] == "tool_execution_end")
            assert tool["toolName"] == name and tool["isError"] is failed, tool
            if name == "bash":
                assert tool["result"]["details"]["exit"] == int(failed), tool
            second_at, following = provider.requests.get(timeout=10)
            assert following["messages"][-1]["role"] == "tool"
            metrics["tool_round_trip"].append(1000 * (second_at - first_at))
            first_at = second_at
        text = child.receive(lambda event: (
            event["type"] == "message_update"
            and event["assistantMessageEvent"].get("type") == "text_delta"
        ))
        assert text["assistantMessageEvent"]["delta"] == "fixture done"
        metrics[f"{label}_submit_to_first_text"].append(1000 * (text["_received_at"] - before))
        result = child.receive(lambda event: event["type"] == "agent_settled")
        assert result["result"]["outcome"] == "done", result
        metrics[f"{label}_submit_to_settled"].append(1000 * (result["_received_at"] - before))

    child = start()
    try:
        turn(child, "read the fixture", "first", ("read",))
        turn(child, "read both files", "read_batch", ("read_many",))
        for _ in range(samples):
            turn(child, "/help", "warm")
        child.send({"id": "permission-change", "type": "set_mode", "mode": "workspace"})
        rejected = child.receive(lambda event: event.get("id") == "permission-change")
        assert rejected["success"] is False
    finally:
        child.close()

    launch["resume"] = True
    env["OX_FIXTURE_KEY"] = "fixture-rotated-key"
    provider.expected_auth = "Bearer fixture-rotated-key"
    child = start()
    try:
        child.send({"id": "history", "type": "get_messages"})
        history = child.receive(lambda event: event.get("id") == "history")
        assert any(row.get("role") == "user" and row["content"].splitlines()[0] == "read the fixture"
                   for row in history["data"]["messages"]), history
        child.send({"id": "latest", "type": "get_history", "limit": 1})
        latest = child.receive(lambda event: event.get("id") == "latest")["data"]
        assert len(latest["messages"]) == 1 and latest["nextBefore"] == latest["messages"][0]["entryId"], latest
        child.send({"id": "older", "type": "get_history", "limit": 1, "before": latest["nextBefore"]})
        older = child.receive(lambda event: event.get("id") == "older")["data"]
        assert len(older["messages"]) == 1 and older["messages"][0]["entryId"] != latest["nextBefore"], older
        turn(child, "continue", "resumed")
        child.send({"id": "hold", "type": "prompt", "message": "hold for stop"})
        provider.requests.get(timeout=10)
        child.send({"id": "stop", "type": "abort"})
        try:
            result = child.receive(lambda event: event["type"] == "agent_settled")
            assert result["result"]["outcome"] == "interrupted", result
        finally:
            provider.finish_hold.set()
        turn(child, "after stop", "recovered")
    finally:
        child.close()

    bound_config = config.read_text()
    with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as other:
        def no_request():
            other.timeout = .2
            other.handle_request()
        other.requests = queue.Queue()
        other.errors = queue.Queue()
        other.expected_auth = provider.expected_auth
        other.expected_effort = provider.expected_effort
        watcher = threading.Thread(target=no_request)
        watcher.start()
        try:
            config.write_text(bound_config.replace(f":{provider.server_port}/", f":{other.server_port}/"))
            result = subprocess.run(
                [bundle / "ox-host", "--oxa-stdio-v1"], cwd=project, env=env,
                input=json.dumps(launch) + "\n"
                      + json.dumps({"type": "prompt", "message": "another turn"}) + "\n",
                text=True, capture_output=True, timeout=5,
            )
            assert result.returncode != 0 and "provider route or project changed" in result.stderr, result
            assert not result.stdout
        finally:
            watcher.join()
            config.write_text(bound_config)
        assert other.requests.empty() and other.errors.empty(), "reopen reached a different endpoint"

    launch["resume"] = False
    for index in range(samples):
        launch["sessionId"] = f"fixture-cold-{index}"
        launch["reasoningEffort"] = "none" if index % 2 == 0 else "low"
        provider.expected_effort = "high" if index % 2 == 0 else "low"
        child = start()
        try:
            turn(child, "cold start", "cold")
        finally:
            child.close()

    launch.update(sessionId="fixture-edit-and-test", reasoningEffort="high", access="yolo")
    provider.expected_effort = "high"
    child = start()
    try:
        turn(child, "edit and verify", "edit_and_test", ("write", "bash"))
        assert (project / "written.txt").read_text() == "write succeeded\n"
    finally:
        child.close()

    launch.update(sessionId="fixture-workspace", access="workspace")
    child = start()
    try:
        turn(child, "edit both files", "edit_batch", ("edit_many",))
        turn(child, "reject an invalid batch", "edit_refusal", (("edit_many", True),))
        assert (project / "fixture.txt").read_text() == "ready\n"
        assert (project / "second.txt").read_text() == "verified\n"
        if child.ready["bash"]:
            turn(child, "verify in workspace", "verify_workspace", ("bash",))
            turn(child, "preserve test exit", "pipeline", (("bash", True),))
            assert not (home / "outside").exists()
        else:
            assert not require_workspace_shell, child.ready
            assert child.ready["bashUnavailableReason"], child.ready
    finally:
        child.close()

    launch.update(sessionId="fixture-exhausted-credits", access="read")
    child = start()
    try:
        child.send({"id": "billing", "type": "prompt", "message": "exhausted credits"})
        provider.requests.get(timeout=10)
        notice = child.receive(lambda event: event["type"] in ("auto_retry_start", "agent_settled")
                               or "The API account has no remaining credits." in event.get("text", ""))
        assert notice["type"] == "notice", notice
        result = child.receive(lambda event: event["type"] in ("auto_retry_start", "agent_settled"))
        assert result["type"] == "agent_settled", result
        assert result["result"]["outcome"] == "blocked", result
        assert result["result"]["error_class"] == "budget_exhausted", result
    finally:
        child.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=lambda path: Path(path).resolve(), help="directory with the three executables")
    parser.add_argument("--samples", type=int, default=5, help="number of cold and warm turns")
    parser.add_argument("--require-workspace-shell", action="store_true")
    args = parser.parse_args()
    run(args.bundle, args.samples, args.require_workspace_shell or sys.platform == "darwin")
