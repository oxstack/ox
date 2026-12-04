"""Exercise the native desktop client over TLS against a disposable headless host."""
import argparse
import json
import socket
from contextlib import ExitStack
from http.server import ThreadingHTTPServer
from pathlib import Path
import shutil
import ssl
import subprocess
import sys
import tempfile

from tailnet_fixture import Forward, ThreadedTCP, admin, admin_socket, managed_server, wait
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tests"))
from host_fixture import session_host


def certificate(root, hostname="studio.fixture.ts.net"):
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=root, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj",
            "/CN=OX native fixture CA", "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign",
            "-addext", "subjectKeyIdentifier=hash",
            "-keyout", "ca.key", "-out", "ca.pem")
    openssl("req", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={hostname}",
            "-keyout", "server.key", "-out", "server.csr")
    (root / "extensions").write_text("basicConstraints=critical,CA:FALSE\n"
                                     f"subjectAltName=DNS:{hostname}\n"
                                     "authorityKeyIdentifier=keyid,issuer\n"
                                     "subjectKeyIdentifier=hash\n"
                                     "extendedKeyUsage=serverAuth\n")
    openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-days", "1", "-extfile", "extensions", "-out", "server.pem")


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

            hello = request({"type": "hello", "version": 1})
            assert "worker_inventory" in hello["capabilities"]
            reply = request({"type": "worker_call", "id": "inventory",
                             "caller": {"project": str(project), "runtime": "codex",
                                        "launch": "fixture-list", "session": None},
                             "call": {"op": "list_hosts"}})
            row, = reply["result"]["hosts"]
            assert row["host"]["id"] == host_id
            assert row["parent_host"] and row["has_project"] and row["status"] == "online"


def paired_host(host_state, root, stack, terminal=False):
    """Enable a disposable TLS endpoint and pair one fresh native device."""
    state_dir = Path(host_state)
    root = Path(root)
    if not state_dir.is_dir():
        raise AssertionError("Expected a running disposable session host")
    wait(lambda: admin_socket(state_dir).exists())
    if admin(state_dir, {"type": "status"})["devices"]:
        raise AssertionError("Expected a fresh disposable remote state")
    root.mkdir(parents=True, exist_ok=True)
    public = ThreadedTCP(("127.0.0.1", 0), Forward)
    port = public.server_address[1]
    origin = f"https://studio.fixture.ts.net:{port}"
    public.backend = admin(state_dir, {"type": "enable", "origin": origin, "port": 0})["port"]
    stack.callback(admin, state_dir, {"type": "disable"})

    def revoke():
        for device in admin(state_dir, {"type": "status"})["devices"]:
            admin(state_dir, {"type": "revoke", "id": device["id"]})

    stack.callback(revoke)
    invitation = admin(state_dir, {
        "type": "pair", "login": "phone@example.test", "terminal": terminal,
    })["pairing"]
    (root / "code").write_text(invitation["short_code"])
    (root / "host-id").write_text((state_dir / "host-id").read_text())
    certificate(root)
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.num_tickets = 0
    tls.load_cert_chain(root / "server.pem", root / "server.key")
    public.socket = tls.wrap_socket(public.socket, server_side=True)
    managed_server(stack, public)
    return state_dir, root, origin, port


def approve_continuity(host_state, root, env, harness, thread, project, route, stack):
    """Allow exactly this thread's pending stock prompt from a signed native client."""
    if not thread:
        raise AssertionError("Expected an exact thread")
    state_dir, root, origin, port = paired_host(host_state, root, stack)
    (root / "scope.json").write_text(
        json.dumps({"thread": thread, "project": str(project), "route": route})
    )
    subprocess.run(
        [harness, "--exact", "client::fixture::native_continuity_approval", "--ignored"],
        check=True,
        timeout=180,
        env=dict(
            env,
            OX_TEST_NATIVE_DIR=str(root),
            OX_TEST_LOOPBACK=f"127.0.0.1:{port}",
            OX_TEST_ORIGIN=origin,
        ),
    )
    assert not admin(state_dir, {"type": "status"})["devices"], (
        "native approval fixture did not revoke its device"
    )


def stream_continuity(host_state, root, env, harness, project, route, stack):
    """Create Beta's first session and witness its split turn from a signed client."""
    state_dir, root, origin, port = paired_host(host_state, root, stack)
    (root / "stream.json").write_text(
        json.dumps({"project": str(project), "route": route})
    )
    process = subprocess.Popen(
        [harness, "--exact", "client::fixture::native_continuity_stream", "--ignored"],
        env=dict(
            env,
            OX_TEST_NATIVE_DIR=str(root),
            OX_TEST_LOOPBACK=f"127.0.0.1:{port}",
            OX_TEST_ORIGIN=origin,
        ),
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
    state_dir, root, origin, port = paired_host(host_state, root, stack)
    (root / "scope.json").write_text(
        json.dumps({"thread": thread, "project": str(project), "route": route})
    )
    process = subprocess.Popen(
        [harness, "--exact", "client::fixture::native_continuity_stop", "--ignored"],
        env=dict(
            env,
            OX_TEST_NATIVE_DIR=str(root),
            OX_TEST_LOOPBACK=f"127.0.0.1:{port}",
            OX_TEST_ORIGIN=origin,
        ),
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
    """Preview, run and disconnect the exact stock thread from a signed client, then continue it."""
    if not thread:
        raise AssertionError("Expected an exact thread")
    state_dir, root, origin, port = paired_host(host_state, root, stack, terminal=True)
    (root / "terminal.json").write_text(
        json.dumps({"thread": thread, "project": str(project), "route": route})
    )
    process = subprocess.Popen(
        [harness, "--exact", "client::fixture::native_continuity_terminal", "--ignored"],
        env=dict(
            env,
            OX_TEST_NATIVE_DIR=str(root),
            OX_TEST_LOOPBACK=f"127.0.0.1:{port}",
            OX_TEST_ORIGIN=origin,
        ),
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
        assert host_cli("policy", "set", "always-write") == "Always write"
        assert host_cli("policy") == "Always write"
        assert host_cli("policy", "set", "follow-interface") == "Follow interface"
        stack.enter_context(session_host(package / "ox-host", root, env))
        host_state = Path(env["OX_HOST_STATE_DIR"])
        wait(lambda: admin_socket(host_state).exists())
        parent_inventory(env, root, (host_state / "host-id").read_text().strip())
        assert host_cli("name", "Studio") == host_cli("name") == "Studio"
        assert host_cli("labels", "set", "build") == host_cli("labels") == "build"
        public = ThreadedTCP(("127.0.0.1", 0), Forward)
        port = public.server_address[1]
        origin = f"https://studio.fixture.ts.net:{port}"
        public.backend = admin(host_state, {"type": "enable", "origin": origin, "port": 0})["port"]
        invitation = admin(host_state, {"type": "pair", "login": "phone@example.test",
                                        "terminal": True})["pairing"]
        (root / "code").write_text(invitation["short_code"])
        (root / "host-id").write_text((host_state / "host-id").read_text())
        certificate(root)
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.num_tickets = 0
        tls.load_cert_chain(root / "server.pem", root / "server.key")
        public.socket = tls.wrap_socket(public.socket, server_side=True)
        managed_server(stack, public)
        subprocess.run([harness, "--exact", "client::fixture::native_desktop", "--ignored"],
                       check=True, timeout=300 if stock else 60, env=dict(env, OX_TEST_NATIVE_DIR=tmp,
                       OX_TEST_LOOPBACK=f"127.0.0.1:{port}", OX_TEST_ORIGIN=origin))
        if stock:
            for runtime in ("claude", "codex"):
                assert (root / "workspace" / runtime / "approved.txt").read_text().strip() == "accepted"
            print("PASS stock Claude and Codex command approvals, fixed starts, YOLO review across reconnect and lower-mode resume", flush=True)
        assert not admin(host_state, {"type": "status"})["devices"]
        assert "fixture-native-brave" in (Path(env["CODEX_HOME"]) / "ox-api-keys.json").read_text()
        print("PASS native manual pairing, signed key import, host identity on reconnect, "
              "remote PTY review and exit, device revocation", flush=True)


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
        certificate(root)
        public = ThreadedTCP(("127.0.0.1", 0), Forward)
        port = public.server_address[1]
        origin = f"https://studio.fixture.ts.net:{port}"
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.num_tickets = 0
        tls.load_cert_chain(root / "server.pem", root / "server.key")
        public.socket = tls.wrap_socket(public.socket, server_side=True)
        managed_server(stack, public)

        def native(phase):
            subprocess.run(
                [harness, "--exact", "client::fixture::native_pairing_restart", "--ignored"],
                check=True, timeout=60,
                env=dict(env, OX_TEST_NATIVE_DIR=tmp, OX_TEST_ORIGIN=origin,
                         OX_TEST_LOOPBACK=f"127.0.0.1:{port}", OX_TEST_NATIVE_RESTART_PHASE=phase),
            )

        with session_host(executable, root, env):
            state = Path(env["OX_HOST_STATE_DIR"])
            wait(lambda: admin(state, {"type": "status"}))
            public.backend = admin(state, {"type": "enable", "origin": origin, "port": 0})["port"]
            invitation = admin(state, {"type": "pair", "login": "phone@example.test",
                                       "terminal": True})["pairing"]
            (root / "code").write_text(invitation["short_code"])
            (root / "host-id").write_text((state / "host-id").read_text())
            native("pair")
            device, = admin(state, {"type": "status"})["devices"]
        (root / "code").unlink()

        # Replace the installed binary atomically, as an upgrade does.
        replacement = executable.with_name("ox-host.next")
        shutil.copy2(host, replacement)
        replacement.replace(executable)
        with session_host(executable, root, env):
            status = wait(lambda: admin(state, {"type": "status"}))
            assert status["enabled"] and status["origin"] == origin, status
            assert [row["id"] for row in status["devices"]] == [device["id"]]
            public.backend = status["port"]
            native("reconnect")
            assert not admin(state, {"type": "status"})["devices"]
        print("PASS signed native pairing reopened after host restart and could revoke itself", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ["host", "cli", "harness"]:
        parser.add_argument(name, type=Path)
    parser.add_argument("--stock", nargs=2, type=Path, metavar=("CODEX", "CLAUDE"))
    parser.add_argument("--key-copy-host", type=Path,
                        help="ox-host test binary that enables the disposable peer transport")
    parser.add_argument("--previous-host", type=Path,
                        help="start the restart check with this older host binary")
    args = parser.parse_args()
    host, cli, harness = (path.resolve() for path in (args.host, args.cli, args.harness))
    run(host, cli, harness, [path.resolve() for path in args.stock] if args.stock else None)
    check_pairing_restart((args.previous_host or host).resolve(), host, cli, harness)
    if args.key_copy_host:
        from native_key_copy import run as run_key_copy
        run_key_copy(host, cli, harness, args.key_copy_host.resolve())
