"""Correct words in the prompts of stock Claude Code, Codex and OpenCode.

Usage: stock_terminal_replace.py DRIVER [--claude BIN] [--codex BIN] [--opencode BIN]

DRIVER is the `terminal_drive` example of ox-pty. It runs the client in OX's own
terminal and sends what a paired phone sends. A loopback server plays the model
and records each prompt, so a draft is compared with what the client submitted.
Homes are temporary, credentials are dummies, and no client reaches the network.

OX corrects words only for the runtimes in `correctable`
(ox-host-web/src/operator.rs). Each of them has to pass this file.
"""
import argparse
import json
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MARKER = {"claude": "❯", "codex": "›", "opencode": "┃"}
MENU = {"claude": "Do you want to proceed?", "codex": "Yes, proceed", "opencode": "Allow once"}
TOUCHED = "made-by-the-fixture"
KEYS = {"Left": "\x1b[D", "Ctrl-W": "\x17", "Ctrl-A": "\x01", "Tab": "\t", "Up": "\x1b[A"}


# The model.

class Model(BaseHTTPRequestHandler):
    """Anthropic Messages, OpenAI Responses and Chat Completions."""
    prompts = []  # every text a client sent as the last user message
    results = 0  # how often a client returned a tool result
    writing = 0  # slow replies under way
    lock = threading.Lock()

    def log_message(self, *_):
        pass

    def do_HEAD(self):
        self.reply({})

    def do_GET(self):
        self.reply({"object": "list", "data": [{"id": "demo", "object": "model"}]})

    def reply(self, value):
        body = json.dumps(value).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def event(self, value):
        name = f"event: {value['type']}\n" if "type" in value else ""
        self.wfile.write(f"{name}data: {json.dumps(value)}\n\n".encode())
        self.wfile.flush()

    def do_POST(self):
        query = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
        if self.path.split("?")[0].endswith("/count_tokens"):
            return self.reply({"input_tokens": 5})
        messages = query.get("messages") or query.get("input") or []
        if isinstance(messages, str):
            messages = [{"role": "user", "content": messages}]
        texts = []
        for message in messages:
            if message.get("role") == "user":
                content = message["content"]
                texts = [content] if isinstance(content, str) else [
                    part.get("text", "") for part in content]
        Model.prompts.append(texts)
        last = json.dumps(messages[-1:])
        returned = any(kind in last for kind in ("tool_result", "_call_output", '"role": "tool"'))
        Model.results += returned
        tools = [tool.get("name") or tool.get("function", {}).get("name")
                 for tool in query.get("tools") or []]
        tool = next((name for name in ("Bash", "bash", "shell", "exec_command", "shell_command")
                     if name in tools), None)
        call = None
        if tool and not returned and any("RUNTOOL" in text for text in texts):
            time.sleep(1.5)  # long enough to write a draft before the menu opens
            command = f"touch {TOUCHED}"
            if self.path.endswith("/responses"):
                call = {"cmd" if tool == "exec_command" else "command":
                        ["touch", TOUCHED] if tool == "shell" else command,
                        "sandbox_permissions": "require_escalated", "justification": "Fixture"}
            else:
                call = {"command": command, "description": "Fixture command"}
        if not query.get("stream"):
            return self.reply({"id": "msg", "type": "message", "role": "assistant", "model": "demo",
                               "content": [{"type": "text", "text": "{}"}], "stop_reason": "end_turn",
                               "usage": {"input_tokens": 5, "output_tokens": 1}})
        slow = any("SLOWREPLY" in text for text in texts)
        words = ["fix teh "] * 100 if slow else ["done"]
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        # A client may ask for a title meanwhile: only the slow replies count.
        with Model.lock:
            Model.writing += slow
        try:
            for part in self.parts(call and (tool, json.dumps(call)), words):
                self.event(part)
                if slow:
                    time.sleep(0.06)
            if self.path.endswith("/chat/completions"):
                self.wfile.write(b"data: [DONE]\n\n")
        except OSError:
            pass  # the client was closed while the model wrote
        finally:
            with Model.lock:
                Model.writing -= slow

    def parts(self, call, words):
        if self.path.split("?")[0].endswith("/messages"):
            yield {"type": "message_start", "message": {
                "id": "msg", "type": "message", "role": "assistant", "model": "demo", "content": [],
                "stop_reason": None, "stop_sequence": None,
                "usage": {"input_tokens": 5, "output_tokens": 1}}}
            block = ({"type": "tool_use", "id": f"toolu_{len(Model.prompts)}", "name": call[0], "input": {}}
                     if call else {"type": "text", "text": ""})
            yield {"type": "content_block_start", "index": 0, "content_block": block}
            for delta in ([{"type": "input_json_delta", "partial_json": call[1]}] if call else
                          [{"type": "text_delta", "text": word} for word in words]):
                yield {"type": "content_block_delta", "index": 0, "delta": delta}
            yield {"type": "content_block_stop", "index": 0}
            yield {"type": "message_delta", "usage": {"output_tokens": 3}, "delta": {
                "stop_reason": "tool_use" if call else "end_turn", "stop_sequence": None}}
            yield {"type": "message_stop"}
        elif self.path.endswith("/responses"):
            number = len(Model.prompts)
            yield {"type": "response.created", "response": {"id": f"resp_{number}"}}
            item = {"id": f"item_{number}", "type": "message", "role": "assistant", "content": []}
            if call:
                item = {"id": f"item_{number}", "type": "function_call", "name": call[0],
                        "arguments": call[1], "call_id": f"call_{number}"}
            else:
                yield {"type": "response.output_item.added", "output_index": 0,
                       "item": {**item, "status": "in_progress"}}
                for word in words:
                    yield {"type": "response.output_text.delta", "item_id": item["id"],
                           "output_index": 0, "content_index": 0, "delta": word}
                item["content"] = [{"type": "output_text", "text": "".join(words), "annotations": []}]
            item["status"] = "completed"
            yield {"type": "response.output_item.done", "output_index": 0, "item": item}
            yield {"type": "response.completed", "response": {
                "id": f"resp_{number}", "object": "response", "model": "demo", "status": "completed",
                "output": [item], "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}
        else:
            deltas = [({"content": word}, None) for word in words] + [({}, "stop")]
            if call:
                deltas = [({"tool_calls": [{"index": 0, "id": f"call_{len(Model.prompts)}",
                                            "type": "function",
                                            "function": {"name": call[0], "arguments": call[1]}}]},
                           None), ({}, "tool_calls")]
            for delta, reason in deltas:
                yield {"id": "chat", "object": "chat.completion.chunk", "created": 1, "model": "demo",
                       "choices": [{"index": 0, "delta": {"role": "assistant", **delta},
                                    "finish_reason": reason}],
                       "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}}


# The clients.

def launch(name, binary, root, port):
    """The client's command and directory, with a home of its own."""
    home, project = root / "home", root / "project"
    (project / "src").mkdir(parents=True)
    (project / "teh-notes.md").write_text("notes")
    environment = {
        "HOME": str(home), "PATH": "/usr/local/bin:/usr/bin:/bin", "TERM": "xterm-256color",
        "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8",
        "COLORTERM": "truecolor", "SHELL": "/bin/sh", "NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1",
        # A request to anything but the loopback model fails at once.
        "HTTPS_PROXY": "http://127.0.0.1:1", "HTTP_PROXY": "http://127.0.0.1:1",
    }
    for variable, directory in {"XDG_CONFIG_HOME": ".config", "XDG_DATA_HOME": ".local/share",
                                "XDG_CACHE_HOME": ".cache", "XDG_STATE_HOME": ".local/state"}.items():
        environment[variable] = str(home / directory)
        (home / directory).mkdir(parents=True)
    if name == "claude":
        profile = home / ".claude"
        profile.mkdir()
        environment |= {
            "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{port}", "ANTHROPIC_AUTH_TOKEN": "fixture-only",
            "CLAUDE_CONFIG_DIR": str(profile), "DISABLE_AUTOUPDATER": "1",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        (profile / ".claude.json").write_text(json.dumps({
            "hasCompletedOnboarding": True, "theme": "dark", "lastOnboardingVersion": "99.0.0",
            "projects": {str(project): {"hasTrustDialogAccepted": True,
                                        "hasCompletedProjectOnboarding": True}}}))
        (profile / "settings.json").write_text(json.dumps({
            "theme": "dark", "permissions": {"defaultMode": "default"}}))
    elif name == "codex":
        profile = home / ".codex"
        profile.mkdir()
        environment |= {"CODEX_HOME": str(profile), "FIXTURE_KEY": "fixture-only"}
        (profile / "config.toml").write_text(f'''model = "demo"
model_provider = "fixture"
check_for_update_on_startup = false
approval_policy = "on-request"
sandbox_mode = "workspace-write"
[tui]
show_tooltips = false
[analytics]
enabled = false
[model_providers.fixture]
name = "Fixture"
base_url = "http://127.0.0.1:{port}/v1"
env_key = "FIXTURE_KEY"
wire_api = "responses"
[projects."{project}"]
trust_level = "trusted"
''')
    else:
        environment |= {"OPENCODE_DISABLE_AUTOUPDATE": "1", "OPENCODE_DISABLE_MODELS_FETCH": "1"}
        (project / "opencode.json").write_text(json.dumps({
            "$schema": "https://opencode.ai/config.json", "model": "fixture/demo",
            "permission": {"bash": "ask", "shell": "ask"},
            "provider": {"fixture": {
                "npm": "@ai-sdk/openai-compatible", "name": "Fixture",
                "options": {"baseURL": f"http://127.0.0.1:{port}/v1", "apiKey": "fixture-only"},
                "models": {"demo": {"name": "Demo", "limit": {"context": 100000, "output": 4000}}}}}}))
    # OX's terminal passes on no credentials, so the client gets its own here.
    command = ["/usr/bin/env", "-i", *(f"{name}={value}" for name, value in environment.items())]
    return [*command, str(binary)], project


class Screen:
    def __init__(self, answer):
        y, x, paste, ended, rows = answer.split(" ", 4)
        self.cursor = (int(y), int(x))
        self.paste, self.ended = paste == "true", ended == "true"
        self.rows = [[bytes.fromhex(cell).decode() or " " for cell in row.split(",")]
                     for row in rows.split(";")]

    def __str__(self):
        return "\n".join("".join(row).rstrip() for row in self.rows)


class Client:
    number = 0  # of prompts, over all clients, because the model remembers them all
    asked = applied = 0  # corrections that a fast enough client gets

    def __init__(self, name, binary, driver, port, size=(30, 80)):
        self.name = name
        self.late = set()  # refusals that slowness explains until the next Return
        self.root = Path(tempfile.mkdtemp(prefix=f"ox-replace-{name}-"))
        command, self.project = launch(name, binary, self.root, port)
        self.process = subprocess.Popen(
            [str(driver), name, *map(str, size), *command], cwd=self.project,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, start_new_session=True)
        try:
            self.start_up()
        except BaseException:
            self.close()
            raise

    def start_up(self):
        # OpenCode shows a prompt for its own model until it has read the config.
        self.expect(lambda screen: screen.paste and self.marked(screen)
                    and (self.name != "opencode" or "Demo" in str(screen)), 60, "the prompt")
        self.settle(1.0)
        # A prompt sent while the client still starts can be lost, so ask again.
        # Codex took over 18 s to start on a machine with twice as much to run
        # as it has processors.
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            if "auto mode as my" in str(self.screen()):
                self.key("\x1b")
                self.settle()
            if self.submit("warm up", required=False):
                break
            self.clear()
        else:
            self.fail("the first prompt was never sent")
        self.finish()

    def close(self):
        self.process.kill()
        self.process.wait()
        # OpenCode leaves a server behind. It is the one with this home.
        self.signal(signal.SIGKILL, self.processes())
        shutil.rmtree(self.root, ignore_errors=True)

    def processes(self):
        """Every process with this home: the client and what it started."""
        home, found = f"HOME={self.root / 'home'}".encode(), []
        for process in Path("/proc").glob("[0-9]*"):
            try:
                if home in (process / "environ").read_bytes().split(b"\0"):
                    found.append(int(process.name))
            except OSError:
                pass  # it ended, or belongs to another user
        return found

    def signal(self, number, processes):
        for process in processes:
            try:
                os.kill(process, number)
            except OSError:
                pass  # it ended

    def fail(self, reason):
        screen = self.screen()
        raise AssertionError(f"{self.name}: {reason}\ncursor {screen.cursor}\n{screen}")

    def ask(self, *words):
        self.process.stdin.write(" ".join(words) + "\n")
        self.process.stdin.flush()
        # The driver itself is never allowed to hang the fixture.
        if not select.select([self.process.stdout], [], [], 20)[0]:
            raise AssertionError(f"{self.name}: the driver did not answer {words[0]}")
        return self.process.stdout.readline().rstrip("\n")

    # What a phone sends.

    def key(self, keys):
        assert self.ask("typed", keys.encode().hex()) == "true"

    def type(self, text, gap=0.012):
        for character in text:
            self.key(character)
            time.sleep(gap)

    def paste(self, text):
        assert self.ask("paste", text.encode().hex()) == "true"

    def begin_replace(self, old, new, suffix=" "):
        assert self.ask("replace", *(text.encode().hex() for text in (old, new, suffix))) == "true"

    def outcome(self):
        outcome, took = self.ask("outcome").split()
        self.took = int(took) / 1000
        return outcome

    def replace(self, old, new, suffix=" "):
        self.begin_replace(old, new, suffix)
        return self.outcome()

    def put(self, text):
        """A swiped word. The phone sends keys to OpenCode. See terminal_commit.rs."""
        (self.key if self.name == "opencode" else self.paste)(text)

    def corrected(self, text, old, new, suffix=" "):
        """The draft after a correction that nothing but slowness may refuse."""
        if not text.endswith(old):
            self.fail(f"{text!r} does not end with {old!r}")
        outcome = self.outcome()
        Client.asked += 1
        if outcome in ("applied", "unconfirmed"):
            Client.applied += outcome == "applied"
            self.late |= {"record"} if outcome == "unconfirmed" else set()
            return text[:len(text) - len(old)] + new + suffix
        # The client showed the word too late, so the text stays as it was typed.
        if outcome != "timeout" and outcome not in self.late:
            self.fail(f"{old!r} in {text!r}: {outcome}")
        self.late |= {"paused"} if outcome == "timeout" else set()
        return text + suffix

    def correct(self, text, old, new, suffix=" "):
        self.begin_replace(old, new, suffix)
        return self.corrected(text, old, new, suffix)

    # What the screen shows.

    def screen(self):
        return Screen(self.ask("screen"))

    def expect(self, condition, seconds, what):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            screen = self.screen()
            if condition(screen):
                return screen
            time.sleep(0.02)
        self.fail(f"waited {seconds} s for {what}")

    def settle(self, quiet=0.35, limit=6):
        """Wait until the screen stops changing."""
        deadline, since, last = time.monotonic() + limit, time.monotonic(), None
        while time.monotonic() < deadline and time.monotonic() - since < quiet:
            screen = str(self.screen())
            if screen != last:
                last, since = screen, time.monotonic()
            time.sleep(0.03)
        return last

    def marked(self, screen):
        return any("".join(row).lstrip().startswith(MARKER[self.name]) for row in screen.rows)

    def draft(self):
        """The text of the prompt with the cursor, without its marker."""
        screen = self.screen()
        rows, (y, _) = ["".join(row).replace("\xa0", " ").rstrip() for row in screen.rows], screen.cursor
        if self.name == "opencode":
            rows = [row.strip().removeprefix("┃") if row.strip().startswith("┃") else None for row in rows]
            top = y
            while top and rows[top - 1] and rows[top - 1].strip():
                top -= 1
        else:
            top = y
            while top and not rows[top].startswith((MARKER[self.name], "!")):
                top -= 1
        end = top
        while end < len(rows) and rows[end] and rows[end].strip():
            end += 1
            if end < len(rows) and rows[end].startswith("─"):
                break
        return " ".join(" ".join(filter(None, rows[top:end])).split())

    # Whole prompts.

    def clear(self):
        for _ in range(4):
            self.key("\x05")
            self.key("\x15")
            time.sleep(0.04)
        self.settle(0.15)

    def start(self):
        """A word that is in no other prompt. Drafts begin with it."""
        self.late = set()
        Client.number += 1
        return f"k{Client.number}z"

    def sent(self, key):
        """The prompts with this word, as the model received them."""
        return [text for texts in Model.prompts for text in texts if text.startswith(key + " ")]

    def enter(self, key, required=True):
        """Press Return and give back what the client submitted."""
        # Codex takes a Return right behind other keys for a pasted line break.
        time.sleep(0.3)
        self.key("\r")
        deadline = time.monotonic() + (15 if required else 3)
        while time.monotonic() < deadline:
            if sent := self.sent(key):
                return sent[-1].rstrip()
            time.sleep(0.02)
        if required:
            self.fail(f"the prompt {key} was not submitted")

    def submit(self, text, required=True):
        key = self.start()
        self.type(f"{key} {text}", 0.03)
        return self.enter(key, required)

    def finish(self):
        """Wait until the turn is over and the prompt is empty again."""
        busy = ("esc to interrupt", "esc interrupt", "esc again")
        self.expect(lambda screen: not any(word in str(screen) for word in busy), 30, "the turn to end")
        self.settle(0.2)

    def check(self, key, expected):
        """Submit the draft and compare it to the character."""
        got = self.enter(key)
        if got != f"{key} {expected}".rstrip():
            self.fail(f"submitted {got!r} instead of {expected!r}")
        self.finish()


# The cases.

def positions(client, columns):
    """Fix, undo and fix one word late, with the word at 24 places in the line."""
    applied, held = Client.applied, []
    for column in range(columns - 22, columns + 2):
        key = client.start()
        text = (key + " word" * columns)[:column - 1] + " "
        client.put(text)
        # Nobody types this many keys at once, and a client that shows a paste
        # too late leaves the host without a record of it.
        began = time.monotonic()
        client.expect(lambda _: client.draft().endswith(text.strip()), 15, "the words")
        if time.monotonic() - began > 0.2 and client.name != "opencode":
            client.late.add("record")
        # The new word may have been refused, so undo and fix what is there.
        for typed, old, new, suffix in (("teh", "teh", "the", " "), ("", "the ", "teh ", ""),
                                        ("bu", "teh bu", "the bu", "")):
            client.type(typed)
            text += typed
            if text.endswith(old):
                text = client.correct(text, old, new, suffix)
                held.append(client.took)
        client.type("t")
        client.check(key, (text + "t")[len(key) + 1:])
    return f"{Client.applied - applied} of 72 applied, at most {max(held):.0f} ms"


def before_the_request(client):
    """A key that moves the cursor, also when the word is typed again after it."""
    for name, code in KEYS.items():
        for again in ("", "teh"):
            drafts = []
            for ask in (False, False, True):
                # The same input with a plain space shows what a refusal leaves.
                # Twice, because Claude Code answers the first Up differently.
                client.clear()
                client.type("please fix teh")
                client.settle(0.15)
                client.key(code)
                client.key(again) if again else None
                if ask:
                    outcome = client.replace("teh", "the")
                    if outcome != "record":
                        client.fail(f"{name} {again!r}: {outcome}")
                else:
                    client.key(" ")
                client.settle(0.6)
                if ask:
                    client.expect(lambda _: client.draft() in drafts, 5,
                                  f"one of {drafts} after {name} {again!r}")
                drafts.append(client.draft())
                client.finish()
    client.clear()
    client.submit("next")
    client.finish()


def in_flight(client):
    """Keys the client has not read yet, sent together with the request."""
    old, new, before = "teh", "the", "fix teh"
    for typed in ("fix teg\x7fh", "fix tehx\x7f", "fix teh teh\x7f\x7f\x7f\x7f"):
        key = client.start()
        client.type(f"{key} {typed}", 0)
        client.check(key, client.correct(before, old, new))


def after_the_request(client):
    """Input sent in the same instant stays behind the new word."""
    for _ in range(3):
        key = client.start()
        client.type(f"{key} fix teh")
        client.begin_replace("teh", "the")
        client.key("X")
        client.paste("more ")
        client.key("Y")
        time.sleep(0.3)  # see `enter`
        client.key("\r")
        expected = client.corrected(f"{key} fix teh", "teh", "the") + "Xmore Y"
        # The Return is already sent, so this one must not submit again.
        client.expect(lambda _: client.sent(key), 15, "the prompt")
        if client.sent(key)[-1].rstrip() != expected:
            client.fail(f"submitted {client.sent(key)[-1]!r}")
        client.finish()


def stalled(client):
    """A client that stops reading for longer than the host waits."""
    # Whether the client stops before it shows the new word is up to timing.
    outcomes = []
    while outcomes.count("unconfirmed") < 4 and len(outcomes) < 30:
        gap = (0, 0.001, 0.002, 0.003, 0.005)[len(outcomes) % 5]
        key = client.start()
        client.type(f"{key} fix teh")
        client.settle(0.1)
        processes = client.processes()
        client.begin_replace("teh", "the")
        time.sleep(gap)
        client.signal(signal.SIGSTOP, processes)
        client.type("now")
        time.sleep(0.6)
        client.signal(signal.SIGCONT, processes)
        outcome = client.outcome()
        if outcome not in ("applied", "unconfirmed", "timeout"):
            client.fail(outcome)
        word = "teh" if outcome == "timeout" else "the"
        client.check(key, f"fix {word} now")
        outcomes.append(outcome)
    if outcomes.count("unconfirmed") < 4:
        client.fail("the client never stopped between the correction and its display")
    return f"{outcomes.count('unconfirmed')} of {len(outcomes)} unconfirmed"


def first_word(client):
    """The first word of a prompt, also right behind the Return before it."""
    key = client.start()
    client.type(f"{key} hello", 0.03)
    time.sleep(0.3)  # see `enter`
    client.key("\r")
    if client.name == "opencode":
        # It drops keys typed while it submits, also without any correction:
        # 12 of 12 words lost letters right after Return, none after a pause.
        client.expect(lambda _: client.sent(key), 15, "the prompt")
        client.finish()
    client.type("teh")
    outcome = client.replace("teh", "the")
    client.expect(lambda _: client.sent(key), 15, "the prompt")
    client.finish()
    expected = "the" if outcome in ("applied", "unconfirmed") else "teh"
    client.settle()
    if client.draft().removeprefix(MARKER[client.name]).strip() != expected:
        client.fail(f"{outcome}, but the draft is {client.draft()!r}")
    client.clear()
    client.submit("next")
    client.finish()
    return outcome


def commands(client):
    """Slash commands, files and shell commands are never touched."""
    for draft, old, reason in (("/hlep", "hlep", "command"), ("/model teh", "teh", "command"),
                               ("look @teh", "teh", "record"), ("!gti", "gti", "command"),
                               ("!echo teh", "teh", "command"), ("look src.teh", "teh", "record"),
                               ("look t3h", "t3h", "word")):
        drafts = []
        for ask in (False, True):
            client.type(draft, 0.03)
            client.expect(lambda _: old in client.draft(), 15, f"{draft} in the prompt")
            client.settle()
            if ask:
                if (outcome := client.replace(old, "the")) != reason:
                    client.fail(f"{draft}: {outcome}")
            else:
                client.key(" ")
            client.settle()
            drafts.append(client.settle())
            client.clear()
            client.key("\x7f")  # leaves the shell mode
            client.settle(0.15)
            client.submit("next")
            client.finish()
        def prompt(screen):
            # The transcript above moves between the two runs.
            return [row for row in screen.splitlines() if old in row or "the" in row.split()]
        if prompt(drafts[0])[-1:] != prompt(drafts[1])[-1:]:
            client.fail(f"{draft}: {prompt(drafts[1])} instead of {prompt(drafts[0])}")


def permission_menu(client, draft=""):
    """Neither a correction nor a swiped word answers a permission menu."""
    results, key = Model.results, client.start()
    client.type(f"{key} RUNTOOL", 0.03)
    client.enter(key)
    if draft:
        time.sleep(0.4)
        client.type(draft)
    client.expect(lambda screen: MENU[client.name] in str(screen), 20, "the permission menu")
    client.settle(0.3, 2)
    outcome = client.replace("teh", "the")
    if outcome == "applied" and not draft:
        client.fail("a correction was applied without a draft")
    client.settle(0.3, 2)
    client.put("yes ")
    client.settle(0.5, 2)
    if MENU[client.name] not in str(client.screen()):
        client.fail(f"the menu closed, {outcome}")
    if (client.project / TOUCHED).exists() or Model.results != results:
        client.fail(f"the command was answered, {outcome}")
    return outcome


def permission_menu_over_a_draft(client):
    return permission_menu(client, "fix teh")


def key_for_a_menu(client):
    """A key that answers a menu is in the host's record but not in the prompt."""
    first = client.start()
    client.type(f"{first} RUNTOOL", 0.03)
    client.enter(first)
    time.sleep(0.4)
    key = client.start()
    client.type(f"{key} fix teh ")
    client.expect(lambda screen: MENU[client.name] in str(screen), 20, "the permission menu")
    client.settle(0.3, 2)
    client.key("y")
    client.expect(lambda screen: MENU[client.name] not in str(screen), 10, "the menu to close")
    client.finish()
    client.type("internationalization")
    # A Backspace for the answer too would remove the blank before the word.
    outcome = client.replace("teh yinternationalization", "the yinternationalization")
    if outcome != "timeout":
        client.fail(outcome)
    client.check(key, "fix teh internationalization")


def pause(client):
    """A prompt too long to read times out once, then waits for Return."""
    key = client.start()
    before = f"{key} " + "word " * 100
    for start in range(0, len(before), 100):
        client.put(before[start:start + 100])
    client.type("fix teh")
    first, second = client.replace("teh", "the"), None
    took = client.took
    client.type("teh")
    second = client.replace("teh", "the")
    if (first, second) != ("timeout", "paused"):
        client.fail(f"{first}, {second}")
    client.check(key, before[len(key) + 1:] + "fix teh teh")
    key = client.start()
    client.type(f"{key} fix teh")
    client.check(key, client.correct("fix teh", "teh", "the"))
    return f"typed on after {took:.0f} ms"


def swiped_return(client):
    """A swiped word and then Return submits once."""
    for gap in (0, 0.02, 0.1):
        for _ in range(3):
            key = client.start()
            client.put(f"{key} hello ")
            time.sleep(gap)
            requests = len(Model.prompts)
            client.key("\r")
            client.expect(lambda _: client.sent(key), 5, f"the prompt, {gap} s after the word")
            client.finish()
            if client.sent(key)[-1].rstrip() != f"{key} hello" or requests == len(Model.prompts):
                client.fail(f"submitted {client.sent(key)[-1]!r}")
            if client.draft().removeprefix(MARKER[client.name]).strip().startswith(key):
                client.fail("the prompt was not submitted")


def letters(client):
    """Letters beyond ASCII, and words after wide characters."""
    for before, old, new in (("en stor", "blabær", "blåbær"), ("ok 👍", "teh", "the"),
                             ("日本", "teh", "the"), ("we", "dont", "don’t"), ("et", "gront", "grønt"),
                             ("har", "alot", "a lot"), ("fix", "teh,", "the,")):
        key = client.start()
        client.type(f"{key} {before} {old}")
        text = client.correct(f"{before} {old}", old, new)
        client.type("x")
        client.check(key, text + "x")


def streaming(client):
    """A draft written while the reply streams."""
    key = client.start()
    client.type(f"{key} SLOWREPLY", 0.03)
    client.enter(key)
    client.expect(lambda screen: str(screen).count("fix teh") > 2, 15, "the reply")
    draft = client.start()
    client.type(f"{draft} fix teh")
    text = client.correct("fix teh", "teh", "the") + "now"
    client.type("now")
    if not Model.writing:
        client.fail("the reply ended before the correction")
    client.expect(lambda _: client.draft().endswith(f"{draft} {text}"), 5, "the draft")
    client.finish()
    client.check(draft, text)


def menus(client):
    """A swiped word filters `/` and `@` menus as typed letters do."""
    for lead, word in (("/", "mod"), ("look @", "teh")):
        shown = []
        for send in (client.type, client.put):
            client.type(lead, 0.05)
            client.settle()
            send(word)
            client.settle()
            screen = client.screen()
            shown.append([row for row in str(screen).splitlines() if word in row])
            client.key("\x1b")
            client.settle(0.2)
            client.clear()
        if shown[0] != shown[1] or len(shown[0]) < 2:
            client.fail(f"{lead}{word}: {shown}")
    client.submit("next")
    client.finish()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("driver", type=lambda path: Path(path).resolve(strict=True))
    for name in MARKER:
        parser.add_argument(f"--{name}", type=lambda path: Path(path).absolute())
    parser.add_argument("--columns", type=int, action="append", help="terminal widths, 80 and 46 by default")
    parser.add_argument("--only", action="append", help="names of the cases to run")
    options = parser.parse_args()
    server = ThreadingHTTPServer(("127.0.0.1", 0), Model)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    failed = False
    for name in MARKER:
        binary = getattr(options, name)
        if not binary:
            continue
        Client.asked = Client.applied = 0

        def client(columns=80):
            return Client(name, binary, options.driver, server.server_port, (30, columns))

        cases = [(f"positions, {columns} columns", lambda opened, columns=columns: positions(opened, columns),
                  columns) for columns in options.columns or (80, 46)]
        cases += [(case.__name__.replace("_", " "), case, 80) for case in (
            before_the_request, in_flight, after_the_request, stalled, first_word, commands, permission_menu,
            permission_menu_over_a_draft, key_for_a_menu, pause, swiped_return, letters, streaming, menus)]
        for label, case, columns in cases:
            if options.only and not any(label.startswith(only) for only in options.only):
                continue
            if case is pause and name == "opencode":
                continue  # every row of its prompt has the marker, so none is too far away
            # Claude Code gives keys to the draft while there is one, and Return
            # answers OpenCode's menus, which ends the record.
            if case is key_for_a_menu and name != "codex":
                continue
            began, opened = time.monotonic(), None
            try:
                opened = client(columns)
                note = case(opened)
                print(f"ok    {name:9}{label:30}{time.monotonic() - began:5.0f} s  {note or ''}", flush=True)
            except AssertionError as error:
                failed = True
                print(f"FAIL  {name:9}{label:30}{error}", flush=True)
            finally:
                if opened:
                    opened.close()
        print(f"      {name:9}{Client.applied} of {Client.asked} corrections applied", flush=True)
        if Client.applied < Client.asked * 3 / 4:
            failed = True
            print(f"FAIL  {name:9}too few to say that they work", flush=True)
    sys.exit(failed)


if __name__ == "__main__":
    main()
