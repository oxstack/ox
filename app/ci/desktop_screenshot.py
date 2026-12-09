#!/usr/bin/env python3
"""Screenshot OX Desktop in a private headless compositor, never the live screen.

  desktop_screenshot.py DESKTOP STATE [--project DIR] [--remote-host [--remote-folder NAME]...] STEP...

DESKTOP is an `ox-desktop` binary with `ox-host` and `ox` beside it. STATE is
a directory for the window's own HOME, so the run never reads or changes your
settings. The window opens DIR, by default the empty STATE/project.

--remote-host starts a disposable host named "Remote host" from the same
`ox-host`, with the named folders in its home. Steps can use its invitation
link as {PAIRING} and its home as {REMOTE_HOME}. Use a new STATE for each run
with it, since each run pairs again. Steps run in order:

  press:TEXT        click the control with this id or label (retried for 30 s)
  press:TEXT*       click the one control whose id or label starts with TEXT
  click:X,Y         click at a point of the 1280x900 output, for a window
                    whose controls the probe does not report
  key:KEYSTROKE     send a GPUI keystroke such as `enter` or `ctrl-a`
  type:TEXT         type into the focused field
  sleep:SECONDS     wait
  shot:FILE         save the whole output as a PNG
  shot:FILE@TITLE   save only the window whose title contains TITLE
  controls          print the controls the window reports, to find ids

The compositor is `app/ci/wayland-smoke.sh --run` (headless sway, `grim`,
`wtype`). See docs/verification.md#screenshots-for-ui-changes.
"""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import signal
import socket
import struct
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
INSIDE = "OX_DESKTOP_SCREENSHOT_COMPOSITOR"


def probe(path, request, timeout=5):
    local = path.with_name(f"client-{os.getpid()}")
    local.unlink(missing_ok=True)
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as client:
        client.bind(str(local))
        client.settimeout(timeout)
        try:
            client.sendto(request.encode(), str(path))
            return json.loads(client.recv(1 << 20))
        finally:
            local.unlink(missing_ok=True)


def until(description, check, seconds=30):
    deadline = time.monotonic() + seconds
    last = None
    while time.monotonic() < deadline:
        try:
            result = check()
            if result:
                return result
        except (OSError, ValueError) as error:
            last = error
        time.sleep(0.25)
    raise SystemExit(f"Timed out waiting for {description}: {last or ''}")


def control_id(stats, query):
    """An exact query, or the id of the one control a `prefix*` query names."""
    if not query.endswith("*"):
        return query
    prefix = query[:-1]
    ids = {c["id"] for c in probe(stats, "snapshot").get("layout", [])
           if c["id"].startswith(prefix) or c["label"].startswith(prefix)}
    return ids.pop() if len(ids) == 1 else query


def window_rect(title):
    tree = json.loads(subprocess.check_output(["swaymsg", "-t", "get_tree"]))
    stack = [tree]
    while stack:
        node = stack.pop()
        if node.get("pid") and title in (node.get("name") or ""):
            r = node["rect"]
            return f"{r['x']},{r['y']} {r['width']}x{r['height']}"
        stack += node.get("nodes", []) + node.get("floating_nodes", [])
    raise SystemExit(f"No window title contains {title!r}")


class VirtualPointer:
    """A pointer made with wlr-virtual-pointer, over the Wayland wire protocol.

    The headless compositor has no input devices, so its seat cursor reaches
    no client. Only windows the probe does not report need this.
    """

    def __init__(self):
        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.socket.connect(str(Path(os.environ["XDG_RUNTIME_DIR"]) / os.environ["WAYLAND_DISPLAY"]))
        self.buffer = b""
        self.send(1, 1, struct.pack("<I", 2))  # wl_display.get_registry -> 2
        globals_ = {}
        for obj, opcode, body in self.roundtrip(3):
            if obj == 2 and opcode == 0:  # wl_registry.global
                name, length = struct.unpack_from("<II", body)
                globals_[body[8:8 + length - 1].decode()] = name
        manager = "zwlr_virtual_pointer_manager_v1"
        if manager not in globals_:
            raise SystemExit("The compositor offers no virtual pointer")
        self.send(2, 0, struct.pack("<I", globals_[manager]) + self.string(manager) + struct.pack("<II", 1, 4))
        self.send(4, 0, struct.pack("<II", 0, 5))  # create_virtual_pointer(seat=null) -> 5
        self.roundtrip(6)
        time.sleep(0.3)  # Let clients bind the seat's new pointer.

    @staticmethod
    def string(text):
        data = text.encode() + b"\0"
        return struct.pack("<I", len(data)) + data + b"\0" * (-len(data) % 4)

    def send(self, obj, opcode, body=b""):
        self.socket.sendall(struct.pack("<II", obj, (8 + len(body)) << 16 | opcode) + body)

    def roundtrip(self, callback):
        self.send(1, 0, struct.pack("<I", callback))  # wl_display.sync
        events = []
        while True:
            while len(self.buffer) >= 8:
                obj, header = struct.unpack_from("<II", self.buffer)
                size = header >> 16
                if len(self.buffer) < size:
                    break
                events.append((obj, header & 0xFFFF, self.buffer[8:size]))
                self.buffer = self.buffer[size:]
                if obj == 1 and header & 0xFFFF == 0:  # wl_display.error
                    raise SystemExit(f"Wayland error: {events[-1][2]!r}")
                if obj == callback:
                    return events
            self.buffer += self.socket.recv(65536)

    def click(self, x, y, width, height):
        now = int(time.monotonic() * 1000) & 0xFFFFFFFF
        self.send(5, 1, struct.pack("<IIIII", now, x, y, width, height))  # motion_absolute
        self.send(5, 4, struct.pack("<I", now))  # frame
        self.roundtrip(7)
        time.sleep(0.1)
        for state in (1, 0):  # BTN_LEFT pressed, then released
            self.send(5, 2, struct.pack("<III", now, 0x110, state))
            self.send(5, 4, struct.pack("<I", now))
        self.roundtrip(8)
        self.send(5, 8)  # destroy
        self.roundtrip(9)
        self.socket.close()


def output_size():
    output = json.loads(subprocess.check_output(["swaymsg", "-t", "get_outputs"]))[0]["rect"]
    return output["width"], output["height"]


def remote_host(stack, desktop, root, folders):
    """A disposable host beside DESKTOP; its invitation link and home."""
    app = HERE.parent
    sys.path[:0] = [str(app / "tests"), str(app / "ox-host-web" / "tests")]
    from host_fixture import session_host
    from iroh_fixture import admin, admin_socket, invite, key_on, wait

    home = root / "home"
    home.mkdir(parents=True, exist_ok=True)
    for folder in folders:
        (home / folder).mkdir(parents=True, exist_ok=True)
    env = dict(HOME=str(home), CODEX_HOME=str(home / ".codex"), PATH=os.defpath,
               XDG_STATE_HOME=str(root / "state"), XDG_CONFIG_HOME=str(home / "config"),
               XDG_DATA_HOME=str(home / "data"), OX_NO_BACKGROUND_UPDATE="1")
    log = stack.enter_context((root / "host.log").open("ab"))
    stack.enter_context(session_host(desktop.with_name("ox-host"), root, env, log))
    state = Path(env["OX_HOST_STATE_DIR"])
    wait(lambda: admin_socket(state).exists() and admin(state, {"type": "status"}, timeout=8), seconds=45)
    # A fixed name keeps this machine's host name out of the screenshots.
    subprocess.run([str(desktop.with_name("ox")), "host", "name", "Remote host"], env=env, check=True,
                   stdout=subprocess.DEVNULL)
    key_on(state)
    return invite(state)["url"], str(home)


def run(desktop, state, project, steps, remote=None):
    home = state / "home"
    home.mkdir(parents=True, exist_ok=True)
    project.mkdir(parents=True, exist_ok=True)
    stats = state / "probe" / "stats.sock"
    stats.parent.mkdir(mode=0o700, exist_ok=True)
    stats.unlink(missing_ok=True)
    # Drop inherited OX_* overrides such as OX_HOST_SOCKET: they take
    # precedence over HOME and would connect the window to the caller's host.
    inherited = {k: v for k, v in os.environ.items() if not k.startswith("OX_")}
    env = dict(inherited, HOME=str(home), CODEX_HOME=str(home / ".codex"),
               CLAUDE_CONFIG_DIR=str(home / ".claude"), XDG_CONFIG_HOME=str(home / "config"),
               XDG_STATE_HOME=str(home / "state"), XDG_DATA_HOME=str(home / "data"),
               XDG_CACHE_HOME=str(home / "cache"), OX_DESK_STATS_SOCKET=str(stats),
               OX_NO_BACKGROUND_UPDATE="1")
    stack = ExitStack()
    if remote is not None:
        pairing, remote_home = remote_host(stack, desktop, state / "remote", remote)
        steps = [s.replace("{PAIRING}", pairing).replace("{REMOTE_HOME}", remote_home) for s in steps]
    log = stack.enter_context((state / "desktop.log").open("ab"))
    # `--desk-stats` binds the probe socket that reports and presses controls.
    app = subprocess.Popen([str(desktop), "--desk-stats", str(project)], env=env, stdout=log, stderr=log,
                           start_new_session=True)
    try:
        until("the desktop window", lambda: stats.is_socket() and probe(stats, "snapshot").get("windows"))
        for step in steps:
            kind, _, value = step.partition(":")
            if kind == "press":
                def pressed():
                    reply = probe(stats, f"press {control_id(stats, value)}")
                    if "ok" not in reply:
                        raise ValueError(reply.get("error", reply))
                    return True
                until(f"control {value!r}", pressed)
            elif kind == "click":
                x, y = (int(n) for n in value.split(","))
                VirtualPointer().click(x, y, *output_size())
            elif kind == "key":
                reply = probe(stats, f"key {value}")
                if "ok" not in reply:
                    raise SystemExit(f"key {value}: {reply}")
            elif kind == "type":
                subprocess.run(["wtype", "-s", "30", value], check=True)
                # The window can still be reading the keys after wtype exits;
                # a probe press now would act on a partial value.
                time.sleep(1 + len(value) / 100)
            elif kind == "sleep":
                time.sleep(float(value))
            elif kind == "shot":
                file, _, title = value.partition("@")
                time.sleep(0.5)  # Let the last input's frame reach the compositor.
                geometry = ["-g", window_rect(title)] if title else []
                subprocess.run(["grim", *geometry, file], check=True)
                print(f"Saved {file}")
            elif kind == "controls":
                snapshot = probe(stats, "snapshot")
                for control in snapshot.get("layout", []):
                    print(json.dumps(control))
            else:
                raise SystemExit(f"Unknown step {step!r}")
    except BaseException:
        subprocess.run(["grim", str(state / "failure.png")], check=False)
        print(f"The screen at the failure: {state / 'failure.png'}", file=sys.stderr)
        raise
    finally:
        os.killpg(app.pid, signal.SIGTERM)
        try:
            app.wait(10)
        except subprocess.TimeoutExpired:
            os.killpg(app.pid, signal.SIGKILL)
        # The desktop starts its own `ox-host` daemon in its own session: stop
        # the binaries beside DESKTOP that run with this HOME's state.
        for pid in os.listdir("/proc"):
            try:
                if (pid.isdigit() and Path(os.readlink(f"/proc/{pid}/exe")).parent == desktop.parent
                        and str(home) in Path(f"/proc/{pid}/cmdline").read_text(errors="replace")):
                    os.kill(int(pid), signal.SIGTERM)
            except (OSError, ProcessLookupError):
                pass
        stack.close()


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("desktop", type=Path)
    parser.add_argument("state", type=Path)
    parser.add_argument("--project", type=Path)
    parser.add_argument("--remote-host", action="store_true")
    parser.add_argument("--remote-folder", action="append", default=[])
    parser.add_argument("steps", nargs="+")
    args = parser.parse_args(argv)
    desktop, state = args.desktop.resolve(), args.state.resolve()
    project = (args.project or state / "project").resolve()
    if not os.environ.get(INSIDE):
        # Start a private headless sway and run this script again inside it.
        env = dict(os.environ, **{INSIDE: "1"})
        options = ["--project", str(project)]
        if args.remote_host:
            options += ["--remote-host", *(f"--remote-folder={f}" for f in args.remote_folder)]
        return subprocess.run(["sh", str(HERE / "wayland-smoke.sh"), "--run", sys.executable, __file__,
                               str(desktop), str(state), *options, *args.steps], env=env).returncode
    run(desktop, state, project, args.steps, args.remote_folder if args.remote_host else None)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
