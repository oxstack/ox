"""A new conversation in an occupied project and route must use the selected release.

Run on Linux with two ox-host binaries, an ox helper, and stock Claude Code or
stock Codex:

    python3 app/tests/host_rolling_session.py OLD_HOST NEW_HOST OX CLAUDE_OR_CODEX

The provider and both installations are disposable. A launcher records the
actual host executable and process in its ancestry when it starts the native
client. With Claude the fixture continues through a third release.
"""

from contextlib import ExitStack
import json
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
from host_fixture import descendants, session_host
from host_stock_session import ask, change
from host_upgrade_session import hello, ready, finish
import copy
import uuid


def install(store, name, host, ox, trace):
    generation = store / name
    bin_dir = generation / "ox-desktop"
    bin_dir.mkdir(parents=True)
    shutil.copy2(host, bin_dir / "ox-host")
    version = (
        subprocess.check_output([host, "--version"], text=True).strip().split()[-1]
    )
    (generation / ".ready").write_text(version)
    (generation / ".in-use").touch()
    helper = bin_dir / "ox"
    helper.write_text(f"""#!/bin/sh
if [ "$1 $2" = 'update --stage-host-update' ]; then
    printf '%s\\n' null
    exit 0
fi
if [ "$1" = claude ]; then
    pid=$PPID
    while [ "$pid" -gt 1 ]; do
        exe=$(readlink "/proc/$pid/exe") || break
        case "$exe" in
            */ox-host) printf '%s %s\\n' "$exe" "$pid" >> {shlex.quote(str(trace))}; break ;;
        esac
        pid=$(awk '/^PPid:/ {{print $2}}' "/proc/$pid/status")
    done
fi
exec {shlex.quote(str(ox))} "$@"
""")
    helper.chmod(0o755)
    return bin_dir / "ox-host"


def executable(pid):
    """The name of a process's executable, or None once it has exited: a short-lived
    child, such as a native client's helper, can exit while it is listed."""
    try:
        return Path(f"/proc/{pid}/exe").resolve(strict=True).name
    except (FileNotFoundError, ProcessLookupError, PermissionError):
        return None


def tracked(client):
    """`client`, remembering the cursor of the last frame it read."""
    read = client.read

    def reading():
        frame = read()
        if "cursor" in frame:
            client.cursor = frame["cursor"]
        for update in frame.get("changes", []):
            if update["kind"] in ("state", "timeline_state"):
                client.patched.add(update.get("thread"))
        return frame

    client.patched = set()
    client.read = reading
    return client


def normal(detail):
    """A detail as both sides compare it: a null member reads as a missing one, and
    reviews come with a thread's items, not with its snapshot."""
    if isinstance(detail, dict):
        return {k: normal(v) for k, v in detail.items() if v is not None and k != "reviews"}
    if isinstance(detail, list):
        return [normal(v) for v in detail]
    return detail


def same_details(client, endpoint, scope, threads):
    """The scope and thread details `client` merged from both engines' patches are
    the whole details a new client is sent."""
    until = time.monotonic() + 20
    while True:
        fresh, _ = hello(endpoint)
        try:
            state = ready(fresh, scope)
        finally:
            fresh.close()
        # Both engines answer after the frames they sent before.
        key = uuid.uuid4().hex
        client.send(type="list_processes", id=key)
        client.until(lambda f: f.get("id") == key)
        held = json.dumps(state["scope"], sort_keys=True)
        theirs = [state["detail"]] + [state["transcripts"][t]["detail"] for t in threads]
        ours = [client.details.get(held)] + [client.details.get((held, t)) for t in threads]
        if normal(theirs) == normal(ours):
            return
        assert time.monotonic() < until, (normal(ours), normal(theirs))
        time.sleep(0.5)


def resumed(client, endpoint, scope):
    """`client` closed and reconnected from its last cursor across both engines: the
    replay ends without a snapshot."""
    client.close()
    again, _ = hello(endpoint)
    again = tracked(again)
    again.details = copy.deepcopy(client.details)
    again.open(scope, client.cursor)
    end = again.until(
        lambda f: f["type"] == "snapshot" or (f["type"] == "delta" and not f["changes"])
    )
    assert end["type"] == "delta", "A merged connection could not resume"
    return again


def launched(trace, start=0):
    """The ox-host executable that started each native client, from `start` on."""
    if not trace.exists():
        return []
    return [line.split()[0] for line in trace.read_text().splitlines()[start:]]


def launcher_pids(trace, start=0):
    """The ox-host process that started each native client, from `start` on."""
    if not trace.exists():
        return []
    return [int(line.split()[1]) for line in trace.read_text().splitlines()[start:]]


class PeerExchange:
    """Ask both stock clients to list, then message, the other engine."""

    def __init__(self):
        self.targets = {}
        self.results = {"FIRST-RELEASE": [], "SECOND-RELEASE": []}
        self.received = []

    def respond(self, body, prompt):
        if prompt.startswith("OX session message from "):
            self.received.append(json.loads(prompt.split("\n\n", 1)[1]))
            return
        history = body["messages"]
        side = next((s for s in self.targets if s in str(history[0])), None)
        if side is None:
            return
        results = self.results[side]
        blocks = history[-1]["content"]
        if isinstance(blocks, list):
            results.extend(b["content"] for b in blocks if b["type"] == "tool_result")
        if len(results) >= 2:
            return
        tool, args = "list_ox_sessions", {}
        if results:
            tool = "message_ox_session"
            args = {"thread": self.targets[side], "text": side}
        return [{
            "type": "tool_use", "name": "mcp__ox_workers__" + tool,
            "input": args, "id": "toolu_" + uuid.uuid4().hex[:16],
        }]

    def exercise(self, client, scope, first, second, release, release_second):
        self.targets = {"FIRST-RELEASE": second, "SECOND-RELEASE": first}
        release.set()
        release_second.set()
        answered = set()

        def complete(frame):
            pending = ask(frame)
            if pending and pending["token"] not in answered:
                answered.add(pending["token"])
                client.act(scope, uuid.uuid4().hex,
                           {"answer_ask": [pending["id"], 0]}, pending["token"])
            for side, result in self.results.items():
                if len(result) == 2:
                    target = self.targets[side]
                    listed, receipt = map(json.loads, result)
                    assert target in {row["thread"] for row in listed["sessions"]}, listed
                    assert receipt.get("accepted") and receipt["thread"] == target, receipt
            return len(self.received) >= 2 and all(len(r) == 2 for r in self.results.values())

        client.until(complete)
        for side, target in self.targets.items():
            sender = first if target == second else second
            assert self.received.count({
                "from": f"Claude Code {sender}", "to": f"Claude Code {target}", "text": side
            }) == 1, self.received
        print("Stock Claude Code listed and messaged peers in both directions", flush=True)

    def after_takeover(self, primary, new, selection, endpoint, scope, other_id):
        # Finishing the last held turn releases the scheduled update. Do not
        # signal the primary while it is replacing its executable. Require the
        # new sole engine to serve both outgoing receipts exactly once.
        until = time.monotonic() + 60
        while selection.exists() or Path(f"/proc/{primary.pid}/exe").resolve() != new:
            assert time.monotonic() < until, "Peer conversations were not taken over"
            time.sleep(0.1)
        while True:
            try:
                sole, _ = hello(endpoint)
                break
            except (FileNotFoundError, ConnectionResetError, ConnectionRefusedError):
                assert time.monotonic() < until, "Updated host did not reopen"
                time.sleep(0.05)
        try:
            rows = {row["id"]: row["detail"] for row in ready(sole, scope)["sessions"]}
            # The old connection can close before its final notification.
            # Check the actual completed reply on the new owner instead.
            sole.act(scope, "check-final", {"select_thread": other_id})
            def reopened(frame):
                for update in frame.get("changes", []):
                    if update.get("thread") == other_id:
                        detail = update.get("timeline", update).get("detail", {})
                        if detail.get("ready") and not detail.get("loading"):
                            return True
                return False

            sole.until(reopened)
            last = sole.read_items(scope, other_id)
            assert last and any("completed OTHER-FIRST" in item["text"] for item in last["items"]), last
            for side, target in self.targets.items():
                source = next(t for t in self.targets.values() if t != target)
                outgoing = rows[source].get("session_messages", [])
                assert [msg["text"] for msg in outgoing] == [side], (source, outgoing)
        finally:
            sole.close()
        print("Each outgoing peer message survived takeover once", flush=True)


def run(root, before, after, ox, claude, third=None, peers=None):
    with ExitStack() as resources:
        provider, env = setup(root, claude, resources)
        env.update(
            XDG_STATE_HOME=str(root / "state"),
            OX_NO_BACKGROUND_UPDATE="1",
            ENABLE_TOOL_SEARCH="false",
        )
        store = root / ".ox-desktop"
        launches = root / "launches"
        old = install(store, "release-" + "a" * 64, before, ox, launches)
        new = install(store, "release-" + "b" * 64, after, ox, launches)
        latest = install(store, "release-" + "c" * 64, third or after, ox, launches)
        (store / "headless").touch()
        (store / "current").symlink_to(old.parent.parent)
        (root / "bin/ox").symlink_to(ox)
        held, release, second = threading.Event(), threading.Event(), threading.Event()

        release_second = threading.Event()
        other, release_other = threading.Event(), threading.Event()
        quick, release_quick = threading.Event(), threading.Event()
        deliveries = []

        def respond(body, prompt):
            if prompt.startswith("FIRST-RELEASE"):
                held.set()
                release.wait(90)
            if prompt.startswith("OTHER-FIRST"):
                other.set()
                release_other.wait(90)
            if prompt.startswith("QUICK-NEW"):
                quick.set()
                release_quick.wait(90)
            if prompt.startswith("SECOND-RELEASE"):
                deliveries.append(prompt)
                second.set()
                release_second.wait(90)
            if peers and (tool := peers.respond(body, prompt)):
                return tool
            return [{"type": "text", "text": "completed " + prompt[:20]}]

        provider.script = respond
        scope = {
            "project": str(root / "Beta"),
            "route": {"runtime": "claude", "billing": {"api": "fixture/demo"}},
        }
        log = resources.enter_context((root / "host.log").open("w"))
        with session_host(old, root, env, log) as primary:
            resources.callback(release.set)
            resources.callback(release_second.set)
            resources.callback(release_other.set)
            resources.callback(release_quick.set)
            client, identity = hello(env["OX_HOST_SOCKET"])
            ready(client, scope)
            client.act(
                scope, "first", {"send_text": [None, "FIRST-RELEASE hold this reply"]}
            )
            first_id = client.until(
                lambda f: f.get("id") == "first" and f["type"] == "opened"
            )["thread"]
            assert held.wait(30), "first turn never reached the provider"
            # A second turn on the primary ends while the primary stays busy, so a
            # merged client gets thread patches from both engines.
            client.act(scope, "other", {"send_text": [None, "OTHER-FIRST hold this"]})
            other_id = client.until(
                lambda f: f.get("id") == "other" and f["type"] == "opened"
            )["thread"]
            assert other.wait(30), "the other turn never reached the provider"
            assert str(old) in launched(launches)
            (store / "previous").symlink_to(old.parent.parent)
            (store / "selected").symlink_to(new.parent.parent)
            (store / "selected").replace(store / "current")

            def command(*args):
                return subprocess.check_output(
                    [
                        old,
                        "update",
                        "--socket",
                        env["OX_HOST_SOCKET"],
                        "--state-dir",
                        env["OX_HOST_STATE_DIR"],
                        *args,
                    ],
                    env=env,
                    text=True,
                    timeout=10,
                )

            command("when-idle")
            deadline = time.monotonic() + 15
            state_dir = Path(env["OX_HOST_STATE_DIR"])
            selection = state_dir / "session-generation.json"
            # The selection is written before the bridge follows it, so wait
            # for the host to report it.
            while "New conversations use" not in command("status"):
                assert time.monotonic() < deadline, command("status")
                time.sleep(0.05)
            previous_launches = len(launched(launches))
            endpoint = env["OX_HOST_SOCKET"]
            phone, successor = hello(endpoint)
            phone = tracked(phone)
            assert identity["host"]["id"] == successor["host"]["id"]
            ready(phone, scope)
            try:
                phone.act(
                    scope,
                    "second",
                    {"send_text": [None, "SECOND-RELEASE start immediately"]},
                )
                response = phone.until(
                    lambda f: (
                        f.get("id") == "second" and f["type"] in ("opened", "error")
                    )
                )
                assert (
                    response["type"] == "opened" and response["thread"] != first_id
                ), response
                assert second.wait(20), (
                    "second conversation waited for the first turn to finish"
                )
                native_hosts = launched(launches, previous_launches)
                assert str(new) in native_hosts and str(old) not in native_hosts, (
                    new,
                    native_hosts,
                )
                print(
                    "Second conversation ran on the new release before the first completed",
                    flush=True,
                )

                if peers:
                    peers.exercise(phone, scope, first_id, response["thread"], release, release_second)
                    release_other.set()
                    peers.after_takeover(primary, new, selection, endpoint, scope, other_id)
                    return

                def sees_second(frame):
                    if frame["type"] == "snapshot":
                        return any(
                            row["id"] == response["thread"]
                            for state in frame["scopes"]
                            for row in state["sessions"]
                        )
                    return any(
                        change.get("session", {}).get("id") == response["thread"]
                        or any(
                            row["id"] == response["thread"]
                            for row in change.get("sessions", [])
                        )
                        for change in frame.get("changes", [])
                    )

                client.until(sees_second)
                phone.send(type="list_processes", id="all-generations")
                processes = phone.until(lambda f: f.get("id") == "all-generations")[
                    "processes"
                ]
                threads = {
                    thread for process in processes for thread in process["threads"]
                }
                assert {first_id, response["thread"]}.issubset(threads), threads
                # One turn ends on each engine while both stay busy.
                phone.act(scope, "quick", {"send_text": [None, "QUICK-NEW on the new release"]})
                quick_id = phone.until(
                    lambda f: f.get("id") == "quick" and f["type"] == "opened"
                )["thread"]
                assert quick.wait(30), "the quick turn never reached the provider"
                both = [other_id, quick_id]
                for thread in both:
                    phone.read_items(scope, thread)
                for done, thread in ((release_other, other_id), (release_quick, quick_id)):
                    done.set()
                    phone.until(
                        lambda f: (n := change(f, "notification"))
                        and n["thread"] == thread
                        and n["event"] == "finished"
                    )
                assert set(both) <= phone.patched, (phone.patched, both)
                same_details(phone, endpoint, scope, both)
                phone = resumed(phone, endpoint, scope)
                same_details(phone, endpoint, scope, both)
                print(
                    "A client merged both engines' detail patches and resumed across them",
                    flush=True,
                )
                release.set()
                client.until(
                    lambda f: (n := change(f, "notification"))
                    and n["thread"] == first_id
                    and n["event"] == "finished"
                )
                print("First conversation completed on the old release", flush=True)
                until = time.monotonic() + 25
                while Path(f"/proc/{primary.pid}/exe").resolve() != new:
                    assert time.monotonic() < until, (
                        "The primary never moved to the new release"
                    )
                    time.sleep(0.05)
                while True:
                    try:
                        again, new_hello = hello(env["OX_HOST_SOCKET"])
                        break
                    except (
                        FileNotFoundError,
                        ConnectionRefusedError,
                        ConnectionResetError,
                    ):
                        assert time.monotonic() < until
                        time.sleep(0.05)
                try:
                    assert new_hello["host"]["id"] == identity["host"]["id"]
                    state = ready(again, scope)
                    ids = {row["id"] for row in state["sessions"]}
                    assert {first_id, response["thread"]}.issubset(ids), ids
                    again.act(
                        scope,
                        "second",
                        {"send_text": [None, "SECOND-RELEASE start immediately"]},
                    )
                    replay = again.until(
                        lambda f: (
                            f.get("id") == "second" and f["type"] in ("opened", "error")
                        )
                    )
                    assert replay.get("thread") == response["thread"], replay
                    (store / "next-previous").symlink_to(new.parent.parent)
                    (store / "next-previous").replace(store / "previous")
                    (store / "selected").symlink_to(latest.parent.parent)
                    (store / "selected").replace(store / "current")
                    command("when-idle")
                    until = time.monotonic() + 30
                    while Path(f"/proc/{primary.pid}/exe").resolve() != latest:
                        assert time.monotonic() < until, "Third release did not start"
                        time.sleep(0.05)
                    while True:
                        try:
                            third_client, _ = hello(endpoint)
                            break
                        except (
                            FileNotFoundError,
                            ConnectionResetError,
                            ConnectionRefusedError,
                        ):
                            assert time.monotonic() < until
                            time.sleep(0.05)
                    try:
                        ready(third_client, scope)
                        start_count = len(launched(launches))
                        third_client.act(
                            scope, "third", {"send_text": [None, "THIRD-RELEASE reply"]}
                        )
                        third_client.until(
                            lambda f: f.get("id") == "third" and f["type"] == "opened"
                        )
                        finish(third_client, scope)
                        assert (
                            str(latest)
                            in launched(launches, start_count)
                        )
                        release_second.set()
                        finish(third_client, scope)
                    finally:
                        third_client.close()
                    # Once both engines are idle, the second one retires and the
                    # primary takes its conversations over when it restarts.
                    until = time.monotonic() + 60
                    while selection.exists():
                        assert time.monotonic() < until, command("status")
                        time.sleep(0.1)
                    while True:
                        try:
                            sole, _ = hello(endpoint)
                            break
                        except (
                            FileNotFoundError,
                            ConnectionResetError,
                            ConnectionRefusedError,
                        ):
                            assert time.monotonic() < until
                            time.sleep(0.05)
                    try:
                        assert Path(f"/proc/{primary.pid}/exe").resolve() == latest
                        assert not (state_dir / "session-generations/secondary").exists()
                        assert not any((state_dir / "session-owners-v1").iterdir())
                        assert not [
                            child
                            for child in descendants(primary.pid)
                            if executable(child) == "ox-host"
                        ], "the second engine is still running"
                        ids = {row["id"] for row in ready(sole, scope)["sessions"]}
                        assert {first_id, response["thread"]} <= ids, ids
                        # The retried start is answered from the absorbed receipt.
                        sole.act(
                            scope,
                            "second",
                            {"send_text": [None, "SECOND-RELEASE start immediately"]},
                        )
                        replay = sole.until(
                            lambda f: (
                                f.get("id") == "second"
                                and f["type"] in ("opened", "error")
                            )
                        )
                        assert replay.get("thread") == response["thread"], replay
                        start_count = len(launched(launches))
                        sole.act(
                            scope,
                            "after",
                            {"send_text": [response["thread"], "AFTER-RETIREMENT reply"]},
                        )
                        finish(sole, scope)
                        assert launcher_pids(launches, start_count) == [primary.pid], (
                            launches.read_text()
                        )
                    finally:
                        sole.close()
                    assert len(deliveries) == 1, deliveries
                    print(
                        "The second engine retired into the primary, which continues its conversation",
                        flush=True,
                    )
                finally:
                    again.close()
            finally:
                release_second.set()
                release.set()
                phone.close()
                client.close()


def trace_launches(bin_dir, name, native, trace):
    """Put a `name` on PATH that records its host ancestry and runs `native`."""
    wrapper = bin_dir / name
    wrapper.write_text(f"""#!/bin/sh
pid=$PPID
while [ "$pid" -gt 1 ]; do
    exe=$(readlink "/proc/$pid/exe") || break
    case "$exe" in
        */ox-host) printf '%s %s\\n' "$exe" "$pid" >> {shlex.quote(str(trace))}; break ;;
    esac
    pid=$(awk '/^PPid:/ {{print $2}}' "/proc/$pid/status")
done
exec {shlex.quote(str(native))} "$@"
""")
    wrapper.chmod(0o755)


def run_codex(root, before, after, ox, codex):
    """The same handoff with stock Codex, whose app-server serves a whole scope."""
    from http.server import ThreadingHTTPServer
    from stock_session import Fixture

    first, second = "FIRST-RELEASE hold this reply", "SECOND-RELEASE start immediately"
    held, release, reached = threading.Event(), threading.Event(), threading.Event()
    go_on = threading.Event()
    prompts = []

    def on_turn(body):
        texts = [
            part.get("text", "")
            for message in body["input"]
            if message.get("role") == "user"
            for part in message["content"]
        ]
        prompts.append(texts[-1] if texts else "")
        if texts and texts[-1] == first:
            held.set()
            release.wait(90)
        if texts and texts[-1] == second:
            reached.set()
            go_on.wait(90)

    with ExitStack() as resources:
        provider = resources.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Fixture))
        provider.mode, provider.on_turn = "host-cut", on_turn
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        resources.callback(provider.shutdown)
        resources.callback(release.set)
        resources.callback(go_on.set)
        for name in ("bin", "home", "codex", "project", "state"):
            (root / name).mkdir()
        launches = root / "launches"
        trace_launches(root / "bin", "codex", codex, launches)
        if node := shutil.which("node"):
            (root / "bin/node").symlink_to(node)
        (root / "bin/ox").symlink_to(ox)
        address = f"http://127.0.0.1:{provider.server_port}"
        (root / "codex/codeox.toml").write_text(
            f'[providers.fixture]\nname="Fixture"\nbase_url="{address}/v1"\n'
            'wire_api="responses"\nenv_key="OX_FIXTURE_KEY"\ndiscovery=false\n'
            '[[providers.fixture.models]]\nid="demo"\ncontext_window=131072\n'
        )
        (root / "codex/config.toml").write_text(
            f'chatgpt_base_url="{address}/backend-api"\n'
        )
        env = {
            "PATH": str(root / "bin") + os.pathsep + os.defpath,
            "HOME": str(root / "home"),
            "CODEX_HOME": str(root / "codex"),
            "XDG_STATE_HOME": str(root / "state"),
            "OX_FIXTURE_KEY": "fixture-only",
            "OX_NO_BACKGROUND_UPDATE": "1",
            "NO_PROXY": "127.0.0.1,localhost",
            "LANG": "C",
            "SHELL": "/bin/sh",
        }
        for key in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
            env[key] = env[key.lower()] = "http://127.0.0.1:1"
        store = root / ".ox-desktop"
        old = install(store, "release-" + "a" * 64, before, ox, root / "unused")
        new = install(store, "release-" + "b" * 64, after, ox, root / "unused")
        (store / "headless").touch()
        (store / "current").symlink_to(old.parent.parent)
        scope = {
            "project": str(root / "project"),
            "route": {"runtime": "codex", "billing": {"api": "fixture/demo"}},
        }
        log = resources.enter_context((root / "host.log").open("w"))
        with session_host(old, root, env, log) as primary:
            client, identity = hello(env["OX_HOST_SOCKET"])
            resources.callback(client.close)
            ready(client, scope)
            client.act(scope, "first", {"send_text": [None, first]})
            first_id = client.until(
                lambda f: f.get("id") == "first" and f["type"] == "opened"
            )["thread"]
            assert held.wait(30), "Codex never sent the first turn to the provider"
            assert set(launcher_pids(launches)) == {primary.pid}, launches.read_text()
            before_second = len(launched(launches))
            (store / "previous").symlink_to(old.parent.parent)
            (store / "selected").symlink_to(new.parent.parent)
            (store / "selected").replace(store / "current")
            def update(command):
                return subprocess.check_output(
                    [old, "update", "--socket", env["OX_HOST_SOCKET"],
                     "--state-dir", env["OX_HOST_STATE_DIR"], command],
                    env=env, text=True, timeout=10,
                )

            update("when-idle")
            selection = Path(env["OX_HOST_STATE_DIR"]) / "session-generation.json"
            deadline = time.monotonic() + 15
            while "New conversations use" not in update("status"):
                assert time.monotonic() < deadline, "The new release was never staged"
                time.sleep(0.05)
            phone, successor = hello(env["OX_HOST_SOCKET"])
            phone = tracked(phone)
            assert identity["host"]["id"] == successor["host"]["id"]
            ready(phone, scope)
            phone.act(scope, "second", {"send_text": [None, second]})
            opened = phone.until(
                lambda f: f.get("id") == "second" and f["type"] in ("opened", "error")
            )
            assert opened["type"] == "opened" and opened["thread"] != first_id, opened
            assert reached.wait(30), "The second conversation waited for the first turn"
            # The second conversation's app-server runs under the new release's engine.
            started = list(
                zip(launched(launches, before_second), launcher_pids(launches, before_second))
            )
            assert started and all(
                exe == str(new) and pid != primary.pid for exe, pid in started
            ), launches.read_text()
            # Opened while it runs, the thread's detail then arrives as patches.
            phone.read_items(scope, opened["thread"])
            go_on.set()
            phone.until(
                lambda f: (n := change(f, "notification"))
                and n["thread"] == opened["thread"]
                and n["event"] == "finished"
            )
            assert opened["thread"] in phone.patched, phone.patched
            print("Codex started the second conversation on the new release", flush=True)
            both = [first_id, opened["thread"]]
            same_details(phone, env["OX_HOST_SOCKET"], scope, both)
            phone = resumed(phone, env["OX_HOST_SOCKET"], scope)
            resources.callback(phone.close)
            same_details(phone, env["OX_HOST_SOCKET"], scope, both)
            print("A Codex client merged both engines' detail patches and resumed", flush=True)
            release.set()
            client.until(
                lambda f: (n := change(f, "notification"))
                and n["thread"] == first_id
                and n["event"] == "finished"
            )
            until = time.monotonic() + 25
            while Path(f"/proc/{primary.pid}/exe").resolve() != new:
                assert time.monotonic() < until, "The primary never moved to the new release"
                time.sleep(0.05)
            while True:
                try:
                    again, _ = hello(env["OX_HOST_SOCKET"])
                    break
                except (FileNotFoundError, ConnectionRefusedError, ConnectionResetError):
                    assert time.monotonic() < until
                    time.sleep(0.05)
            resources.callback(again.close)
            ids = {row["id"] for row in ready(again, scope)["sessions"]}
            assert {first_id, opened["thread"]} <= ids, ids
            again.act(scope, "second", {"send_text": [None, second]})
            replay = again.until(
                lambda f: f.get("id") == "second" and f["type"] in ("opened", "error")
            )
            assert replay.get("thread") == opened["thread"], replay
            assert prompts.count(second) == 1, prompts
            # The second engine was idle when the primary restarted on its release,
            # so the primary took its conversations over before serving.
            assert not selection.exists(), selection.read_text()
            follow_up = len(launched(launches))
            again.act(scope, "follow", {"send_text": [opened["thread"], "AFTER-RETIREMENT"]})
            again.until(
                lambda f: (n := change(f, "notification"))
                and n["thread"] == opened["thread"]
                and n["event"] == "finished"
            )
            assert set(launcher_pids(launches, follow_up)) <= {primary.pid}, launches.read_text()
            assert "AFTER-RETIREMENT" in prompts, prompts
            print("Codex finished the first turn on the old release, then the primary took the second conversation over", flush=True)


if __name__ == "__main__":
    args = [Path(arg).resolve() for arg in sys.argv[1:]]
    with tempfile.TemporaryDirectory(prefix="ox-rolling-") as directory:
        if args[-1].name.startswith("codex"):
            run_codex(Path(directory), *args)
        else:
            run(Path(directory), *args)
            # The regular lifecycle case also runs with older binaries.
            if args[0] == args[1]:
                with tempfile.TemporaryDirectory(prefix="ox-peers-") as other:
                    run(Path(other), *args, peers=PeerExchange())
