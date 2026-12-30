"""Exercise mixed client releases on a real host. Pass the ox-host binary."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import socket
import sys
import tempfile

from host_fixture import session_host
from host_stock_session import assert_refuses_older


def send(sock, **frame):
    sock.sendall(json.dumps(frame).encode() + b"\n")


def check_versions(endpoint):
    with ExitStack() as stack:
        assert_refuses_older(endpoint)
        peers = []
        for version, declare in [(12, False), (13, True), (13, False), (17, True)]:
            sock = stack.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_STREAM))
            sock.settimeout(10)
            sock.connect(endpoint)
            reader = stack.enter_context(sock.makefile("rb"))
            send(sock, type="hello", version=version)
            reply = json.loads(reader.readline())
            assert reply["type"] == "hello" and reply["version"] == min(13, version), reply
            assert ("client_capabilities" in reply["capabilities"]) == (version >= 13), reply
            if declare:
                send(sock, type="capabilities", capabilities=["merge_patch", "future"])
            peers.append((sock, reader))
        # Keep all four clients live, then request the same baseline operation.
        for sock, reader in peers:
            send(sock, type="subscribe", scope=None, terminal=False)
            snapshot = json.loads(reader.readline())
            assert snapshot["type"] == "snapshot" and snapshot["scopes"] == [], snapshot


def main(host):
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        env = dict(HOME=str(root), PATH=os.defpath, OX_NO_BACKGROUND_UPDATE="1")
        stack.enter_context(session_host(host, root, env, sys.stderr))
        endpoint = env["OX_HOST_SOCKET"]
        check_versions(endpoint)
    print("Mixed session protocol checks passed")


if __name__ == "__main__":
    main(sys.argv[1])
