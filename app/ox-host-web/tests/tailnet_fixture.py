"""Disposable TLS forwarder and administration helpers for paired-host tests."""

import json
import os
from pathlib import Path
import select
import socket
import socketserver
import ssl
import threading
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


def admin(directory, action):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(4)
        client.connect(str(admin_socket(directory)))
        client.sendall(json.dumps(action).encode() + b"\n")
        reply = json.loads(client.makefile("rb").readline())
        assert "Ok" in reply, reply.get("Err")
        return reply["Ok"]


class ThreadedTCP(socketserver.ThreadingTCPServer):
    daemon_threads = True


def forward_upgrade(client, upstream):
    """Drive both directions of one TLS socket on the same thread."""
    client.setblocking(False)
    upstream.setblocking(False)
    to_client = b""
    to_upstream = b""
    upstream_open = True
    client_open = True
    read_needs_write = False
    write_needs_read = False
    while upstream_open or to_client:
        read_client = client_open and not to_upstream
        receive_buffered = (read_client and isinstance(client, ssl.SSLSocket)
                            and client.pending() > 0 and not read_needs_write)
        read = []
        write = []
        if (read_client and not read_needs_write) or (to_client and write_needs_read):
            read.append(client)
        if (read_client and read_needs_write) or (to_client and not write_needs_read):
            write.append(client)
        if upstream_open and not to_client:
            read.append(upstream)
        if to_upstream:
            write.append(upstream)
        readable, writable, _ = select.select(read, write, [], 0 if receive_buffered else None)

        if to_client and client in (readable if write_needs_read else writable):
            try:
                sent = client.send(to_client)
                to_client = to_client[sent:]
                write_needs_read = False
            except ssl.SSLWantReadError:
                write_needs_read = True
            except (ssl.SSLWantWriteError, BlockingIOError):
                write_needs_read = False
        if read_client and (receive_buffered or client in (writable if read_needs_write else readable)):
            try:
                to_upstream = client.recv(65536)
                client_open = bool(to_upstream)
                read_needs_write = False
                if not client_open:
                    upstream.shutdown(socket.SHUT_WR)
            except ssl.SSLWantWriteError:
                read_needs_write = True
            except (ssl.SSLWantReadError, BlockingIOError):
                read_needs_write = False
        if upstream in readable:
            try:
                to_client = upstream.recv(65536)
                upstream_open = bool(to_client)
            except BlockingIOError:
                pass
        if upstream in writable:
            try:
                to_upstream = to_upstream[upstream.send(to_upstream):]
            except BlockingIOError:
                pass


class Forward(socketserver.StreamRequestHandler):
    """TLS-to-loopback proxy, accepting no client-supplied identity."""

    def handle(self):
        headers = []
        first = self.rfile.readline(8192)
        if not first:
            return
        length = 0
        upgrade = False
        while line := self.rfile.readline(8192):
            if line == b"\r\n":
                break
            name, value = line.decode("latin1").split(":", 1)
            if name.lower() == "content-length":
                length = int(value)
            if name.lower() == "upgrade":
                upgrade = True
            if name.lower() in ("connection", "tailscale-user-login"):
                continue
            headers.append(line)
        body = self.rfile.read(length)
        if fault := getattr(self.server, "job_fault", None):
            if reply := fault(first, body):
                self.wfile.write(reply)
                return
        with socket.create_connection(
            ("127.0.0.1", self.server.backend), timeout=10
        ) as upstream:
            connection = "upgrade" if upgrade else "close"
            upstream.sendall(
                first
                + b"".join(headers)
                + f"Connection: {connection}\r\nTailscale-User-Login: phone@example.test\r\n\r\n".encode()
                + body
            )
            try:
                if upgrade:
                    forward_upgrade(self.request, upstream)
                else:
                    upstream.settimeout(None)
                    while data := upstream.recv(65536):
                        self.request.sendall(data)
            except OSError:
                pass


def managed_server(stack, server):
    stack.enter_context(server)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    return server
