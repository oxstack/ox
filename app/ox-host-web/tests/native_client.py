"""Exercise the native desktop client against a disposable headless host, by its key."""
import argparse
import json
import socket
from contextlib import ExitStack
from http.server import ThreadingHTTPServer
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading

from iroh_fixture import admin, admin_socket, client_env, invite, key_on, wait
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tests"))
from host_fixture import session_host
from host_stock_session import PROTOCOL


def managed_server(stack, server):
    stack.enter_context(server)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    return server


def local_environment(home, package):
    env = dict(HOME=str(home), CODEX_HOME=str(home / ".codex"), SHELL="/bin/sh",
               PATH=str(package), CLAUDE_CONFIG_DIR=str(home / ".claude"))
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
        env[name] = env[name.lower()] = "http://127.0.0.1:1"
    env["NO_PROXY"] = env["no_proxy"] = "127.0.0.1,localhost"
    return env


def parent_inventory(env, project, host_id):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.settimeout(12)
        conn.connect(env["OX_HOST_SOCKET"])
        with conn.makefile("rwb") as frames:
            def request(frame):
                frames.write(json.dumps(frame).encode() + b"\n")
                frames.flush()
                return json.loads(frames.readline())

            hello = request({"type": "hello", "version": PROTOCOL})
            assert "worker_inventory" in hello["capabilities"]
            reply = request({"type": "worker_call", "id": "inventory",
                             "caller": {"project": str(project), "runtime": "codex",
                                        "launch": "fixture-list", "session": None},
                             "call": {"op": "list_hosts"}})
            row, = reply["result"]["hosts"]
            assert row["host"]["id"] == host_id
            assert row["parent_host"] and row["has_project"] and row["status"] == "online"


def paired_host(host_state, root, stack, terminal=False):
    """Turn the host key on and invite one fresh native device.

    Returns the state directory, the fixture root, and the environment the
    Rust harness needs to reach the host by its key."""
    state_dir = Path(host_state)
    root = Path(root)
    if not state_dir.is_dir():
        raise AssertionError("Expected a running disposable session host")
    wait(lambda: admin_socket(state_dir).exists())
    if admin(state_dir, {"type": "status"})["devices"]:
        raise AssertionError("Expected a fresh disposable remote state")
    root.mkdir(parents=True, exist_ok=True)
    origin, iroh_addr = key_on(state_dir)
    stack.callback(admin, state_dir, {"type": "iroh", "enabled": False})

    def revoke():
        for device in admin(state_dir, {"type": "status"})["devices"]:
            admin(state_dir, {"type": "revoke", "id": device["id"]})

    stack.callback(revoke)
    invitation = invite(state_dir, terminal=terminal)
    assert invitation["grants"] == {"device": True, "terminal": terminal, "worker": False}
    (root / "code").write_text(invitation["short_code"])
    (root / "host-id").write_text((state_dir / "host-id").read_text())
    return state_dir, root, client_env(origin, iroh_addr, OX_TEST_NATIVE_DIR=str(root))


def approve_continuity(host_state, root, env, harness, thread, project, route, stack):
    """Allow exactly this thread's pending stock prompt from a signed native client."""
    if not thread:
        raise AssertionError("Expected an exact thread")
    state_dir, root, reach = paired_host(host_state, root, stack)
    (root / "scope.json").write_text(
        json.dumps({"thread": thread, "project": str(project), "route": route})
    )
    subprocess.run(
        [harness, "--exact", "client::fixture::native_continuity_approval", "--ignored"],
        check=True,
        timeout=180,
        env=dict(env, **reach),
    )
    assert not admin(state_dir, {"type": "status"})["devices"], (
        "native approval fixture did not revoke its device"
    )


def stream_continuity(host_state, root, env, harness, project, route, stack):
    """Create Beta's first session and witness its split turn from a signed client."""
    state_dir, root, reach = paired_host(host_state, root, stack)
    (root / "stream.json").write_text(
        json.dumps({"project": str(project), "route": route})
    )
    process = subprocess.Popen(
        [harness, "--exact", "client::fixture::native_continuity_stream", "--ignored"],
        env=dict(env, **reach),
    )

    def reap(exc_type, _exc_value, _traceback):
        if exc_type is not None and process.poll() is None:
            process.terminate()
        try:
            code = process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            if exc_type is None:
                raise
            return
        if exc_type is None:
            assert code == 0, f"native stream fixture exited {code}"
            assert not admin(state_dir, {"type": "status"})["devices"], (
                "native stream fixture did not revoke its device"
            )

    stack.push(reap)
    return process, root / "thread", root / "witness"


def stop_continuity(host_state, root, env, harness, thread, project, route, stack):
    """Confirm YOLO, restore Default and stop a pending turn from a signed client."""
    if not thread:
        raise AssertionError("Expected an exact thread")
    state_dir, root, reach = paired_host(host_state, root, stack)
    (root / "scope.json").write_text(
        json.dumps({"thread": thread, "project": str(project), "route": route})
    )
    process = subprocess.Popen(
        [harness, "--exact", "client::fixture::native_continuity_stop", "--ignored"],
        env=dict(env, **reach),
    )

    def reap(exc_type, _exc_value, _traceback):
        if exc_type is not None and process.poll() is None:
            process.terminate()
        try:
            code = process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            if exc_type is None:
                raise
            return
        if exc_type is None:
            assert code == 0, f"native stop fixture exited {code}"
            assert not admin(state_dir, {"type": "status"})["devices"], (
                "native stop fixture did not revoke its device"
            )

    stack.push(reap)
    return process, root / "witness", root / "default", root / "stop"


def terminal_continuity(host_state, root, env, harness, thread, project, route, stack):
    """Preview, run, reattach and close the exact stock thread, then continue it."""
    if not thread:
        raise AssertionError("Expected an exact thread")
    state_dir, root, reach = paired_host(host_state, root, stack, terminal=True)
    (root / "terminal.json").write_text(
        json.dumps({"thread": thread, "project": str(project), "route": route})
    )
    process = subprocess.Popen(
        [harness, "--exact", "client::fixture::native_continuity_terminal", "--ignored"],
        env=dict(env, **reach),
    )

    def reap(exc_type, _exc_value, _traceback):
        if exc_type is not None and process.poll() is None:
            process.terminate()
        try:
            code = process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            if exc_type is None:
                raise
            return
        if exc_type is None:
            assert code == 0, f"native terminal fixture exited {code}"
            assert not admin(state_dir, {"type": "status"})["devices"], (
                "native terminal fixture did not revoke its device"
            )

    stack.push(reap)
    return process, root / "witness"


def run(host, cli, harness, stock=None):
    with tempfile.TemporaryDirectory(prefix="ox-native-") as tmp, ExitStack() as stack:
        root = Path(tmp)
        (root / "workspace").mkdir()
        home = root / "home"
        package = root / "bin"
        if stock:
            from claude_stock_session import setup
            from stock_session import Fixture
            codex, claude = stock
            _, env = setup(root, claude, stack)
            (package / "codex").symlink_to(codex)
            vendor = ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
            vendor.mode = "allow"
            managed_server(stack, vendor)
            with (Path(env["CODEX_HOME"]) / "codeox.toml").open("a") as cfg:
                cfg.write('[providers.garden]\nname="Garden"\nwire_api="chat_completions"\n'
                          f'base_url="http://127.0.0.1:{vendor.server_port}/v1"\n'
                          'env_key="OX_FIXTURE_KEY"\ndiscovery=false\n'
                          '[[providers.garden.models]]\nid="demo"\ncontext_window=131072\n')
            env.update(OX_FIXTURE_KEY="fixture-only", OX_TEST_STOCK_TURNS="1")
        else:
            package.mkdir()
            home.mkdir()
            env = local_environment(home, package)
        # The host locates the settings helper beside its own binary.
        for src, name in [(host, "ox-host"), (cli, "ox")]:
            shutil.copy2(src, package / name)
        env.update(XDG_STATE_HOME=str(root / "state"), XDG_CONFIG_HOME=str(home / "config"),
                   XDG_DATA_HOME=str(home / "data"), OX_NO_BACKGROUND_UPDATE="1")
        # Run the packaged public CLI before first startup, then exercise the
        # live admin commands. The host requires an owner-only state directory.
        def host_cli(command, *args):
            return subprocess.check_output([package / "ox", "host", command, *args],
                                           env=env, text=True, timeout=10).strip()
        assert host_cli("policy", "set", "always-write") == "Default: Write"
        assert host_cli("policy") == "Default: Write"
        assert host_cli("policy", "set", "default-write") == "Default: Write"
        assert host_cli("policy", "set", "follow-interface") == "Follow interface"
        stack.enter_context(session_host(package / "ox-host", root, env))
        host_state = Path(env["OX_HOST_STATE_DIR"])
        wait(lambda: admin_socket(host_state).exists())
        parent_inventory(env, root, (host_state / "host-id").read_text().strip())
        assert host_cli("name", "Studio") == host_cli("name") == "Studio"
        assert host_cli("labels", "set", "build") == host_cli("labels") == "build"
        origin, iroh_addr = key_on(host_state)
        invitation = invite(host_state, terminal=True)
        (root / "code").write_text(invitation["short_code"])
        (root / "host-id").write_text((host_state / "host-id").read_text())
        subprocess.run([harness, "--exact", "client::fixture::native_desktop", "--ignored"],
                       check=True, timeout=300 if stock else 60,
                       env=dict(env, **client_env(origin, iroh_addr, OX_TEST_NATIVE_DIR=tmp)))
        if stock:
            for runtime in ("claude", "codex"):
                assert (root / "workspace" / runtime / "approved.txt").read_text().strip() == "accepted"
            print("PASS stock Claude and Codex command approvals, fixed starts, YOLO review across reconnect and lower-mode resume", flush=True)
        assert not admin(host_state, {"type": "status"})["devices"]
        assert "fixture-native-brave" in (Path(env["CODEX_HOME"]) / "ox-api-keys.json").read_text()
        print("PASS native manual pairing, signed key import, host identity on reconnect, "
              "remote interactive shells, login review and exit, device revocation", flush=True)


def check_pairing_restart(previous_host, host, cli, harness):
    with tempfile.TemporaryDirectory(prefix="ox-native-restart-") as tmp, ExitStack() as stack:
        root = Path(tmp)
        home, package = root / "home", root / "bin"
        home.mkdir()
        package.mkdir()
        executable = package / "ox-host"
        shutil.copy2(previous_host, executable)
        shutil.copy2(cli, package / "ox")
        env = local_environment(home, package)
        env.update(XDG_STATE_HOME=str(root / "state"), XDG_CONFIG_HOME=str(home / "config"),
                   XDG_DATA_HOME=str(home / "data"), OX_NO_BACKGROUND_UPDATE="1")

        def native(phase, origin, iroh_addr):
            subprocess.run(
                [harness, "--exact", "client::fixture::native_pairing_restart", "--ignored"],
                check=True, timeout=60,
                env=dict(env, OX_TEST_NATIVE_RESTART_PHASE=phase,
                         **client_env(origin, iroh_addr, OX_TEST_NATIVE_DIR=tmp)),
            )

        with session_host(executable, root, env):
            state = Path(env["OX_HOST_STATE_DIR"])
            wait(lambda: admin(state, {"type": "status"}))
            origin, iroh_addr = key_on(state)
            invitation = invite(state, terminal=True)
            (root / "code").write_text(invitation["short_code"])
            (root / "host-id").write_text((state / "host-id").read_text())
            native("pair", origin, iroh_addr)
            device, = admin(state, {"type": "status"})["devices"]
        (root / "code").unlink()

        # Replace the installed binary atomically, as an upgrade does.
        replacement = executable.with_name("ox-host.next")
        shutil.copy2(host, replacement)
        replacement.replace(executable)
        with session_host(executable, root, env):
            # The host answers on the same key after the restart, on a new
            # local socket.
            status = wait(lambda: (reply := admin(state, {"type": "status"}))
                          .get("iroh_sockets") and reply)
            assert status["enabled"] and status["iroh"] == origin, status
            assert [row["id"] for row in status["devices"]] == [device["id"]]
            _, iroh_addr = key_on(state)
            native("reconnect", origin, iroh_addr)
            assert not admin(state, {"type": "status"})["devices"]
        print("PASS signed native pairing reopened after host restart and could revoke itself", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ["host", "cli", "harness"]:
        parser.add_argument(name, type=Path)
    parser.add_argument("--stock", nargs=2, type=Path, metavar=("CODEX", "CLAUDE"))
    parser.add_argument("--key-copy-host", type=Path,
                        help="ox-host test binary that dials fixture hosts by their local sockets")
    parser.add_argument("--previous-host", type=Path,
                        help="start the restart check with this older host binary")
    args = parser.parse_args()
    host, cli, harness = (path.resolve() for path in (args.host, args.cli, args.harness))
    run(host, cli, harness, [path.resolve() for path in args.stock] if args.stock else None)
    check_pairing_restart((args.previous_host or host).resolve(), host, cli, harness)
    if args.key_copy_host:
        from native_key_copy import run as run_key_copy
        run_key_copy(host, cli, harness, args.key_copy_host.resolve())
