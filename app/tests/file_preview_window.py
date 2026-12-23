"""Open a paired host's out-of-workspace PNG from the real native transcript."""
import argparse
from contextlib import ExitStack
import fcntl
import os
from pathlib import Path
import shutil
import socket
import statistics
import subprocess
import tempfile
import time
import tomllib
import zlib

from claude_stock_session import setup
from fleet_window import invitation_for, key_on
from host_fixture import session_host
from host_stock_session import Client, change
from mixed_runtime_window import Window


def verify_image(window, source, capture):
    # Compare what GPUI painted through X11 with the input after the same
    # aspect-preserving fit. A placeholder, truncated bitmap or swapped path fails.
    png = source.read_bytes()
    width, height = (int.from_bytes(png[n:n + 4], "big") for n in (16, 20))
    box = window.control("file-preview-image", enabled=False)
    scale = min(1, box["w"] / width, box["h"] / height)
    w, h = round(width * scale), round(height * scale)
    x, y = box["x"] + (box["w"] - w) // 2, box["y"] + (box["h"] - h) // 2
    convert = shutil.which("magick") or "convert"
    opts = ["-colorspace", "sRGB", "-filter", "box", "-resize", "32x32!", "-depth", "8"]
    ref = subprocess.check_output([convert, source, *opts, "rgba:-"])
    samples = [i for i in range(32 * 32) if ref[4 * i + 3] >= 250]
    assert len(samples) > 64 and len({ref[4 * i:4 * i + 3] for i in samples}) > 4
    shot = window.root / "rendered.png"
    last_error = None
    reference = [ref[4 * i + c] for i in samples for c in range(3)]
    ref_colors = [sum(reference[i:i + 3]) for i in range(0, len(reference), 3)]

    def matches(_):
        nonlocal last_error
        window.command("import", "-window", window.id, str(shot))
        actual = subprocess.check_output([convert, shot, "-crop", f"{w}x{h}+{x}+{y}", "+repage", *opts, "rgb:-"])
        assert len(actual) == 3 * 32 * 32
        observed = [actual[3 * i + c] for i in samples for c in range(3)]
        mae = statistics.mean(abs(a - b) for a, b in zip(reference, observed))
        # The real screenshot is mostly pale. A flat panel can have low mean error.
        # Correlate spatial luminance too, independent of the window's palette.
        colors = [sum(observed[i:i + 3]) for i in range(0, len(observed), 3)]
        correlation = statistics.correlation(colors, ref_colors) if max(colors) > min(colors) else 0
        last_error = (mae, correlation)
        return mae < 10 and correlation > 0.9

    try:
        window.wait(matches, "PNG pixels on the paired desktop")
    except AssertionError:
        raise AssertionError(f"PNG mismatch: RGB error and spatial correlation {last_error}, image bounds {box}") from None
    if capture:
        shutil.copyfile(shot, capture / "rendered.png")
    print(f"PASS {width}×{height} PNG pixels at {w}×{h}, mean RGB error {last_error[0]:.2f}/255, spatial correlation {last_error[1]:.3f}.", flush=True)


def configured(profile):
    return tomllib.loads(profile.read_text()).get("host", {}).get("allow_outside_workspace_preview", False)


def run(gui, harness, claude, root, image, capture, legacy_host, phone_harness):
    with ExitStack() as stack:
        local, remote = root / "local", root / "studio"
        local.mkdir()
        remote.mkdir()
        _, env = setup(local, claude, stack)
        provider, target = setup(remote, claude, stack)
        for folder, context in [(local, env), (remote, target)]:
            for key in ("DISPLAY", "XAUTHORITY", "VK_DRIVER_FILES", "LD_LIBRARY_PATH"):
                if key in os.environ:
                    context[key] = os.environ[key]
            runtime = folder / "runtime"
            runtime.mkdir(mode=0o700)
            context.update(XDG_STATE_HOME=str(folder / "state"), XDG_RUNTIME_DIR=str(runtime),
                           XDG_CONFIG_HOME=str(folder / "config"), XDG_SESSION_TYPE="x11",
                           OX_NO_BACKGROUND_UPDATE="1", LANG="C.UTF-8")
            host = legacy_host if folder == remote and legacy_host else gui.with_name("ox-host")
            for name in ("ox", "ox-host"):
                (folder / "bin" / name).symlink_to(host.with_name(name))
            stack.enter_context(session_host(host, folder, context))
        project = remote / "Beta"
        png = remote / image.name
        # This literal :17 filename exercises the original candidate across the settings retry.
        literal = png.with_name(png.name + ":17")
        shutil.copyfile(image, literal)
        png.write_text("The preview must resolve the literal filename.")
        note = project / "sample.md"
        note.write_text("Gilded observations.")
        # Keep the PNG envelope intact while making its compressed stream invalid.
        broken = project / "broken.png"
        damaged = bytearray(image.read_bytes())
        idx = damaged.index(b"IDAT")
        size = int.from_bytes(damaged[idx-4:idx], "big")
        damaged[idx+4] = 0
        end = idx + 4 + size
        damaged[end:end+4] = zlib.crc32(damaged[idx:end]).to_bytes(4, "big")
        broken.write_bytes(damaged)
        if legacy_host:
            links = "\n\n".join(f"[{name}]({path.as_uri()})" for name, path in [
                ("Contactsheet", literal), ("Readme", note), ("Folder", project),
            ])
        else:
            links = f"[Contactsheet]({literal.as_uri()}) · [Readme]({note.as_uri()}) · [Broken]({broken.as_uri()})"
        provider.script = lambda body, prompt: [{"type": "text", "text": links}]
        subprocess.run([remote / "bin/ox", "host", "name", "Preview studio"], check=True, env=target, capture_output=True)
        subprocess.run([remote / "bin/ox", "host", "policy", "set", "always_read"], check=True, env=target, capture_output=True)
        subprocess.run([remote / "bin/ox-host", "project", "create", "Proof", project], check=True, env=target, capture_output=True)
        scope = {"project": str(project), "route": {"runtime": "claude", "billing": {"api": "fixture/demo"}}}
        peer = Client(target["OX_HOST_SOCKET"])
        stack.callback(peer.close)
        peer.open(scope)
        state = peer.until(lambda f: f["type"] == "snapshot")["scopes"][0]
        if "start" not in state["capabilities"]:
            peer.until(lambda f: (s := change(f, "state")) and "start" in s["capabilities"])
        peer.act(scope, "seed-links", {"send_text": [None, "Inspect studio preview"]})
        thread = peer.until(lambda f: f["type"] == "opened")["thread"]
        peer.until(lambda f: any(d.get("kind") == "notification" and d.get("event") == "finished"
                                 and d.get("thread") == thread for d in f.get("changes", [])))
        host_state = Path(target["OX_HOST_STATE_DIR"])
        origin, transport = key_on(host_state)
        env.update(OX_TEST_NATIVE_DIR=str(remote), OX_TEST_ORIGIN=origin, OX_TEST_IROH_ADDR=transport,
                   OX_TEST_PROJECT=str(local / "Alpha"), OX_DESK_STATS_SOCKET=str(local / "stats"))
        if phone_harness:
            shutil.copyfile(image, project / "input.png")
            (remote / "code").write_text(invitation_for(host_state)["short_code"])
            subprocess.run([phone_harness, "--exact", "client::fixture::paired_phone_file_preview", "--ignored"],
                           check=True, env=dict(env, OX_TEST_PNG_CAPABILITY=str(int(not legacy_host))))
        (remote / "code").write_text(invitation_for(host_state)["short_code"])
        app = subprocess.Popen([harness, "--exact", "paired_fleet_window", "--ignored", "--nocapture"], env=env)
        stack.callback(lambda: app.wait(timeout=8))
        stack.callback(app.terminate)
        probe = stack.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM))
        probe.bind(str(local / "probe"))
        probe.settimeout(1)
        window = Window(local, app, env["OX_DESK_STATS_SOCKET"], probe)

        def screenshot(label):
            if capture:
                capture.mkdir(parents=True, exist_ok=True)
                window.command("import", "-window", window.id, str(capture / (label + ".png")))
        stack.callback(screenshot, "last-frame")

        def close_preview():
            window.press("file-preview-close")
            window.wait(lambda s: all(c["id"] != "file-preview-close" for c in s["layout"]),
                        "the file sheet to leave the transcript")
            window.control("Ask for a second opinion")

        def press_tree(prefix, text):
            found = window.wait(lambda s: any(c["id"].startswith(prefix) and text in c["label"]
                                             and c["enabled"] for c in s["layout"]), text)
            control = next(c for c in found["layout"] if c["id"].startswith(prefix) and text in c["label"] and c["enabled"])
            window.press(control["id"])

        def scroll_to(name):
            # Turn the wheel over the page until the control is drawn in full.
            # The layout lists only the visible part of a control.
            target = window.window()
            _, height = map(int, window.command("xdotool", "getwindowgeometry", "--shell", target)
                            .split("WIDTH=")[1].split("\nSCREEN")[0].split("\nHEIGHT="))
            window.command("xdotool", "mousemove", "--window", target, "560", str(height // 2))
            for _ in range(20):
                shown = next((c for c in window.snapshot()["layout"] if name in (c["id"], c["label"])), None)
                if shown and shown["y"] + shown["h"] < height - 8:
                    return
                window.command("xdotool", "click", "5")
                time.sleep(.15)
            raise AssertionError(f"Scrolling the page never showed {name}")

        window.wait(lambda s: s["connected"] and any(c["id"] == "show-fleet-tree" for c in s["layout"]),
                    "the connected native workspace")
        window.press("show-fleet-tree")
        press_tree("tree-host", "Preview studio · collapsed")

        def project_row(state):
            return next((c for c in state["layout"] if c["id"].startswith("tree-project")
                         and c["label"].startswith("Proof · ") and str(project) in c["label"]), None)
        tree = window.wait(project_row, "the remote project row")
        if "collapsed" in project_row(tree)["label"]:
            window.press(project_row(tree)["id"])

        def thread_row(state):
            return next((c for c in state["layout"] if c["id"].startswith("tree-thread")
                         and thread in c["id"] and c["enabled"]), None)
        tree = window.wait(thread_row, "the seeded remote thread")
        window.press(thread_row(tree)["id"])
        window.control("Ask for a second opinion")
        window.word("Contactsheet", after_x=240)
        screenshot("transcript")
        if legacy_host:
            window.word("Readme", click=True, after_x=240)
            window.word("Gilded", after_x=240)
            window.control("file-preview-copy-content")
            close_preview()
            window.word("Folder", click=True, after_x=240)
            window.press("sample.md")
            window.word("Gilded", after_x=240)
            close_preview()
            window.word("Contactsheet", click=True, after_x=240)
            window.press("allow-outside-preview")
            err = window.control("file-preview-save-error", enabled=False)
            assert "Update OX on this host" in err["label"], err
            window.control("file-preview-copy-path")
            screenshot("old-host-upgrade")
            print("PASS older host Markdown, folder entry and upgrade guidance.", flush=True)
            return
        window.word("Contactsheet", click=True, after_x=240)
        profile = remote / "codex/codeox.toml"
        local_profile = local / "codex/codeox.toml"
        original = profile.read_text()
        # Relay the real companion's disk error. Reading the file must wait
        # for a successful edit; Copy path and the retry action stay usable.
        window.control("file-preview-copy-path")
        screenshot("outside-workspace")
        try:
            profile.write_text('host = "wrong type"\n' + original)
            window.press("allow-outside-preview")
            err = window.control("file-preview-save-error", enabled=False)
            assert "Expected [host] to be a table" in err["label"], err
            window.control("file-preview-copy-path")
            screenshot("save-error")
        finally:
            profile.write_text(original)
        window.press("allow-outside-preview")
        window.wait(lambda _: configured(profile), "the owning host's saved permission")
        assert not configured(local_profile), "the controller's permission changed"
        verify_image(window, image, capture)

        def pixels_alive(state):
            return any(w["preview_pixels_alive"] for w in state["windows"])

        assert pixels_alive(window.snapshot()), "the native PNG allocation was not observed"
        window.press("file-preview-copy-path")
        close_preview()
        window.wait(lambda s: not pixels_alive(s), "release of the previous sheet's decoded pixels")
        window.press("choose-local")
        window.press("composer")
        window.key("ctrl+v")
        window.wait(lambda s: s.get("draft") == str(literal), "the retried PNG's literal path on the native clipboard")

        # Hosts opens directly on the remote controller's current machine.
        studio = "select-host-" + (host_state / "host-id").read_text().strip()
        window.press(studio)
        window.press("manage-hosts")
        window.control("Host name and labels")
        scroll_to("host-file-preview-settings")
        window.press("host-file-preview-settings")
        window.control("host-file-preview-settings")
        scroll_to("Workspace only")
        window.press("Workspace only")
        window.wait(lambda _: not configured(profile), "turning off outside previews on Preview studio")
        assert not configured(local_profile)
        window.control("Workspace only")  # The settings response has reached the controller.
        window.press(studio)
        window.control("session-host-route", enabled=False)
        window.word("Contactsheet", click=True, after_x=240)
        window.control("allow-outside-preview")

        # Hold the host's real config-write lock to close the first preview
        # and open another while its authenticated save is definitely in flight.
        with (profile.parent / ".codeox.toml.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            window.press("allow-outside-preview")
            busy = window.control("Saving…", enabled=False)
            assert not busy["enabled"] and not configured(profile)
            close_preview()
            window.word("Readme", click=True, after_x=240)
            assert window.control("file-preview-path", enabled=False)["label"] == str(note)
        window.wait(lambda _: configured(profile), "completion of the first sheet's host edit")
        window.control("file-preview-copy-content")
        window.word("Gilded", after_x=240)
        assert not configured(local_profile)
        close_preview()
        window.word("Broken", click=True, after_x=240)
        window.word("decode", after_x=240)
        window.control("file-preview-copy-path")
        print("PASS failed save, exact retry, Copy path, scoped Hosts setting, replacement sheet and malformed PNG.", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gui", type=Path)
    parser.add_argument("desktop_test", type=Path)
    parser.add_argument("claude", type=Path)
    parser.add_argument("--png", type=Path, default=Path(__file__).resolve().parents[1] / "ox-desktop/assets/workstation.png")
    parser.add_argument("--capture", type=Path)
    parser.add_argument("--phone-harness", type=Path, help="Also verify signed phone-class reads on this host.")
    parser.add_argument("--legacy-host", type=Path, help="Verify against a packaged host predating PNG support.")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="ox-file-") as tmp:
        run(args.gui.resolve(), args.desktop_test.resolve(), args.claude.resolve(), Path(tmp), args.png.resolve(), args.capture, args.legacy_host, args.phone_harness)
