"""Isolated HTTPS stand-in for the approval relay host API wire tests.

Generates a throwaway CA and leaf certificate in the directory given as the
first argument, serves the JSON scenario read from stdin once per request and
records each request as one JSON line next to the certificates. It never
reaches a real relay and refuses to run without exactly one request per step.
"""

import http.server
import json
from pathlib import Path
import ssl
import subprocess
import sys

root = Path(sys.argv[1])
scenario = json.load(sys.stdin)
HOST = "relay.fixture.test"


def openssl(*args):
    subprocess.run(
        ["openssl", *args],
        cwd=root,
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


openssl(
    "req",
    "-x509",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-days",
    "1",
    "-subj",
    "/CN=OX relay fixture CA",
    "-addext",
    "basicConstraints=critical,CA:TRUE",
    "-out",
    "ca.pem",
    "-keyout",
    "ca.key",
)
openssl(
    "req",
    "-new",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-subj",
    f"/CN={HOST}",
    "-out",
    "leaf.csr",
    "-keyout",
    "leaf.key",
)
(root / "extensions").write_text(
    f"subjectAltName=DNS:{HOST}\nextendedKeyUsage=serverAuth\n"
)
openssl(
    "x509",
    "-req",
    "-in",
    "leaf.csr",
    "-CA",
    "ca.pem",
    "-CAkey",
    "ca.key",
    "-CAcreateserial",
    "-days",
    "1",
    "-out",
    "leaf.pem",
    "-extfile",
    "extensions",
)


class Receiver(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.answer()

    def do_PUT(self):
        self.answer()

    def do_DELETE(self):
        self.answer()

    def do_POST(self):
        self.answer()

    def answer(self):
        declared = self.headers.get("Content-Length", "0")
        length = int(declared) if declared.isdigit() else 0
        body = self.rfile.read(length) if length else b""
        record = {
            "method": self.command,
            "path": self.path,
            "authorization": self.headers.get("Authorization"),
            "content_type": self.headers.get("Content-Type"),
            "body": body.decode("utf-8", "replace"),
        }
        with open(root / "requests.jsonl", "a", encoding="utf-8") as log:
            log.write(json.dumps(record) + "\n")

        index = self.server.count
        self.server.count += 1
        step = self.server.scenario[index] if index < len(self.server.scenario) else {}
        if "raw" in step:
            payload = step["raw"].encode()
        elif step.get("oversized"):
            payload = b"x" * 4096
        else:
            payload = json.dumps(step.get("body", {})).encode()
        self.send_response(step.get("status", 500))
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        if "retryAfter" in step:
            self.send_header("Retry-After", step["retryAfter"])
        if "location" in step:
            self.send_header("Location", step["location"])
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        try:
            self.wfile.write(payload)
        except (BrokenPipeError, ConnectionResetError):
            pass


with http.server.HTTPServer(("127.0.0.1", 0), Receiver) as server:
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(root / "leaf.pem", root / "leaf.key")
    server.socket = context.wrap_socket(server.socket, server_side=True)
    server.timeout = 10
    server.scenario = scenario
    server.count = 0
    print(server.server_port, flush=True)
    for _ in scenario:
        server.handle_request()
