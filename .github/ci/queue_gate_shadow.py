#!/usr/bin/env python3
"""Observe a narrow candidate check without changing the required merge gate."""

import argparse
import os
from pathlib import Path
import re
import subprocess
import time


QUEUE_FILES = frozenset(("auto-queue.sh", "test_auto_queue.py"))


def queue_only_dir(paths):
    """Return the CI directory only for a nonempty set of queue-script edits."""
    paths = set(paths)
    for directory in (Path("desktop/ci"), Path("app/ci")):
        if paths and paths <= {str(directory / name) for name in QUEUE_FILES}:
            return directory
    return None


def changed_paths(base, head):
    if not all(re.fullmatch(r"[0-9a-f]{40}", value) for value in (base, head)):
        raise ValueError("Expected exact GitHub event commit SHAs")
    checked_out = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    if checked_out != head:
        raise ValueError("Checkout does not match the candidate SHA")
    # Do not hide an out-of-scope deletion under a rename into an allowed path.
    entries = subprocess.check_output(
        ["git", "diff", "--name-only", "--no-renames", "-z", base, head, "--"]
    )
    return [os.fsdecode(path) for path in entries.split(b"\0") if path]


def run_queue_tests(directory):
    for name in QUEUE_FILES:
        if not (directory / name).is_file():
            raise ValueError(f"Missing queue check input: {directory / name}")
    subprocess.run(["bash", "-n", str(directory / "auto-queue.sh")], check=True)
    subprocess.run(
        ["python3", "-m", "unittest", "discover", "-s", str(directory), "-p", "test_auto_queue.py"],
        check=True,
    )


def report(base, head):
    start = time.monotonic()
    verdict = "error"
    try:
        directory = queue_only_dir(changed_paths(base, head))
        if directory is None:
            verdict = "not eligible; keep full CI"
            return 0
        run_queue_tests(directory)
        verdict = "passed"
        return 0
    except (subprocess.CalledProcessError, ValueError) as error:
        print(error)
        return 1
    finally:
        result = (
            f"Queue gate shadow: {verdict} ({time.monotonic() - start:.1f}s of check execution).\n\n"
            f"Candidate: `{head}` | Base: `{base}`\n\n"
            "Compare with OX merge check for this candidate. This observer is not required.\n"
        )
        print(result)
        if summary := os.getenv("GITHUB_STEP_SUMMARY"):
            with open(summary, "a", encoding="utf-8") as file:
                file.write(result)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base")
    parser.add_argument("head")
    args = parser.parse_args()
    raise SystemExit(report(args.base, args.head))
