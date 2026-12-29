"""Exercise a signed phone's live terminal in an already installed simulator app."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

import preview_png

HERE = Path(__file__).resolve().parent
APP = HERE.parents[2]
sys.path[:0] = [str(APP / "tests"), str(APP / "ox-host-web" / "tests")]
from host_fixture import session_host
from iroh_fixture import admin, admin_socket, invite, key_on, wait

MARKER = "OX paired terminal "
# Compare the indexed ANSI output against the OX theme the phone sent.
THEMES = {
    (0xFF, 0xFF, 0xFF): ([0xA8, 0x2F, 0x35], [0x21, 0x67, 0x47], [0x23, 0x4B, 0xBB], [0, 0x63, 0x64]),
    (0x12, 0x13, 0x1F): ([0xF3, 0xA5, 0x98], [0x92, 0xD9, 0xBC], [0x89, 0xA9, 0xFA], [0x87, 0xD8, 0xDF]),
}


def check_grid(grid, label):
    def cell(text, foreground=None, background=None):
        return {k: v for k, v in (("t", text), ("f", foreground), ("b", background)) if v}

    background = tuple(grid["background"])
    assert background in THEMES, f"Unexpected terminal background {background}"
    red, green, blue, cyan = THEMES[background]
    expected = [[{} for _ in range(10)] for _ in range(6)]
    expected[0][:3] = [cell(char, red, blue) for char in "RED"]
    expected[1][4:9] = [cell(char, green) for char in "GREEN"]
    expected[3][2:2 + len(label)] = [
        cell(char, cyan if label == "INPUT OK" else None) for char in label
    ]
    assert grid["size"][0] >= 6 and grid["size"][1] >= 10, grid["size"]
    assert grid["rows"] == expected, f"{label} grid mismatch: {grid['rows']}"
    assert grid["cursor"] == ([4, 6] if label == "READY" else [5, 8]), grid["cursor"]


class Simulator:
    def __init__(self, args, artifacts, config, container=None):
        self.args = args
        self.artifacts = artifacts
        self.ios = args.device is not None
        self.adb = [os.environ.get("ADB", "adb")]
        self.simctl = ["xcrun", "simctl", "--set", args.device_set] if self.ios else None
        self.stderr = artifacts / "app-stderr.log"
        self.container = Path(container) if container is not None else None
        if self.ios:
            if self.container is None:
                self.container = Path(self.simctl_container(args.device, args.bundle))
            for index in range(3):
                self.input_file(index).unlink(missing_ok=True)
            self.stderr.write_bytes(b"")
            stdout = artifacts / "app-stdout.log"
            stdout.write_bytes(b"")
            self.launch([
                *self.simctl, "launch", "--terminate-running-process",
                f"--stdout={stdout}", f"--stderr={self.stderr}", args.device,
                args.bundle, "--paired-terminal-smoke", config,
            ])
        else:
            self.command(self.adb, "shell", "run-as dev.ox.mobile rm -f "
                         + " ".join(f"files/terminal-smoke-input-{index}" for index in range(3)))
            self.launch([
                *self.adb, "shell", "am start -S -W -n dev.ox.mobile/dev.gpui.mobile.GpuiInputActivity"
                " --es ox-paired-terminal-smoke " + shlex.quote(config),
            ], status="Status: ok")
            self.pid = wait(lambda: self.command(
                self.adb, "shell", "pidof dev.ox.mobile || true"
            ).strip())

    @staticmethod
    def command(prefix, *args, timeout=15):
        return subprocess.check_output([*prefix, *args], text=True, timeout=timeout)

    def simctl_container(self, device, bundle, *, attempts=2, timeout=30):
        # CoreSimulator IPC can stall past 15 s on busy macOS CI runners (see #561).
        last_error = None
        for attempt in range(1, attempts + 1):
            try:
                return self.command(
                    self.simctl, "get_app_container", device, bundle, "data",
                    timeout=timeout,
                ).strip()
            except subprocess.TimeoutExpired as error:
                last_error = error
                print(
                    f"::warning::iOS get_app_container attempt {attempt}: {error}",
                    file=sys.stderr,
                    flush=True,
                )
        raise last_error

    def launch(self, command, status=None):
        # The command includes a one-use pairing code. Avoid echoing argv.
        try:
            reply = subprocess.check_output(command, text=True, timeout=45)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            raise RuntimeError("Could not launch the paired terminal probe") from None
        if status and status not in reply:
            raise RuntimeError("The paired terminal activity did not start")

    def log(self):
        if self.ios:
            return self.stderr.read_text(errors="replace")
        return self.command(self.adb, "logcat", "-d", f"--pid={self.pid}")

    def checkpoint(self, label):
        def marker():
            for line in self.log().splitlines():
                if MARKER not in line:
                    continue
                message = line.split(MARKER, 1)[1]
                if message.startswith("failed"):
                    raise AssertionError(message)
                if label in ("compose", "preview image", "preview disabled") and message == label:
                    return True
                if label == "exit" and message == "exit 0":
                    return True
                if message.startswith("grid "):
                    grid = json.loads(message[5:])
                    if grid["label"] == label:
                        return grid
            return None

        try:
            return wait(marker, seconds=50)
        except AssertionError as error:
            raise AssertionError(f"{label}: {error}") from error

    def screenshot(self, name, *, required=True, attempts=2, timeout=45):
        png = self.artifacts / f"{name}.png"
        if self.ios:
            # CoreSimulator can hang taking a screenshot on busy CI runners even after
            # the app recorded its checkpoint (see app/ox-mobile/check-ios-launch.sh).
            last_error = None
            for attempt in range(1, attempts + 1):
                try:
                    subprocess.run(
                        [*self.simctl, "io", self.args.device, "screenshot", "--display=1", png],
                        check=True,
                        timeout=timeout,
                    )
                    with png.open("rb") as screenshot:
                        assert screenshot.read(8) == b"\x89PNG\r\n\x1a\n", f"Invalid screenshot {png}"
                    return
                except (OSError, AssertionError, subprocess.SubprocessError) as error:
                    png.unlink(missing_ok=True)
                    last_error = error
                    print(
                        f"::warning::iOS screenshot for {name}, attempt {attempt}: {error}",
                        file=sys.stderr,
                        flush=True,
                    )
            if required and last_error is not None:
                raise last_error
            return
        with png.open("wb") as screenshot:
            subprocess.run([*self.adb, "exec-out", "screencap", "-p"],
                           stdout=screenshot, check=True, timeout=15)
        with png.open("rb") as screenshot:
            assert screenshot.read(8) == b"\x89PNG\r\n\x1a\n", f"Invalid screenshot {png}"

    def input_file(self, index):
        return (self.container / "Library/Application Support/ox-mobile"
                / f"terminal-smoke-input-{index}")

    def input(self, index):
        if self.ios:
            self.input_file(index).touch()
        else:
            self.command(self.adb, "shell", "run-as", "dev.ox.mobile", "touch",
                         f"files/terminal-smoke-input-{index}")

    def diagnostics(self):
        try:
            if not self.ios:
                self.stderr.write_text(self.log())
            self.screenshot("final", required=False, attempts=1, timeout=20)
        except (OSError, AssertionError, subprocess.SubprocessError) as error:
            print(f"Could not collect final app diagnostics: {error}", file=sys.stderr)

    def close(self):
        if self.ios:
            command = [*self.simctl, "terminate", self.args.device, self.args.bundle]
        else:
            command = [*self.adb, "shell", "am", "force-stop", "dev.ox.mobile"]
        try:
            subprocess.run(command, timeout=15, check=False, capture_output=True)
        except subprocess.TimeoutExpired:
            print("Timed out stopping the paired terminal app", file=sys.stderr)


def check_preview(args, artifacts, root, env, state, origin, port, container=None):
    project = root / "project"
    project.mkdir()
    outside = root / "outside.png"
    preview_png.write(outside)
    profile = Path(env["CODEX_HOME"]) / "codeox.toml"

    def configured():
        return (profile.exists() and tomllib.loads(profile.read_text())
                .get("host", {}).get("allow_outside_workspace_preview", False))

    assert not configured()
    pairing = invite(state)
    config = json.dumps(dict(origin=origin, port=port, code=pairing["short_code"],
                             preview=dict(project=str(project), path=str(outside))), separators=(",", ":"))
    directory = artifacts / "file-preview"
    directory.mkdir()
    screen = Simulator(args, directory, config, container=container)
    try:
        screen.checkpoint("preview image")
        assert configured(), "Enable did not persist on the paired host"
        seconds = 60
        deadline = time.monotonic() + seconds
        wait(lambda: preview_png.visible(screen, deadline), seconds=seconds)
        screen.input(0)  # Now open Settings and tap the host switch off.
        screen.checkpoint("preview disabled")
        assert not configured(), "Settings Off did not persist on the paired host"
        screen.screenshot("disabled", required=False)
        print("PASS signed phone opened and displayed the outside PNG, then disabled the paired host setting.")
    finally:
        screen.diagnostics()


def system_path():
    """The system directories, with the real git ahead of Apple's /usr/bin/git.

    That one is a wrapper: its first use on a runner starts xcodebuild to find git. It took
    over 15 s, so the host's repository lookup outlived the host (#744). Find git here
    instead, before anything has a deadline.
    """
    if sys.platform != "darwin":
        return os.defpath
    git = subprocess.run(["xcrun", "--find", "git"], check=True, capture_output=True, text=True).stdout.strip()
    return f"{Path(git).parent}:{os.defpath}"


def run(args):
    artifacts = args.artifacts.resolve()
    artifacts.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="ox-paired-terminal-") as tmp, ExitStack() as stack:
        root = Path(tmp).resolve()
        home = root / "home"
        home.mkdir()
        shell = root / "terminal-shell"
        shell.write_text("#!/bin/sh\nexec " + shlex.join([
            str(Path(sys.executable).resolve()), str(HERE / "terminal_smoke.py")
        ]) + "\n")
        shell.chmod(0o700)
        # The production HostShell launches this fixture in a real PTY.
        env = {
            "HOME": str(home), "CODEX_HOME": str(home / ".codex"), "SHELL": str(shell),
            "PATH": system_path(), "XDG_STATE_HOME": str(root / "state"),
            "XDG_CONFIG_HOME": str(home / "config"), "XDG_DATA_HOME": str(home / "data"),
            "OX_NO_BACKGROUND_UPDATE": "1",
        }
        def save_host_errors():
            state_dir = env.get("OX_HOST_STATE_DIR")
            if state_dir:
                errors = Path(state_dir) / "errors.log"
                if errors.is_file():
                    shutil.copy2(errors, artifacts / "host-errors.log")

        stack.callback(save_host_errors)
        host_log = stack.enter_context((artifacts / "host.log").open("wb"))
        process = stack.enter_context(session_host(args.host.resolve(), root, env, host_log))
        state = Path(env["OX_HOST_STATE_DIR"])
        # Wait for the admin listener to answer before enabling iroh; bind()
        # exposes the socket path before accept() runs. Cold ox-host startup
        # has been measured at 9-22 s on loaded macOS simulator runners (see
        # iroh_fixture.key_on), exceeding 20 s on runs 48173778854 and 48179525011.
        wait(lambda: admin_socket(state).exists() and admin(state, {"type": "status"}, timeout=8),
             seconds=45)
        origin, address = key_on(state)
        sockets = address.split("@", 1)[1].split(",")
        loopback = next((sock for sock in sockets if sock.startswith("127.0.0.1:")), None)
        assert loopback, f"The host reported no IPv4 loopback socket: {sockets}"
        port = int(loopback.rsplit(":", 1)[1])
        invitation = invite(state, terminal=True)
        config = json.dumps(dict(origin=origin, port=port, code=invitation["short_code"]),
                            separators=(",", ":"))
        simulator = Simulator(args, artifacts, config)
        # Keep the app lifecycle owned by run() so check_preview replaces it
        # atomically with --terminate-running-process / am start -S instead of
        # racing a separate simctl terminate against CoreSimulator IPC.
        stack.callback(simulator.close)
        try:
            for index, (label, name) in enumerate([("READY", "ready"), ("INPUT OK", "input-ok")]):
                grid = simulator.checkpoint(label)
                (artifacts / f"{name}.json").write_text(json.dumps(grid, indent=2) + "\n")
                # Bound pre-input diagnostic captures tightly (1 x 10s max; healthy
                # captures finish in ~0.5-1.5s) so a stalled CoreSimulator screenshot
                # cannot starve simulator.input(index) past terminal_smoke.py's deadline.
                simulator.screenshot(name, required=False, attempts=1, timeout=10)
                check_grid(grid, label)
                simulator.input(index)
            simulator.checkpoint("compose")
            time.sleep(1)  # UIKit lays its editor out after the app's own frame.
            simulator.screenshot("compose", required=False, attempts=1, timeout=10)
            simulator.input(2)
            simulator.checkpoint("exit")
            assert process.poll() is None, "Disposable host exited during the smoke"
            devices = admin(state, {"type": "status"})["devices"]
            device, = devices
            assert device["class"] == "phone", device["class"]
            admin(state, {"type": "revoke", "id": device["id"]})
        finally:
            simulator.diagnostics()
        check_preview(args, artifacts, root, env, state, origin, port,
                      container=simulator.container)
    print("PASS signed mobile pairing, live terminal grids, native view input and PTY exit 0")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("artifacts", type=Path)
    parser.add_argument("--device")
    parser.add_argument("--device-set")
    parser.add_argument("--bundle")
    args = parser.parse_args()
    if any((args.device, args.device_set, args.bundle)) and not all(
        (args.device, args.device_set, args.bundle)
    ):
        parser.error("iOS requires --device, --device-set and --bundle together")
    run(args)
