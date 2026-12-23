"""Fix a misspelled word in stock Claude Code from the Android app.

Usage: agent_terminal.py HOST OX CLAUDE ARTIFACTS

Runs a disposable host whose Claude Code talks to a loopback model, pairs an
installed debug build made with OX_PAIRED_TERMINAL_SMOKE=1, and opens a session
in its own terminal. The phone's spell checker has to offer the fix, and what
the model receives has to be what the user saw. It runs by hand: the mobile
jobs have no Claude Code.
"""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

from paired_terminal import MARKER, Simulator
from claude_stock_session import setup
from host_fixture import session_host
from host_stock_session import Client, change
from iroh_fixture import admin, admin_socket, invite, key_on, wait

ROUTE = {"runtime": "claude", "billing": {"api": "fixture/demo"}}


def start_session(env, project):
    """A finished turn, so that the terminal can take the session over."""
    client = Client(env["OX_HOST_SOCKET"])
    scope = {"project": str(project), "route": ROUTE}
    client.open(scope)
    state = client.until(lambda f: f["type"] == "snapshot")["scopes"][0]
    if "start" not in state["capabilities"]:
        client.until(lambda f: (c := change(f, "state")) and "start" in c["capabilities"])
    client.act(scope, "first", {"send_text": [None, "Help me water the garden"]})
    thread = client.until(lambda f: f["type"] == "opened")["thread"]
    client.until(lambda f: (n := change(f, "notification")) and n["event"] == "finished")
    client.close()
    return scope, thread


def skip_welcome(root, project):
    """Claude Code asks a new user for a theme and whether to trust the folder."""
    profiles = [root / "native", *(root / "codex/ox-clients").glob("claude*")]
    for profile in profiles:
        path = profile / ".claude.json"
        settings = json.loads(path.read_text()) if path.exists() else {}
        settings.update(hasCompletedOnboarding=True, theme="dark", lastOnboardingVersion="99.0.0")
        settings.setdefault("projects", {}).setdefault(str(project), {}).update(
            hasTrustDialogAccepted=True, hasCompletedProjectOnboarding=True)
        path.write_text(json.dumps(settings))


class Phone(Simulator):
    def fix(self):
        lines = [line.split(MARKER, 1)[1] for line in self.log().splitlines() if MARKER in line]
        for line in lines:
            assert not line.startswith("failed"), line
        fixes = [json.loads(line[4:]) for line in lines if line.startswith("fix ")]
        return fixes[-1] if fixes else {"slot": False, "chip": None}

    def until(self, condition, what, seconds=30):
        try:
            return wait(lambda: (fix := self.fix()) and condition(fix) and fix, seconds=seconds)
        except AssertionError:
            raise AssertionError(f"{what}: {self.fix()}") from None

    def type(self, text):
        path = "files/terminal-smoke-type"
        subprocess.run([*self.adb, "shell",
                        f"run-as dev.ox.mobile sh -c 'cat > {path}.new && mv {path}.new {path}'"],
                       input=text.encode(), check=True, timeout=15)
        wait(lambda: "gone" in self.command(
            self.adb, "shell", f"run-as dev.ox.mobile ls {path} >/dev/null 2>&1 || echo gone"))
        time.sleep(0.06 * len(text) + 0.7)  # the letters, and an answer about the last word

    def press(self, fix, milliseconds=60):
        x, y = map(str, fix["at"])
        self.command(self.adb, "shell", "input", "swipe", x, y, x, y, str(milliseconds))


def check(phone, provider):
    def prompts():
        # Claude Code can add a reminder after the prompt.
        return json.dumps([request["messages"] for request in provider.requests])

    def submitted(text):
        wait(lambda: text in prompts(), seconds=30)

    phone.until(lambda fix: fix["slot"], "the terminal to offer fixes", seconds=90)
    time.sleep(3)  # Claude Code draws its prompt
    phone.screenshot("prompt")
    phone.type("please fix teh ")
    offer = phone.until(lambda fix: fix["chip"] and fix["ready"], "a fix for teh")
    assert offer["chip"] == "Replace teh with the", offer
    phone.screenshot("chip")

    phone.press(offer)
    undo = phone.until(lambda fix: fix["ready"] and fix["chip"] != offer["chip"], "undo")
    assert undo["chip"] == "Undo. Replace the with teh", undo
    assert undo["at"] == offer["at"], "the chip moved"
    phone.screenshot("undo")
    phone.type("gate")
    phone.press(undo)
    phone.until(lambda fix: not fix["chip"], "the undo to finish")
    phone.type("\n")
    submitted("please fix teh gate")

    # One word late, with the next word begun. The word is now in the
    # conversation above, so another one is misspelled.
    phone.type("open wich do")
    offer = phone.until(lambda fix: fix["chip"] and fix["ready"], "a fix for wich")
    new = offer["chip"].rsplit(" ", 1)[1]
    phone.press(offer)
    phone.until(lambda fix: fix["ready"] and fix["chip"].startswith("Undo"), "the late fix")
    phone.type("or\n")
    submitted(f"open {new} door")

    # Commands, files and words from the screen get no chip.
    for text in ("/hlep ", "@wich ", "see src.wich ", "please fix teh "):
        phone.type(text)
        assert not phone.fix()["chip"], (text, phone.fix())
        assert phone.fix()["slot"], "the slot went away"
        phone.type("\b" * len(text))
    phone.type("\n")

    # Hold the chip for its actions.
    phone.type("a recieve ")
    offer = phone.until(lambda fix: fix["chip"] and fix["ready"], "a fix for recieve")
    phone.press(offer, 900)
    time.sleep(0.5)
    phone.screenshot("actions")
    assert phone.fix()["chip"] == offer["chip"], "holding the chip also tapped it"


def run(args):
    args.artifacts.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="ox-agent-terminal-") as tmp, ExitStack() as stack:
        root = Path(tmp).resolve()
        provider, env = setup(root, args.claude.resolve(), stack)
        # The host starts the session through the `ox` beside its own binary.
        for source, name in ((args.host, "ox-host"), (args.ox, "ox-stock")):
            shutil.copy2(source, root / "bin" / name)
        # A terminal does not inherit provider keys from the host.
        key = "OX_CLAUDE_FIXTURE_KEY"
        wrapper = root / "bin/ox"
        wrapper.write_text(f'#!/bin/sh\n{key}={env[key]} exec "{root}/bin/ox-stock" "$@"\n')
        wrapper.chmod(0o700)
        env.update(XDG_STATE_HOME=str(root / "state"), XDG_CONFIG_HOME=str(root / "home/config"),
                   XDG_DATA_HOME=str(root / "home/data"), OX_NO_BACKGROUND_UPDATE="1")
        env["TERM"] = "xterm-256color"
        log = stack.enter_context((args.artifacts / "host.log").open("wb"))
        stack.enter_context(session_host(root / "bin/ox-host", root, env, log))
        state = Path(env["OX_HOST_STATE_DIR"])
        wait(lambda: admin_socket(state).exists() and admin(state, {"type": "status"}), seconds=45)
        scope, thread = start_session(env, root / "Alpha")
        skip_welcome(root, root / "Alpha")
        origin, address = key_on(state)
        loopback = next(s for s in address.split("@", 1)[1].split(",") if s.startswith("127.0.0.1:"))
        config = json.dumps(dict(origin=origin, port=int(loopback.rsplit(":", 1)[1]),
                                 code=invite(state, terminal=True)["short_code"],
                                 session=[scope, thread]), separators=(",", ":"))
        phone = Phone(SimpleNamespace(device=None), args.artifacts, config)
        stack.callback(phone.close)
        try:
            check(phone, provider)
        finally:
            phone.diagnostics()
    print("PASS the phone's spell checker fixed and undid a word in stock Claude Code")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("host", "ox", "claude", "artifacts"):
        parser.add_argument(name, type=Path)
    run(parser.parse_args())
