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
from zipfile import BadZipFile, ZipFile

from pr_scope import android_input, changed_paths, delivery_channels

CHANNELS = ("dev", "testflight", "android")
RECEIPTS = {"testflight": "ox-testflight-submission", "android": "ox-android-submission"}
REJECTION_STATES = ("INVALID", "FAILED", "MISSING", "MISMATCH", "SUPERSEDED", "REJECTED")


def git(*args, input=None):
    return subprocess.check_output(["git", *args], input=input, text=True).strip()


def ancestor(older, newer):
    result = subprocess.run(["git", "merge-base", "--is-ancestor", older, newer])
    if result.returncode > 1:
        result.check_returncode()
    return result.returncode == 0


def fetch_commit(sha, ref):
    if subprocess.run(["git", "cat-file", "-e", f"{sha}^{{commit}}"], stderr=subprocess.DEVNULL).returncode:
        git("fetch", "--quiet", "--no-tags", "origin", ref)


def delivery_state(channel):
    ref = f"refs/heads/delivery-state/{channel}"
    tag = f"refs/tags/delivered/{channel}"
    refs = {}
    for line in git("ls-remote", "--refs", "origin", ref, tag).splitlines():
        sha, name = line.split()
        refs[name] = sha
    record, legacy = refs.get(ref), refs.get(tag)
    position = legacy
    if record:
        fetch_commit(record, ref)
        position = git("show", f"{record}:commit")
        if not re.fullmatch(r"[0-9a-f]{40}", position):
            raise ValueError(f"Invalid delivered SHA in {ref}")
    if position:
        fetch_commit(position, "refs/heads/main" if record else tag)
    if legacy and position != legacy:
        # A release job that started before this change can still advance the
        # old tag during rollout. Keep whichever verified position is newer.
        fetch_commit(legacy, tag)
        if ancestor(position, legacy):
            position = legacy
        elif not ancestor(legacy, position):
            raise ValueError(f"{tag} and {ref} diverged")
    return ref, record, position


def remote_position(channel):
    return delivery_state(channel)[2]


def oldest_relevant(channel, position, head):
    if ancestor(head, position):
        return None
    if not ancestor(position, head):
        raise ValueError(f"delivery-state/{channel} and {head} diverged")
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
    for _ in range(3):
        ref, record, old = delivery_state(channel)
        if old:
            if ancestor(head, old):
                print(f"{ref} already covers {head} at {old}")
                return
            if not ancestor(old, head):
                raise ValueError(f"{ref} diverged from {head}")
        # The metadata branch never contains workflow files, even when the
        # exact verified main commit changed them or is no longer main's tip.
        blob = git("hash-object", "-w", "--stdin", input=f"{head}\n")
        tree = git("mktree", input=f"100644 blob {blob}\tcommit\n")
        parent = ("-p", record) if record else ()
        new_record = git("-c", "user.name=github-actions[bot]",
                         "-c", "user.email=41898282+github-actions[bot]@users.noreply.github.com",
                         "commit-tree", tree, *parent, "-m", f"Record {channel} delivery at {head}")
        push = subprocess.run(["git", "-c", "credential.helper=!gh auth git-credential", "push",
                               f"--force-with-lease={ref}:{record or ''}", "origin", f"{new_record}:{ref}"])
        if push.returncode == 0:
            print(f"{channel} delivery covers {old or 'initial delivery'}..{head}")
            return
        if record == delivery_state(channel)[1]:
            push.check_returncode()
    raise RuntimeError(f"concurrent updates to {ref} exhausted the retry")


def mark_rejected(repo, channel, sha, receipt_id, state):
    # Re-running CI on the same SHA creates a new artifact ID for the new upload.
    subprocess.run(["gh", "api", "--silent", "--method", "POST", f"repos/{repo}/statuses/{sha}",
                    "-f", "state=failure", "-f", f"context=delivery/{channel}/{receipt_id}",
                    "-f", f"description={channel} delivery reported {state}",
                    "-f", f"target_url=https://github.com/{repo}/actions/runs/{os.environ['GITHUB_RUN_ID']}"], check=True)


def submissions(repo, channel, position, head):
    """Return trusted CI receipts in main history order, newest first."""
    if position and ancestor(head, position):
        return []
    history = git("rev-list", "--first-parent", f"{position}..{head}" if position else head).splitlines()
    rank = {sha: i for i, sha in enumerate(history)}
    if not rank:
        return []
    lines = subprocess.check_output(["gh", "api", "--paginate",
        f"repos/{repo}/actions/artifacts?name={RECEIPTS[channel]}&per_page=100",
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
            if f"delivery/{channel}/{artifact['id']}" not in rejections[sha]:
                receipts.append((sha, run["id"], artifact["id"]))
    return sorted(receipts, key=lambda r: (rank[r[0]], -r[1]))


def android_bootstrap_position(head):
    # Until the first confirmed Play delivery, use the commit that introduced
    # the publisher as the beginning of channel history. A later workspace
    # rename or a push that never reached CI cannot move this baseline.
    additions = git("log", "--first-parent", "--reverse", "--format=%H", "--diff-filter=A",
                    head, "--", ":(glob)**/ox-mobile/play_bundle.py").splitlines()
    if not additions:
        raise ValueError("Cannot find the introduction of Play delivery in main history")
    return additions[0]


def plan(repo, head, before, *, play_enabled=True):
    dev = remote_position("dev")
    ios = remote_position("testflight")
    dev_due = not dev or bool(oldest_relevant("dev", dev, head))
    ios_due = not ios or bool(oldest_relevant("testflight", ios, head))
    paths = changed_paths(before, head) if before and before.strip("0") else changed_paths(f"{head}^1", head)
    android_build = any(android_input(path) for path in paths)
    android_due = False
    if play_enabled:
        android_pos = remote_position("android")
        baseline = android_pos or android_bootstrap_position(head)
        android_due = bool(oldest_relevant("android", baseline, head))
        if android_due:
            receipts = submissions(repo, "android", baseline, head)
            if receipts:
                android_due = bool(oldest_relevant("android", receipts[0][0], head))
    if ios_due:
        receipts = submissions(repo, "testflight", ios, head)
        if receipts:
            ios_due = bool(oldest_relevant("testflight", receipts[0][0], head))
    return {"dev_due": dev_due, "testflight_due": ios_due, "android_due": android_due, "android": android_build,
            "docs_only": not (dev_due or ios_due or android_build or android_due)}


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
            if channel == "android":
                print("android: no delivery marker yet; the first verified upload creates it")
                continue
            print(f"::error::Missing verified delivery position for {channel}")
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


def android_receipt(repo, receipt_id):
    raw = subprocess.check_output(["gh", "api", f"repos/{repo}/actions/artifacts/{receipt_id}/zip"],
                                  stderr=subprocess.DEVNULL)
    with ZipFile(io.BytesIO(raw)) as archive:
        receipt = json.loads(archive.read("android-submission.json"))
    sha = receipt.get("sha")
    code = receipt.get("version_code")
    version_name = receipt.get("version_name")
    uploaded_at = receipt.get("uploaded_at")
    if (not isinstance(sha, str) or not re.fullmatch(r"[0-9a-f]{40}", sha)
            or isinstance(code, bool) or not isinstance(code, int) or code <= 0
            or not isinstance(version_name, str) or not re.fullmatch(r"[0-9A-Za-z][0-9A-Za-z._+-]{0,127}", version_name)
            or isinstance(uploaded_at, bool) or not isinstance(uploaded_at, int) or uploaded_at <= 0):
        raise ValueError("Invalid Android delivery receipt")
    return sha, code, version_name, uploaded_at


def delivered_testflight_build(repo, position, head):
    """Return the build number of the delivered commit's newest receipt, if one is kept."""
    if not position:
        return None
    # `position^1..head` includes the delivered commit itself.
    receipts = [r for r in submissions(repo, "testflight", f"{position}^1", head) if r[0] == position]
    return submitted_build_number(repo, receipts[0][2]) if receipts else None


def report_external_testflight(number, sha):
    """Distribute one VALID build to the external groups and report Apple's state.

    External review never decides delivery: the position follows VALID, as
    for internal testers, and this report cannot fail the recheck.
    """
    groups = os.environ.get("TESTFLIGHT_EXTERNAL_GROUPS", "")
    if not groups.strip():
        return None
    args = [sys.executable, "app/ox-mobile/distribute-testflight.py", "--json", number,
            os.environ["APPLE_KEY_FILE"], os.environ["APPLE_API_KEY_ID"], os.environ["APPLE_API_ISSUER_ID"], groups]
    check = subprocess.run(args, capture_output=True, text=True)
    try:
        state = json.loads(check.stdout).get("state", "UNAVAILABLE")
    except (json.JSONDecodeError, AttributeError):
        state = "UNAVAILABLE"
    line = f"TestFlight external beta for build {number} at {sha}: {state}"
    if check.returncode == 2 or state == "BETA_REJECTED":
        print(f"::warning::{line}. Beta App Review rejected it; external testers keep the previous build.")
    elif check.returncode != 0:
        print(f"::warning::{line}. {check.stderr.strip()}")
    else:
        print(line)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a") as out:
            print(line, file=out)
    return state


def recheck(repo, head, channel):
    channels = [channel]
    failed = False
    for name in channels:
        position = remote_position(name)
        pending = submissions(repo, name, position, head)
        verified = None
        for sha, _, receipt_id in pending:
            if name == "testflight":
                number = submitted_build_number(repo, receipt_id)
                args = [sys.executable, "app/ox-mobile/check-testflight-processing.py", "--json", "--build",
                        number, os.environ["APPLE_KEY_FILE"], os.environ["APPLE_API_KEY_ID"],
                        os.environ["APPLE_API_ISSUER_ID"]]
                check = subprocess.run(args, capture_output=True, text=True)
                state = json.loads(check.stdout)["state"]
                print(f"TestFlight build {number} for {sha}: {state}")
                if state == "VALID" and check.returncode == 0:
                    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
                        print(f"verified_sha={sha}", file=out)
                    verified = (number, sha)
                    break
                if state in ("INVALID", "FAILED"):
                    failed = True
                    print(f"::error::TestFlight {state} for build {number} at {sha}")
                    mark_rejected(repo, name, sha, receipt_id, state)
                continue
            recorded, code, version_name, uploaded_at = android_receipt(repo, receipt_id)
            if recorded != sha:
                raise ValueError("Android receipt names another commit")
            args = [sys.executable, "app/ox-mobile/play_bundle.py",
                    "--service-account", os.environ["GOOGLE_PLAY_SERVICE_ACCOUNT_FILE"],
                    "--version-code", str(code), "--version-name", version_name,
                    "--track", "internal", "verify", "--uploaded-at", str(uploaded_at), "--json"]
            check = subprocess.run(args, capture_output=True, text=True)
            try:
                state = json.loads(check.stdout).get("state", "UNAVAILABLE")
            except json.JSONDecodeError:
                state = "UNAVAILABLE"
            print(f"Google Play version code {code} for {sha}: {state}")
            if state == "DELIVERED" and check.returncode == 0:
                with open(os.environ["GITHUB_OUTPUT"], "a") as out:
                    print(f"verified_sha={sha}", file=out)
                break
            if state in ("MISSING", "MISMATCH", "SUPERSEDED"):
                failed = True
                print(f"::error::Google Play {state} for version code {code} at {sha}")
                mark_rejected(repo, name, sha, receipt_id, state)
        if name == "testflight" and os.environ.get("TESTFLIGHT_EXTERNAL_GROUPS", "").strip():
            # A build that turned VALID here never reached the upload job's
            # distribution step. Otherwise follow the delivered build until
            # Beta App Review decides, and submit it if an earlier try failed.
            try:
                if verified is None:
                    number = delivered_testflight_build(repo, position, head)
                    verified = (number, position) if number else None
                if verified:
                    report_external_testflight(*verified)
                else:
                    print("TestFlight external beta: no retained receipt for the delivered build")
            except (subprocess.SubprocessError, OSError, ValueError, KeyError, BadZipFile) as error:
                # Reporting only: the processing result above stands either way.
                print(f"::warning::TestFlight external beta could not be checked ({type(error).__name__})")
    return int(failed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("plan").add_argument("--before", required=True)
    commands.add_parser("age")
    recheck_parser = commands.add_parser("recheck")
    recheck_parser.add_argument("channel", choices=("testflight", "android"))
    tag = commands.add_parser("advance")
    tag.add_argument("channel", choices=CHANNELS)
    tag.add_argument("sha")
    reject = commands.add_parser("reject")
    reject.add_argument("channel", choices=CHANNELS)
    reject.add_argument("sha")
    reject.add_argument("receipt_id", type=int)
    reject.add_argument("state", choices=REJECTION_STATES)
    args = parser.parse_args()
    if args.command == "advance":
        advance(args.channel, args.sha)
    elif args.command == "reject":
        mark_rejected(os.environ["GITHUB_REPOSITORY"], args.channel, args.sha, args.receipt_id, args.state)
    elif args.command == "age":
        sys.exit(check_age(os.environ["GITHUB_REPOSITORY"], git("rev-parse", "HEAD")))
    elif args.command == "recheck":
        sys.exit(recheck(os.environ["GITHUB_REPOSITORY"], git("rev-parse", "HEAD"), args.channel))
    else:
        flags = plan(os.environ["GITHUB_REPOSITORY"], git("rev-parse", "HEAD"), args.before,
                     play_enabled=os.environ.get("OX_ANDROID_PLAY_RELEASE") == "1")
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            for name, value in flags.items():
                print(f"{name}={json.dumps(value)}", file=out)
                print(f"{name}={value}")
