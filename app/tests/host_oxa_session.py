"""Run a bundled Oxa tool turn and reopen it through the actual host launcher."""
import argparse
import collections
import copy
from contextlib import closing
import json
import os
from pathlib import Path
import queue
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from host_antigravity_session import Client, ready, response, setup, timeline_detail
from host_fixture import session_host
from host_stock_session import PROTOCOL, assert_refuses_older, restore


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
            if last["role"] == "user" and last["content"].splitlines()[0] == "reply across a selection":
                def chunk(delta, finish=None):
                    return b"data: " + json.dumps({"choices": [
                        {"index": 0, "delta": delta, "finish_reason": finish}
                    ]}).encode() + b"\n\n"

                first = chunk({"role": "assistant", "content": "First part."})
                second = chunk({"content": " Second part."})
                usage = json.dumps({"choices": [], "usage": {
                    "prompt_tokens": 500, "completion_tokens": 8, "total_tokens": 508,
                }}).encode()
                end = chunk({}, "stop") + b"data: " + usage + b"\n\ndata: [DONE]\n\n"
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Content-Length", str(len(first) + len(second) + len(end)))
                self.end_headers()
                self.wfile.write(first)
                self.wfile.flush()
                assert self.server.selected_during_stream.wait(timeout=10), "no selection during stream"
                self.wfile.write(second)
                self.wfile.flush()
                assert self.server.second_part_visible.wait(timeout=10), "second part missing while streaming"
                self.wfile.write(end)
                self.wfile.flush()
                return
            if last["role"] == "user" and last["content"].splitlines()[0] == "steer during shell":
                delta = self.tool("steer-shell", "bash", {
                    "command": "touch steer-ready; while ! test -f steer-release; do sleep .05; done; printf shell-finished",
                })
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "Use the updated requirement":
                assert any("shell-finished" in m["content"] for m in messages if m["role"] == "tool")
                delta = {"role": "assistant", "content": "updated requirement received"}
                finish = "stop"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "read the fixture":
                delta = self.tool("read-fixture", "read", {"path": "fixture.txt"})
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "read both files":
                delta = self.tool("read-batch", "read_many", {"paths": ["fixture.txt", "second.txt"]})
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "capture long log":
                delta = self.tool("capture-log", "read", {"path": "long-log.txt", "offset": 1})
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "capture shell log":
                delta = self.tool("capture-log", "bash", {
                    "command": "printf x >> command-executions.txt; cat long-log.txt",
                })
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].startswith("Stop working on the task now."):
                original = next(message for message in messages if message.get("tool_call_id") == "capture-log")
                assert "Historical build event 041 " in original["content"], original
                delta = {"role": "assistant", "content": "The earlier build log has been captured."}
                finish = "stop"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "recover compacted log":
                saved = next(message["content"] for message in messages if message.get("tool_call_id") == "capture-log")
                marker, separator, saved_path = saved.partition("Use the read tool to open the recorded output at ")
                assert separator and marker.startswith("[output elided at compaction:"), saved
                delta = self.tool("recover-log", "read", {
                    "path": saved_path.removesuffix(".]"), "offset": 42, "limit": 1,
                })
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "edit both files":
                args = {"files": [
                    {"path": "fixture.txt", "edits": [{"oldText": "sandbox tool fixture", "newText": "ready"}]},
                    {"path": "second.txt", "edits": [{"oldText": "second fixture", "newText": "verified"}]},
                ]}
                if self.server.check_batch:
                    args["check"] = 'test "$(cat fixture.txt)" = ready && test "$(cat second.txt)" = verified && printf "both checks passed"'
                delta = self.tool("edit-batch", "edit_many", args)
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "reject an invalid batch":
                args = {"files": [
                    {"path": "fixture.txt", "edits": [{"oldText": "ready", "newText": "unexpected"}]},
                    {"path": "second.txt", "edits": [{"oldText": "not in this file", "newText": "unexpected"}]},
                ]}
                if self.server.check_batch:
                    args["check"] = "touch invalid-check-ran"
                delta = self.tool("bad-batch", "edit_many", args)
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "retain edits after failed verification":
                delta = self.tool("failed-check", "edit_many", {
                    "files": [{"path": "second.txt", "edits": [{"oldText": "verified", "newText": "still saved"}]}],
                    "check": "false | cat",
                })
                finish = "tool_calls"
            elif last["role"] == "user" and last["content"].splitlines()[0] == "apply and verify a patch":
                delta = self.tool("apply-patch", "apply_patch", {
                    "patch": (
                        "*** Begin Patch\n*** Update File: fixture.txt\n@@\n-ready\n+patched\n"
                        "*** Add File: created.txt\n+new file\n*** Delete File: second.txt\n*** End Patch"
                    ),
                    "check": 'test "$(cat fixture.txt)" = patched && test -f created.txt && test ! -e second.txt',
                })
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
            elif last["role"] == "user" and last["content"].splitlines()[0] in ("ask to read outside", "stop during approval"):
                delta = self.tool("outside-read", "read", {"path": "../home/private.txt"})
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
                if last.get("tool_call_id") == "outside-read":
                    assert "fixture outside content" in last["content"], last
                if last.get("tool_call_id") == "read-fixture":
                    assert "sandbox tool fixture" in last["content"], last
                if last.get("tool_call_id") == "verify-fixture":
                    assert "verified write" in last["content"], last
                if last.get("tool_call_id") == "read-batch":
                    assert "sandbox tool fixture" in last["content"] and "second fixture" in last["content"], last
                if last.get("tool_call_id") == "recover-log":
                    assert last["content"].startswith("Historical build event 041 recorded for this session."), last
                if last.get("tool_call_id") == "workspace-check":
                    assert "checks passed" in last["content"], last
                if last.get("tool_call_id") == "bad-batch":
                    assert "No files changed." in last["content"], last
                if last.get("tool_call_id") == "edit-batch" and self.server.check_batch:
                    assert "Verification passed." in last["content"] and "both checks passed" in last["content"], last
                if last.get("tool_call_id") == "failed-check":
                    assert "Verification failed. The edits were saved." in last["content"], last
                if last.get("tool_call_id") == "apply-patch":
                    assert "Verification passed." in last["content"], last
                    assert 'Check command: test "$(cat fixture.txt)"' in last["content"], last
                    assert "Exit status: 0" in last["content"], last
                    assert "Check completed after recorded edit 1" in last["content"], last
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


class NativeProvider(Provider):
    signature = "fixture-thinking-signature"
    opaque = "fixture-encrypted-reasoning"

    def do_POST(self):
        server = self.server
        try:
            anthropic = server.wire == "anthropic_messages"
            assert self.path == ("/v1/messages" if anthropic else "/v1/responses"), self.path
            if anthropic:
                assert self.headers["x-api-key"] == "fixture-key", self.headers
                assert self.headers["anthropic-version"], self.headers
                assert "Authorization" not in self.headers, self.headers
            else:
                assert self.headers["Authorization"] == "Bearer fixture-key", self.headers
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert body["model"] == "fixture-model" and body["stream"] is True, body
            key = "system" if anthropic else "instructions"
            prefix = (body.get(key), body["tools"])
            if server.prefix is None:
                server.prefix = prefix
            assert prefix == server.prefix, body
            first = server.calls == 0
            server.calls += 1
            if anthropic:
                events = self.messages(body, first)
            else:
                events = self.responses_events(body, first)
            stream = b"".join(b"data: " + json.dumps(event).encode() + b"\n\n" for event in events)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(stream)))
            self.end_headers()
            self.wfile.write(stream)
        except (AssertionError, KeyError, ValueError) as error:
            server.errors.put(repr(error))
            self.send_error(400)

    def messages(self, body, first):
        assert body["system"][-1]["cache_control"] == {"type": "ephemeral"}, body
        assert body["tools"][-1]["cache_control"] == {"type": "ephemeral"}, body
        assert body["messages"][-1]["content"][-1]["cache_control"] == {"type": "ephemeral"}, body
        if not first:
            blocks = [block for message in body["messages"] for block in message["content"]]
            assert any(block.get("signature") == self.signature for block in blocks), body
            result = next(block for block in blocks if block["type"] == "tool_result")
            assert result["tool_use_id"] == "toolu_fixture", result
            assert "native readable file" in result["content"][0]["text"], result
        usage = {"input_tokens": 12, "output_tokens": 0,
                 "cache_read_input_tokens": 0 if first else 3072, "cache_creation_input_tokens": 3072 if first else 0}
        blocks = ([{"type": "thinking", "thinking": "Use the local read tool.", "signature": self.signature},
                   {"type": "tool_use", "id": "toolu_fixture", "name": "read", "input": {"path": "native.txt"}}]
                  if first else [{"type": "text", "text": "native fixture done"}])
        events = [{"type": "message_start", "message": {"id": "msg_fixture", "usage": usage}}]
        for index, block in enumerate(blocks):
            events.extend([{"type": "content_block_start", "index": index, "content_block": block},
                           {"type": "content_block_stop", "index": index}])
        return events + [{"type": "message_delta", "delta": {"stop_reason": "tool_use" if first else "end_turn"},
                          "usage": {"output_tokens": 8}}, {"type": "message_stop"}]

    def responses_events(self, body, first):
        assert body["store"] is False and "previous_response_id" not in body, body
        assert "reasoning.encrypted_content" in body["include"], body
        prompt = body["input"][-1].get("content", "")
        assert not any(item.get("call_id") == "call_truncated" for item in body["input"]), body
        if isinstance(prompt, str) and prompt.startswith("truncate a tool"):
            return [{"type": "response.incomplete", "response": {
                "incomplete_details": {"reason": "max_output_tokens"},
                "output": [
                    {"type": "message", "id": "msg_partial",
                     "content": [{"type": "output_text", "text": "Partial answer"}]},
                    {"type": "function_call", "id": "fc_truncated", "call_id": "call_truncated",
                     "name": "read", "arguments": "{"},
                ],
                "usage": {"input_tokens": 3084, "output_tokens": 8},
            }}]
        if isinstance(prompt, str) and prompt.startswith("exhausted credits"):
            error = {"code": "credit_balance_exhausted", "message": "The API account has no remaining credits."}
            return [{"type": "response.created", "response": {}}, {"type": "error", **error},
                    {"type": "response.failed", "response": {"error": error}}]
        if not first:
            assert any(item.get("encrypted_content") == self.opaque for item in body["input"]), body
            result = next(item for item in body["input"] if item.get("type") == "function_call_output")
            assert result["call_id"] == "call_fixture" and "native readable file" in result["output"], result
        output = ([{"type": "reasoning", "id": "rs_fixture", "encrypted_content": self.opaque, "summary": []},
                   {"type": "function_call", "id": "fc_fixture", "call_id": "call_fixture", "name": "read",
                    "arguments": '{"path":"native.txt"}'}]
                  if first else [{"type": "message", "id": "msg_fixture",
                                 "content": [{"type": "output_text", "text": "native fixture done"}]}])
        return [{"type": "response.completed", "response": {"output": output, "usage": {
            "input_tokens": 3084, "input_tokens_details": {
                "cached_tokens": 0 if first else 3072, "cache_write_tokens": 3072 if first else 0,
            },
            "output_tokens": 8}}}]


def exercise_native(bundle, root, wire):
    with ThreadingHTTPServer(("127.0.0.1", 0), NativeProvider) as server:
        server.errors, server.calls, server.prefix, server.wire = queue.Queue(), 0, None, wire
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            home, codex, project, state = (root / name for name in ("home", "codex", "project", "state"))
            for path in (home, codex, project, state):
                path.mkdir(mode=0o700, parents=True)
            (project / "native.txt").write_text("native readable file\n")
            config = codex / "codeox.toml"
            config.write_text(f'''
[providers.fixture]
base_url = "http://127.0.0.1:{server.server_port}/v1"
wire_api = "{wire}"
env_key = "OX_FIXTURE_KEY"
discovery = false

[[providers.fixture.models]]
id = "fixture-model"
''')
            config.chmod(0o600)
            env = dict(os.environ, HOME=str(home), CODEX_HOME=str(codex), OX_FIXTURE_KEY="fixture-key",
                       OXA_SYSTEM_SKILLS_DIR="")
            launch = {"protocol": 1, "stateDir": str(state), "sessionId": "fixture-native",
                      "model": "fixture/fixture-model", "access": "read"}
            for resume in (False, True):
                child = Session(bundle, project, env, dict(launch, resume=resume))
                try:
                    child.receive(lambda event: event["type"] == "host_ready")
                    assert server.calls == (2 if resume else 0)
                    child.send({"id": "native-prompt", "type": "prompt", "message": (
                        "Can you still see the file?" if resume else "Read the file.")})
                    if not resume:
                        tool = child.receive(lambda event: event["type"] in ("tool_execution_end", "agent_settled"))
                        assert tool["type"] == "tool_execution_end" and not tool["isError"], (tool, list(server.errors.queue))
                    answer = child.receive(lambda event: event["type"] == "agent_settled" or (
                        event["type"] == "message_end" and event["message"]["role"] == "assistant"))
                    assert answer["type"] == "message_end", (answer, list(server.errors.queue))
                    assert answer["message"]["usage"]["cacheRead"] == 3072, answer
                    assert answer["message"]["usage"]["cacheWrite"] == 0, answer
                    assert answer["message"]["usage"]["cacheWriteReported"] is True, answer
                    assert answer["message"]["usage"]["input"] == 12, answer
                    result = child.receive(lambda event: event["type"] == "agent_settled")
                    assert result["result"]["outcome"] == "done", (result, list(server.errors.queue))
                    child.send({"id": "native-history", "type": "get_messages"})
                    history = child.receive(lambda event: event.get("id") == "native-history")
                    serialized = json.dumps(history)
                    assert NativeProvider.signature not in serialized and NativeProvider.opaque not in serialized
                    journal = next((state / "sessions" / launch["sessionId"]).rglob("*.jsonl"))
                    body = [json.loads(line) for line in journal.read_text().splitlines()]
                    usage = [entry["usage"] for entry in body if entry.get("type") == "usage"]
                    assert usage[0]["cacheWrite"] == 3072 and usage[0]["cacheWriteReported"] is True, usage
                    if resume and wire == "responses":
                        child.send({"id": "native-truncated", "type": "prompt", "message": "truncate a tool"})
                        cut = child.receive(lambda event: event["type"] in ("tool_execution_start", "agent_settled"))
                        assert cut["type"] == "agent_settled", cut
                        assert cut["result"]["outcome"] == "done", (cut, list(server.errors.queue))
                        child.send({"id": "native-quota", "type": "prompt", "message": "exhausted credits"})
                        refused = child.receive(lambda event: event["type"] in ("auto_retry_start", "agent_settled"))
                        assert refused["type"] == "agent_settled", refused
                        assert refused["result"]["error_class"] == "budget_exhausted", refused
                finally:
                    child.close()
            expected_calls = 6 if wire == "responses" else 3
            assert server.calls == expected_calls and server.errors.empty(), (server.calls, list(server.errors.queue))
            print(f"{wire} cache reads and private tool replay verified across resume")
        finally:
            server.shutdown()
            thread.join()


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
                provider.expected_auth = "Bearer fixture-key"
                provider.finish_hold.clear()
                hosted = Path(work).resolve() / "hosted"
                hosted.mkdir()
                exercise_host(bundle, hosted, provider, samples, metrics)
                assert provider.errors.empty(), list(provider.errors.queue)
                assert provider.requests.empty(), list(provider.requests.queue)
            finally:
                provider.shutdown()
                thread.join()
        for wire in ("anthropic_messages", "responses"):
            exercise_native(bundle, Path(work).resolve() / wire, wire)
    size = (bundle / "oxa-host").stat().st_size
    licenses = bundle.parent / "Resources" / "oxa-licenses" if sys.platform == "darwin" else bundle / "oxa-licenses"
    revision = (licenses / "SOURCE-REVISION").read_text().strip()
    assert len(revision) == 40 and all(c in "0123456789abcdef" for c in revision), revision
    assert revision == os.environ.get("OX_OXA_REVISION", revision), revision
    print(f"oxa-host installed bytes={size} source={revision}")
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
        if label == "cold":
            metrics["cold_spawn_to_first_text"].append(1000 * (text["_received_at"] - child.started_at))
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
        provider.check_batch = child.ready["bash"]
        turn(child, "edit both files", "edit_batch", ("edit_many",))
        turn(child, "reject an invalid batch", "edit_refusal", (("edit_many", True),))
        assert (project / "fixture.txt").read_text() == "ready\n"
        assert (project / "second.txt").read_text() == "verified\n"
        assert not (project / "invalid-check-ran").exists()
        if child.ready["bash"]:
            turn(child, "verify in workspace", "verify_workspace", ("bash",))
            turn(child, "preserve test exit", "pipeline", (("bash", True),))
            turn(child, "retain edits after failed verification", "edit_check_failure", (("edit_many", True),))
            assert (project / "second.txt").read_text() == "still saved\n"
            turn(child, "apply and verify a patch", "apply_patch", ("apply_patch",))
            assert (project / "fixture.txt").read_text() == "patched\n"
            assert (project / "created.txt").read_text() == "new file\n"
            assert not (project / "second.txt").exists()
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

    # Leave room for the manual cut to keep the long result in its recent tail
    # while exceeding both keepRecentTokens (~3 bytes/token fallback) and the
    # tail-elision threshold (max(1000, keepRecentTokens / 2) = 1750 tokens).
    config.write_text(config.read_text() + "\ncontext_window = 65536\n")
    (state / "settings.json").write_text(json.dumps({
        "compaction": {"keepRecentTokens": 3500},
        "oxa": {"toolOutputCap": 16384},
    }))
    log = project / "long-log.txt"
    log.write_text("".join(f"Historical build event {index:03d} recorded for this session.\n" for index in range(140)))
    launch.update(sessionId="fixture-compact-log", resume=False, access="workspace")
    child = start()
    try:
        shell = child.ready["bash"]
        turn(child, "earlier task", "before_long_log")
        turn(child, "historical context " * 300 + "end", "pad_history")
        if shell:
            turn(child, "capture shell log", "capture_log", ("bash",))
        else:
            assert not require_workspace_shell, child.ready
            turn(child, "capture long log", "capture_log", ("read",))
        child.send({"id": "compact-log", "type": "compact"})
        compacted = child.receive(lambda event: event.get("id") == "compact-log")
        assert compacted["success"], (compacted, list(provider.errors.queue))
        provider.requests.get_nowait()
    finally:
        child.close()
    log.write_text("The current log has changed.\n")
    launch["resume"] = True
    child = start()
    try:
        turn(child, "recover compacted log", "recover_log", ("read",))
    finally:
        child.close()
    if shell:
        assert (project / "command-executions.txt").read_text() == "x"


def exercise_host(bundle, root, provider, samples, metrics):
    """Desktop and Mobile use the same host actions and execution-host route."""
    env = setup(root, bundle / "ox-host", bundle / "ox")
    env["OX_FIXTURE_KEY"] = "fixture-key"
    project = root / "project"
    (project / "fixture.txt").write_text("sandbox tool fixture\n")
    (project / "second.txt").write_text("second fixture\n")
    (root / "home" / "private.txt").write_text("fixture outside content\n")
    (root / "codex" / "codeox.toml").write_text(f'''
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
    route = {"project": str(project), "route": {"runtime": "oxa", "billing": {"api": "fixture/fixture-model"}}}

    def item_in(frame, role, text):
        for change in frame.get("changes", []):
            if role == "assistant" and change["kind"] == "append" and text in change["text"]:
                return True
            items = change.get("items", change.get("timeline", {}).get("items", []))
            items = [restore(copy.deepcopy(item)) for item in items]
            if any(item["role"] == role and
                   (text in item["text"] or text in (item.get("detail") or {}).get("output", ""))
                   for item in items):
                return True
        return False

    def result_in(frame, thread, outcome):
        return any(
            row["id"] == thread and row["status"] in ("idle", "failed")
            and (row.get("detail", {}).get("last_result") or {}).get("outcome") == outcome
            for change in frame.get("changes", [])
            for row in change.get("sessions", [change["session"]] if "session" in change else [])
        )

    def result(client, thread, outcome):
        client.until(lambda frame: result_in(frame, thread, outcome))

    def reply(client, thread, started=None, early_frames=()):
        first_text = None
        settled = False

        def both(frame, received=None):
            nonlocal first_text, settled
            if first_text is None and item_in(frame, "assistant", "fixture done"):
                first_text = received if received is not None else time.monotonic()
            settled = settled or result_in(frame, thread, "completed")
            return settled and first_text is not None

        if not any(both(frame, received) for frame, received in early_frames):
            client.until(both)
        return 1000 * (first_text - started) if started is not None else None

    def open_reply(client, key, started):
        # The host broadcasts a batch of timeline changes before it sends Opened.
        # A fast turn can both stream text and settle within that same batch.
        early_frames = []

        def opened(frame):
            if frame["type"] == "opened" and frame.get("id") == key:
                return True
            early_frames.append((frame, time.monotonic()))
            return False

        thread = client.until(opened)["thread"]
        return thread, reply(client, thread, started, early_frames)

    provider.selected_during_stream = threading.Event()
    provider.second_part_visible = threading.Event()

    with session_host(root / "bin" / "ox-host", root, env, log=sys.stderr):
        with closing(Client(env["OX_HOST_SOCKET"], PROTOCOL)) as missing:
            assert not any(r["runtime"] == "oxa" for r in missing.hello["routes"]), missing.hello
            missing.send(type="surface", surface="desktop")
            missing.send(type="local_opencode_available", project=str(project))
            readiness = missing.until(lambda frame: frame["type"] == "local_opencode_available")
            assert not readiness.get("oxa", False), readiness
        shutil.copy2(bundle / "oxa-host", root / "bin" / "oxa-host")
        # Clients and hosts update together: one older than this host never sees Oxa.
        assert_refuses_older(env["OX_HOST_SOCKET"])
        with closing(Client(env["OX_HOST_SOCKET"], PROTOCOL)) as desktop:
            assert route["route"] in desktop.hello["routes"], desktop.hello
            assert not any(r["runtime"] == "oxa" and r["billing"] == "subscription"
                           for r in desktop.hello["routes"]), desktop.hello
            desktop.send(type="surface", surface="desktop")
            desktop.send(type="local_opencode_available", project=str(project))
            readiness = desktop.until(lambda frame: frame["type"] == "local_opencode_available")
            assert readiness["oxa"] is True, readiness
            ready(desktop, route)
            desktop.act(route, "workspace", {"set_next_access": "workspace"})
            response(desktop, "workspace", ["ack"])
            before = time.monotonic()
            desktop.act(route, "edit", {"send_text": [None, "edit both files"]})
            thread, elapsed = open_reply(desktop, "edit", before)
            metrics["host_start_to_first_text_with_edit_and_check"].append(elapsed)
            assert (project / "fixture.txt").read_text() == "ready\n"
            assert (project / "second.txt").read_text() == "verified\n"
            _, edit = provider.requests.get(timeout=10)
            _, check = provider.requests.get(timeout=10)
            assert edit["messages"][-1]["role"] == "user"
            assert "both checks passed" in check["messages"][-1]["content"]
            desktop.act(route, "approval", {"send_text": [thread, "ask to read outside"]})
            request = desktop.until(lambda f: next((
                ask for c in f.get("changes", []) if c["kind"] == "asks" for ask in c["asks"]
            ), None))
            desktop.act(route, "allow", {"answer_ask": [request["id"], 0]}, request["token"])
            response(desktop, "allow", ["ack"])
            result(desktop, thread, "completed")
            provider.requests.get(timeout=10)
            provider.requests.get(timeout=10)
            desktop.act(route, "split", {"send_text": [thread, "reply across a selection"]})
            desktop.until(lambda frame: item_in(frame, "assistant", "First part."))
            desktop.act(route, "select-active", {"select_thread": thread})
            response(desktop, "select-active", ["ack"])
            provider.selected_during_stream.set()
            desktop.until(lambda frame: item_in(frame, "assistant", "Second part."))
            provider.second_part_visible.set()
            result(desktop, thread, "completed")
            provider.requests.get(timeout=10)
            desktop.act(route, "steer-shell", {"send_text": [thread, "steer during shell"]})
            response(desktop, "steer-shell", ["ack"])
            deadline = time.monotonic() + 10
            while not (project / "steer-ready").exists():
                assert time.monotonic() < deadline, "Workspace shell did not start"
                time.sleep(0.02)
            try:
                with closing(Client(env["OX_HOST_SOCKET"], desktop.hello["version"])) as steering_phone:
                    steering_phone.send(type="surface", surface="phone")
                    steering_phone.open(route)
                    scope = steering_phone.until(lambda frame: frame["type"] == "snapshot")["scopes"][0]
                    row = next(row for row in scope["sessions"] if row["id"] == thread)
                    assert "steer" in row["capabilities"], row
                    steering_phone.act(route, "steer", {"send_text": [thread, "Use the updated requirement"]})
                    response(steering_phone, "steer", ["ack"])
            finally:
                (project / "steer-release").touch()
            saw_reply = saw_completion = False

            def steer_finished(frame):
                nonlocal saw_reply, saw_completion
                saw_reply = saw_reply or item_in(frame, "assistant", "updated requirement received")
                saw_completion = saw_completion or result_in(frame, thread, "completed")
                return saw_reply and saw_completion

            desktop.until(steer_finished)
            provider.requests.get(timeout=10)
            _, steered = provider.requests.get(timeout=10)
            assert steered["messages"][-1]["content"].splitlines()[0] == "Use the updated requirement", steered
            desktop.act(route, "pending-approval", {"send_text": [thread, "stop during approval"]})
            desktop.until(lambda f: any(c["kind"] == "asks" and c["asks"] for c in f.get("changes", [])))
            provider.requests.get(timeout=10)
            desktop.act(route, "stop-approval", {"stop": thread})
            result(desktop, thread, "stopped")
            response(desktop, "stop-approval", ["ack"])
            assert provider.requests.empty(), "a cancelled approval reached the provider"
            desktop.act(route, "hold", {"send_text": [thread, "hold for stop"]})
            provider.requests.get(timeout=10)
        with closing(Client(env["OX_HOST_SOCKET"], PROTOCOL)) as phone:
            phone.send(type="surface", surface="phone")
            phone.open(route)
            state = phone.until(lambda f: f["type"] == "snapshot")["scopes"][0]
            assert any(row["id"] == thread and "stop" in row["capabilities"]
                       for row in state["sessions"]), state
            phone.act(route, "stop", {"stop": thread})
            result(phone, thread, "stopped")
            response(phone, "stop", ["ack"])
            provider.finish_hold.set()

    with session_host(root / "bin" / "ox-host", root, env, log=sys.stderr):
        with closing(Client(env["OX_HOST_SOCKET"], PROTOCOL)) as phone:
            phone.send(type="surface", surface="phone")
            ready(phone, route)
            phone.act(route, "reopen", {"select_thread": thread})
            reopen_seen = set()

            def reopened(frame):
                if frame.get("id") == "reopen" and frame["type"] == "ack":
                    reopen_seen.add("ack")
                if (t := timeline_detail(frame, thread)) and t.get("ready") and not t.get("loading"):
                    reopen_seen.add("ready")
                return reopen_seen == {"ack", "ready"}
            phone.until(reopened)
            # A client is sent a thread's items when it asks for them.
            timeline = phone.read_items(route, thread)
            assert any(item["role"] == "tool" and "both checks passed" in
                       item["text"] + (item["detail"].get("output") or "")
                       for item in timeline["items"]), timeline
            phone.act(route, "continue", {"send_text": [thread, "after stop"]})
            reply(phone, thread)
            _, payload = provider.requests.get(timeout=10)
            assert any(message["role"] == "tool" and "both checks passed" in message["content"]
                       for message in payload["messages"]), payload
            seen = {thread}
            for index in range(samples):
                key = f"cold-host-{index}"
                start = time.monotonic()
                phone.act(route, key, {"send_text": [None, "cold start"]})
                other, elapsed = open_reply(phone, key, start)
                assert other not in seen
                seen.add(other)
                metrics["host_cold_send_to_first_text"].append(elapsed)
                provider.requests.get(timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=lambda path: Path(path).resolve(), help="directory with the three executables")
    parser.add_argument("--samples", type=int, default=5, help="number of cold and warm turns")
    parser.add_argument("--require-workspace-shell", action="store_true")
    args = parser.parse_args()
    run(args.bundle, args.samples, args.require_workspace_shell or sys.platform == "darwin")
