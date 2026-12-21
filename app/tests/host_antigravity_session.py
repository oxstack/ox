"""Drive an interactive Antigravity handoff through the real OX session host.

Usage: python3 app/tests/host_antigravity_session.py OX_HOST OX [LINUX_AGY]
The optional official binary exercises the signed-out service in an isolated home.
"""
from contextlib import closing, contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import base64
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
from threading import Thread

from host_fixture import session_host
from host_stock_session import PROTOCOL, Client as SessionClient, ask, assert_refuses_older, change, restore


FIXTURES = Path(__file__).resolve().parents[1] / "ox-host/tests/fixtures"
SOURCE_PLAN = "Inspect the workspace before changing anything."
REQUEST = "Continue this plan in Antigravity."
FIRST_REPLY = "The plan is ready for review."
REOPEN_REPLY = "Continuing the same Antigravity session."
PINNED_MEMORY = "The first Antigravity turn should receive this pinned fact."
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jX1sAAAAASUVORK5CYII="
UPLOAD = {"clipboard": ["image/png", "data:image/png;base64," + PNG]}
ACP_IMAGE = {"type": "image", "mimeType": "image/png", "data": PNG}
LOCAL_MEMORY = "This pinned local-only fact must stay in OX."


class Client(SessionClient):
    def __init__(self, path, version=PROTOCOL):
        self.conn = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.conn.settimeout(25)
        self.conn.connect(path)
        self.input = self.conn.makefile("rb")
        self.send(type="hello", version=version)
        self.hello = self.until(lambda f: f["type"] == "hello")
        assert self.hello["version"] == version, self.hello


def setup(root, host, helper):
    for name in ("bin", "home", "project", "codex"):
        (root / name).mkdir()
    for name, source in (("ox-host", host), ("ox", helper)):
        target = root / "bin" / name
        try:
            os.link(source, target)
        except OSError:
            shutil.copy2(source, target)
    return {"PATH": os.pathsep.join((str(root / "bin"), str(Path(sys.executable).parent), os.defpath)),
            "HOME": str(root / "home"), "CODEX_HOME": str(root / "codex"),
            "XDG_STATE_HOME": str(root / "state"), "XDG_CONFIG_HOME": str(root / "config"),
            "XDG_CACHE_HOME": str(root / "cache"), "SHELL": "/bin/sh", "LANG": "C",
            "GEMINI_API_KEY": "host-only-test-value", "AGY_CLI_DISABLE_AUTO_UPDATE": "true"}


def install_fixture(root, name, fixture):
    program = root / "bin" / name
    shutil.copyfile(FIXTURES / fixture, program)
    program.chmod(0o700)


def install_claude(root):
    install_fixture(root, "fixture-claude", "worker-claude.py")
    launcher = root / "bin/claude"
    launcher.write_text('''#!/bin/sh
for arg do
    if [ "$arg" = auth ]; then
        printf '%s\\n' '{"loggedIn":true,"apiProvider":"firstParty","authMethod":"claude.ai"}'
        exit 0
    fi
done
exec "$(dirname "$0")/fixture-claude" "$@"
''')
    launcher.chmod(0o700)


def scope(root, runtime):
    return {"project": str(root / "project"), "route": {"runtime": runtime, "billing": "subscription"}}


def snapshot(client, route):
    client.open(route)
    return client.with_transcripts(client.until(lambda frame: frame["type"] == "snapshot")["scopes"][0])


def ready(client, route):
    state = snapshot(client, route)
    if "start" not in state["capabilities"]:
        client.until(lambda f: (s := change(f, "state")) and "start" in s["capabilities"])


def response(client, key, kinds):
    return client.until(lambda f: f.get("id") == key and f["type"] in kinds)


def finished(client, thread):
    client.until(lambda f: (n := change(f, "notification")) and
                 n["thread"] == thread and n["event"] == "finished")


def texts(timeline, role):
    return [item["text"] for item in timeline["items"] if item["role"] == role]


def timeline_detail(frame, thread):
    for update in frame.get("changes", []):
        if update.get("thread") != thread:
            continue
        if update["kind"] == "timeline_state":
            return update["detail"]
        if update["kind"] == "transcript":
            return update["timeline"]["detail"]


def run(root, host, helper, log):
    env = setup(root, host, helper)
    install_claude(root)
    install_fixture(root, "agy", "antigravity-acp.py")
    frames_path = root / "agy.jsonl"
    prompt_path = root / "agy-prompt"
    env["CLAUDE_CONFIG_DIR"] = str(root / "project/native")
    source_scope = scope(root, "claude")
    target_scope = scope(root, "antigravity")
    binary = root / "bin/ox-host"

    with session_host(binary, root, env, log), \
            closing(Client(env["OX_HOST_SOCKET"])) as source, \
            closing(Client(env["OX_HOST_SOCKET"])) as target:
        routes = source.hello["routes"]
        assert [r for r in routes if r["runtime"] == "antigravity"] == [target_scope["route"]], routes
        assert_refuses_older(env["OX_HOST_SOCKET"])
        ready(source, source_scope)
        ready(target, target_scope)
        source.act(source_scope, "source", {"send_text": [None, SOURCE_PLAN]})
        source_id = response(source, "source", {"opened"})["thread"]
        finished(source, source_id)

        handoff = {"source": source_id, "runtime": "antigravity", "mode": "plan", "request": REQUEST}
        source.act(source_scope, "api", {"start_handoff": dict(handoff, model="fixture/api")})
        api = response(source, "api", {"error"})
        assert "Google account" in api["message"], api
        source.act(source_scope, "worker-api", {"start_worker": {"parent": source_id,
                   "runtime": "antigravity", "model": "fixture/api", "mode": "session", "task": "Run on API"}})
        worker_api = response(source, "worker-api", {"error", "worker_reply"})
        assert "Google account" in (worker_api.get("message") or worker_api.get("error") or ""), worker_api
        assert not frames_path.exists(), "A rejected API handoff or worker request spawned agy"

        source.act(source_scope, "handoff", {"start_handoff": handoff})
        result = response(source, "handoff", {"worker_reply"})
        assert not result.get("error") and result["result"]["scope"] == target_scope, result
        session = result["result"]["session"]
        first_ask = target.until(ask)
        assert first_ask["thread"] == session and first_ask["choices"] == ["Allow once", "Reject once"], first_ask
        assert first_ask["command"] == {
            "command": "sudo id", "cwd": target_scope["project"], "decline": 1,
            "allow_once": 0,
        }, first_ask
        active = snapshot(target, target_scope)
        timeline = active["transcripts"][session]
        assert FIRST_REPLY in texts(timeline, "assistant"), timeline
        assert any("Review the workspace before editing" in plan for plan in texts(timeline, "plan")), timeline
        row = next(row for row in active["sessions"] if row["id"] == session)
        origin = row["detail"]["origin"]
        assert origin["relation"] == "handoff" and origin["parent"]["session"] == source_id, origin
        assert origin["started"] == "plan" and row["detail"]["access"] == "plan", row
        assert set(row["detail"]["command_caps"]["models"]) == {"fixture-gemini-a", "fixture-gemini-b"}, row
        assert "/goal" in (row["detail"]["command_caps"].get("session_commands") or {}), row
        assert "auto" in row["detail"].get("access_choices", []), row
        target.act(target_scope, "reject", {"answer_ask": [first_ask["id"], 1]}, first_ask["token"])
        finished(target, session)

        target.act(target_scope, "select-model", {"model_options": [session, {"model": "fixture-gemini-b"}]})
        target.until(lambda f: (t := timeline_detail(f, session)) and t["model"] == "fixture-gemini-b")
        target.act(target_scope, "select-effort", {"model_options": [session, {"effort": "xhigh"}]})
        target.until(lambda f: (t := timeline_detail(f, session)) and t["effort"] == "xhigh")
        target.act(target_scope, "select-auto", {"set_access": [session, "auto"]})
        target.until(lambda f: any(
            c.get("session", {}).get("id") == session and c["session"]["detail"].get("access") == "auto"
            for c in f.get("changes", [])))
        target.act(target_scope, "fork-session", {"fork_thread": session})
        fork_id = response(target, "fork-session", {"opened"})["thread"]
        assert fork_id == "antigravity:fixture-antigravity-fork", fork_id
        forked_snap = snapshot(target, target_scope)
        assert FIRST_REPLY in texts(forked_snap["transcripts"][fork_id], "assistant"), forked_snap["transcripts"][fork_id]
        target.act(target_scope, "second-prompt", {"send_text": [session, "Cancel this turn"]})
        second_ask = target.until(ask)
        assert second_ask["id"] != first_ask["id"] and second_ask["thread"] == session, second_ask
        assert "command" not in second_ask, second_ask
        target.act(target_scope, "cancel", {"stop": session})
        target.until(lambda f: (t := timeline_detail(f, session)) and t["interrupted"] and t["active"] is None)
        stopped = snapshot(target, target_scope)
        assert stopped["asks"] == [], "The cancelled turn left a permission request open"
        stopped_result = next(row for row in stopped["sessions"] if row["id"] == session)["detail"]["last_result"]
        assert stopped_result["outcome"] == "stopped", stopped_result

    (Path(env["OX_HOST_STATE_DIR"]) / "host-mode-policy.json").write_text(json.dumps("always_read"))
    with session_host(binary, root, env, log), closing(Client(env["OX_HOST_SOCKET"])) as target:
        state = snapshot(target, target_scope)
        assert any(row["id"] == session for row in state["sessions"]), state
        target.act(target_scope, "continue", {"send_images": [session, "Continue after reopening", [UPLOAD]]})
        finished(target, session)
        resumed = snapshot(target, target_scope)
        timeline = resumed["transcripts"][session]
        assert texts(timeline, "assistant") == [FIRST_REPLY, REOPEN_REPLY], timeline
        assert texts(timeline, "user") == [prompt_path.read_text(), "Continue after reopening"], timeline
        detail = next(row for row in resumed["sessions"] if row["id"] == session)["detail"]
        assert detail["access"] == "plan", detail
        assert detail["last_result"]["outcome"] == "completed", detail
        assert detail["last_result"]["turn"] != stopped_result["turn"], detail
        target.send(type="terminal_preview", id="term-preview", scope=target_scope, thread=session)
        preview = response(target, "term-preview", {"terminal_preview"})
        assert preview["argv"] == ["agy", "--resume", "fixture-antigravity-session"], preview
        target.act(target_scope, "term-handoff", {"terminal_text": [session, "/terminal"]})
        handoff_frame = target.until(lambda f: f["type"] == "handoff" and f["thread"] == session)
        assert handoff_frame["argv"] == ["agy", "--resume", "fixture-antigravity-session"], handoff_frame
        target.act(target_scope, "term-resume", {"resume_here": session})
        target.until(lambda f: (t := timeline_detail(f, session)) and t.get("ready") and not t.get("loading"))

    first = prompt_path.read_text()
    assert first.startswith("<ox-handoff>\n") and first.endswith("</ox-handoff>\n\n" + REQUEST), first
    assert SOURCE_PLAN in first and "read_ox_thread" in first, first
    frames = [json.loads(line) for line in frames_path.read_text().splitlines()]
    assert any(f.get("method") == "session/prompt" and f["params"]["prompt"][-1] == ACP_IMAGE for f in frames), frames
    methods = [frame["method"] for frame in frames if "method" in frame]
    assert methods == ["initialize", "session/new", "session/set_config_option", "session/prompt",
                       "session/set_config_option", "session/set_config_option", "session/set_config_option",
                       "initialize", "session/fork", "session/set_config_option",
                       "session/prompt", "session/cancel", "initialize",
                       "session/load", "session/set_config_option", "session/prompt",
                       "initialize", "session/load", "session/set_config_option"], methods
    print("PASS: Google account handoff carries the plan and ACP streams, changes model/effort/auto, forks, answers, cancels and reopens")


def switch_yolo(root, host, helper, log):
    env = setup(root, host, helper)
    install_fixture(root, "agy", "antigravity-acp.py")
    route = scope(root, "antigravity")
    marker = root / "expect-yolo"
    with session_host(root / "bin/ox-host", root, env, log), closing(Client(env["OX_HOST_SOCKET"])) as phone:
        ready(phone, route)
        phone.act(route, "start", {"send_text": [None, "Start permission mode test"]})
        session = response(phone, "start", {"opened"})["thread"]
        finished(phone, session)

        def view():
            return next(row for row in snapshot(phone, route)["sessions"] if row["id"] == session)

        def mode_changed(mode):
            return lambda frame: any(change.get("session", {}).get("id") == session
                                     and change["session"]["detail"].get("access") == mode
                                     for change in frame.get("changes", []))

        assert "yolo" in view()["detail"]["access_choices"]
        phone.act(route, "model", {"model_options": [session, {"model": "fixture-gemini-b"}]})
        phone.until(lambda f: (t := timeline_detail(f, session)) and t["model"] == "fixture-gemini-b")
        phone.act(route, "effort", {"model_options": [session, {"effort": "xhigh"}]})
        phone.until(lambda f: (t := timeline_detail(f, session)) and t["effort"] == "xhigh")

        phone.act(route, "hold", {"send_text": [session, "Cancel this turn"]})
        pending = phone.until(ask)
        marker.touch()
        phone.act(route, "mode", {"set_access": [session, "yolo"]})
        response(phone, "mode", {"ack"})
        queued = view()["detail"]
        assert queued["access"] == "default" and queued["queued_access"] == "yolo", queued
        assert pending["thread"] == session
        phone.act(route, "stop", {"stop": session})
        response(phone, "stop", {"ack"})
        phone.until(mode_changed("yolo"))
        state = snapshot(phone, route)
        assert texts(state["transcripts"][session], "assistant") == [FIRST_REPLY]
        detail = next(row["detail"] for row in state["sessions"] if row["id"] == session)
        assert detail["options"] == {"model": "fixture-gemini-b", "effort": "xhigh", "tier": None}, detail

        phone.act(route, "verify", {"send_text": [session, "Verify reopened YOLO"]})
        finished(phone, session)
        marker.unlink()
        phone.act(route, "end", {"end_session": session})
        response(phone, "end", {"ack"})
        ready(phone, route)
        assert "yolo" in view()["detail"]["access_choices"], view()
        phone.act(route, "resume-mode", {"set_access": [session, "plan"]})
        response(phone, "resume-mode", {"ack"})
        assert view()["detail"]["resume_access"] == "plan"
        phone.act(route, "resume", {"send_text": [session, "Verify reopened Plan"]})
        finished(phone, session)
        assert view()["detail"]["access"] == "plan"
    print("PASS: An active Antigravity lead queues YOLO, stops, and reopens the same session with its model and effort")


def steer(root, host, helper, log):
    env = setup(root, host, helper)
    install_fixture(root, "agy", "antigravity-acp.py")
    route = scope(root, "antigravity")
    with session_host(root / "bin/ox-host", root, env, log), closing(Client(env["OX_HOST_SOCKET"])) as phone:
        phone.send(type="surface", surface="phone")
        ready(phone, route)
        phone.act(route, "start", {"send_images": [None, "Start the steering test", [UPLOAD]]})
        session = response(phone, "start", {"opened"})["thread"]
        state = snapshot(phone, route)
        row = next(r for r in state["sessions"] if r["id"] == session)
        assert {"steer", "stop"} <= set(row["capabilities"]), row
        assert {"access", "queue_access"} <= set(row["capabilities"]), row
        assert "model_options" not in row["capabilities"], row
        turn = state["transcripts"][session]["detail"]["active"]
        assert turn is not None

        phone.act(route, "steer", {"send_text": [session, "Steer while working"]})
        approval = phone.until(ask)
        state = snapshot(phone, route)
        assert state["transcripts"][session]["detail"]["active"] == turn, state
        assert texts(state["transcripts"][session], "user") == ["Start the steering test", "Steer while working"]
        phone.act(route, "reject-image", {"send_images": [session, "Rejected steer", [UPLOAD]]})
        phone.until(lambda f: any(c.get("session", {}).get("detail", {}).get("image_result", {}).get("request")
                                  == "reject-image" for c in f.get("changes", [])))
        state = snapshot(phone, route)
        row = next(r for r in state["sessions"] if r["id"] == session)
        assert row["detail"]["image_results"] == [{"request": "start", "accepted": True},
                                                   {"request": "reject-image", "accepted": False}], row
        rejected_texts = ["Reject the first text", "Reject the second text"]
        for key, text in enumerate(rejected_texts):
            phone.act(route, f"text-{key}", {"send_text": [session, text]})
        phone.until(lambda f: any(c.get("session", {}).get("detail", {}).get("restored_drafts")
                                  for c in f.get("changes", [])))
        state = snapshot(phone, route)
        row = next(r for r in state["sessions"] if r["id"] == session)
        assert [r["text"] for r in row["detail"]["restored_drafts"]] == rejected_texts, row
        phone.act(route, "again", {"send_text": [session, "Another steer"]})
        phone.until(lambda f: "Still working" in json.dumps(f))
        state = snapshot(phone, route)
        assert state["transcripts"][session]["detail"]["active"] == turn, state
        assert [a["id"] for a in state["asks"]] == [approval["id"]], state
        phone.act(route, "answer", {"answer_ask": [approval["id"], 1]}, approval["token"])
        finished(phone, session)
        state = snapshot(phone, route)
        assert state["transcripts"][session]["detail"]["active"] is None and not state["asks"], state
        row = next(r for r in state["sessions"] if r["id"] == session)
        assert row["detail"]["last_result"]["outcome"] == "completed", row
        assert texts(state["transcripts"][session], "assistant") == ["Working", "Steered", "Still working"]
    frames = [json.loads(line) for line in (root / "agy.jsonl").read_text().splitlines()]
    assert [f["method"] for f in frames if "method" in f] == [
        "initialize", "session/new", *(["session/prompt"] * 6)]
    print("PASS: phone steers the running ACP turn, preserving approvals, image receipts and streamed output")


def signed_out(root, host, helper, agy, log):
    env = setup(root, host, helper)
    if agy is None:
        install_fixture(root, "agy", "antigravity-acp.py")
        (root / "signed-out").touch()
    else:
        assert sys.platform.startswith("linux"), "The isolated real-CLI check uses Linux"
        (root / "bin/agy").symlink_to(agy)
    target_scope = scope(root, "antigravity")
    with session_host(root / "bin/ox-host", root, env, log), closing(Client(env["OX_HOST_SOCKET"])) as target:
        ready(target, target_scope)
        target.act(target_scope, "signed-out", {"send_text": [None, "Unsigned smoke prompt"]})
        error = state = None
        while error is None or state is None:
            frame = target.read()
            if frame.get("id") == "signed-out":
                assert frame["type"] == "error", frame
                error = frame
            if (update := change(frame, "state")) and update["connection"] == "sign_in_required":
                state = update
        assert "agy acp --login" in state["detail"]["notice"], state
        assert snapshot(target, target_scope)["sessions"] == [], "Signed-out launch created a session"
        assert "agy acp --login" in error["message"], error
    print(f"PASS: OX correlates the signed-out {'official CLI' if agy else 'ACP fixture'} launch failure")


def yolo_with_memory(root, host, helper, log):
    env = setup(root, host, helper)
    install_fixture(root, "agy", "antigravity-acp.py")
    frames_path = root / "agy.jsonl"
    (root / "expect-yolo").touch()
    env["OX_MEMORY_PATH"] = str(root / "memory.json")
    for text, sensitivity in ((PINNED_MEMORY, "private"), (LOCAL_MEMORY, "local_only")):
        subprocess.run([helper, "memory", "add", text, "--scope", "global", "--pin",
                        "--sensitivity", sensitivity], env=env, cwd=root / "project",
                       stdout=subprocess.DEVNULL, check=True, timeout=8)

    target_scope = scope(root, "antigravity")
    first = "Start in explicit YOLO"
    with session_host(root / "bin/ox-host", root, env, log), closing(Client(env["OX_HOST_SOCKET"])) as target:
        target.send(type="surface", surface="desktop")
        ready(target, target_scope)
        (Path(env["OX_HOST_STATE_DIR"]) / "host-mode-policy.json").write_text(json.dumps("yolo_asks_every_time"))
        assert "attach_image" in snapshot(target, target_scope)["capabilities"]
        target.act(target_scope, "new-thread", {"send_images": [None, first, [UPLOAD]]})
        review = target.until(ask)
        assert review["thread"] is None and "Open this session in YOLO" in review["title"], review
        assert not frames_path.exists(), "The host started Antigravity before approval"
        target.act(target_scope, "approve-new-thread", {"answer_ask": [review["id"], 0]}, review["token"])
        session = response(target, "new-thread", {"opened"})["thread"]
        state = snapshot(target, target_scope)
        if state["transcripts"][session]["detail"]["active"] is not None:
            finished(target, session)
            state = snapshot(target, target_scope)
        row = next(row for row in state["sessions"] if row["id"] == session)
        assert row["detail"]["access"] == "yolo", row
        assert row["detail"]["memory_attachment"] == {
            "entries": 1,
            "from_parent_host": False,
        }, row
        assert texts(state["transcripts"][session], "user") == [first], state["transcripts"][session]
        assert "attach_image" in row["capabilities"], row
        assert row["detail"]["image_result"] == {"request": "new-thread", "accepted": True}, row
        target.act(target_scope, "follow-up", {"send_images": [session, "", [UPLOAD]]})
        finished(target, session)
        timeline = snapshot(target, target_scope)["transcripts"][session]
        last = [item for item in timeline["items"] if item["role"] == "user"][-1]
        assert last["detail"]["UserMessage"]["content"] == [{"text": None, "path": None}], last

    frames = [json.loads(line) for line in frames_path.read_text().splitlines()]
    methods = [frame["method"] for frame in frames if "method" in frame]
    assert methods == ["initialize", "session/new", "session/prompt", "session/prompt"], methods
    before, after = [frame["params"]["prompt"] for frame in frames if frame.get("method") == "session/prompt"]
    assert [part["type"] for part in before] == ["resource", "text", "image"], before
    assert before[0]["annotations"]["audience"] == ["assistant"], before
    resource = before[0]["resource"]["text"]
    assert "OX Desktop" in resource and PINNED_MEMORY in resource and LOCAL_MEMORY not in resource, resource
    assert all(tool in resource for tool in ("list_ox_hosts", "recall_ox_memory", "save_ox_memory")), resource
    assert before[1:] == [{"type": "text", "text": first}, ACP_IMAGE], before
    assert [part for part in after if part["type"] != "resource"] == [ACP_IMAGE], after
    assert PINNED_MEMORY not in json.dumps(after) and LOCAL_MEMORY not in json.dumps(after), after
    print("PASS: Antigravity receives first-turn memory, mixed text and image input and an image-only follow-up using YOLO")


def document_upload(root, host, helper, log):
    env = setup(root, host, helper)
    install_fixture(root, "agy", "antigravity-acp.py")
    target_scope = scope(root, "antigravity")
    with session_host(root / "bin/ox-host", root, env, log), closing(Client(env["OX_HOST_SOCKET"])) as target:
        ready(target, target_scope)
        assert "attach_file" in snapshot(target, target_scope)["capabilities"]
        upload = {"document": {"name": "Review notes.pdf", "data": base64.b64encode(b"%PDF-1.7\nfixture").decode()}}
        action = {"send_images": [None, "", [upload]]}
        target.act(target_scope, "upload", action)
        session = response(target, "upload", {"opened"})["thread"]
        state = snapshot(target, target_scope)
        if state["transcripts"][session]["detail"]["active"] is not None:
            finished(target, session)
            state = snapshot(target, target_scope)
        assert "Read Review notes.pdf" in texts(state["transcripts"][session], "assistant"), state
        # A retry after a lost reply must match the original bytes, not a new staging path.
        target.act(target_scope, "upload", action)
        assert response(target, "upload", {"opened"})["thread"] == session
        staged = Path(env["OX_HOST_STATE_DIR"]) / "uploads"
        assert len(list(staged.glob("turn-*/*/Review notes.pdf"))) == 1
    print("PASS: the ACP subprocess reads the named phone document from host storage")


def text_only(root, host, helper, log):
    env = setup(root, host, helper)
    install_fixture(root, "agy", "antigravity-acp.py")
    (root / "text-only").touch()
    target_scope = scope(root, "antigravity")
    with session_host(root / "bin/ox-host", root, env, log), closing(Client(env["OX_HOST_SOCKET"])) as target:
        ready(target, target_scope)
        target.act(target_scope, "image", {"send_images": [None, "", [UPLOAD]]})
        error = response(target, "image", {"error"})
        assert "does not accept images" in error["message"], error
        state = snapshot(target, target_scope)
        assert "attach_image" not in state["capabilities"] and state["sessions"] == [], state
    frames = [json.loads(line) for line in (root / "agy.jsonl").read_text().splitlines()]
    assert [frame["method"] for frame in frames] == ["initialize"], frames
    print("PASS: a text-only ACP server reports the attachment error before creating a session")


class EnvProvider(BaseHTTPRequestHandler):
    def do_POST(self):
        assert self.path == "/v1/responses", self.path
        assert self.headers.get("Authorization") == "Bearer fixture-host-only-key"
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert request["model"] == "fixture-model", request
        event = {"type": "response.completed", "response": {"output": [
            {"type": "message", "role": "assistant", "content": [
                {"type": "output_text", "text": "The host API key worked."}]}]}}
        body = f"data: {json.dumps(event)}\n\n".encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


@contextmanager
def env_provider(root, env):
    env["ANTIGRAVITY_FIXTURE_API_KEY"] = "fixture-host-only-key"
    with HTTPServer(("127.0.0.1", 0), EnvProvider) as provider:
        (root / "codex/codeox.toml").write_text(f"""
[providers.fixture]
base_url = "http://127.0.0.1:{provider.server_port}/v1"
wire_api = "responses"
env_key = "ANTIGRAVITY_FIXTURE_API_KEY"
discovery = false
[[providers.fixture.models]]
id = "fixture-model"
""")
        worker = Thread(target=provider.serve_forever)
        worker.start()
        try:
            yield
        finally:
            provider.shutdown()
            worker.join()


def worker_launch(root, host, helper, log):
    env = setup(root, host, helper)
    env["CLAUDE_CONFIG_DIR"] = str(root / "project/native")
    install_claude(root)
    install_fixture(root, "agy", "antigravity-acp.py")
    route = scope(root, "antigravity")
    with env_provider(root, env), session_host(root / "bin/ox-host", root, env, log), \
            closing(Client(env["OX_HOST_SOCKET"])) as target:
        ready(target, route)
        target.act(route, "start-worker", {"send_text": [None, "Start one OX worker"]})
        session = response(target, "start-worker", {"opened"})["thread"]
        target.until(lambda f: any(
            c.get("session", {}).get("id") == session and
            (c["session"]["detail"].get("last_result") or {}).get("turn") == "1"
            for c in f.get("changes", [])))
        state = snapshot(target, route)
        row = next(row for row in state["sessions"] if row["id"] == session)
        assert row["detail"]["worker_notice"]["status"] == "completed", row
        prompts = texts(state["transcripts"][session], "user")
        assert len(prompts) == 2 and prompts[1].startswith(
            f"OX worker #{row['detail']['worker_notice']['job_id']}: completed"), prompts
        assert texts(state["transcripts"][session], "assistant") == [
            "Started the fixture worker.", "Received the fixture worker result."]
    print("PASS: Antigravity uses a host-only API key, starts a worker, and receives its result")


def antigravity_worker_and_system_prompt(root, host, helper, log):
    env = setup(root, host, helper)
    env["CLAUDE_CONFIG_DIR"] = str(root / "project/native")
    env["OX_MEMORY_PATH"] = str(root / "memory.json")
    subprocess.run([helper, "memory", "add", PINNED_MEMORY, "--scope", "global", "--pin",
                    "--sensitivity", "private"], env=env, cwd=root / "project",
                   stdout=subprocess.DEVNULL, check=True, timeout=8)
    install_claude(root)
    install_fixture(root, "agy", "antigravity-acp.py")
    (root / "system-prompt-append").touch()
    (root / "worker-session").touch()
    source_scope = scope(root, "claude")
    target_scope = scope(root, "antigravity")
    with session_host(root / "bin/ox-host", root, env, log), \
            closing(Client(env["OX_HOST_SOCKET"])) as source, \
            closing(Client(env["OX_HOST_SOCKET"])) as target:
        ready(source, source_scope)
        ready(target, target_scope)
        source.act(source_scope, "source", {"send_text": [None, SOURCE_PLAN]})
        source_id = response(source, "source", {"opened"})["thread"]
        finished(source, source_id)

        source.act(source_scope, "agy-worker", {"start_worker": {
            "parent": source_id,
            "runtime": "antigravity",
            "mode": "goal",
            "permission": "read",
            "subscription_model": "fixture-gemini-b-xhigh",
            "task": "Verify the repository state",
        }})
        started = response(source, "agy-worker", {"worker_reply"})
        assert not started.get("error"), started
        worker_session = started["result"]["session"]
        assert worker_session == "antigravity:fixture-antigravity-worker", started
        finished(target, worker_session)
        state = snapshot(target, target_scope)
        row = next(r for r in state["sessions"] if r["id"] == worker_session)
        assert row["detail"]["worker_model"]["pinned_model"] == "fixture-gemini-b-xhigh", row
        assert row["detail"]["worker_model"]["actual_model"] == "fixture-gemini-b-xhigh", row
        assert row["detail"]["worker_model"]["model_state"] == "confirmed", row
        assert row["detail"]["memory_attachment"] == {"entries": 1, "from_parent_host": False}, row
        assert "Antigravity goal worker finished." in texts(state["transcripts"][worker_session], "assistant")
        # Changing the idle worker's model without running another turn must not overwrite its answering model.
        target.act(target_scope, "idle-model-switch", {"model_options": [worker_session, {"model": "fixture-gemini-a"}]})
        target.until(lambda f: (t := timeline_detail(f, worker_session)) and t["model"] == "fixture-gemini-a")
        after_switch = snapshot(target, target_scope)
        switched_row = next(r for r in after_switch["sessions"] if r["id"] == worker_session)
        assert switched_row["detail"]["worker_model"]["actual_model"] == "fixture-gemini-b-xhigh", switched_row
        assert switched_row["detail"]["worker_model"]["model_state"] == "confirmed", switched_row

    frames = [json.loads(line) for line in (root / "agy.jsonl").read_text().splitlines()]
    new_req = next(f for f in frames if f.get("method") == "session/new")
    appended = new_req["params"]["_meta"]["antigravity"]["systemPrompt"]["append"]
    assert PINNED_MEMORY in appended and "recall_ox_memory" in appended, appended
    prompt_req = next(f for f in frames if f.get("method") == "session/prompt")
    assert all(PINNED_MEMORY not in json.dumps(part) for part in prompt_req["params"]["prompt"]), prompt_req
    print("PASS: Antigravity runs a pinned-model goal worker and delivers OX memory via systemPrompt.append")


def routine_claude_failover_to_antigravity_backup(root, host, helper, log):
    env = setup(root, host, helper)
    claude_log = root / "claude-frames.jsonl"
    claude = root / "bin/claude"
    claude.write_text(f"""#!{sys.executable}
import json, sys
from pathlib import Path

if "auth" in sys.argv[1:]:
    print(json.dumps({{"loggedIn": True, "apiProvider": "firstParty", "authMethod": "claude.ai"}}), flush=True)
    raise SystemExit(0)

log = Path({str(claude_log)!r})
for line in sys.stdin:
    with log.open("a") as out:
        out.write(line)
    frame = json.loads(line)
    if frame.get("type") == "control_request" and frame["request"].get("subtype") == "initialize":
        print(json.dumps({{
            "type": "control_response",
            "response": {{
                "subtype": "success",
                "request_id": frame["request_id"],
                "response": {{
                    "claude_code_version": "2.1.330",
                    "account": {{"apiProvider": "firstParty"}},
                    "commands": [],
                    "models": [],
                }},
            }},
        }}), flush=True)
        continue
    if frame.get("type") == "user":
        raise AssertionError(f"Primary Claude received a prompt after inconclusive startup: {{frame!r}}")
""")
    claude.chmod(0o700)
    install_fixture(root, "agy", "antigravity-acp.py")
    env["CLAUDE_CONFIG_DIR"] = str(root / "project/native")

    def routine_rpc(client, op, **fields):
        key = f"routine-{op}-{fields.get('routine', 'new')}"
        client.send(type="routine", id=key, request={"op": op, **fields})
        return client.until(lambda f: f["type"] == "routines" and f["id"] == key)["response"]

    with session_host(root / "bin/ox-host", root, env, log), closing(Client(env["OX_HOST_SOCKET"])) as owner:
        definition = routine_rpc(owner, "save", definition={
            "folder": str(root / "project"),
            "title": "Claude primary to Antigravity backup",
            "instructions": "Routine backup failover fixture",
            "primary": {"route": {"runtime": "claude", "billing": "subscription"}, "access": "plan"},
            "backup": {
                "route": {"runtime": "antigravity", "billing": "subscription"},
                "access": "accept_edits",
                "model": "fixture-gemini-b-xhigh",
            },
        })["definitions"][0]
        routine_rpc(owner, "run", routine=definition["id"])
        run_record = None
        for _ in range(300):
            runs = routine_rpc(owner, "get", routine=definition["id"])["runs"]
            assert not [r for r in runs if r["status"] in {"failed", "interrupted"}], runs
            completed = [r for r in runs if r["status"] == "completed"]
            if completed:
                run_record = completed[0]
                break
            import time
            time.sleep(0.1)
        assert run_record is not None, "Routine did not complete on Antigravity backup"
        assert len(run_record["attempts"]) == 2, run_record
        primary, backup = run_record["attempts"]
        assert primary["route"]["route"] == {"runtime": "claude", "billing": "subscription"}, primary
        assert "Claude Code could not verify the subscription" in (backup["reason"] or ""), backup
        assert backup["route"]["route"] == {"runtime": "antigravity", "billing": "subscription"}, backup
        assert backup["route"]["model"] == "fixture-gemini-b-xhigh", backup
        assert backup["actual_model"] == "fixture-gemini-b-xhigh", backup
        assert run_record["output"] == "Antigravity backup routine finished.", run_record

    claude_frames = [json.loads(line) for line in claude_log.read_text().splitlines()] if claude_log.exists() else []
    assert not [f for f in claude_frames if f.get("type") == "user"], claude_frames
    agy_frames = [json.loads(line) for line in (root / "agy.jsonl").read_text().splitlines()]
    prompts = [f for f in agy_frames if f.get("method") == "session/prompt"]
    assert len(prompts) == 1, prompts
    assert any(
        f.get("method") == "session/set_config_option"
        and f["params"].get("configId") == "model"
        and f["params"].get("value") == "fixture-gemini-b-xhigh"
        for f in agy_frames
    ), agy_frames
    print("PASS: inconclusive Claude startup fails over before sending to the pinned Antigravity backup")


def tail_pagination_and_resume(root, host, helper, log):
    env = setup(root, host, helper)
    app_data = root / "antigravity-data"
    env["ANTIGRAVITY_APP_DATA_DIR"] = str(app_data)
    install_fixture(root, "agy", "antigravity-acp.py")
    route = scope(root, "antigravity")
    frames_path = root / "agy.jsonl"
    with session_host(root / "bin/ox-host", root, env, log), closing(Client(env["OX_HOST_SOCKET"])) as phone:
        ready(phone, route)
        phone.act(route, "start", {"send_text": [None, "Start permission mode test"]})
        session = response(phone, "start", {"opened"})["thread"]
        finished(phone, session)
        phone.act(route, "end", {"end_session": session})
        response(phone, "end", {"ack"})

        native = session.removeprefix("antigravity:")
        log_path = app_data / "brain" / native / ".system_generated" / "logs" / "transcript.jsonl"
        log_path.parent.mkdir(parents=True, exist_ok=True)
        padding = "p" * (180 * 1024)
        records = []
        for turn in range(4):
            base = turn * 2
            records.append({
                "step_index": base,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "status": "DONE",
                "content": f"<USER_REQUEST>\nTurn {turn} question\n</USER_REQUEST>",
            })
            records.append({
                "step_index": base + 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": f"Turn {turn} answer {padding}",
            })
        log_path.write_text("\n".join(json.dumps(r) for r in records) + "\n")

        frames_path.write_text("")
        phone.act(route, "reopen", {"select_thread": session})
        response(phone, "reopen", {"ack"})
        phone.until(lambda f: (t := timeline_detail(f, session)) and t.get("ready") and not t.get("loading"))
        state = snapshot(phone, route)
        timeline = state["transcripts"][session]
        assert timeline["detail"]["older"] is True, timeline["detail"]
        assert timeline["hidden"] > 0
        initial_users = texts(timeline, "user")
        assert "Turn 3 question" in initial_users and "Turn 0 question" not in initial_users, initial_users

        # Retain the items across pages, as a replica does. It reads items
        # already on the host before asking Antigravity to read older records.
        saw_earlier = False
        for step in range(len(records)):
            hidden = timeline.get("hidden", 0)
            key = f"older-{step}"
            if hidden:
                first = timeline["items"][0]
                action = {"read_items": [session, [first["turn"], first["id"]]]}
                update_kind = "older"
            elif timeline["detail"]["older"]:
                action = {"load_older": session}
                update_kind = "earlier"
            else:
                break
            phone.act(route, key, action)
            # A host page is sent before the acknowledgement. A journal read
            # completes asynchronously after the acknowledgement.
            if update_kind == "earlier":
                response(phone, key, {"ack"})
            delta = phone.until(lambda f: any(
                c.get("kind") == update_kind and c.get("thread") == session
                for c in f.get("changes", [])
            ))
            assert not any(c.get("kind") == "transcript" for c in delta.get("changes", [])), delta
            update = change(delta, update_kind)
            for item in update["items"]:
                restore(item)
            timeline["items"][:0] = update["items"]
            if update_kind == "older":
                timeline["hidden"] = update.get("hidden", 0)
                assert timeline["hidden"] + len(update["items"]) == hidden, update
                response(phone, key, {"ack"})
            else:
                detail = timeline_detail(delta, session)
                if detail is not None:
                    timeline["detail"] = detail
                saw_earlier = True
        assert saw_earlier
        assert timeline.get("hidden", 0) == 0
        assert timeline["detail"]["older"] is False, timeline["detail"]
        assert texts(timeline, "user") == [f"Turn {i} question" for i in range(4)], texts(timeline, "user")
        assert texts(timeline, "assistant") == [f"Turn {i} answer {padding}" for i in range(4)]

        # Live follow-up prompt still works cleanly after session/resume.
        phone.act(route, "follow-up", {"send_text": [session, "Start with system prompt"]})
        response(phone, "follow-up", {"ack"})
        finished(phone, session)
        after = snapshot(phone, route)["transcripts"][session]
        assert texts(after, "user")[-1] == "Start with system prompt", texts(after, "user")
        assert texts(after, "assistant")[-1] == "YOLO fixture response", texts(after, "assistant")

    reopen_frames = [json.loads(line) for line in frames_path.read_text().splitlines() if line.strip()]
    reopen_methods = [frame["method"] for frame in reopen_frames if "method" in frame]
    assert "session/resume" in reopen_methods and "session/load" not in reopen_methods, reopen_methods
    print("PASS: Antigravity reopens tail-first via transcript.jsonl + session/resume and pages older turns with Change::Earlier")


def check(test, *paths):
    with tempfile.TemporaryDirectory(prefix="ox-host-agy-", dir="/tmp") as tmp:
        root = Path(tmp).resolve()
        with (root / "host.log").open("w+") as log:
            try:
                test(root, *paths, log)
            except Exception:
                log.seek(0)
                print(log.read(), file=sys.stderr, end="")
                for name in ("agy-errors", "agy.jsonl"):
                    output = root / name
                    if output.is_file():
                        print(output.read_text(), file=sys.stderr, end="")
                raise


if __name__ == "__main__":
    if len(sys.argv) not in (3, 4):
        raise SystemExit("Usage: host_antigravity_session.py OX_HOST OX [LINUX_AGY]")
    paths = [Path(value).resolve(strict=True) for value in sys.argv[1:]]
    check(run, *paths[:2])
    check(tail_pagination_and_resume, *paths[:2])
    check(worker_launch, *paths[:2])
    check(antigravity_worker_and_system_prompt, *paths[:2])
    check(routine_claude_failover_to_antigravity_backup, *paths[:2])
    check(steer, *paths[:2])
    check(switch_yolo, *paths[:2])
    check(yolo_with_memory, *paths[:2])
    check(text_only, *paths[:2])
    check(document_upload, *paths[:2])
    check(signed_out, *paths[:2], None)
    if len(paths) == 3:
        check(signed_out, *paths)
