"""Run a bundled Oxa tool turn and reopen it through the actual host launcher."""
import argparse
import collections
import json
import os
from pathlib import Path
import queue
import statistics
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Provider(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_GET(self):
        self.server.errors.put("unexpected startup model discovery")
        self.send_error(404)

    def do_POST(self):
        try:
            assert self.path == "/v1/chat/completions", self.path
            assert self.headers["Authorization"] == "Bearer fixture-key", self.headers
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert body["model"] == "fixture-model", body["model"]
            assert body["stream"] is True
            self.server.requests.put((time.monotonic(), body))
            messages = body["messages"]
            last = messages[-1]
            if last["role"] == "user" and last["content"].splitlines()[0] == "hold for stop":
                self.server.finish_hold.wait(timeout=15)
                self.close_connection = True
                return
            if last["role"] == "user" and last["content"].splitlines()[0] == "read the fixture":
                delta = {
                    "role": "assistant",
                    "tool_calls": [{
                        "index": 0,
                        "id": "read-fixture",
                        "type": "function",
                        "function": {"name": "read", "arguments": '{"path":"fixture.txt"}'},
                    }],
                }
                finish = "tool_calls"
            else:
                if last["role"] == "tool":
                    assert "sandbox tool fixture" in last["content"], last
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
        self.process = subprocess.Popen(
            [bundle / "ox-host", "--oxa-stdio-v1"],
            cwd=project, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            text=True, bufsize=1,
        )
        threading.Thread(target=self.read, daemon=True).start()
        self.send(launch)

    def read(self):
        for line in self.process.stdout:
            self.inbox.put(json.loads(line))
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


def run(bundle, samples):
    metrics = collections.defaultdict(list)
    with tempfile.TemporaryDirectory(prefix="ox-oxa-fixture-") as work:
        with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as provider:
            provider.errors = queue.Queue()
            provider.requests = queue.Queue()
            provider.finish_hold = threading.Event()
            thread = threading.Thread(target=provider.serve_forever, daemon=True)
            thread.start()
            try:
                exercise(bundle, Path(work).resolve(), provider, samples, metrics)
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


def exercise(bundle, root, provider, samples, metrics):
    home, codex, project, state = (root / name for name in ("home", "codex", "project", "state"))
    for path in (home, codex, project, state):
        path.mkdir(mode=0o700)
    (project / "fixture.txt").write_text("sandbox tool fixture\n")
    config = codex / "codeox.toml"
    config.write_text(f'''
[providers.fixture]
base_url = "http://127.0.0.1:{provider.server_port}/v1"
wire_api = "chat_completions"
env_key = "OX_FIXTURE_KEY"
discovery = false

[[providers.fixture.models]]
id = "fixture-model"
''')
    config.chmod(0o600)
    env = dict(os.environ, HOME=str(home), CODEX_HOME=str(codex), OX_FIXTURE_KEY="fixture-key",
               OXA_SYSTEM_SKILLS_DIR="")
    launch = {"protocol": 1, "stateDir": str(state), "sessionId": "fixture-session",
              "model": "fixture/fixture-model", "access": "read"}

    def start():
        before = time.monotonic()
        child = Session(bundle, project, env, launch)
        event = child.receive(lambda event: event["type"] == "host_ready")
        metrics["spawn_to_ready"].append(1000 * (time.monotonic() - before))
        assert event["sessionId"] == launch["sessionId"] and event["access"] == "read", event
        assert provider.requests.empty(), "startup contacted the provider"
        return child

    def turn(child, message, label):
        before = time.monotonic()
        child.send({"id": label, "type": "prompt", "message": message})
        try:
            first_at, body = provider.requests.get(timeout=10)
        except queue.Empty as error:
            raise AssertionError((message, list(child.inbox.queue), list(provider.errors.queue))) from error
        assert body["messages"][-1]["content"].splitlines()[0] == message
        metrics[f"{label}_submit_to_provider"].append(1000 * (first_at - before))
        if message == "read the fixture":
            tool = child.receive(lambda event: event["type"] == "tool_execution_end")
            assert tool["toolName"] == "read" and tool["isError"] is False, tool
            second_at, following = provider.requests.get(timeout=10)
            assert following["messages"][-1]["role"] == "tool"
            metrics["tool_round_trip"].append(1000 * (second_at - first_at))
        text = child.receive(lambda event: (
            event["type"] == "message_update"
            and event["assistantMessageEvent"].get("type") == "text_delta"
        ))
        assert text["assistantMessageEvent"]["delta"] == "fixture done"
        result = child.receive(lambda event: event["type"] == "agent_settled")
        assert result["result"]["outcome"] == "done", result

    child = start()
    try:
        turn(child, "read the fixture", "first")
        for _ in range(samples):
            turn(child, "/help", "warm")
        child.send({"id": "permission-change", "type": "set_mode", "mode": "workspace"})
        rejected = child.receive(lambda event: event.get("id") == "permission-change")
        assert rejected["success"] is False
    finally:
        child.close()

    launch["resume"] = True
    child = start()
    try:
        child.send({"id": "history", "type": "get_messages"})
        history = child.receive(lambda event: event.get("id") == "history")
        assert any(row.get("role") == "user" and row["content"].splitlines()[0] == "read the fixture"
                   for row in history["data"]["messages"]), history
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

    launch["resume"] = False
    for index in range(samples):
        launch["sessionId"] = f"fixture-cold-{index}"
        child = start()
        try:
            turn(child, "cold start", "cold")
        finally:
            child.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=lambda path: Path(path).resolve(), help="directory with the three executables")
    parser.add_argument("--samples", type=int, default=5, help="number of cold and warm turns")
    args = parser.parse_args()
    run(args.bundle, args.samples)
