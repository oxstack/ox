"""Call a local ChromeDriver session over its WebDriver HTTP API."""

import json
import urllib.request


def browser(port, method, path, data=None):
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}" + path,
        method=method,
        data=None if data is None else json.dumps(data).encode(),
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=14) as resp:
        return json.load(resp)["value"]
