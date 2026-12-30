"""Exercise the packaged gateway and real daemon with a disposable user-service manager."""
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import tempfile
import time

from host_wire_compat import check_versions

MANAGER = """#!/usr/bin/env python3
import json, os, signal, subprocess, sys
from pathlib import Path
args = sys.argv[1:]
state = Path(os.environ["OX_HOST_STATE_DIR"])
pidfile = state / "mock-service-pid"
with (state / "manager-events").open("a") as out: print(json.dumps(args), file=out)
if args[0] == "print" or "is-active" in args:
    raise SystemExit(0 if pidfile.exists() else 1)
if "start" in args or args[0] in ["bootstrap", "kickstart"]:
    p = subprocess.Popen([os.environ["FIXTURE_HOST"], "run", "--socket", os.environ["OX_HOST_SOCKET"],
                          "--state-dir", str(state)], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                         stderr=subprocess.DEVNULL, start_new_session=True)
    pidfile.write_text(str(p.pid))
if args[0] == "bootout" or "--now" in args or "stop" in args:
    if pidfile.exists():
        os.kill(int(pidfile.read_text()), signal.SIGTERM)
        pidfile.unlink()
"""


def exited(pid):
    try:
        os.kill(pid, 0)
        return False
    except ProcessLookupError:
        return True


def wait(predicate):
    until = time.monotonic() + 8
    while not (value := predicate()):
        if time.monotonic() >= until:
            raise AssertionError("Session host did not change service state")
        time.sleep(.025)
    return value


LEGACY_HELP = ("This pairing used Tailscale, which OX no longer uses. Pair again: run "
               "`ox host pair` on the host and scan or paste the invitation.")


def legacy_tailscale_registry(state):
    """An earlier registry with a Tailscale pairing and a key pairing."""
    path = state / "remote.json"

    def phone(id, label, login):
        return {"device": {"class": "phone", "terminal": False, "id": id,
                           "label": label, "login": login, "last_used": int(time.time())},
                "token_hash": "unused", "key": "unused"}

    path.write_text(json.dumps({"origin": "https://workstation.fixture.ts.net:8443", "port": 48162,
                                "devices": {"old": phone("old", "Old phone", "fixture@example.test"),
                                            "key-phone": phone("key-phone", "Current phone", "ox-iroh")}}))
    path.chmod(0o600)


def admin_request(state, kind, **args):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(8 if kind == "host_service" else 4)
        client.connect(str(state / "remote-admin.sock"))
        client.sendall(json.dumps({"type": kind, **args}).encode() + b"\n")
        with client.makefile("rb") as reader:
            line = reader.readline()
    return json.loads(line) if line else None


def admin_status_when_ready(state):
    # bind() publishes the socket path before listen() can accept a connection.
    # Wait for the first status reply on each install. All later commands run once.
    def status():
        try:
            return admin_request(state, "status")
        except (FileNotFoundError, ConnectionRefusedError):
            return None
    return wait(status)["Ok"]


def remote_access_by_key(state):
    """Remote access is the host key, administered over the private socket."""
    def request(kind, **args):
        return admin_request(state, kind, **args)

    status = admin_status_when_ready(state)
    # The Tailscale pairing is gone, and the host says why.
    assert [row["id"] for row in status["devices"]] == ["key-phone"], status
    assert [(row["label"], row["class"]) for row in status["legacy_tailscale"]] == [("Old phone", "phone")]
    # The Tailscale Serve requests are gone; the host answers nothing to them.
    for kind, args in [("enable", {"origin": "https://workstation.fixture.ts.net:8443", "port": 48162}),
                       ("reserve", {"origin": "https://workstation.fixture.ts.net:8443", "port": 48162}),
                       ("disable", {})]:
        reply = request(kind, **args)
        assert reply is None or "Err" in reply, (kind, reply)
    # An invitation is made for the key, so it needs the key listener.
    assert "Err" in request("pair")
    on = request("iroh", enabled=True)["Ok"]
    origin = on["iroh"]
    assert on["enabled"] and re.fullmatch(r"iroh://[0-9a-f]{64}", origin), on
    assert on["iroh_sockets"], on
    grants = {"device": True, "terminal": True, "worker": True}
    pairing = request("pair", grants=grants)["Ok"]["pairing"]
    assert pairing["url"].startswith(origin + "/#pair=") and pairing["grants"] == grants, pairing
    assert pairing["share"]["url"] == pairing["url"].replace("iroh://", "ox://", 1), pairing
    # A worker host never gets terminal access, and an invitation grants something.
    for refused in ({"device": False, "terminal": False, "worker": False},
                    {"device": False, "terminal": True, "worker": True}):
        assert "Err" in request("pair", grants=refused), refused
    # Desktops from the previous release ask for terminal access with this field alone.
    legacy = request("pair", terminal=True)["Ok"]["pairing"]
    assert legacy["grants"] == {"device": True, "terminal": True, "worker": False}, legacy
    off = request("iroh", enabled=False)["Ok"]
    assert not off["enabled"] and "iroh" not in off, off
    assert "Err" in request("pair")
    assert "Err" in request("open_window")
    # The key is the host's address for good: turning it on again keeps it.
    assert request("iroh", enabled=True)["Ok"]["iroh"] == origin
    return origin


def run(ox, host, root):
    directories = {name: root / name for name in ["bin", "home", "runtime", "state", "config"]}
    for directory in directories.values():
        directory.mkdir(mode=0o700)
    binary = directories["bin"]
    fake_manager = binary / ("launchctl" if sys.platform == "darwin" else "systemctl")
    fake_manager.write_text(MANAGER)
    fake_manager.chmod(0o700)
    (binary / "ox-host").symlink_to(host)
    (binary / "python3").symlink_to(sys.executable)
    sock = directories["runtime"] / "host.sock"
    env = dict(os.environ, PATH=str(binary) + ":/usr/bin:/bin", HOME=str(directories["home"]),
               XDG_CONFIG_HOME=str(directories["config"]), XDG_STATE_HOME=str(directories["state"]),
               XDG_RUNTIME_DIR=str(directories["runtime"]), OX_HOST_SOCKET=str(sock),
               OX_HOST_STATE_DIR=str(directories["state"]), FIXTURE_HOST=str(host),
               OX_TEST_VENDOR_TOKEN="unshared-service-fixture")
    env["CODEX_HOME"] = str(root / "empty-codex")
    env["CLAUDE_CONFIG_DIR"] = str(root / "empty-claude")
    def command(*argv, check=True):
        return subprocess.run([ox, "host", *argv], env=env, text=True, capture_output=True, check=check, timeout=15)
    try:
        assert "stopped" in command("status").stdout
        legacy_tailscale_registry(directories["state"])
        command("install")
        wait(sock.is_socket)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as probe:
            probe.connect(str(sock))
        check_versions(str(sock))
        assert sock.stat().st_mode & 0o777 == 0o600
        status = command("status").stdout
        assert "running" in status and "Login service: installed" in status
        unit = (directories["config"] / "systemd/user/ox-host.service" if sys.platform != "darwin" else
                directories["home"] / "Library/LaunchAgents/dev.ox.session-host.plist")
        assert unit.is_file() and b"unshared-service-fixture" not in unit.read_bytes()
        if sys.platform == "darwin":
            import plistlib
            args = plistlib.loads(unit.read_bytes())["ProgramArguments"]
            assert Path(args[0]).resolve() == host and args[1:] == ["run", "--socket", str(sock), "--state-dir", str(directories["state"])]
        else:
            import shlex
            args = shlex.split(next(line.removeprefix("ExecStart=") for line in unit.read_text().splitlines() if line.startswith("ExecStart=")))
            assert Path(args[0]).resolve() == host and args[1:] == ["run", "--socket", str(sock), "--state-dir", str(directories["state"])]
        origin = remote_access_by_key(directories["state"])
        for removed in (["--port", "9443"], ["--listen-port", "49162"], ["--for", "you@example.test"],
                        ["--iroh"]):
            refused = command("pair", *removed, check=False)
            assert refused.returncode != 0, (removed, refused)
        branded = origin.replace("iroh://", "ox://", 1)
        paired = command("pair")
        assert f"Invitation  {branded}/#pair=" in paired.stdout, paired
        assert f"Address     {branded}" in paired.stdout, paired
        code = re.search(r"^Code        (\S+)$", paired.stdout, re.MULTILINE)
        assert code and re.fullmatch(r"[0-9A-Z]{4}-[0-9A-Z]{4}-[0-9A-Z]{4}", code.group(1)), paired
        assert any(block in paired.stdout for block in "█▀▄"), f"no QR code in {paired.stdout!r}"
        # Grants combine: one invitation for a device with terminal access that
        # may also link this host as a worker host.
        combined = command("pair", "--terminal", "--worker-host")
        assert f"{branded}/#pair=" in combined.stdout and "terminal" in combined.stdout, combined
        assert f"Remote access by host key: {origin}" in command("status").stdout
        # A pairing window lets the phone enter the host key and wait for approval.
        window = command("pair", "--window")
        assert branded in window.stdout, window
        command("relay", "use", "public")
        public = command("pair")
        assert f"Invitation  {origin}/#pair=" in public.stdout, public
        assert f"Address     {origin}" in public.stdout, public
        command("relay", "use", "ox")
        assert "No device is waiting to pair." in command("pending").stdout
        devices = command("devices").stdout
        assert "key-phone  Current phone · Phone" in devices and "Last used " in devices, devices
        assert "Legacy Tailscale pairings" in devices, devices
        assert "old  Old phone · Phone · Dropped " in devices and LEGACY_HELP in devices, devices
        doctor = command("doctor", check=False)
        assert f"remote access: on, {origin}" in doctor.stdout, doctor
        assert "host key: " + str(directories["state"] / "iroh-key.json") in doctor.stdout, doctor
        assert "home relay: " in doctor.stdout, doctor
        assert "warn Old phone (phone): " + LEGACY_HELP in doctor.stdout, doctor
        command("rename", "key-", "Work phone")
        command("dismiss-pairing", "old")
        devices = command("devices").stdout
        assert "key-phone  Work phone · Phone" in devices and "Old phone" not in devices, devices
        for gone in ("Tailscale Serve", "Funnel", "tailnet only"):
            assert gone not in doctor.stdout, (gone, doctor)
        first = (directories["state"] / "mock-service-pid").read_text()
        command("install")
        assert (directories["state"] / "mock-service-pid").read_text() == first
        # Toggling the login service off over the admin socket removes the unit
        # file, returns cleanly with stopping=True, and stops the active login
        # service so switching it off in the UI matches `ox host uninstall`.
        toggled_off = admin_request(directories["state"], "host_service", enabled=False)["Ok"]
        assert toggled_off["host_service"]["installed"] is False, toggled_off
        assert toggled_off["host_service"]["stopping"] is True, toggled_off
        assert not unit.exists()
        wait(lambda: not sock.exists() and exited(int(first)))
        assert not (directories["state"] / "mock-service-pid").exists()
        assert "stopped" in command("status").stdout
        # Re-installing brings the login service back; enabling over the admin
        # socket while already installed keeps the running PID intact.
        command("install")
        wait(sock.is_socket)
        admin_status_when_ready(directories["state"])
        # A peer that connects and closes immediately must not exit the admin
        # loop (on macOS, getpeereid fails with ENOTCONN on a closed peer).
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as probe:
            probe.connect(str(directories["state"] / "remote-admin.sock"))
        reinstalled = (directories["state"] / "mock-service-pid").read_text()
        toggled_on = admin_request(directories["state"], "host_service", enabled=True)["Ok"]
        assert toggled_on["host_service"]["installed"] is True, toggled_on
        assert not toggled_on["host_service"].get("stopping", False), toggled_on
        assert unit.is_file() and sock.is_socket()
        assert (directories["state"] / "mock-service-pid").read_text() == reinstalled
        saved_unit = unit.read_text()
        # Even if the unit file was already removed while the service remained
        # active, `ox host uninstall` still stops the active service.
        unit.unlink()
        command("uninstall")
        wait(lambda: not sock.exists())
        assert not unit.exists() and "stopped" in command("status").stdout
        command("uninstall")
        # A previous apply switched the package, drained the old host, then lost
        # the restart. The marker must survive if a service revives an older host.
        version = subprocess.check_output([host, "--version"], text=True).split()[1]
        marker = directories["state"] / "pending-update-restart"
        marker.write_text(version)
        unit.write_text(saved_unit)
        wrong_host = binary / "older-host"
        wrong_host.write_text("""#!/usr/bin/env python3
import json, os, socket
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as server:
    path = os.environ["OX_HOST_SOCKET"]
    server.bind(path)
    os.chmod(path, 0o600)
    server.listen()
    while True:
        conn, _ = server.accept()
        with conn:
            if conn.recv(1024):
                reply = dict(type="hello", version=12, capabilities=[], routes=dict(aliases=[], runtimes=[]), projects=[],
                             host=dict(version="old-fixture", epoch="old"))
                conn.sendall(json.dumps(reply).encode() + bytes([10]))
                break
    os.unlink(path)
""")
        wrong_host.chmod(0o700)
        helper = [host, "restart-if-updated"]
        failed = subprocess.run(helper, env=dict(env, FIXTURE_HOST=str(wrong_host)), text=True,
                                capture_output=True, timeout=15)
        assert failed.returncode and "version differs" in failed.stderr, failed
        assert marker.read_text() == version
        wait(lambda: not sock.exists())
        unit.unlink()
        (directories["state"] / "mock-service-pid").unlink(missing_ok=True)
        subprocess.run(helper, env=env, check=True, timeout=15)
        assert sock.is_socket() and not marker.exists()
        command("stop")
        wait(lambda: not sock.exists())
        subprocess.run(helper, env=env, check=True, timeout=15)
        assert not sock.exists()
        print("PASS: an incorrect host retains the restart marker; retry recovers a stopped host on the installed version.")
        print("Gateway service install, idempotent reinstall/status, private daemon socket and SIGTERM uninstall passed.")
    finally:
        if (directories["state"] / "mock-service-pid").exists():
            try:
                pid = int((directories["state"] / "mock-service-pid").read_text())
                os.kill(pid, signal.SIGTERM)
                wait(lambda: exited(pid))
            except (ProcessLookupError, AssertionError):
                pass


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="ox-host-service-", dir="/tmp") as tmp:
        run(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve(strict=True), Path(tmp))
