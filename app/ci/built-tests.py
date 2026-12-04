#!/usr/bin/env python3
"""Move a build of the app workspace's tests to another machine and run it there.

  built-tests.py pack ARTIFACTS ARCHIVE   every executable the build produced, as a tar
  built-tests.py run ARTIFACTS            run every test executable, as `cargo test` does

ARTIFACTS is the output of
  cargo test --workspace --no-run --message-format=json-render-diagnostics

macOS Intel compiles two to three times slower than Apple silicon and runs the
result as fast, so the package job's Intel leg compiles nothing: an Apple
silicon runner builds for x86_64-apple-darwin and the Intel runner unpacks
that build at the same path and runs it. The path matters. Tests hold the
absolute paths cargo compiled in (CARGO_BIN_EXE_*, CARGO_MANIFEST_DIR), so the
archive keeps each file's place below the checkout.

`run` starts each executable in its package directory with CARGO_MANIFEST_DIR
set and stops at the first failure, like `cargo test`. It does not run
documentation tests, which cargo compiles when it runs them.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile


def artifacts(path):
    """(executable, manifest, is a test) for each executable, in build order."""
    found = []
    for line in Path(path).read_text().splitlines():
        try:
            message = json.loads(line)
        except ValueError:
            continue
        if isinstance(message, dict) and message.get("reason") == "compiler-artifact" and message.get("executable"):
            found.append((message["executable"], message["manifest_path"], bool(message["profile"]["test"])))
    return found


def pack(listing, archive, root):
    built = artifacts(listing)
    if not any(test for _, _, test in built):
        raise SystemExit(f"{listing} names no test executable")
    with tarfile.open(archive, "w") as tar:
        for executable in sorted({executable for executable, _, _ in built}):
            tar.add(executable, arcname=str(Path(executable).resolve().relative_to(root)))


def run(listing):
    tests = [(executable, manifest) for executable, manifest, test in artifacts(listing) if test]
    if not tests:
        raise SystemExit(f"{listing} names no test executable")
    for executable, manifest in tests:
        package = str(Path(manifest).parent)
        print(f"     Running {executable}", flush=True)
        code = subprocess.run([executable], cwd=package, env=dict(os.environ, CARGO_MANIFEST_DIR=package),
                              check=False).returncode
        if code:
            raise SystemExit(f"error: test failed: {executable} (exit {code})")
    print(f"{len(tests)} test executables passed")


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "pack":
        pack(sys.argv[2], sys.argv[3], Path.cwd().resolve())
    elif len(sys.argv) == 3 and sys.argv[1] == "run":
        run(sys.argv[2])
    else:
        raise SystemExit(__doc__)
