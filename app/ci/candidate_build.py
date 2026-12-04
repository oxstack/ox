"""Find the merge candidate that already built what main is about to release.

The merge queue builds and tests every code candidate with the full unsigned
release matrix, and main then fast-forwards to that same commit and builds it
again. This reports whether the candidate's artifacts could have been
released instead. It observes only: nothing is signed or published from them.
"""
import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

from delivery import git, remote_position
from pr_scope import changed_paths, delivery_channels

QUEUE_BRANCH = "gh-readonly-queue/main/"
VERSION = re.compile(r"ox-(\d+\.\d+\.\d+-dev\.\d+)-x86_64-unknown-linux-gnu")


def release_source(position, head):
    """Return the newest commit after position that changed what dev ships, or None."""
    history = git("log", "--first-parent", "--format=%H %P", f"{position}..{head}")
    for line in history.splitlines():
        commit, parent, *_ = line.split()
        if "dev" in delivery_channels(changed_paths(parent, commit)):
            return commit
    return None


def trusted(run, repo, sha):
    """Accept only this repository's own green queue run of ci.yml on exactly this commit."""
    return (run.get("event") == "merge_group" and run.get("path") == ".github/workflows/ci.yml"
            and run.get("head_sha") == sha and run.get("conclusion") == "success"
            and (run.get("head_branch") or "").startswith(QUEUE_BRANCH)
            and (run.get("head_repository") or {}).get("full_name") == repo)


def candidate_run(repo, sha):
    runs = json.loads(subprocess.check_output([
        "gh", "api", f"repos/{repo}/actions/workflows/ci.yml/runs?event=merge_group&head_sha={sha}&per_page=100",
    ], text=True))["workflow_runs"]
    matches = [run for run in runs if trusted(run, repo, sha)]
    return max(matches, key=lambda run: run["id"]) if matches else None


def built_version(directory):
    """Read the one dev version the candidate compiled into its Linux x86-64 binary's name."""
    versions = {match[1] for path in (directory / "ox-x86_64-unknown-linux-gnu").glob("ox-*")
                if (match := VERSION.fullmatch(path.name))}
    return versions.pop() if len(versions) == 1 else None


def order(version):
    """Sort key the updater's comparison agrees with: 0.0.1-dev.2143 -> (0, 0, 1, 2143)."""
    return tuple(int(part) for part in re.fullmatch(r"(\d+)\.(\d+)\.(\d+)-dev\.(\d+)", version).groups())


def published_version(repo):
    """Read the version of the rolling dev pre-release from its Linux x86-64 asset, or None."""
    names = subprocess.check_output(["gh", "api", f"repos/{repo}/releases/tags/dev", "--jq", ".assets[].name"],
                                    text=True).split()
    versions = {match[1] for name in names if (match := VERSION.fullmatch(name))}
    return versions.pop() if len(versions) == 1 else None


def observe(repo, head, directory):
    position = remote_position("dev")
    if not position:
        return "no verified dev delivery to measure from"
    source = release_source(position, head)
    if not source:
        return f"nothing after verified dev delivery {position[:7]} changes what dev ships"
    run = candidate_run(repo, source)
    if not run:
        return f"no green merge-queue run of ci.yml built {source}"
    where = f"candidate run {run['id']} (#{run['run_number']}) of {source[:7]}"
    # gh follows temporary signed storage URLs and names them in its errors. Keep them out of the log.
    download = subprocess.run(["gh", "run", "download", str(run["id"]), "--repo", repo, "--pattern", "ox-*",
                               "--dir", str(directory)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if download.returncode:
        return f"{where}: its artifacts did not download (gh exit {download.returncode})"
    version = built_version(directory)
    if not version:
        return f"{where}: no single dev version among its Linux x86-64 files"
    check = subprocess.run([str(Path(__file__).with_name("release-assets.sh")), "--unsigned", str(directory), version],
                           capture_output=True, text=True)
    if check.returncode:
        return f"{where}: version {version} fails the release asset list: {check.stderr.strip()[-300:]}"
    files = len(check.stdout.splitlines())
    # Run numbers are shared by pull request, queue and main runs, so a queue build of a newer
    # commit can carry a lower number than main's build of an older one. An installed dev build
    # only takes a higher version: releasing a lower one would reach nobody.
    published = published_version(repo)
    if not published:
        return f"{where}: complete as {version}, but the published dev version could not be read"
    if order(version) <= order(published):
        return (f"{where}: complete, but its version {version} does not advance the published {published}; "
                "main's own build is needed")
    return f"REUSABLE {where}: version {version} advances {published}, {files} release files match their checksums"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("head")
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    try:
        result = observe(os.environ["GITHUB_REPOSITORY"], args.head, args.directory)
    except (subprocess.CalledProcessError, ValueError, KeyError, OSError) as error:
        result = f"could not complete the observation ({type(error).__name__})"
    line = f"Merge candidate build for {args.head[:7]}: {result}"
    print(line if result.startswith("REUSABLE") else f"::warning::{line}")
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as out:
            out.write(f"- {line}\n")
    sys.exit(0)  # An observation never decides whether main releases.
