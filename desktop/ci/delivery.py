"""Plan distribution from verified channel positions and advance confirmed deliveries."""
import argparse
import io
import json
import os
import re
import subprocess
import sys
import time
from datetime import datetime
from zipfile import ZipFile

from pr_scope import android_input, changed_paths, delivery_channels

CHANNELS = ("dev", "testflight")
RECEIPT = "ox-testflight-submission"


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def ancestor(older, newer):
    result = subprocess.run(["git", "merge-base", "--is-ancestor", older, newer])
    if result.returncode > 1:
        result.check_returncode()
    return result.returncode == 0


def remote_position(channel):
    lines = git("ls-remote", "--refs", "origin", f"refs/tags/delivered/{channel}")
    if not lines:
        return None
    sha = lines.split()[0]
    if subprocess.run(["git", "cat-file", "-e", f"{sha}^{{commit}}"], stderr=subprocess.DEVNULL).returncode:
        git("fetch", "--quiet", "--no-tags", "origin", sha)
    return sha


def oldest_relevant(channel, position, head):
    if ancestor(head, position):
        return None
    if not ancestor(position, head):
        raise ValueError(f"delivered/{channel} and {head} diverged")
    history = git("log", "--first-parent", "--reverse", "--format=%H %P", f"{position}..{head}")
    for line in history.splitlines():
        commit, parent, *_ = line.split()
        if channel in delivery_channels(changed_paths(parent, commit)):
            return commit
    return None


def advance(channel, head):
    if not re.fullmatch(r"[0-9a-f]{40}", head):
        raise ValueError("Expected a full main commit SHA")
    # Supply gh credentials only to the push in this trusted delivery job.
    git("fetch", "--quiet", "--no-tags", "origin", "refs/heads/main")
    if not ancestor(head, "FETCH_HEAD"):
        raise ValueError(f"{head} is outside main")
    ref = f"refs/tags/delivered/{channel}"
    for _ in range(3):
        old = remote_position(channel)
        if old:
            if ancestor(head, old):
                print(f"{ref} already covers {head} at {old}")
                return
            if not ancestor(old, head):
                raise ValueError(f"{ref} diverged from {head}")
        push = subprocess.run(["git", "-c", "credential.helper=!gh auth git-credential", "push",
                               f"--force-with-lease={ref}:{old or ''}", "origin", f"{head}:{ref}"])
        if push.returncode == 0:
            print(f"{channel} delivery covers {old or 'initial delivery'}..{head}")
            return
        if old == remote_position(channel):
            push.check_returncode()
    raise RuntimeError(f"concurrent updates to {ref} exhausted the retry")


def mark_rejected(repo, sha, receipt_id, state):
    # Re-running CI on the same SHA creates a new artifact ID for the new upload.
    subprocess.run(["gh", "api", "--silent", "--method", "POST", f"repos/{repo}/statuses/{sha}",
                    "-f", "state=failure", "-f", f"context=delivery/testflight/{receipt_id}",
                    "-f", f"description=App Store Connect reported {state}",
                    "-f", f"target_url=https://github.com/{repo}/actions/runs/{os.environ['GITHUB_RUN_ID']}"], check=True)


def submissions(repo, position, head):
    """Return trusted CI receipts in main history order, newest first."""
    if position and ancestor(head, position):
        return []
    history = git("rev-list", "--first-parent", f"{position}..{head}" if position else head).splitlines()
    rank = {sha: i for i, sha in enumerate(history)}
    if not rank:
        return []
    lines = subprocess.check_output(["gh", "api", "--paginate",
        f"repos/{repo}/actions/artifacts?name={RECEIPT}&per_page=100",
        "--jq", ".artifacts[] | select(.expired == false) | {id, workflow_run} | @json"], text=True)
    receipts = []
    rejections = {}
    for line in lines.splitlines():
        artifact = json.loads(line)
        run = artifact["workflow_run"]
        if (run["head_branch"] != "main" or run["head_sha"] not in rank
                or run["head_repository_id"] != run["repository_id"]):
            continue
        trusted = json.loads(subprocess.check_output(["gh", "api", f"repos/{repo}/actions/runs/{run['id']}"], text=True))
        if (trusted["event"] in ("push", "workflow_dispatch") and trusted["path"] == ".github/workflows/ci.yml"
                and trusted["head_branch"] == "main" and trusted["head_sha"] == run["head_sha"]
                and trusted["head_repository"]["full_name"] == repo):
            sha = run["head_sha"]
            if sha not in rejections:
                statuses = subprocess.check_output(["gh", "api", "--paginate", f"repos/{repo}/commits/{sha}/statuses?per_page=100",
                    "--jq", '.[] | select(.state == "failure") | .context'], text=True)
                rejections[sha] = set(statuses.splitlines())
            if f"delivery/testflight/{artifact['id']}" not in rejections[sha]:
                receipts.append((sha, run["id"], artifact["id"]))
    return sorted(receipts, key=lambda r: (rank[r[0]], -r[1]))


def plan(repo, head, before):
    dev = remote_position("dev")
    ios = remote_position("testflight")
    dev_due = not dev or bool(oldest_relevant("dev", dev, head))
    ios_due = not ios or bool(oldest_relevant("testflight", ios, head))
    if ios_due:
        receipts = submissions(repo, ios, head)
        if receipts:
            ios_due = bool(oldest_relevant("testflight", receipts[0][0], head))
    paths = changed_paths(before, head) if before and before.strip("0") else changed_paths(f"{head}^1", head)
    android = any(android_input(path) for path in paths)
    return {"dev_due": dev_due, "testflight_due": ios_due, "android": android, "docs_only": not (dev_due or ios_due or android)}


def landed_at(repo, sha):
    # A merge queue commit is created before CI starts and may land an hour later.
    pulls = json.loads(subprocess.check_output(["gh", "api", f"repos/{repo}/commits/{sha}/pulls?per_page=100"], text=True))
    dates = [p["merged_at"] for p in pulls if p["base"]["ref"] == "main"
             and p["merge_commit_sha"] == sha and p["merged_at"]]
    if not dates:
        runs = json.loads(subprocess.check_output(["gh", "api",
            f"repos/{repo}/actions/workflows/ci.yml/runs?branch=main&event=push&head_sha={sha}"], text=True))
        dates = [r["created_at"] for r in runs["workflow_runs"] if r["head_sha"] == sha]
    if not dates:
        raise ValueError(f"Cannot confirm when {sha} landed on main")
    return int(datetime.fromisoformat(min(dates).replace("Z", "+00:00")).timestamp())


def check_age(repo, head):
    stale = False
    for channel in CHANNELS:
        position = remote_position(channel)
        if not position:
            print(f"::error::Missing verified baseline delivered/{channel}")
            stale = True
            continue
        sha = oldest_relevant(channel, position, head)
        if sha:
            landed = landed_at(repo, sha)
            age = int(time.time()) - landed
            overdue = age > 2 * 60 * 60
            stale |= overdue
            print(f"{'::error::' if overdue else ''}{channel}: oldest uncovered {sha}, age {age // 60} min, delivered {position}")
        else:
            print(f"{channel}: all relevant merges covered at {position}")
    return int(stale)


def submitted_build_number(repo, receipt_id):
    # gh follows a temporary signed storage URL. Keep it out of error logs.
    raw = subprocess.check_output(["gh", "api", f"repos/{repo}/actions/artifacts/{receipt_id}/zip"], stderr=subprocess.DEVNULL)
    with ZipFile(io.BytesIO(raw)) as archive:
        number = archive.read("build-number.txt").decode("ascii").strip()
    if not re.fullmatch(r"[0-9]+(?:\.[0-9]+){0,2}", number):
        raise ValueError("Invalid uploaded build number")
    return number


def recheck(repo, head):
    pending = submissions(repo, remote_position("testflight"), head)
    failed = False
    for sha, _, receipt_id in pending:
        number = submitted_build_number(repo, receipt_id)
        args = [sys.executable, "desktop/ox-mobile/check-testflight-processing.py", "--json", "--build",
                number, os.environ["APPLE_KEY_FILE"], os.environ["APPLE_API_KEY_ID"], os.environ["APPLE_API_ISSUER_ID"]]
        check = subprocess.run(args, capture_output=True, text=True)
        state = json.loads(check.stdout)["state"]
        print(f"TestFlight build {number} for {sha}: {state}")
        if state == "VALID" and check.returncode == 0:
            with open(os.environ["GITHUB_OUTPUT"], "a") as out:
                print(f"verified_sha={sha}", file=out)
            break
        if state in ("INVALID", "FAILED"):
            failed = True
            print(f"::error::TestFlight {state} for build {number} at {sha}")
            mark_rejected(repo, sha, receipt_id, state)
    return int(failed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("plan").add_argument("--before", required=True)
    commands.add_parser("age")
    commands.add_parser("recheck")
    tag = commands.add_parser("advance")
    tag.add_argument("channel", choices=CHANNELS)
    tag.add_argument("sha")
    reject = commands.add_parser("reject")
    reject.add_argument("sha")
    reject.add_argument("receipt_id", type=int)
    reject.add_argument("state", choices=("INVALID", "FAILED"))
    args = parser.parse_args()
    if args.command == "advance":
        advance(args.channel, args.sha)
    elif args.command == "reject":
        mark_rejected(os.environ["GITHUB_REPOSITORY"], args.sha, args.receipt_id, args.state)
    elif args.command == "age":
        sys.exit(check_age(os.environ["GITHUB_REPOSITORY"], git("rev-parse", "HEAD")))
    elif args.command == "recheck":
        sys.exit(recheck(os.environ["GITHUB_REPOSITORY"], git("rev-parse", "HEAD")))
    else:
        flags = plan(os.environ["GITHUB_REPOSITORY"], git("rev-parse", "HEAD"), args.before)
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            for name, value in flags.items():
                print(f"{name}={json.dumps(value)}", file=out)
                print(f"{name}={value}")
