#!/usr/bin/env python3
"""Rehearse the stage 2 PWA cutover in a loopback-only Chromium profile.

Serve the preserved retired worker fixture as an installed PWA with an open tab,
prove it still answers with the listener stopped, then serve the prepared
``cutover/sw.js`` and ``cutover/migration.html`` at the same URLs. The retired
worker's original shell files are gone from the source tree, so their paths get
inert, correctly typed placeholder bodies. The test checks that the real worker
installs and caches offline, scoped cache cleanup, preserved pairing and
unrelated storage, signed API routes, registration release, and the reopened
migration page.

No host, real pairing data or non-loopback network is used.
"""

import http.server
import json
import os
import shutil
import socket
import subprocess
import tempfile
import threading
import urllib.parse
from pathlib import Path

from webdriver import browser
from tailnet_fixture import wait

ROOT = Path(__file__).resolve().parent.parent
CUTOVER = ROOT / "cutover"
FIXTURES = ROOT / "tests" / "fixtures"
LEGACY_SHELL = "ox-remote-shell-0123456789abcdef"
LEGACY_SW = (
    f'const shell = "{LEGACY_SHELL}";\n'.encode()
    + (FIXTURES / "legacy-shell-sw.js").read_bytes()
)
CUTOVER_SW = (CUTOVER / "sw.js").read_bytes()
MIGRATION = (CUTOVER / "migration.html").read_bytes()
MIGRATION_STYLESHEET = (CUTOVER / "migration.css").read_bytes()
MIGRATION_TITLE = "OX Mobile has replaced the browser app"
# The retired shell precached "/" and these paths. Its source files are deleted;
# this compact page and typed placeholders let the preserved worker install and
# prove offline loading without keeping the unserved asset tree.
LEGACY_INDEX = (
    b"<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">"
    b"<title>OX Sessions</title></head><body><div id=\"pair\"></div></body></html>"
)
LEGACY_FILES = {
    path: ("text/javascript", b"// retired shell placeholder\n")
    for path in (
        "/app.js",
        "/operator.js",
        "/composer-tools.js",
        "/activity.js",
        "/model.js",
        "/controls.js",
        "/move-controls.js",
        "/sky.js",
        "/settings.js",
        "/device.js",
        "/pair-camera.js",
        "/vendor/jsQR-1.4.0.js",
        "/vendor/marked-18.3.0.js",
        "/wire.js",
    )
}
LEGACY_FILES.update({
    path: ("text/css", b"/* retired shell placeholder */\n")
    for path in ("/settings.css", "/style.css")
})
LEGACY_FILES.update({
    path: ("image/png", b"retired shell placeholder")
    for path in ("/marquee.png", "/horizon.png", "/cartridges.png", "/icon.png", "/icon-192.png")
})
LEGACY_FILES["/manifest.webmanifest"] = (
    "application/manifest+json",
    b'{"name":"OX","display":"standalone"}',
)


class Server(http.server.ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True


def serve(port, state):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, body, kind="text/plain; charset=utf-8", *, migration_page=False):
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            if migration_page:
                self.send_header("Content-Security-Policy", "style-src 'self'")
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            path = urllib.parse.urlsplit(self.path).path
            if path == "/sw.js":
                return self.reply(
                    CUTOVER_SW if state["cutover"] else LEGACY_SW, "text/javascript"
                )
            if path == "/":
                if state["cutover"]:
                    state["migration"] += 1
                    return self.reply(MIGRATION, "text/html; charset=utf-8", migration_page=True)
                state["root"] += 1
                return self.reply(LEGACY_INDEX, "text/html; charset=utf-8")
            if path == "/mobile-migration.css" and state["cutover"]:
                return self.reply(MIGRATION_STYLESHEET, "text/css")
            if not state["cutover"] and path in LEGACY_FILES:
                kind, body = LEGACY_FILES[path]
                return self.reply(body, kind)
            self.send_error(404)

        def do_POST(self):
            path = urllib.parse.urlsplit(self.path).path
            self.rfile.read(int(self.headers.get("Content-Length", "0")))
            state["api"].append(path)
            self.reply(
                json.dumps({"fixture": path}).encode(), "application/json"
            )

    server = Server(("127.0.0.1", port), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def run():
    state = {"cutover": False, "root": 0, "migration": 0, "api": []}
    server = serve(0, state)
    origin = f"http://127.0.0.1:{server.server_address[1]}"
    port = server.server_address[1]
    profile_env = os.environ.get("OX_TEST_CHROMIUM_PROFILE")
    work = None if profile_env else tempfile.TemporaryDirectory(prefix="ox-pwa-cutover.")
    profile = (
        os.path.join(profile_env, "pwa-cutover")
        if profile_env
        else os.path.join(work.name, "browser")
    )
    driver = None
    try:
        driver_port = free_port()
        driver = subprocess.Popen(
            [
                os.environ.get("OX_TEST_CHROMEDRIVER")
                or shutil.which("chromedriver"),
                f"--port={driver_port}",
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        wait(lambda: browser(driver_port, "GET", "/status")["ready"], 15)
        binary = (
            os.environ.get("OX_TEST_CHROMIUM")
            or shutil.which("chromium")
            or shutil.which("google-chrome")
        )
        capabilities = {
            "browserName": "chrome",
            "goog:chromeOptions": {
                "binary": binary,
                "args": [
                    "--headless=new",
                    "--disable-dev-shm-usage",
                    "--no-sandbox",
                    "--no-proxy-server",
                    "--disable-background-networking",
                    "--disable-component-update",
                    "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
                    f"--user-data-dir={profile}",
                ],
                "mobileEmulation": {
                    "deviceMetrics": {
                        "width": 390,
                        "height": 844,
                        "pixelRatio": 1,
                        "touch": True,
                    },
                    "userAgent": (
                        "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 "
                        "(KHTML, like Gecko) Chrome/132.0.0.0 Mobile Safari/537.36"
                    ),
                },
            },
        }
        session = browser(
            driver_port,
            "POST",
            "/session",
            {"capabilities": {"alwaysMatch": capabilities}},
        )["sessionId"]
        base = f"/session/{session}"

        def command(method, path, data=None):
            return browser(driver_port, method, base + path, data)

        def js(script):
            return command("POST", "/execute/sync", {"script": script, "args": []})

        def js_async(body):
            reply = command(
                "POST",
                "/execute/async",
                {
                    "script": (
                        "const done = arguments[arguments.length - 1];"
                        "Promise.resolve((async () => {"
                        + body
                        + "})()).then(v => done({ok: true, value: v}),"
                        "e => done({ok: false, error: String((e && e.stack) || e)}));"
                    ),
                    "args": [],
                },
            )
            if not reply.get("ok"):
                raise AssertionError(reply.get("error"))
            return reply["value"]

        # Install the preserved retired worker and leave this tab open.
        command("POST", "/url", {"url": origin + "/"})
        wait(lambda: js("return !!document.getElementById('pair')"))
        # The compact page is inert; the rehearsal registers the preserved worker.
        js_async("return navigator.serviceWorker.register('/sw.js').then(() => true)")
        wait(lambda: js_async("return !!(await navigator.serviceWorker.getRegistration());"))
        wait(lambda: js("return !!navigator.serviceWorker.controller"))
        shell = js_async(
            """
            const key = (await caches.keys()).find(k => k.startsWith("ox-remote-shell-"));
            if (!key) throw new Error("legacy shell cache missing");
            const cache = await caches.open(key);
            const paths = (await cache.keys()).map(r => new URL(r.url).pathname);
            localStorage.setItem("ox-rehearsal-draft", "keep me");
            const open = indexedDB.open("ox-device", 1);
            open.onupgradeneeded = () => open.result.createObjectStore("keys");
            const db = await new Promise((resolve, reject) => {
              open.onsuccess = () => resolve(open.result);
              open.onerror = () => reject(open.error);
            });
            await new Promise((resolve, reject) => {
              const tx = db.transaction("keys", "readwrite");
              tx.objectStore("keys").put("fixture device key", "device");
              tx.oncomplete = resolve;
              tx.onabort = () => reject(tx.error);
            });
            db.close();
            await (await caches.open("ox-remote-shell-fixture-older"))
              .put("/older", new Response("older shell"));
            await (await caches.open("ox-remote-unrelated"))
              .put("/keep", new Response("keep"));
            await (await caches.open("archive-ox-remote-shell-notes"))
              .put("/near", new Response("near"));
            return {key, paths};
            """
        )
        assert shell["key"] == LEGACY_SHELL
        assert {"/", "/app.js", "/style.css", "/manifest.webmanifest"} <= set(
            shell["paths"]
        )

        # Stop the only listener: the cached shell must still open in this tab.
        server.shutdown()
        server.server_close()
        hits = state["root"]
        command("POST", "/refresh", {})
        wait(
            lambda: js(
                "return document.title === 'OX Sessions' && "
                "!!document.getElementById('pair')"
            )
        )
        assert state["root"] == hits
        print("PASS legacy shell opens offline from CacheStorage")

        # Bring the same URLs back with the candidate files.
        server = serve(port, state)
        state["cutover"] = True
        command("POST", "/refresh", {})
        wait(lambda: js(f"return document.title === {json.dumps(MIGRATION_TITLE)}"))
        keys = wait(
            lambda: (
                lambda current: current
                if not any(k.startswith("ox-remote-shell-") for k in current)
                else None
            )(js_async("return await caches.keys();")),
            30,
        )
        assert {"ox-remote-unrelated", "archive-ox-remote-shell-notes"} <= set(keys)
        kept = js_async(
            """
            const a = await caches.open("ox-remote-unrelated");
            const b = await caches.open("archive-ox-remote-shell-notes");
            return [
              await (await a.match("/keep")).text(),
              await (await b.match("/near")).text(),
            ];
            """
        )
        assert kept == ["keep", "near"]
        print("PASS normal navigation updated the worker and removed only shell caches")

        pairing = js_async(
            """
            const open = indexedDB.open("ox-device", 1);
            open.onupgradeneeded = () => open.result.createObjectStore("keys");
            const db = await new Promise((resolve, reject) => {
              open.onsuccess = () => resolve(open.result);
              open.onerror = () => reject(open.error);
            });
            const value = await new Promise((resolve, reject) => {
              const request = db.transaction("keys").objectStore("keys").get("device");
              request.onsuccess = () => resolve(request.result);
              request.onerror = () => reject(request.error);
            });
            db.close();
            return [localStorage.getItem("ox-rehearsal-draft"), value];
            """
        )
        assert pairing == ["keep me", "fixture device key"]
        wait(
            lambda: (
                "empty"
                if js_async(
                    "return (await navigator.serviceWorker.getRegistrations()).length;"
                )
                == 0
                else None
            ),
            30,
        )
        print("PASS pairing storage survived and the retired registration is gone")

        replies = js_async(
            """
            const post = path => fetch(path, {
              method: "POST",
              headers: {"Content-Type": "application/json"},
              body: "{}",
            }).then(r => r.json());
            return [await post("/api/settings"), await post("/api/worker-link")];
            """
        )
        assert replies == [
            {"fixture": "/api/settings"},
            {"fixture": "/api/worker-link"},
        ]
        assert {"/api/settings", "/api/worker-link"} <= set(state["api"])
        print("PASS signed API and linked-host POST routes bypass the worker")

        # Reopen online: the migration page comes from the host, uncontrolled.
        handle = command("POST", "/window/new", {"type": "tab"})["handle"]
        command("POST", "/window", {"handle": handle})
        command("POST", "/url", {"url": origin + "/"})
        wait(lambda: js(f"return document.title === {json.dumps(MIGRATION_TITLE)}"))
        assert state["migration"] > 0
        assert js("return navigator.serviceWorker.controller === null")
        assert js_async(
            "return (await navigator.serviceWorker.getRegistrations()).length;"
        ) == 0
        assert js_async("return (await fetch('/app.js')).status;") == 404
        layout = js(
            """
            const link = document.querySelector("main a");
            return [
              document.documentElement.scrollWidth <= window.innerWidth,
              link.getBoundingClientRect().height,
              link.textContent.trim(),
            ];
            """
        )
        assert layout[0] and layout[1] >= 44 and layout[2]
        print("PASS reopen reaches the uncontrolled migration page")
        print("PASS PWA cutover stage 2 rehearsal")
    finally:
        try:
            command("DELETE", "")
        except Exception:
            pass
        if driver is not None:
            driver.terminate()
            try:
                driver.wait(5)
            except subprocess.TimeoutExpired:
                driver.kill()
                driver.wait(5)
        server.shutdown()
        server.server_close()
        if work is not None:
            work.cleanup()


if __name__ == "__main__":
    run()
