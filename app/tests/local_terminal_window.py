"""Exercise a user-operated terminal from the desktop palette in an isolated project."""
from contextlib import ExitStack
from pathlib import Path
import os
import socket
import subprocess
import sys
import tempfile
import time

from host_fixture import session_host
from mixed_runtime_window import Window


def run(gui, root):
    project = root / "terminal project"
    project.mkdir()
    home = root / "home"
    home.mkdir()
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    env = {key: os.environ[key] for key in ("PATH", "DISPLAY", "XAUTHORITY", "LD_LIBRARY_PATH", "VK_DRIVER_FILES") if key in os.environ}
    env.update(OX_NO_BACKGROUND_UPDATE="1", HOME=str(home), XDG_STATE_HOME=str(root / "state"), XDG_CONFIG_HOME=str(root / "config"),
               XDG_RUNTIME_DIR=str(runtime), XDG_SESSION_TYPE="x11", CODEX_HOME=str(home / ".codex"),
               CLAUDE_CONFIG_DIR=str(home / ".claude"), SHELL="/bin/sh", OX_DESK_STATS_SOCKET=str(root / "stats"))
    with ExitStack() as resources:
        resources.enter_context(session_host(gui.with_name("ox-host"), root, env))
        app = subprocess.Popen([gui, "--desk-stats", project], env=env)
        resources.callback(app.wait, 10)
        resources.callback(app.terminate)
        probe = resources.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM))
        probe.bind(str(root / "probe"))
        probe.settimeout(2)
        window = Window(root, app, env["OX_DESK_STATS_SOCKET"], probe)
        def terminal(snapshot):
            if not any(item["id"] == "terminal-back" for item in snapshot.get("layout", [])):
                return None
            return next((w["state"] for w in snapshot.get("windows", []) if w["title"] == "OX Desktop"), None)

        window.key("ctrl+k")
        window.text("Open project terminal")
        window.word("terminal")  # The palette has filtered to the rendered command.
        window.key("Return")
        state = window.wait(lambda s: (t := terminal(s)) is not None and t["running"], "the shell to start on open")
        assert not terminal(state)["reviewing"], terminal(state)
        assert len(state["windows"]) == 1, state["windows"]
        window.command("xdotool", "windowfocus", window.window("OX Desktop"))
        # Paste is visible even on an empty desktop clipboard, and returns focus to the shell.
        window.press("terminal-paste", "OX Desktop")
        # A direct file operation proves that the PTY owns a real shell in the chosen project.
        window.text("test -t 0 && test -t 1 && pwd -P > ox-terminal-working-directory")
        window.key("Return")
        witness = project / "ox-terminal-working-directory"
        until = time.monotonic() + 8
        while not witness.exists() and time.monotonic() < until:
            time.sleep(.05)
        assert witness.read_text().strip() == str(project.resolve())
        window.text("exit 7")
        window.key("Return")
        state = window.wait(lambda s: (t := terminal(s)) is not None and t["exited"], "the shell to exit")
        assert terminal(state)["status"] == "Exited with status 7", terminal(state)
        window.press("new-terminal", "OX Desktop")
        window.wait(lambda s: (t := terminal(s)) is not None and t["running"],
                    "a new shell to start from the exited tab")
        window.text("echo $$ > original-tab")
        window.key("Return")
        original = project / "original-tab"
        window.wait(lambda _: original.is_file() and original.read_text().strip(),
                    "the replacement shell to receive keyboard input")
        window.press("split-terminal")
        window.control("Unsplit")
        window.wait(lambda s: (t := terminal(s)) is not None and t["running"],
                    "the new split to start its shell")
        window.text("echo $$ > active-split")
        window.key("Return")
        active = project / "active-split"
        window.wait(lambda _: active.is_file() and active.read_text().strip(),
                    "the new split to receive keyboard input")
        assert active.read_text() != original.read_text(), "Split should start a second live shell"
        window.press("terminal-back", "OX Desktop")
        window.wait(lambda s: terminal(s) is None, "the workbench to return")
        window.key("ctrl+k")
        window.text("Open project terminal")
        window.word("terminal")
        window.key("Return")
        window.control("Unsplit")
        window.wait(lambda s: (t := terminal(s)) is not None and t["running"],
                    "the split to reconnect to its host")
        window.text("echo $$ > returned-split")
        window.key("Return")
        returned = project / "returned-split"
        window.wait(lambda _: returned.is_file() and returned.read_text() == active.read_text(),
                    "the same active shell to receive input after the mode flip")
        # With another live tab available, Split should reuse that shell.
        window.press("split-terminal")
        window.control("Split")
        window.press("split-terminal")
        window.control("Unsplit")
        window.text("echo $$ > reused-split")
        window.key("Return")
        reused = project / "reused-split"
        window.wait(lambda _: reused.is_file() and reused.read_text() == original.read_text(),
                    "Split to select the existing live shell without launching another")
        assert app.poll() is None
        print("Local GPUI terminal: main-window palette, interactive PTY, project cwd, exit status, detach and split restoration passed.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="ox-tty-", dir="/tmp") as tmp:
        run(Path(sys.argv[1]).resolve(strict=True), Path(tmp))
