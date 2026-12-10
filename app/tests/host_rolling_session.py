"""A new conversation in an occupied project and route must use the selected release.

Run on Linux with two ox-host binaries, an ox helper, and stock Claude Code.
The provider and both installations are disposable. The launcher records the
actual host executable in its process ancestry when it starts native Claude.
"""
from contextlib import ExitStack
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time

from claude_stock_session import setup
from host_fixture import session_host
from host_upgrade_session import hello, ready, finish


def install(store, name, host, ox, trace):
    generation = store / name
    bin_dir = generation / "ox-desktop"
    bin_dir.mkdir(parents=True)
    shutil.copy2(host, bin_dir / "ox-host")
    version = subprocess.check_output([host, "--version"], text=True).strip().split()[-1]
    (generation / ".ready").write_text(version)
    (generation / ".in-use").touch()
    helper = bin_dir / "ox"
    helper.write_text(f"""#!/bin/sh
if [ "$1" = claude ]; then
    pid=$PPID
    while [ "$pid" -gt 1 ]; do
        exe=$(readlink "/proc/$pid/exe") || break
        case "$exe" in
            */ox-host) printf '%s\\n' "$exe" >> {shlex.quote(str(trace))}; break ;;
        esac
        pid=$(awk '/^PPid:/ {{print $2}}' "/proc/$pid/status")
    done
fi
exec {shlex.quote(str(ox))} "$@"
""")
    helper.chmod(0o755)
    return bin_dir / "ox-host"


def run(root, before, after, ox, claude, private):
    with ExitStack() as resources:
        provider, env = setup(root, claude, resources)
        env.update(XDG_STATE_HOME=str(root / "state"), OX_NO_BACKGROUND_UPDATE="1",
                   ENABLE_TOOL_SEARCH="false")
        store = root / ".ox-desktop"
        launches = root / "launches"
        old = install(store, "release-" + "a"*64, before, ox, launches)
        new = install(store, "release-" + "b"*64, after, ox, launches)
        (store / "headless").touch()
        (store / "current").symlink_to(old.parent.parent)
        (root / "bin/ox").symlink_to(ox)
        held, release, second = threading.Event(), threading.Event(), threading.Event()

        def respond(body, prompt):
            if prompt.startswith("FIRST-RELEASE"):
                held.set()
                release.wait(90)
            if prompt.startswith("SECOND-RELEASE"):
                second.set()
            return [{"type": "text", "text": "completed " + prompt[:20]}]

        provider.script = respond
        scope = {"project": str(root / "Beta"), "route": {"runtime": "claude", "billing": {"api": "fixture/demo"}}}
        log = resources.enter_context((root / "host.log").open("w"))
        with session_host(old, root, env, log):
            resources.callback(release.set)
            client, identity = hello(env["OX_HOST_SOCKET"])
            ready(client, scope)
            client.act(scope, "first", {"send_text": [None, "FIRST-RELEASE hold this reply"]})
            first_id = client.until(lambda f: f.get("id") == "first" and f["type"] == "opened")["thread"]
            assert held.wait(30), "first turn never reached the provider"
            assert str(old) in launches.read_text().splitlines()
            (store / "previous").symlink_to(old.parent.parent)
            (store / "selected").symlink_to(new.parent.parent)
            (store / "selected").replace(store / "current")
            def command(*args):
                return subprocess.check_output([old, "update", "--socket", env["OX_HOST_SOCKET"],
                      "--state-dir", env["OX_HOST_STATE_DIR"], *args], env=env, text=True, timeout=10)
            command("when-idle")
            deadline = time.monotonic() + 15
            while "Waiting" not in (status := command("status")) and "new conversations" not in status.lower():
                assert time.monotonic() < deadline, status
                time.sleep(.1)
            previous_launches = len(launches.read_text().splitlines())
            endpoint = env["OX_HOST_SOCKET"]
            if private:
                endpoint = str(Path(endpoint).with_name("generation.sock"))
                proc = subprocess.Popen([new, "session-generation", "--socket", endpoint, "--state-dir", env["OX_HOST_STATE_DIR"]], env=env, stderr=log)
                def stop_private():
                    if proc.poll() is None:
                        proc.terminate()
                    proc.wait(timeout=10)
                resources.callback(stop_private)
                until = time.monotonic() + 10
                while not Path(endpoint).exists():
                    assert proc.poll() is None and time.monotonic() < until
                    time.sleep(.01)
            phone, successor = hello(endpoint)
            assert identity["host"]["id"] == successor["host"]["id"]
            ready(phone, scope)
            try:
                phone.act(scope, "second", {"send_text": [None, "SECOND-RELEASE start immediately"]})
                response = phone.until(lambda f: f.get("id") == "second" and f["type"] in ("opened", "error"))
                assert response["type"] == "opened" and response["thread"] != first_id, response
                assert second.wait(20), "second conversation waited for the first turn to finish"
                native_hosts = launches.read_text().splitlines()[previous_launches:]
                assert str(new) in native_hosts and str(old) not in native_hosts, (new, native_hosts)
                print("Second conversation ran on the new release before the first completed", flush=True)
                release.set()
                finish(client, scope)
                print("First conversation completed on the old release", flush=True)
            finally:
                release.set()
                phone.close()
                client.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="ox-rolling-") as directory:
        args = list(sys.argv[1:])
        private = "--private" in args
        if private:
            args.remove("--private")
        run(Path(directory), *(Path(arg).resolve() for arg in args), private=private)
