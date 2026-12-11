"""Crash and roll back in the middle of a rolling host update, with stock Claude Code.

    python3 app/tests/host_rolling_recovery.py NEW_HOST OX CLAUDE [PREVIOUS_HOST]

With the real host, OX helper and installed Claude Code against a local
Messages API, the fixture:

- holds a turn on the primary, stages a second copy of the release beside it
  and holds the first turn of a conversation there too, then kills the second
  engine with SIGKILL before Claude Code has saved the prompt. The next client
  connection starts it again, the retried start is not replayed, and the
  conversation continues on the restarted engine;
- kills the primary with SIGKILL while both run a turn: a crash during the
  switch. Every engine and native client stops with it: no orphan keeps writing
  either ledger. The login service's restart starts the selected package, the
  second engine's own release, which takes that engine's conversations over
  before it serves. Both conversations are listed and neither is still running,
  a retried request is not sent again, and the second conversation continues on
  the primary;
- with PREVIOUS_HOST, a published release from before rolling handoffs: stages
  another release beside a busy primary, holds a turn on it and selects the
  previous release. The primary waits until both turns finish, then stops the
  second engine and becomes the previous release, which reads its own ledger
  and keeps the second engine's for later. Selecting a rolling release again
  takes the second engine's conversation over, and it continues.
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

        def ran_on_primary(since, primary):
            pids = launcher_pids(launches, since)
            return pids and all(pid == primary.pid for pid in pids)

        def sole(primary):
            return not engines(primary.pid) and not selection.exists()

        # 1. Kill the second engine during a turn, while the primary runs one too.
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
        wait(
            lambda: "New conversations use" in update(first, "status"),
            15,
            lambda: update(first, "status"),
        )
        phone, _ = connect(endpoint)
        ready(phone, scope)
        # Killed during its first turn, before Claude Code saved the prompt.
        two = hold("HOLD-TWO")
        count = len(launched(launches))
        phone.act(scope, "two", {"send_text": [None, "HOLD-TWO on the second engine"]})
        t2 = opened(phone, "two")["thread"]
        assert two[0].wait(30), "The second conversation waited for the first turn"
        assert ran_on_second_engine(count, primary), launches.read_text()
        [engine] = engines(primary.pid)
        children = descendants(engine) | {engine}
        os.kill(engine, signal.SIGKILL)
        assert not wait_gone(children, 20), "The second engine's clients outlived it"
        two[1].set()
        phone.close()
        phone, _ = connect(endpoint)
        wait(lambda: engines(primary.pid), 15, "The second engine was not started again")
        state = ready(phone, scope)
        assert row(state, t2) and row(state, t2)["status"] != "running", row(state, t2)
        phone.act(scope, "two", {"send_text": [None, "HOLD-TWO on the second engine"]})
        assert opened(phone, "two").get("thread") == t2
        time.sleep(1)
        assert sum(p.startswith("HOLD-TWO") for p in deliveries) == 1, deliveries
        four = hold("HOLD-FOUR")
        count = len(launched(launches))
        phone.act(scope, "four", {"send_text": [t2, "HOLD-FOUR on the second engine"]})
        answer = opened(phone, "four")
        assert answer["type"] != "error", answer
        assert four[0].wait(30), "The turn never reached the provider"
        assert ran_on_second_engine(count, primary), launches.read_text()
        journals = next((root / "codex/ox-clients/claude/projects").iterdir())
        journal = journals / (t2.rsplit(":", 1)[-1] + ".jsonl")
        if answer["type"] == "opened":
            # Claude Code had not saved the prompt, so nothing could resume it: the
            # message started a new conversation, and the first says why.
            t4 = answer["thread"]
            assert t4 != t2, answer
            # Older Claude Code releases write no journal before the prompt.
            assert not journal.exists() or '"type":"user"' not in journal.read_text(), "Claude Code saved the prompt"
            detail = phone.details.get((json.dumps(state["scope"], sort_keys=True), t2)) or {}
            assert "cut off" in str(detail.get("error")), detail
            print("Claude Code had not saved the first prompt: the message started a new conversation", flush=True)
        else:
            t4 = t2
        print("A killed second engine came back, the retry was not replayed and the conversation continued", flush=True)

        # 2. Kill the primary while both releases run a turn: the crash during a
        # switch. The login service starts the selected release, which is the
        # second engine's own, so it takes that engine's conversations over.
        children = descendants(primary.pid)
        os.kill(primary.pid, signal.SIGKILL)
        primary.wait(timeout=5)
        client.close()
        phone.close()
        assert not (alive := wait_gone(children, 20)), f"Processes outlived the killed host: {alive}"
        one[1].set()
        four[1].set()
        print("A killed primary took its second engine and native clients with it", flush=True)
        primary = start()
        client, again = connect(endpoint)
        assert again["host"]["id"] == identity["host"]["id"]
        assert sole(primary), "The restarted primary did not take the second engine over"
        state = ready(client, scope)
        rows = {t: row(state, t) for t in (t1, t2, t4)}
        assert all(rows.values()), state["sessions"]
        assert all(r["status"] != "running" for r in rows.values()), rows
        client.act(scope, "four", {"send_text": [t2, "HOLD-FOUR on the second engine"]})
        assert opened(client, "four").get("thread", t4) == t4
        time.sleep(1)
        assert sum(p.startswith("HOLD-FOUR") for p in deliveries) == 1, deliveries
        count = len(launched(launches))
        client.act(scope, "after-crash", {"send_text": [t4, "AFTER-CRASH continue"]})
        finish(client, scope)
        assert ran_on_primary(count, primary), launches.read_text()
        print("After the restart the primary listed both conversations, did not replay the retry and continued the second", flush=True)

        if old is None:
            client.close()
            return
        # 3. Roll back to the previous published release while the second engine
        # runs a turn, then update again.
        six = hold("HOLD-SIX")
        client.act(scope, "six", {"send_text": [t1, "HOLD-SIX on the primary"]})
        opened(client, "six")
        assert six[0].wait(30)
        select(first)
        update(second, "when-idle")
        wait(
            lambda: "New conversations use" in update(second, "status"),
            15,
            lambda: update(second, "status"),
        )
        five = hold("HOLD-FIVE")
        count = len(launched(launches))
        client.act(scope, "five", {"send_text": [None, "HOLD-FIVE on the second engine"]})
        t5 = opened(client, "five")["thread"]
        assert five[0].wait(30)
        assert ran_on_second_engine(count, primary), launches.read_text()
        select(old)
        update(second, "when-idle")
        six[1].set()
        time.sleep(5)
        assert Path(f"/proc/{primary.pid}/exe").resolve() == second, "Switched during a turn"
        status = update(second, "status")
        assert "other release" in status, status
        five[1].set()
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
        assert row(state, t1) and row(state, t2), state["sessions"]
        assert not engines(primary.pid), "The second engine outlived the switch"
        assert selection.exists(), "The previous release lost the saved selection"
        print("The previous release took over after the second engine finished its turn", flush=True)
        select(second)
        update(old, "when-idle")
        wait(lambda: Path(f"/proc/{primary.pid}/exe").resolve() == second, 30, "No update")
        client.close()
        client, _ = connect(endpoint)
        assert sole(primary), "The updated primary did not take the second engine over"
        state = ready(client, scope)
        assert all(row(state, t) for t in (t1, t2, t5)), state["sessions"]
        count = len(launched(launches))
        client.act(scope, "after-rollback", {"send_text": [t5, "AFTER-ROLLBACK continue"]})
        finish(client, scope)
        assert ran_on_primary(count, primary), launches.read_text()
        client.close()
        print("Updating again took the second engine's conversation over, and it continued", flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="ox-rolling-recovery-") as directory:
        run(Path(directory).resolve(), *(Path(arg).resolve(strict=True) for arg in sys.argv[1:]))
