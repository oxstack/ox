"""Check the migration UI and cache policy on the guarded host in Chromium."""
import argparse
import base64
import hashlib
import http.client
import os
import shutil
import socket
import ssl
import subprocess
import tempfile
from contextlib import ExitStack, closing
from pathlib import Path

from native_client import certificate, session_host
from tailnet_fixture import Forward, ThreadedTCP, admin, admin_socket, managed_server, wait
from webdriver import browser

CUTOVER = Path(__file__).resolve().parent.parent / "cutover"
HOSTNAME = "studio.fixture.ts.net"
TITLE = "OX Mobile has replaced the browser app"


def check_routes(port, origin):
    authority = origin.removeprefix("https://")

    def fetch(path, login=True, host=authority, method="GET", **extra):
        headers = {"Host": host, "Origin": origin, **extra}
        if login:
            headers["Tailscale-User-Login"] = "phone@example.test"
        with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=8)) as conn:
            conn.request(method, path, headers=headers)
            reply = conn.getresponse()
            return reply.status, dict(reply.getheaders()), reply.read()

    assert fetch("/", login=False)[0] == 403
    assert fetch("/", host="wrong.example")[0] == 403
    assert fetch("/", **{"Tailscale-Funnel-Request": "1"})[0] == 403
    assert fetch("/api/push", method="POST")[0] == 404
    for path in ("/manifest.webmanifest", "/app.js", "/style.css", "/operator.js", "/icon.png"):
        status, _, _ = fetch(path)
        assert status == 404, (path, status)
    for path, name, content_type in [
        ("/", "migration.html", "text/html; charset=utf-8"),
        ("/mobile-migration.css", "migration.css", "text/css"),
        ("/sw.js", "sw.js", "text/javascript"),
    ]:
        status, headers, body = fetch(path)
        headers = {name.lower(): value for name, value in headers.items()}
        assert status == 200, (path, status)
        assert headers["cache-control"] == "no-store", (path, headers)
        assert headers["content-type"] == content_type, (path, headers)
        assert body == (CUTOVER / name).read_bytes(), path
        if path == "/":
            assert "style-src 'self'" in headers["content-security-policy"], headers
            assert "unsafe-inline" not in headers["content-security-policy"], headers
    print("PASS migration routes use no-store and preserve the tailnet guard", flush=True)


def check_browser(stack, root, origin):
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    driver = subprocess.Popen(
        [os.environ.get("OX_TEST_CHROMEDRIVER") or shutil.which("chromedriver"), f"--port={port}"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )

    def stop_driver():
        driver.terminate()
        try:
            driver.wait(timeout=5)
        except subprocess.TimeoutExpired:
            driver.kill()
            driver.wait(timeout=5)

    stack.callback(stop_driver)
    wait(lambda: browser(port, "GET", "/status")["ready"], 15)

    # Allow Chromium to trust only the ephemeral test server certificate.
    public_key = subprocess.check_output(
        ["openssl", "x509", "-in", root / "server.pem", "-noout", "-pubkey"]
    )
    der = subprocess.check_output(
        ["openssl", "pkey", "-pubin", "-outform", "DER"], input=public_key
    )
    pin = base64.b64encode(hashlib.sha256(der).digest()).decode()
    profile = Path(os.environ.get("OX_TEST_CHROMIUM_PROFILE", root)) / root.name
    session = browser(port, "POST", "/session", {"capabilities": {"alwaysMatch": {
        "browserName": "chrome",
        "goog:chromeOptions": {
            "binary": os.environ.get("OX_TEST_CHROMIUM")
            or shutil.which("chromium") or shutil.which("google-chrome"),
            "args": [
                "--headless=new", "--disable-dev-shm-usage", "--no-sandbox",
                "--no-proxy-server", "--disable-background-networking", "--disable-component-update",
                f"--ignore-certificate-errors-spki-list={pin}",
                f"--host-resolver-rules=MAP {HOSTNAME} 127.0.0.1, MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
                f"--user-data-dir={profile}",
            ],
            "mobileEmulation": {"deviceMetrics": {
                "width": 390, "height": 844, "pixelRatio": 1, "touch": True,
            }},
        },
    }}})["sessionId"]
    base = f"/session/{session}"

    def command(method, path, data=None):
        return browser(port, method, base + path, data)

    def close_session():
        try:
            command("DELETE", "")
        except OSError:
            pass

    stack.callback(close_session)
    command("POST", "/url", {"url": origin + "/"})
    page = command("POST", "/execute/async", {"args": [], "script": """
        const done = arguments[arguments.length - 1];
        (async () => {
            const button = document.querySelector("main a");
            return {
                title: document.title,
                secure: window.isSecureContext,
                controller: navigator.serviceWorker.controller !== null,
                registrations: (await navigator.serviceWorker.getRegistrations()).length,
                shellCache: (await caches.keys()).some(name => name.startsWith("ox-remote-shell-")),
                display: getComputedStyle(button).display,
                height: button.getBoundingClientRect().height,
                overflow: document.documentElement.scrollWidth > window.innerWidth,
            };
        })().then(done, error => done({error: String(error)}));
    """})
    assert page.get("title") == TITLE and page["secure"], page
    assert page["display"] == "flex" and page["height"] >= 48 and not page["overflow"], page
    assert not page["controller"] and page["registrations"] == 0 and not page["shellCache"], page
    print("PASS Chromium rendered the guarded migration page without installing a worker", flush=True)


def run(host, cli):
    with tempfile.TemporaryDirectory(prefix="ox-pwa-migration.") as tmp, ExitStack() as stack:
        root = Path(tmp)
        (root / "workspace").mkdir()
        home = root / "home"
        package = root / "bin"
        home.mkdir()
        package.mkdir()
        shutil.copy2(host, package / "ox-host")
        shutil.copy2(cli, package / "ox")
        env = dict(
            HOME=str(home), CODEX_HOME=str(home / ".codex"), SHELL="/bin/sh",
            PATH=str(package), CLAUDE_CONFIG_DIR=str(home / ".claude"),
            XDG_STATE_HOME=str(root / "state"), XDG_CONFIG_HOME=str(home / "config"),
            XDG_DATA_HOME=str(home / "data"), OX_NO_BACKGROUND_UPDATE="1",
            NO_PROXY="127.0.0.1,localhost", no_proxy="127.0.0.1,localhost",
        )
        for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
            env[name] = env[name.lower()] = "http://127.0.0.1:1"
        certificate(root, HOSTNAME)
        public = ThreadedTCP(("127.0.0.1", 0), Forward)
        origin = f"https://{HOSTNAME}:{public.server_address[1]}"
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(root / "server.pem", root / "server.key")
        public.socket = tls.wrap_socket(public.socket, server_side=True)
        managed_server(stack, public)

        stack.enter_context(session_host(package / "ox-host", root, env))
        state = Path(env["OX_HOST_STATE_DIR"])
        wait(lambda: admin_socket(state).exists())
        public.backend = admin(state, {"type": "enable", "origin": origin, "port": 0})["port"]
        check_routes(public.backend, origin)
        check_browser(stack, root, origin)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("cli", type=Path)
    args = parser.parse_args()
    run(args.host.resolve(), args.cli.resolve())
