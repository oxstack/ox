"""Choose extra PR checks from the delta main would receive, including deleted paths."""
import json
import os
import re
import subprocess
from fnmatch import fnmatchcase
from pathlib import Path


def documentation_only(paths):
    guides = {"app/ox-mobile/DESIGN.md", "app/ox-mobile/Verification.txt",
              "app/ox-mobile/live-activity/VERIFICATION.md", "mobile-push-relay/CONTAINER.md",
              "mobile-push-relay/RUNNING.md"}
    return bool(paths) and all(
        path in guides or (path.endswith(".md") and ("/" not in path or path.startswith("docs/") or path.endswith("/README.md")))
        for path in paths
    )


def changed_paths(base, head="HEAD"):
    raw = subprocess.check_output(["git", "diff", "--no-renames", "--name-only", "-z", base, head, "--"])
    paths = [os.fsdecode(path) for path in raw.split(b"\0") if path]
    # Delivery markers and queue timing reports can refer to commits before the workspace moved.
    return ["app/" + path.removeprefix("desktop/") if path.startswith("desktop/") else path for path in paths]


def lanes(paths, full_ci):
    packaging = (
        "install.sh", "src/update.rs", "src/update/*", "src/managed_install.rs", "app/package.sh", "app/packaging/*",
        "app/ci/release-assets.sh", "app/ci/macos-*.sh", "app/tests/host_clean_account.sh",
        "app/tests/host_service.py", ".github/workflows/desktop.yml",
        "app/ci/build-oxa.sh", "app/tests/host_oxa_session.py", "src/oxa_host.rs",
        # Every package runner installs stock clients through these.
        "app/ci/npm.sh", ".github/actions/stock-client-downloads/*",
        ".github/actions/upload-artifact/*", ".github/actions/ghostty-vt/*",
        "app/ci/ghostty-vt.sh",
    )
    window_tests = (
        "app/gate.toml", "app/ci/linux-deps.sh", "app/ci/apt-update.sh",
        "app/ci/apt_archives.py", "app/ci/test_apt_archives.py",
        ".github/actions/apt-index/*",
        "app/ci/*protocol.sh", "app/ci/test-bin.sh", "app/ci/built-tests.py", "app/ci/await-artifact.sh", "app/ci/wayland-smoke.sh",
        "app/ox-desk-probe/*", "app/tests/*_window.py", "app/tests/packaged-window*",
        "app/tests/probe_input.py", "app/tests/stock_*.py", "app/tests/gtk_drop.py",
        "app/tests/claude_stock_session.py",
    )
    build_inputs = (
        "Cargo.*", "build.rs", ".cargo/*", "rust-toolchain*", "app/Cargo.*",
        "app/build.rs", "app/.cargo/*", "app/rust-toolchain*",
        "app/ox-*/Cargo.toml", "app/ox-*/build.rs",
    )
    # ox-desktop and the browser's real server share these local build inputs.
    shared = (*build_inputs, "app/ox-desk-core/src/*", "app/ox-pty/src/*", "app/ox-memory/src/*",
              "app/ox-terminal-grid/src/*", "app/common/terminal_view.rs", "app/common/terminal_record.rs",
              "app/common/home_scene.rs",
              "app/common/protocol_update.rs", "app/common/protocol_update_task.rs",
              "src/claude_models.rs", "src/claude_worker_contract.rs", "src/settings_protocol*",
              "src/worker_checkout.rs", "src/managed_install.rs", "src/desktop_state.rs", "src/update_preferences.rs",
              "app/ox-host-service/src/*", "app/ox-worktree/src/*",
              ".github/workflows/ci.yml", "app/ci/pr_scope.py")
    mac_desktop = (*shared, "app/ox-desktop/*", "app/ox-host-service/src/*",
                   "app/ox-host-web/src/*", "src/version.rs")
    # The phone settings tests launch the ox CLI against a temporary configuration.
    browser = (*shared, "app/ox-host/*", "app/ox-host-web/*", "src/*")
    mobile = (*shared, "app/ox-host/src/engine/fleet.rs", "app/ox-host/src/engine/evidence.rs",
              "app/ox-host/src/engine/routines.rs", "app/ox-host/src/engine/review_guide.rs",
              "app/ox-host/src/engine/side_chat.rs", "app/ox-host/src/engine/planner.rs",
              "app/ox-host/src/engine/portable_task.rs", "app/ox-host-web/src/*", "app/ox-host-protocol/*",
              "app/ox-mobile/*", "app/packaging/ox-desktop.png", "app/packaging/ox-mobile-icon.png",
              ".github/workflows/mobile.yml")
    # What decides whether a stock agent's prompt takes a correction.
    corrections = ("app/ox-pty/*", "app/common/terminal_record.rs", "app/ox-host-web/src/operator.rs",
                   "app/tests/stock_terminal_replace.py", "app/ci/stock-clients.sh", "app/ci/stock-opencode.sh",
                   "app/gate.toml", ".github/actions/ghostty-vt/*", "app/ci/ghostty-vt.sh",
                   ".github/workflows/ci.yml", "app/ci/pr_scope.py")
    native_tests = (
        *build_inputs, "src/*.rs", "tests/*.rs", "app/ox-*/*.rs",
        "app/ox-*/tests/*", "app/tests/*",
        "app/ci/*", "evals/*", ".github/workflows/*",
    )

    def touched(patterns):
        return any(fnmatchcase(path, pattern) for path in paths for pattern in patterns)

    # full-ci asks for the legs main builds: every release binary, every native
    # leg and all four desktop packages, so green predicts the release build.
    mac_package = full_ci or touched((*packaging, "app/tests/*.swift", "app/ox-desk-probe/src/gate.py",
                                      "app/gate.toml"))
    packages = mac_package or full_ci or touched(window_tests)
    # The package runs the same tests on its platform. Exercise the focused workflow
    # itself when it or its selector changes, even if this PR also changes packaging.
    verify_focus = touched((".github/workflows/ci.yml", "app/ci/pr_scope.py", "app/ci/test-bin.sh"))
    focused = []
    if verify_focus or (not mac_package and (full_ci or touched(mac_desktop))):
        focused.append("macos-26")
    if verify_focus or (not packages and touched(browser)):
        focused.append("ubuntu-24.04")
    return {"native": full_ci or touched(native_tests), "packages": packages,
            "mac_package": mac_package, "focused": focused, "full": full_ci,
            "mobile": full_ci or touched(mobile), "corrections": full_ci or touched(corrections)}


def delivery_channels(paths):
    """Distribution inputs, independent of which validation matrix was requested."""
    channels = set()
    for path in paths:
        if documentation_only([path]):
            continue
        if android_input(path):
            channels.add("android")
        if path.startswith("app/ox-mobile/"):
            relative = path.removeprefix("app/ox-mobile/")
            android_only = ("android/*", "src/android_*.rs", "src/native_pairing.rs", "src/native_transcript.rs",
                            "src/qr_decode.rs", "*android*.sh", "gradle-release.py", "tests/android_*")
            if not any(fnmatchcase(relative, pattern) for pattern in android_only):
                channels.add("testflight")
        elif path == ".github/workflows/mobile.yml":
            channels.add("testflight")
        elif lanes([path], False)["mobile"] or path in ("app/ci/delivery.py", ".github/workflows/delivery-watch.yml"):
            channels.update(("dev", "testflight"))
        elif path.startswith(("src/", "tests/", "examples/", "app/ox-desktop/", "app/ox-host/",
                              "app/ox-desk-probe/", "app/ci/", "app/tests/", "app/packaging/")) or path in (
                                  "install.sh", "app/package.sh", "app/gate.toml"):
            channels.add("dev")
        elif path.startswith(("mobile-push-worker/", "mobile-push-relay/", "relay-gate/", "evals/")):
            continue  # Independently deployed services and offline eval harnesses.
        else:
            channels.update(("dev", "testflight"))
    return channels


def android_input(path):
    if documentation_only([path]) or not lanes([path], False)["mobile"]:
        return False
    ios_only = ("app/ox-mobile/*.m", "app/ox-mobile/*.h", "app/ox-mobile/*.plist",
                "app/ox-mobile/live-activity/*", "app/ox-mobile/*testflight*",
                "app/ox-mobile/check-ios-launch.sh", "app/ox-mobile/ios_provisioning.py",
                "app/ox-mobile/src/ios_*.rs")
    return not any(fnmatchcase(path, pattern) for pattern in ios_only)


def validation_scope(paths, event, full_ci):
    docs_only = documentation_only(paths) and not full_ci
    full = full_ci or (event == "merge_group" and not docs_only)
    flags = lanes([] if docs_only else paths, full)
    flags["docs_only"] = docs_only
    return flags


if __name__ == "__main__":
    base = os.environ.get("SCOPE_BASE")
    paths = changed_paths(base or "HEAD^1")
    event = os.environ["GITHUB_EVENT_NAME"]
    force_full = os.environ.get("FULL_CI") == "true"
    flags = validation_scope(paths, event, force_full)
    # Report the PR-shaped alternative from the same diff. These observations
    # do not contribute to the selected jobs or the required check's result.
    head = os.environ.get("GITHUB_SHA", "")
    if event == "merge_group" and all(re.fullmatch(r"[0-9a-f]{40}", ref or "") for ref in (base, head)):
        checkout = subprocess.run(["git", "rev-parse", "HEAD"], text=True, capture_output=True)
        if checkout.returncode == 0 and checkout.stdout.strip() == head:
            print("OX_QUEUE_SHADOW " + json.dumps({
                "base": base,
                "head": head,
                "scope": validation_scope(paths, "pull_request", force_full),
            }, sort_keys=True))
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as out:
        for key, value in flags.items():
            print(f"{key}={json.dumps(value)}", file=out)
