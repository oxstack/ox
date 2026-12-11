"""Crash and roll back in the middle of a rolling host update, with stock Claude Code.

    python3 app/tests/host_rolling_recovery.py NEW_HOST OX CLAUDE [PREVIOUS_HOST]

With the real host, OX helper and installed Claude Code against a local
Messages API, the fixture:

- holds a turn on the primary, stages a second copy of the release beside it
  and holds a turn there too, then kills the primary with SIGKILL during that
  switch. Every engine and native client stops with it: no orphan keeps writing
  either ledger. The login service's restart starts the selected package, which
  starts the second engine again from the saved selection. Both conversations
  are listed and neither is still running, a retried start returns the thread it
  opened instead of sending the prompt again, and a new turn in the second
  conversation runs on the second engine;
- kills the second engine with SIGKILL during a turn. The next client connection
  starts it again, the retried request is not replayed, and the conversation
  continues on the restarted engine;
- with PREVIOUS_HOST, a published release from before rolling handoffs: holds a
  turn on the second engine and selects the previous release. The primary keeps
  running until that turn finishes, then retires the second engine and becomes
  the previous release, which reads the session ledger. Selecting a rolling
  release again brings the second engine's conversation back, and it continues.
"""

from contextlib import ExitStack
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

from claude_stock_session import setup
from host_fixture import descendants, wait_gone
from host_rolling_session import install, launched, launcher_pids
from host_upgrade_session import hello, ready, finish


def wait(condition, seconds, message):
    until = time.monotonic() + seconds
    while not (result := condition()):
        assert time.monotonic() < until, message() if callable(message) else message
        time.sleep(0.05)
    return result


def engines(pid):
    """Second engines below the primary."""
    found = []
    for child in descendants(pid):
        try:
            if b"session-generation" in Path(f"/proc/{child}/cmdline").read_bytes():
                found.append(child)
        except FileNotFoundError:
            pass
    return found


def connect(endpoint, seconds=25):
    def attempt():
        try:
            return hello(endpoint)
        except (FileNotFoundError, ConnectionRefusedError, ConnectionResetError):
            return None

    return wait(attempt, seconds, "The host did not answer")


def row(state, thread):
    return next((r for r in state["sessions"] if r["id"] == thread), None)


def run(root, new, ox, claude, previous=None):
    with ExitStack() as resources:
        provider, env = setup(root, claude, resources)
        env.update(
            XDG_STATE_HOME=str(root / "state"),
            OX_NO_BACKGROUND_UPDATE="1",
            ENABLE_TOOL_SEARCH="false",
        )
        store = root / ".ox-desktop"
        launches = root / "launches"
        first = install(store, "release-" + "a" * 64, new, ox, launches)
        second = install(store, "release-" + "b" * 64, new, ox, launches)
        old = previous and install(store, "release-" + "0" * 64, previous, ox, launches)
        (store / "headless").touch()
        (store / "current").symlink_to(first.parent.parent)
        (root / "bin/ox").symlink_to(ox)

        holds = {}
        deliveries = []

        def hold(prefix):
            holds[prefix] = (threading.Event(), threading.Event())
            resources.callback(holds[prefix][1].set)
            return holds[prefix]

        def respond(body, prompt):
            deliveries.append(prompt)
            for prefix, (reached, release) in list(holds.items()):
                if prompt.startswith(prefix):
                    reached.set()
                    release.wait(90)
            return [{"type": "text", "text": "completed " + prompt[:20]}]

        provider.script = respond
        scope = {
            "project": str(root / "Beta"),
            "route": {"runtime": "claude", "billing": {"api": "fixture/demo"}},
        }
        state_dir = root / "state/ox/host"
        state_dir.mkdir(mode=0o700, parents=True)
        runtime = resources.enter_context(
            tempfile.TemporaryDirectory(prefix="ox-recovery-", dir="/tmp")
        )
        endpoint = str(Path(runtime) / "host.sock")
        env.update(OX_HOST_SOCKET=endpoint, OX_HOST_STATE_DIR=str(state_dir))
        log = resources.enter_context((root / "host.log").open("w"))
        hosts = []

        def start():
            """What the login service runs: the selected package's host."""
            binary = store / "current/ox-desktop/ox-host"
            proc = subprocess.Popen(
                [binary, "run", "--socket", endpoint, "--state-dir", state_dir],
                env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                start_new_session=True,
            )
            hosts.append(proc)
            return proc

        def stop_all():
            for proc in hosts:
                if proc.poll() is None:
                    children = descendants(proc.pid)
                    proc.terminate()
                    proc.wait(timeout=15)
                    assert not wait_gone(children), "Processes outlived the host"

        resources.callback(stop_all)

        def select(release):
            running = (store / "current").resolve()
            for name, target in (("previous", running), ("current", release.parent.parent)):
                link = store / f"{name}.next"
                link.unlink(missing_ok=True)
                link.symlink_to(target)
                link.replace(store / name)

        def update(binary, *args):
            return subprocess.check_output(
                [binary, "update", "--socket", endpoint, "--state-dir", state_dir, *args],
                env=env, text=True, timeout=15,
            )

        def opened(client, key):
            frame = client.until(
                lambda f: f.get("id") == key and f["type"] in ("opened", "error", "ack")
            )
            return frame

        def ran_on_second_engine(since, primary):
            pids = launcher_pids(launches, since)
            return pids and all(pid != primary.pid for pid in pids)

        # 1. Kill the primary while both releases run a turn.
        primary = start()
        client, identity = connect(endpoint)
        ready(client, scope)
        one = hold("HOLD-ONE")
        client.act(scope, "one", {"send_text": [None, "HOLD-ONE on the primary"]})
        t1 = opened(client, "one")["thread"]
        assert one[0].wait(30), "The first turn never reached the provider"
        select(second)
        update(first, "when-idle")
        selection = state_dir / "session-generation.json"
        wait(selection.exists, 15, lambda: update(first, "status"))
        phone, _ = connect(endpoint)
        ready(phone, scope)
        two = hold("HOLD-TWO")
        count = len(launched(launches))
        phone.act(scope, "two", {"send_text": [None, "HOLD-TWO on the second engine"]})
        t2 = opened(phone, "two")["thread"]
        assert two[0].wait(30), "The second conversation waited for the first turn"
        assert ran_on_second_engine(count, primary), launches.read_text()
        children = descendants(primary.pid)
        assert engines(primary.pid), "No second engine ran"
        os.kill(primary.pid, signal.SIGKILL)
        primary.wait(timeout=5)
        client.close()
        phone.close()
        assert not (alive := wait_gone(children, 20)), f"Processes outlived the killed host: {alive}"
        one[1].set()
        two[1].set()
        print("A killed primary took its second engine and native clients with it", flush=True)

        primary = start()
        client, again = connect(endpoint)
        assert again["host"]["id"] == identity["host"]["id"]
        state = ready(client, scope)
        rows = {t: row(state, t) for t in (t1, t2)}
        assert all(rows.values()), state["sessions"]
        assert all(r["status"] != "running" for r in rows.values()), rows
        assert engines(primary.pid), "The selection did not start the second engine again"
        client.act(scope, "two", {"send_text": [None, "HOLD-TWO on the second engine"]})
        replay = opened(client, "two")
        assert replay.get("thread") == t2, replay
        assert sum(p.startswith("HOLD-TWO") for p in deliveries) == 1, deliveries
        count = len(launched(launches))
        client.act(scope, "after-crash", {"send_text": [t2, "AFTER-CRASH continue"]})
        finish(client, scope)
        assert ran_on_second_engine(count, primary), launches.read_text()
        print("After the restart both conversations were listed, the retry was not replayed and the second continued on its engine", flush=True)

        # 2. Kill the second engine during a turn.
        three = hold("HOLD-THREE")
        client.act(scope, "three", {"send_text": [t2, "HOLD-THREE on the second engine"]})
        opened(client, "three")
        assert three[0].wait(30), "The turn never reached the provider"
        [engine] = engines(primary.pid)
        children = descendants(engine) | {engine}
        os.kill(engine, signal.SIGKILL)
        assert not wait_gone(children, 20), "The second engine's clients outlived it"
        three[1].set()
        client.close()
        client, _ = connect(endpoint)
        wait(lambda: engines(primary.pid), 15, "The second engine was not started again")
        state = ready(client, scope)
        assert row(state, t2) and row(state, t2)["status"] != "running", row(state, t2)
        client.act(scope, "three", {"send_text": [t2, "HOLD-THREE on the second engine"]})
        opened(client, "three")
        time.sleep(1)
        assert sum(p.startswith("HOLD-THREE") for p in deliveries) == 1, deliveries
        count = len(launched(launches))
        client.act(scope, "after-engine", {"send_text": [t2, "AFTER-ENGINE continue"]})
        finish(client, scope)
        assert ran_on_second_engine(count, primary), launches.read_text()
        print("A killed second engine came back, the retry was not replayed and the conversation continued", flush=True)

        if old is None:
            client.close()
            return
        # 3. Roll back to the previous published release, then update again.
        five = hold("HOLD-FIVE")
        client.act(scope, "five", {"send_text": [t2, "HOLD-FIVE on the second engine"]})
        opened(client, "five")
        assert five[0].wait(30)
        select(old)
        update(second, "when-idle")
        time.sleep(5)
        assert Path(f"/proc/{primary.pid}/exe").resolve() == second, "Switched during a turn"
        status = update(second, "status")
        assert "other release" in status, status
        five[1].set()
        finish(client, scope)
        wait(
            lambda: Path(f"/proc/{primary.pid}/exe").resolve() == old,
            30,
            lambda: update(second, "status"),
        )
        client.close()
        client, back = connect(endpoint)
        assert back["host"]["id"] == identity["host"]["id"]
        assert back["host"]["version"] == subprocess.check_output(
            [previous, "--version"], text=True
        ).split()[-1], back["host"]
        state = ready(client, scope)
        assert row(state, t1), state["sessions"]
        assert not engines(primary.pid), "The second engine outlived the switch"
        assert selection.exists(), "The previous release lost the saved selection"
        print("The previous release took over after the second engine finished its turn", flush=True)
        select(first)
        update(old, "when-idle")
        wait(lambda: Path(f"/proc/{primary.pid}/exe").resolve() == first, 30, "No update")
        client.close()
        client, _ = connect(endpoint)
        state = ready(client, scope)
        assert row(state, t1) and row(state, t2), state["sessions"]
        count = len(launched(launches))
        client.act(scope, "after-rollback", {"send_text": [t2, "AFTER-ROLLBACK continue"]})
        finish(client, scope)
        assert ran_on_second_engine(count, primary), launches.read_text()
        client.close()
        print("Updating again brought the second engine's conversation back", flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="ox-rolling-recovery-") as directory:
        run(Path(directory).resolve(), *(Path(arg).resolve(strict=True) for arg in sys.argv[1:]))
