"""Close the actual desktop during a stock tool approval, then approve, stream, confirm YOLO, restore Default and Stop, and open the exact session terminal from a signed native client before reopening."""
import argparse
from contextlib import contextmanager, ExitStack
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time

from claude_stock_session import setup
from host_fixture import session_host
from mixed_runtime_window import Window

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ox-host-web/tests"))
from native_client import (
    approve_continuity,
    stop_continuity,
    stream_continuity,
    terminal_continuity,
)
from iroh_fixture import wait

ROUTE = {"runtime": "claude", "billing": {"api": "fixture/demo"}}


@contextmanager
def desktop_window(gui, root, env, project, name):
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as probe:
        probe.bind(str(root / f"probe-{name}"))
        probe.settimeout(1)
        env = dict(env, OX_DESK_STATS_SOCKET=str(root / f"stats-{name}"))
        with subprocess.Popen([gui, "--desk-stats", project], env=env) as app:
            try:
                window = Window(root, app, env["OX_DESK_STATS_SOCKET"], probe)
                window.wait(lambda s: s["connected"], "desktop subscribed to session host")
                yield window
            finally:
                app.terminate()
                app.wait(timeout=8)


def inline_terminal(snapshot):
    for rendered in snapshot["windows"]:
        if rendered["title"] == "OX Desktop":
            return (rendered["state"] or {}).get("inline_terminal") or {}
    return {}


def run_reviewed_fixture(window, marker, expected):
    staged = window.wait(lambda s: inline_terminal(s).get("reviewing"),
                         "an inline terminal review in the existing desktop window")
    assert not any(w["title"] == "OX Terminal" for w in staged["windows"])
    assert not marker.exists(), "Original request or unconfirmed terminal review executed"
    window.press("terminal-run")
    window.wait(lambda s: inline_terminal(s).get("echo") is False,
                "the terminal to take focus at a no-echo prompt")
    window.press("inline-terminal-composer")
    window.text("composer focus test")
    window.wait(lambda s: s["draft"] == "composer focus test",
                "the composer to accept input while the terminal is still running")
    window.key("ctrl+a")
    window.key("BackSpace")
    window.wait(lambda s: not s["draft"], "clear the composer test input")
    window.press("inline-terminal-composer")
    window.key("ctrl+l")
    window.key("ctrl+u")  # Clear a Ctrl+L byte if the key was forwarded to the PTY.
    window.text("fixture-secret-42")
    window.key("Return")
    result = window.wait(lambda s: inline_terminal(s).get("exited"),
                         "the reviewed command to exit")
    assert inline_terminal(result)["status"] == "Exited with status 0", result
    assert not result["draft"], "Terminal input appeared in the composer"
    assert marker.read_text().splitlines() == expected
    window.press("inline-terminal-close")
    window.wait(lambda s: not inline_terminal(s), "the terminal card to close")


def capture(window, name):
    """Save the app's view and a screenshot for the Linux gate artifact."""
    print(f"desktop state at {name}:", json.dumps(window.snapshot()), flush=True)
    if temp := os.environ.get("RUNNER_TEMP"):
        window.command("import", "-window", window.id, str(Path(temp) / f"continuity-{name}.png"))


def open_transcript_find(window):
    """Open transcript find and wait for its rendered Previous control."""
    window.key("ctrl+f")
    try:
        window.control("find-prev")
    except AssertionError:
        capture(window, "find")
        raise


def local_tool_terminal(window, provider, root, project):
    import shlex
    program = root / "bin/tty-demo"
    # Exercise Bash's real no-TTY failure without running privileged commands.
    program.write_text("#!/bin/sh\n" +
                       'if ! test -t 0 || ! test -t 1; then echo "tty-demo: a terminal is required" >&2; exit 91; fi\n' +
                       'stty -echo; printf "Password: "; IFS= read -r secret; stty echo\n' +
                       'test "$secret" = fixture-secret-42 || exit 92\n' +
                       '{ pwd -P; printf "%s\\n" "$@"; } >> terminal-witness\n' +
                       'echo PrivateTerminalOutput\n')
    program.chmod(0o700)
    marker = project / "terminal-witness"
    provider.review_command = "/usr/bin/sudo -- /usr/bin/true"
    window.prompt("TERMINAL-REVIEW manual command")
    owner = window.wait(lambda s: s["selected_requests"], "stock sudo approval")["selected_thread"]
    window.press("terminal-approval")
    window.wait(lambda s: s["selected_requests"] and inline_terminal(s).get("reviewing"),
                "sudo preview with the original approval still pending")
    window.press("inline-terminal-close")
    window.wait(lambda s: s["selected_thread"] == owner and s["selected_requests"] and not inline_terminal(s),
                "closing the preview to leave the approval in its original thread")
    window.press("terminal-approval")
    window.press("terminal-run")
    window.wait(
        lambda s: not s["selected_requests"]
        and (inline_terminal(s).get("running") or inline_terminal(s).get("exited")),
        "Run to decline the original approval before the local terminal starts",
    )
    # When the command ends, the composer comes back and moves the terminal's buttons, so a
    # click aimed before that lands beside Close. Let it end. Where sudo wants a password it
    # keeps running and nothing moves.
    try:
        window.wait(lambda s: inline_terminal(s).get("exited"), "sudo to finish", 10)
    except AssertionError:
        window.wait(lambda s: inline_terminal(s).get("running"), "sudo to keep waiting for a password", 3)
    window.press("inline-terminal-close")
    window.wait(lambda s: not s["visible_turn"] and not inline_terminal(s),
                "the original turn to finish and the command terminal to close")
    provider.review_command = f"{shlex.quote(str(program))} -- fixture-failed 'two words'"
    window.prompt("TERMINAL-REVIEW failed command")
    window.wait(lambda s:s["selected_requests"], "stock non-PTY command request")
    window.key("ctrl+alt+1")
    window.wait(lambda s:not s["selected_requests"] and not s["visible_turn"], "stock shell returned its terminal-required diagnostic")
    assert not marker.exists()
    # Native transcript search expands the exact matching tool and scrolls it into view.
    # Earlier approvals can have another identically titled Terminal header on screen.
    open_transcript_find(window)
    window.text("fixture-failed")
    try:
        window.press("Run in OX terminal")
    except AssertionError:
        capture(window, "run")
        raise
    run_reviewed_fixture(window, marker, [str(project.resolve()), "--", "fixture-failed", "two words"])
    requests = json.dumps(provider.requests)
    assert "PrivateTerminalOutput" not in requests
    assert "fixture-secret-42" not in requests
    print("PASS approval cancel and Run, composer focus, and one no-echo retry with exact argv and cwd.", flush=True)


def conversation_shell(window, provider, project):
    """Open a shell in the conversation, then take a command the agent suggested."""
    provider.shell_block = "echo suggested > shell-block-witness"
    window.prompt("SHELL-BLOCK suggest a command")
    window.wait(lambda s: not s["visible_turn"], "the reply with a shell block")
    window.press("open-terminal")
    opened = window.wait(lambda s: inline_terminal(s).get("running"),
                         "a shell inside the conversation")
    assert not inline_terminal(opened)["reviewing"], inline_terminal(opened)
    assert not any(item["id"] == "terminal-back" for item in opened["layout"]), \
        "Terminal left the conversation for the terminal workspace"
    assert len(opened["windows"]) == 1, opened["windows"]
    window.text("test -t 0 && pwd -P > shell-directory && echo $$ > shell-pid")
    window.key("Return")
    directory, pid = project / "shell-directory", project / "shell-pid"
    window.wait(lambda _: pid.is_file() and pid.read_text().strip(),
                "the conversation shell to take keyboard input")
    assert directory.read_text().strip() == str(project.resolve())
    # The suggested command waits at the prompt: it runs only with the text
    # typed after it, and only once Enter is pressed.
    window.press("open-shell-block")
    witness = project / "shell-block-witness"
    time.sleep(2.5)
    assert not witness.exists(), "The suggested command ran without Enter"
    window.text(" && echo edited >> shell-block-witness")
    window.key("Return")
    window.wait(lambda _: witness.is_file() and witness.read_text().split() == ["suggested", "edited"],
                "the suggested command to run after Enter")
    capture(window, "conversation-shell")
    assert not window.snapshot()["draft"], "Terminal input appeared in the composer"
    window.press("inline-terminal-close")
    window.wait(lambda s: not inline_terminal(s), "the conversation shell to close")
    shell = Path(f"/proc/{pid.read_text().strip()}")
    window.wait(lambda _: not shell.exists(), "closing the card to end the host's shell")
    requests = json.dumps(provider.requests)
    assert "shell-pid" not in requests and "echo edited" not in requests
    print("PASS conversation shell in the session directory, a suggested command held at the prompt, and close ending the shell.", flush=True)


def approval_written(marker):
    # Shell redirection may create the file before echo writes the witness.
    return marker.read_text().strip() == "accepted"


def native_event(process, witness, event):
    if witness.exists() and event in witness.read_text().splitlines():
        return True
    if process.poll() is not None:
        raise AssertionError(
            f"native continuity fixture exited {process.returncode} before {event}"
        )
    return False


def live_session(window, provider, env, root, harness):
    import threading
    beta = root / "Beta"
    marker = beta / "approved.txt"
    provider.release_stream = threading.Event()
    with ExitStack() as native:
        process, thread_file, witness = stream_continuity(
            Path(env["OX_HOST_STATE_DIR"]), root / "native-stream", env, harness,
            beta, ROUTE, native
        )
        native.callback(provider.release_stream.set)

        def seen(event):
            return native_event(process, witness, event)
        def thread_id():
            if thread_file.exists() and (text := thread_file.read_text().strip()):
                return text
            if process.poll() is not None:
                raise AssertionError(
                    f"native continuity fixture exited {process.returncode} before creating the thread"
                )
            return ""
        thread = wait(thread_id, 30)
        # Opening the rendered sidebar row must work while native-history discovery stays idle.
        wait(lambda: seen("ask"), 30)
        try:
            window.word("Marigold", click=True)
        except AssertionError:
            capture(window, "native-stream-sidebar")
            print(f"Signed native thread: {thread}, witness: {witness.read_text()}", flush=True)
            raise
        window.wait(lambda s:s["selected_requests"]==1 and s["visible_turn"] and s["selected_thread"]==thread,
                    "signed-native Beta thread with the same approvable tool")
        assert not marker.exists()
        window.key("ctrl+alt+1")
        wait(lambda: seen("approved"), 30)
        wait(lambda: approval_written(marker), 30)
        window.wait(lambda s:s["selected_thread"]==thread and not s["visible_turn"], "completed signed-native thread")
        window.prompt("LIVE-SPLIT desktop message")
        wait(lambda: seen("first"), 30)
        window.word("Copperstream")
        provider.release_stream.set()
        wait(lambda: seen("final"), 30)
        window.wait(lambda s:s["selected_thread"]==thread and not s["visible_turn"], "signed native and desktop received the final chunk")
        try:
            window.word("Sunbeam")
        except AssertionError:
            capture(window, "native-final")
            raise

    marker.unlink()
    with ExitStack() as stopped:
        process, witness, default_gate, stop_gate = stop_continuity(
            Path(env["OX_HOST_STATE_DIR"]), root / "native-stop", env, harness,
            thread, beta, ROUTE, stopped
        )
        def seen_stop(event):
            return native_event(process, witness, event)
        def chip(label):
            return window.wait(
                lambda s: any(c["id"] == "access-preset" and c["label"] == label
                              for c in s["layout"]),
                f"desktop permission chip {label!r}")
        wait(lambda: seen_stop("yolo"), 30)
        chip("YOLO")
        wait(lambda: seen_stop("yolo-approved"), 30)
        wait(lambda: approval_written(marker), 30)
        window.wait(lambda s:s["selected_thread"]==thread and not s["visible_turn"] and not s["selected_requests"], "confirmed YOLO allowed native tool")
        default_gate.touch()
        wait(lambda: seen_stop("default"), 30)
        # Claude's Default is named "Ask before edits" on the desktop chip.
        chip("Ask before edits")
        marker.unlink()
        wait(lambda: seen_stop("ask-stop"), 30)
        window.wait(lambda s:s["selected_thread"]==thread and s["selected_requests"], "baseline permission restored")
        stop_gate.touch()
        wait(lambda: seen_stop("stopped"), 30)
        window.wait(lambda s:s["selected_thread"]==thread and not s["visible_turn"] and not s["selected_requests"], "signed native Stop reached stock")
        assert not marker.exists(), "Stopped tool ran"

    with ExitStack() as terminal:
        process, witness = terminal_continuity(
            Path(env["OX_HOST_STATE_DIR"]), root / "native-terminal", env, harness,
            thread, beta, ROUTE, terminal
        )
        try:
            wait(lambda: native_event(process, witness, "followup"), 120)
        except AssertionError:
            seen = witness.read_text() if witness.exists() else ""
            print(f"Signed terminal witness: {seen}", flush=True)
            raise
    window.wait(lambda s:s["selected_thread"]==thread and not s["visible_turn"],"host owns original thread after the signed terminal closed")
    wait(lambda:any("Back from native terminal" in json.dumps(entry["messages"]) for entry in provider.requests),30)
    print("PASS signed native reviewed terminal, run, exit and the same stock thread and billing route.",flush=True)

    print("PASS signed native cross-project session and split stream, desktop approval, signed native YOLO confirm/restore and Stop.",flush=True)


def run(gui, claude, root, harness, capture=None):
    with ExitStack() as stack:
        provider, env = setup(root, claude, stack)
        project = root / "Alpha"
        state = root / "state"
        workspace = state / "ox/desktop/workspace.json"
        workspace.parent.mkdir(parents=True)
        workspace.write_text(json.dumps({"project": str(project), "recent": [
            {"project": str(project), "runtime": "claude", "api_model": "fixture/demo"},
            {"project": str(root / "Beta"), "runtime": "claude", "api_model": "fixture/demo"}
        ]}))
        runtime = root / "runtime"
        runtime.mkdir(mode=0o700)
        env.update(DISPLAY=os.environ["DISPLAY"], XDG_SESSION_TYPE="x11", LANG="C.UTF-8",
                   XDG_STATE_HOME=str(state), XDG_RUNTIME_DIR=str(runtime), OX_DESK_STATS_SOCKET=str(root / "stats"))
        for key in ("XAUTHORITY","VK_DRIVER_FILES","LD_LIBRARY_PATH"):
            if key in os.environ:
                env[key] = os.environ[key]
        if node := shutil.which("node"):
            (root / "bin/node").symlink_to(node)
        with session_host(gui.with_name("ox-host"), root, env):
            with desktop_window(gui,root,env,project,"first") as window:
                window.prompt("APPROVAL Help me water the garden")
                snap = window.wait(lambda s: s["selected_requests"] and s["visible_turn"], "stock Claude approval")
                thread = snap["selected_thread"]
                if capture:
                    window.command("import","-window",window.id,str(capture))
            marker = project / "approved.txt"
            assert not marker.exists()
            with ExitStack() as native:
                approve_continuity(
                    Path(env["OX_HOST_STATE_DIR"]), root / "native-approval", env, harness,
                    thread, project.resolve(), ROUTE, native,
                )
            wait(lambda: approval_written(marker), 15)
            with desktop_window(gui,root,env,project,"reopened") as restored:
                snap = restored.snapshot()
                if snap["selected_thread"] != thread:
                    restored.choose("Help me water the garden")
                restored.wait(lambda s: s["selected_thread"]==thread and not s["visible_turn"] and not s["selected_requests"],
                              "same completed thread after reopening")
                local_tool_terminal(restored,provider,root,project)
                conversation_shell(restored,provider,project)
                live_session(restored,provider,env,root,harness)
            assert not provider.errors, provider.errors
            print("PASS stock Claude, desktop exit, signed native approval, original-project write, signed native stream, YOLO confirm/restore and Stop, and desktop reopen.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gui", type=Path)
    parser.add_argument("claude", type=Path)
    parser.add_argument("--harness", type=Path, required=True)
    parser.add_argument("--capture", type=Path)
    args = parser.parse_args()
    harness = args.harness.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="ox-phone-") as tmp:
        run(args.gui.resolve(strict=True), args.claude.resolve(strict=True), Path(tmp), harness,
            args.capture)
