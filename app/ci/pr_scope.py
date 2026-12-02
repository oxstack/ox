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
        "install.sh", "src/update.rs", "src/update/*", "src/managed_install.rs", "app/package.sh", "app/packaging/*",
        "app/ci/release-assets.sh", "app/ci/macos-*.sh", "app/tests/host_clean_account.sh",
        "app/tests/host_service.py", ".github/workflows/desktop.yml",
    )
    window_tests = (
        "app/gate.toml", "app/ci/linux-deps.sh", "app/ci/apt-update.sh",
        "app/ci/apt_archives.py", "app/ci/test_apt_archives.py",
        "app/ci/browser-runtime.sh",
        "app/ci/*protocol.sh", "app/ci/test-bin.sh", "app/ci/wayland-smoke.sh",
        "app/ox-desk-probe/*", "app/tests/*_window.py", "app/tests/packaged-window*",
        "app/tests/probe_input.py", "app/tests/stock_*.py", "app/tests/gtk_drop.py",
        "app/tests/claude_stock_session.py",
    )
    build_inputs = (
        "Cargo.*", "build.rs", ".cargo/*", "rust-toolchain*", "app/Cargo.*",
        "app/build.rs", "app/.cargo/*", "app/rust-toolchain*",
        "app/ox-*/Cargo.toml", "app/ox-*/build.rs", "app/gpui-mobile/Cargo.toml",
    )
    # ox-desktop and the browser's real server share these local build inputs.
    shared = (*build_inputs, "app/ox-desk-core/src/*", "app/ox-pty/src/*", "app/ox-memory/src/*",
              "src/claude_models.rs", "src/claude_worker_contract.rs", "src/settings_protocol*",
              "src/worker_checkout.rs", "src/managed_install.rs", "src/desktop_state.rs", "src/update_preferences.rs",
              "app/ox-host-service/src/*",
              ".github/workflows/ci.yml", "app/ci/pr_scope.py")
    mac_desktop = (*shared, "app/ox-desktop/*", "app/ox-host-service/src/*",
                   "app/ox-host-web/src/*", "src/version.rs")
    # The phone settings tests launch the ox CLI against a temporary configuration.
    browser = (*shared, "app/ox-host/*", "app/ox-host-web/*", "src/*", "app/ci/browser-runtime.sh")
    mobile = (*shared, "app/ox-host-web/src/*", "app/ox-host-protocol/*",
              "app/ox-mobile/*", "app/gpui-mobile/*", "app/packaging/ox-desktop.png", ".github/workflows/mobile.yml")
    native_tests = (
        *build_inputs, "src/*.rs", "tests/*.rs", "app/ox-*/*.rs", "app/gpui-mobile/*.rs",
        "app/ox-*/tests/*", "app/tests/*",
        "app/ci/*", ".github/workflows/*",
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
            "mobile": full_ci or touched(mobile)}


if __name__ == "__main__":
    paths = changed_paths(os.environ.get("SCOPE_BASE") or "HEAD^1")
    full = os.environ.get("FULL_CI") == "true"
    docs_only = documentation_only(paths) and not full
    flags = lanes([] if docs_only else paths, full)
    flags["docs_only"] = docs_only
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as out:
        for key, value in flags.items():
            print(f"{key}={json.dumps(value)}", file=out)
