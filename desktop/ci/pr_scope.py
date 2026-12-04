"""Choose extra PR checks from the delta main would receive, including deleted paths."""
import json
import os
import re
import subprocess
from fnmatch import fnmatchcase
from pathlib import Path


def documentation_only(paths):
    guides = {"desktop/ox-mobile/DESIGN.md", "desktop/ox-mobile/Verification.txt",
              "desktop/ox-mobile/live-activity/VERIFICATION.md", "mobile-push-relay/CONTAINER.md",
              "mobile-push-relay/RUNNING.md"}
    return bool(paths) and all(
        path in guides or (path.endswith(".md") and ("/" not in path or path.startswith("docs/") or path.endswith("/README.md")))
        for path in paths
    )


def changed_paths(base, head="HEAD"):
    raw = subprocess.check_output(["git", "diff", "--no-renames", "--name-only", "-z", base, head, "--"])
    return [os.fsdecode(path) for path in raw.split(b"\0") if path]


def lanes(paths, full_ci):
    packaging = (
        "install.sh", "src/update.rs", "src/update/*", "src/managed_install.rs", "desktop/package.sh", "desktop/packaging/*",
        "desktop/ci/release-assets.sh", "desktop/ci/macos-*.sh", "desktop/tests/host_clean_account.sh",
        "desktop/tests/host_service.py", ".github/workflows/desktop.yml",
        # Every package runner installs stock clients through these.
        "desktop/ci/npm.sh", ".github/actions/stock-client-downloads/*",
        ".github/actions/upload-artifact/*",
    )
    window_tests = (
        "desktop/gate.toml", "desktop/ci/linux-deps.sh", "desktop/ci/apt-update.sh",
        "desktop/ci/apt_archives.py", "desktop/ci/test_apt_archives.py",
        "desktop/ci/browser-runtime.sh",
        "desktop/ci/*protocol.sh", "desktop/ci/test-bin.sh", "desktop/ci/wayland-smoke.sh",
        "desktop/ox-desk-probe/*", "desktop/tests/*_window.py", "desktop/tests/packaged-window*",
        "desktop/tests/probe_input.py", "desktop/tests/stock_*.py", "desktop/tests/gtk_drop.py",
        "desktop/tests/claude_stock_session.py",
    )
    build_inputs = (
        "Cargo.*", "build.rs", ".cargo/*", "rust-toolchain*", "desktop/Cargo.*",
        "desktop/build.rs", "desktop/.cargo/*", "desktop/rust-toolchain*",
        "desktop/ox-*/Cargo.toml", "desktop/ox-*/build.rs",
    )
    # ox-desktop and the browser's real server share these local build inputs.
    shared = (*build_inputs, "desktop/ox-desk-core/src/*", "desktop/ox-pty/src/*", "desktop/ox-memory/src/*",
              "src/claude_models.rs", "src/claude_worker_contract.rs", "src/settings_protocol*",
              "src/worker_checkout.rs", "src/managed_install.rs", "src/desktop_state.rs", "src/update_preferences.rs",
              "desktop/ox-host-service/src/*",
              ".github/workflows/ci.yml", "desktop/ci/pr_scope.py")
    mac_desktop = (*shared, "desktop/ox-desktop/*", "desktop/ox-host-service/src/*",
                   "desktop/ox-host-web/src/*", "src/version.rs")
    # The phone settings tests launch the ox CLI against a temporary configuration.
    browser = (*shared, "desktop/ox-host/*", "desktop/ox-host-web/*", "src/*", "desktop/ci/browser-runtime.sh")
    mobile = (*shared, "desktop/ox-host-web/src/*", "desktop/ox-host-protocol/*",
              "desktop/ox-mobile/*", "desktop/packaging/ox-desktop.png", ".github/workflows/mobile.yml")
    native_tests = (
        *build_inputs, "src/*.rs", "tests/*.rs", "desktop/ox-*/*.rs",
        "desktop/ox-*/tests/*", "desktop/tests/*",
        "desktop/ci/*", ".github/workflows/*",
    )

    def touched(patterns):
        return any(fnmatchcase(path, pattern) for path in paths for pattern in patterns)

    # full-ci asks for the legs main builds: every release binary, every native
    # leg and all four desktop packages, so green predicts the release build.
    mac_package = full_ci or touched((*packaging, "desktop/tests/*.swift", "desktop/ox-desk-probe/src/gate.py",
                                      "desktop/gate.toml"))
    packages = mac_package or full_ci or touched(window_tests)
    # The package runs the same tests on its platform. Exercise the focused workflow
    # itself when it or its selector changes, even if this PR also changes packaging.
    verify_focus = touched((".github/workflows/ci.yml", "desktop/ci/pr_scope.py", "desktop/ci/test-bin.sh"))
    focused = []
    if verify_focus or (not mac_package and (full_ci or touched(mac_desktop))):
        focused.append("macos-26")
    if verify_focus or (not packages and touched(browser)):
        focused.append("ubuntu-24.04")
    return {"native": full_ci or touched(native_tests), "packages": packages,
            "mac_package": mac_package, "focused": focused, "full": full_ci,
            "mobile": full_ci or touched(mobile)}


def delivery_channels(paths):
    """Distribution inputs, independent of which validation matrix was requested."""
    channels = set()
    for path in paths:
        if documentation_only([path]):
            continue
        if android_input(path):
            channels.add("android")
        if path.startswith("desktop/ox-mobile/"):
            relative = path.removeprefix("desktop/ox-mobile/")
            android_only = ("android/*", "src/android_*.rs", "src/native_pairing.rs", "src/native_transcript.rs",
                            "src/qr_decode.rs", "*android*.sh", "gradle-release.py", "tests/android_*")
            if not any(fnmatchcase(relative, pattern) for pattern in android_only):
                channels.add("testflight")
        elif path == ".github/workflows/mobile.yml":
            channels.add("testflight")
        elif lanes([path], False)["mobile"] or path in ("desktop/ci/delivery.py", ".github/workflows/delivery-watch.yml"):
            channels.update(("dev", "testflight"))
        elif path.startswith(("src/", "tests/", "examples/", "desktop/ox-desktop/", "desktop/ox-host/",
                              "desktop/ox-desk-probe/", "desktop/ci/", "desktop/tests/", "desktop/packaging/")) or path in (
                                  "install.sh", "desktop/package.sh", "desktop/gate.toml"):
            channels.add("dev")
        elif path.startswith(("mobile-push-worker/", "mobile-push-relay/")):
            continue  # Independently deployed services.
        else:
            channels.update(("dev", "testflight"))
    return channels


def android_input(path):
    if documentation_only([path]) or not lanes([path], False)["mobile"]:
        return False
    ios_only = ("desktop/ox-mobile/*.m", "desktop/ox-mobile/*.h", "desktop/ox-mobile/*.plist",
                "desktop/ox-mobile/live-activity/*", "desktop/ox-mobile/*testflight*",
                "desktop/ox-mobile/check-ios-launch.sh", "desktop/ox-mobile/ios_provisioning.py",
                "desktop/ox-mobile/src/ios_*.rs")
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
