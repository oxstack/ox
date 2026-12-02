"""Choose extra PR checks from the delta main would receive, including deleted paths."""
import json
import os
import subprocess
from fnmatch import fnmatchcase
from pathlib import Path


def documentation_only(paths):
    return bool(paths) and all(
        path.endswith(".md") and ("/" not in path or path.startswith("docs/") or path.endswith("/README.md"))
        for path in paths
    )


def changed_paths(base):
    raw = subprocess.check_output(["git", "diff", "--no-renames", "--name-only", "-z", base, "HEAD", "--"])
    return [os.fsdecode(path) for path in raw.split(b"\0") if path]


def lanes(paths, full_ci):
    packaging = (
        "install.sh", "src/update.rs", "src/update/*", "src/managed_install.rs", "desktop/package.sh", "desktop/packaging/*",
        "desktop/ci/release-assets.sh", "desktop/ci/macos-*.sh", "desktop/tests/host_clean_account.sh",
        "desktop/tests/host_service.py", ".github/workflows/desktop.yml",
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


def validation_scope(paths, event, full_ci):
    docs_only = documentation_only(paths) and not full_ci
    full = full_ci or (event == "merge_group" and not docs_only)
    flags = lanes([] if docs_only else paths, full)
    flags["docs_only"] = docs_only
    return flags


if __name__ == "__main__":
    paths = changed_paths(os.environ.get("SCOPE_BASE") or "HEAD^1")
    flags = validation_scope(paths, os.environ["GITHUB_EVENT_NAME"], os.environ.get("FULL_CI") == "true")
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as out:
        for key, value in flags.items():
            print(f"{key}={json.dumps(value)}", file=out)
