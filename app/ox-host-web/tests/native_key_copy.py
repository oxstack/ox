"""Copy one API key between two disposable real hosts through the signed native client.

The source and the receiver are both the real ox-host executable; the source
copies through the same signed settings actions the phone uses. The source
reaches the receiver by the receiver's key, dialing its loopback key listener
directly: the source is a fixture-transport build without a relay.
"""
from contextlib import ExitStack
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from native_client import session_host
from iroh_fixture import addresses, admin_socket, invite, key_on, wait

TRANSFER = {
    "name": "OX_NATIVE_TRANSFER",
    "scope": "https://transfer.example.test/v1",
    "value": "fixture-native-transfer-value",
}
KEEP = {
    "name": "OX_NATIVE_KEEP",
    "scope": "https://keep.example.test/v1",
    "value": "fixture-native-source-keep",
}
ROTATED = "fixture-native-source-rotated"
RECEIVER_KEEP = {
    "name": "OX_NATIVE_RECEIVER_KEEP",
    "scope": "https://receiver.example.test/v1",
    "value": "fixture-native-receiver-keep",
}


def write_keys(codex, entries):
    codex.mkdir(parents=True, exist_ok=True)
    path = codex / "ox-api-keys.json"
    path.write_text(json.dumps({entry["name"]: {"scope": entry["scope"], "value": entry["value"]}
                                for entry in entries}))
    path.chmod(0o600)


def write_provider(codex, entry):
    # One saved key is declared by a provider so the signed edit_key path,
    # which validates the key's scope against codeox.toml, can rotate it.
    (codex / "codeox.toml").write_text(
        "[providers.keep]\n"
        'name="Keep"\n'
        f'base_url="{entry["scope"]}"\n'
        'wire_api="chat_completions"\n'
        f'env_key="{entry["name"]}"\n'
        "discovery=false\n"
        "[[providers.keep.models]]\n"
        'id="keep-model"\n')


def host_env(root, package, extra=None):
    home = root / "home"
    env = dict(
        HOME=str(home),
        CODEX_HOME=str(home / ".codex"),
        XDG_STATE_HOME=str(home / "state"),
        XDG_CONFIG_HOME=str(home / "config"),
        PATH=str(package) + ":/usr/bin:/bin",
        OX_NO_BACKGROUND_UPDATE="1",
        SHELL="/bin/sh",
        DBUS_SESSION_BUS_ADDRESS="unix:path=" + str(root / "no-session-bus"),
    )
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
        env[name] = env[name.lower()] = "http://127.0.0.1:1"
    env["NO_PROXY"] = env["no_proxy"] = "127.0.0.1,localhost"
    env.update(extra or {})
    return env


def run(host, cli, harness, host_harness):
    if not sys.platform.startswith("linux"):
        raise SystemExit("native_key_copy.py runs on the Linux integration lane")
    with tempfile.TemporaryDirectory(prefix="ox-native-key-copy-") as tmp, ExitStack() as stack:
        root = Path(tmp)

        # The receiver is the real ox-host packaged beside its matching CLI.
        destination_root = root / "destination"
        destination_bin = destination_root / "bin"
        destination_bin.mkdir(parents=True)
        for source, name in [(host, "ox-host"), (cli, "ox")]:
            shutil.copy2(source, destination_bin / name)
        destination_env = host_env(destination_root, destination_bin)
        write_keys(destination_root / "home/.codex", [RECEIVER_KEEP])
        destination_state = Path(destination_env["XDG_STATE_HOME"]) / "ox/host"
        stack.enter_context(
            session_host(destination_bin / "ox-host", destination_root, destination_env))
        wait(lambda: admin_socket(destination_state).exists())
        destination_origin, destination_addr = key_on(destination_state)
        invitation = invite(destination_state)["url"]
        assert invitation.startswith(destination_origin + "/#pair="), invitation
        destination_id = (destination_state / "host-id").read_text().strip()

        # The source is the same ox-host test binary used by the other two-host
        # fixtures: it enables the disposable peer transport before serving.
        source_root = root / "source"
        source_bin = source_root / "bin"
        source_bin.mkdir(parents=True)
        shutil.copy2(cli, source_bin / "ox")
        shutil.copy2(host_harness, source_bin / "host-test")
        wrapper = source_root / "fixture-host"
        wrapper.write_text(
            '#!/bin/sh\nexec "$OX_TEST_HOST_HARNESS" --ignored --exact linked_parent_fixture --nocapture\n')
        wrapper.chmod(0o700)
        write_keys(source_root / "home/.codex", [KEEP, TRANSFER])
        write_provider(source_root / "home/.codex", KEEP)
        # The source dials the destination's key listener on loopback.
        source_env = host_env(source_root, source_bin, {
            "OX_TEST_IROH_ADDR": destination_addr,
            "OX_TEST_HOST_HARNESS": str(source_bin / "host-test"),
            "OX_TEST_SETTINGS_OX": str(source_bin / "ox"),
        })
        source_state = Path(source_env["XDG_STATE_HOME"]) / "ox/host"
        stack.enter_context(session_host(wrapper, source_root, source_env))
        wait(lambda: admin_socket(source_state).exists())
        source_origin, source_addr = key_on(source_state)
        code = invite(source_state)["short_code"]
        # An invitation to the source itself, offered as a destination.
        own = invite(source_state)["url"]

        (source_root / "code").write_text(code)
        (source_root / "destination.json").write_text(json.dumps({
            "address": invitation,
            "own_url": own,
            "id": destination_id,
            "origin": destination_origin,
        }))
        (source_root / "keys.json").write_text(json.dumps({
            "transfer": TRANSFER, "unrelated": KEEP, "rotated": ROTATED,
        }))
        subprocess.run(
            [harness, "--exact", "client::fixture::native_key_copy", "--ignored"],
            check=True,
            timeout=180,
            env=dict(source_env, OX_TEST_ORIGIN=source_origin,
                     OX_TEST_NATIVE_DIR=str(source_root),
                     OX_TEST_IROH_ADDR=addresses(source_addr, destination_addr)),
        )

        review = json.loads((source_root / "review.json").read_text())
        sent = json.loads((source_root / "sent.json").read_text())
        for reply in (review, sent):
            assert TRANSFER["value"] not in json.dumps(reply)
        source_keys = json.loads((source_root / "home/.codex/ox-api-keys.json").read_text())
        receiver_keys = json.loads(
            (destination_root / "home/.codex/ox-api-keys.json").read_text())
        assert source_keys[KEEP["name"]]["value"] == ROTATED
        assert source_keys[TRANSFER["name"]]["value"] == TRANSFER["value"]
        assert receiver_keys[RECEIVER_KEEP["name"]]["value"] == RECEIVER_KEEP["value"]
        assert receiver_keys[TRANSFER["name"]] == {
            "scope": TRANSFER["scope"], "value": TRANSFER["value"]}
        assert sent["sent"] == 1 and sent["message"].startswith("Sent 1 key to ")
        registry = json.loads((source_state / "key-destinations.json").read_text())
        assert [row["id"] for row in registry] == [destination_id]
        assert registry[0]["origin"] == destination_origin
        assert TRANSFER["value"] not in json.dumps(registry)
        print("PASS signed native key review and send to a disposable destination by its key, "
              "own-host refusal, stale review refusal, persisted receipts and unrelated credentials",
              flush=True)


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("host", "cli", "harness", "host_harness"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    run(args.host.resolve(), args.cli.resolve(), args.harness.resolve(),
        args.host_harness.resolve())
