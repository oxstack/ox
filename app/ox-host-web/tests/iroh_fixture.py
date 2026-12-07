"""Administration helpers for paired-host tests that reach a disposable host by its key.

A test turns the host key on over the same-user administration socket, makes an
invitation, and hands the Rust client harness the host's key and the loopback
sockets its key listener is bound to. The harness dials those sockets directly:
test builds run iroh without a relay or an address lookup.
"""

import json
import os
from pathlib import Path
import socket
import time


def wait(fn, seconds=12):
    until = time.monotonic() + seconds
    error = None
    while time.monotonic() < until:
        try:
            result = fn()
            if result:
                return result
        except (OSError, ValueError, KeyError) as exc:
            error = exc
        time.sleep(0.06)
    raise AssertionError(f"Timed out ({type(error).__name__})")


def admin_socket(directory):
    """Follow the host's socket location for this disposable state directory."""
    path = directory / "remote-admin.sock"
    if len(os.fsencode(path)) < 100:
        return path
    # Match admin::named_socket_path for paths too long to bind directly.
    state_hash = 0xcbf29ce484222325
    for byte in os.fsencode(directory):
        state_hash = ((state_hash ^ byte) * 0x100000001b3) & 0xffffffffffffffff
    return Path("/tmp") / f"ox-remote-{os.geteuid()}-{state_hash:016x}" / path.name


def admin(directory, action, timeout=8):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(timeout)
        client.connect(str(admin_socket(directory)))
        client.sendall(json.dumps(action).encode() + b"\n")
        reply = json.loads(client.makefile("rb").readline())
        assert "Ok" in reply, reply.get("Err")
        return reply["Ok"]


def key_on(directory):
    """Turn the host key on. Returns the host's iroh:// origin and the value
    the Rust harness reads from OX_TEST_IROH_ADDR."""
    # First enable persists iroh-key.json and remote.json with full fsyncs and
    # binds the iroh endpoint; loaded macOS simulator runners have exceeded 8 s
    # on that first call when cold ox-host startup took 9-22 s.
    reply = admin(directory, {"type": "iroh", "enabled": True}, timeout=20)
    origin = reply["iroh"]
    sockets = reply.get("iroh_sockets") or []
    assert origin and origin.startswith("iroh://"), reply
    assert sockets, f"the host reported no key listener sockets: {reply}"
    return origin, address(origin, sockets)


def address(origin, sockets):
    """`<host key>@<ip:port>[,<ip:port>…]` for one fixture host."""
    return origin[len("iroh://"):] + "@" + ",".join(sockets)


def addresses(*values):
    """Several fixture hosts known at once, separated by ';'."""
    return ";".join(values)


def invite(directory, device=True, terminal=False, worker=False):
    """Make an invitation on the host key with exactly these grants."""
    grants = {"device": device, "terminal": terminal, "worker": worker}
    return admin(directory, {"type": "pair", "grants": grants})["pairing"]


def client_env(origin, iroh_addr, **extra):
    """What the Rust harness needs to reach the fixture host."""
    return dict(OX_TEST_ORIGIN=origin, OX_TEST_IROH_ADDR=iroh_addr, **extra)
