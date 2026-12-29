#!/usr/bin/env python3
"""Decide OX merge check from the results of the jobs it needs.

macOS Intel reports on a pull request and a merge candidate and does not decide
them. Its jobs carry continue-on-error, which covers a failure. A hosted runner
that is lost ends at the job's time limit as cancelled, which it does not
cover, so a cancelled lane is accepted when Intel is all that did not pass.
"""

import json
import os
import subprocess

INTEL = ("(macos-x86_64)", "(macos-26-intel)")
# The lanes with an Intel leg, and how the names of their jobs begin.
INTEL_LANES = {
    "release": "Release binaries (",
    "native": "Native process and host tests (",
    "desktop-release": "Build matching desktop packages / ",
}


def selected_lanes(scope):
    lanes = {"version", "docs"}
    if scope["docs_only"] != "true":
        lanes.update(("fast", "verify", "release"))
    for lane, flag in [("native", "native"), ("desktop-release", "packages"),
                       ("mobile", "mobile"), ("release-assets", "full")]:
        if scope[flag] == "true":
            lanes.add(lane)
    if json.loads(scope["focused"]):
        lanes.add("focused")
    return lanes


def only_intel_lost(lane, jobs):
    """True when the lane lost an Intel job and its other jobs passed.

    The other lanes answer for themselves: a job of theirs may fail and be advisory.
    """
    lost = False
    for job in jobs:
        if not job["name"].startswith(INTEL_LANES[lane]):
            continue
        if job["status"] != "completed" or job["conclusion"] in ("success", "skipped"):
            continue
        if not job["name"].endswith(INTEL):
            return False
        lost |= job["conclusion"] == "cancelled"
    return lost


def refused(needs, jobs):
    """The first lane that blocks a merge, or None. `jobs` is called only for a cancelled lane."""
    selected = selected_lanes(needs["version"]["outputs"])
    for name, need in needs.items():
        expected = "success" if name in selected else "skipped"
        print(f"{name}: {need['result']} (expected {expected})")
        if need["result"] == expected:
            continue
        if name in selected and name in INTEL_LANES and need["result"] == "cancelled" and only_intel_lost(name, jobs()):
            print(f"::warning::{name}: a macOS Intel runner was lost. It does not decide a merge.")
            continue
        return name
    return None


def run_jobs():
    path = "repos/{GITHUB_REPOSITORY}/actions/runs/{GITHUB_RUN_ID}/attempts/{GITHUB_RUN_ATTEMPT}/jobs?per_page=100"
    pages = subprocess.run(["gh", "api", "--paginate", "--slurp", path.format(**os.environ)],
                           check=True, stdout=subprocess.PIPE, text=True).stdout
    return [job for page in json.loads(pages) for job in page["jobs"]]


if __name__ == "__main__":
    raise SystemExit(1 if refused(json.loads(os.environ["RESULTS"]), run_jobs) else 0)
