"""Report the queue entry represented by one completed merge-group CI run."""
import argparse
import json
import re
import subprocess
import sys
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from math import ceil
from pathlib import Path
from datetime import datetime


def api(*args):
    return json.loads(subprocess.check_output(["gh", "api", *args], text=True))


def timestamp(value):
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def report(repo, run_id):
    run = api(f"repos/{repo}/actions/runs/{run_id}")
    head = re.search(r"/pr-(\d+)-[a-f0-9]+$", run["head_branch"] or "")
    if run["event"] != "merge_group" or not head or run["status"] != "completed":
        raise SystemExit("Supply a completed merge-group run ID.")
    owner, name = repo.split("/")
    query = """query($owner:String!, $name:String!, $number:Int!, $sha:GitObjectID!) {
      repository(owner:$owner,name:$name) {object(oid:$sha){... on Commit {committedDate}}
        pullRequest(number:$number) {
        timelineItems(last:100,itemTypes:[ADDED_TO_MERGE_QUEUE_EVENT,REMOVED_FROM_MERGE_QUEUE_EVENT,MERGED_EVENT]) {
          nodes {__typename ... on AddedToMergeQueueEvent {createdAt} ... on RemovedFromMergeQueueEvent {createdAt reason}
            ... on MergedEvent {createdAt}} } } } }"""
    number = head[1]
    result = api("graphql", "-f", f"query={query}", "-f", f"owner={owner}", "-f", f"name={name}",
                 "-F", f"number={number}", "-f", f"sha={run['head_sha']}")["data"]["repository"]
    entries = result["pullRequest"]["timelineItems"]["nodes"]
    created = timestamp(run["created_at"])
    admissions = [timestamp(e["createdAt"]) for e in entries
                  if e["__typename"] == "AddedToMergeQueueEvent" and timestamp(e["createdAt"]) <= created]
    if not admissions:
        raise SystemExit("No matching queue admission in the PR timeline.")
    admitted = max(admissions)
    departures = [e for e in entries if e["__typename"] != "AddedToMergeQueueEvent" and timestamp(e["createdAt"]) >= admitted]
    print(f"PR #{number} / candidate {run['head_sha']} / {run['conclusion']}")
    print("Enqueue to CI run creation:", created - admitted)
    commit = result["object"]
    if commit and admitted <= timestamp(commit["committedDate"]) <= created:
        print("Candidate commit to CI run creation:", created - timestamp(commit["committedDate"]))
    print("CI run creation to verdict:", timestamp(run["updated_at"]) - created)
    if departures:
        departed = min(timestamp(e["createdAt"]) for e in departures)
        first = [e for e in departures if timestamp(e["createdAt"]) == departed]
        reason = next((e["reason"] for e in first if e.get("reason")), None)
        if reason == "merged" or any(e["__typename"] == "MergedEvent" for e in first):
            outcome = "merged"
        else:
            outcome = f"removed, {reason}" if reason else "removed"
        print(f"Total residence ({outcome}):", departed - admitted)
    endpoint = f"repos/{repo}/actions/runs/{run_id}/attempts/{run['run_attempt']}/jobs?per_page=100"
    lines = subprocess.check_output(["gh", "api", "--paginate", endpoint, "--jq", ".jobs[] | @json"], text=True)
    runner_seconds = 0
    for line in lines.splitlines():
        job = json.loads(line)
        if job["conclusion"] == "skipped" or not job["started_at"] or not job["completed_at"]:
            continue
        started = timestamp(job["started_at"])
        runner_seconds += (timestamp(job["completed_at"]) - started).total_seconds()
        print(f"{job['name']}: job created to start {started - timestamp(job['created_at'])}")
    print(f"Runner-minutes in attempt {run['run_attempt']}: {runner_seconds / 60:.1f}")



# Use Actions' actual names so a missing or renamed lane is unknown, not green.
ALWAYS = {"Resolve the build version", "Documentation links and shortcut reference"}
FAST = {
    "Fast lane / Fast Linux workbench check",
    "Fast lane / ox crate (fmt, clippy, tests)",
    "Fast lane / Host sessions (stock Claude floor)",
    "Fast lane / Stock-client protocol (baseline)",
    "Fast lane / Stock-client protocol (latest)",
}
MOBILE = {
    "Check and deliver OX Mobile / Launch on an iOS 27 simulator",
    "Check and deliver OX Mobile / Build unsigned iPhone app",
    "Check and deliver OX Mobile / Build and launch on Android",
}
FAILURES = {"failure", "timed_out", "action_required", "startup_failure"}
# continue-on-error outside the nightly run: fast.yml's latest protocol job and
# ci.yml's latest stock clients report an upstream release and never block a merge.
CORRECTIONS = {f"Corrections in agent prompts ({client}, {track})"
               for client in ("claude", "codex", "opencode") for track in ("baseline", "latest")}
OPTIONAL = {"Stock clients (latest)", "Fast lane / Stock-client protocol (latest)"} | {
    name for name in CORRECTIONS if name.endswith(", latest)")}
# macOS Intel reports on a pull request and a merge candidate without deciding them.
ADVISORY = OPTIONAL | {"Native process and host tests (macos-26-intel)"}


def scoped_jobs(scope):
    if scope["docs_only"] or scope["full"]:
        return None
    selected = ALWAYS | FAST | {
        "Stock clients (baseline)", "Stock clients (latest)",
        "Release binaries (linux-x86_64)",
    }
    if scope["native"]:
        selected |= {f"Native process and host tests ({runner})" for runner in
                     ("ubuntu-24.04-arm", "macos-26", "macos-26-intel")}
    if scope["packages"]:
        runners = ("ubuntu-24.04", "macos-26") if scope["mac_package"] else ("ubuntu-24.04",)
        selected |= {f"Build matching desktop packages / {task} ({runner})"
                     for runner in runners for task in ("package", "clean-account")}
    if scope["mobile"]:
        selected |= MOBILE
    # Runs from before this lane existed do not name it.
    if scope.get("corrections"):
        selected |= CORRECTIONS
    return selected | {f"Desktop application tests ({runner})" for runner in scope["focused"]}


def observation(log, head):
    if not re.fullmatch(r"[0-9a-f]{40}", head):
        return None
    matches = []
    seen_marker = False
    for line in log.splitlines():
        if (marker := re.search(r"OX_QUEUE_SHADOW (\{.*\})\s*$", line)):
            seen_marker = True
            try:
                item = json.loads(marker[1])
                claimed_head, base, scope = item["head"], item["base"], item["scope"]
                if claimed_head == head and re.fullmatch(r"[0-9a-f]{40}", base):
                    if scope.get("focused") not in ([], ["macos-26"], ["ubuntu-24.04"], ["macos-26", "ubuntu-24.04"]):
                        continue
                    if all(type(scope.get(key)) is bool for key in
                           ("docs_only", "full", "native", "packages", "mac_package", "mobile")):
                        matches.append(scope)
            except (ValueError, KeyError, AttributeError, TypeError):
                continue
    if len(matches) == 1:
        return matches[0]
    if seen_marker:
        return None
    # Older runs have no observation. Reuse the exact base logged by CI and
    # the same classifier, only if both commit objects exist in this checkout.
    bases = set(re.findall(r"\bSCOPE_BASE:\s*([0-9a-f]{40})\s*$", log, re.MULTILINE))
    forced = set(re.findall(r"\bFULL_CI:\s*(true|false)\s*$", log, re.MULTILINE))
    if len(bases) == len(forced) == 1:
        from pr_scope import changed_paths, validation_scope
        try:
            return validation_scope(changed_paths(bases.pop(), head), "pull_request", forced.pop() == "true")
        except subprocess.CalledProcessError:
            pass
    return None


def compare_scope(jobs, scope):
    """Return verdict, omitted failures, and optimistic ready-time savings."""
    if scope is None:
        return "unknown plan", [], None
    if (selected := scoped_jobs(scope)) is None:
        return "same plan", [], None
    by_name = {job["name"]: job for job in jobs}
    if len(by_name) != len(jobs):
        return "ambiguous jobs", [], None
    if missing := sorted(name for name in selected
                         if name not in by_name or by_name[name]["conclusion"] in ("skipped", None)):
        return "missing scoped jobs", missing, None
    if not all(by_name[name]["conclusion"] == "success" or
               (name in ADVISORY and by_name[name]["conclusion"] in FAILURES) for name in selected):
        return "scoped not green", [], None
    gate = by_name.get("OX merge check", {})
    omitted = sorted(name for name, job in by_name.items()
                     if name not in selected and name != "OX merge check" and job["conclusion"] in FAILURES)
    if gate.get("conclusion") in FAILURES:
        return ("miss" if omitted else "unattributed full failure"), omitted, None
    if gate.get("conclusion") != "success":
        return "full verdict unavailable", [], None
    if omitted:  # An optional job may fail without affecting the required check.
        return "full green with omitted failures", omitted, None
    try:
        ready = max(timestamp(by_name[name]["completed_at"]) for name in selected)
        saved = (timestamp(gate["completed_at"]) - ready).total_seconds()
    except (KeyError, ValueError, TypeError, AttributeError):
        return "both green, timing unavailable", [], None
    return "both green", [], max(0, saved)


def percentile(values, quantile):
    return sorted(values)[max(0, ceil(len(values) * quantile) - 1)] / 60


def minutes(values):
    return f"{percentile(values, .50):.1f}/{percentile(values, .90):.1f}" if values else "-"


def pr_number(run):
    match = re.search(r"/pr-(\d+)-[a-f0-9]+$", run.get("head_branch") or "")
    return int(match[1]) if match else None


def admission_times(repo, runs):
    """Batch the timeline lookups; missing events stay unmeasured."""
    owner, name = repo.split("/")
    numbers = sorted({number for run in runs if (number := pr_number(run)) is not None})
    events = {}
    for start in range(0, len(numbers), 20):
        fields = " ".join(
            f"p{n}: pullRequest(number:{n}) {{ timelineItems(last:100,itemTypes:[ADDED_TO_MERGE_QUEUE_EVENT]) "
            "{ nodes { ... on AddedToMergeQueueEvent { createdAt } } } }"
            for n in numbers[start:start + 20]
        )
        query = "query($owner:String!,$name:String!) { repository(owner:$owner,name:$name) {" + fields + "} }"
        try:
            result = api("graphql", "-f", f"query={query}", "-f", f"owner={owner}", "-f", f"name={name}")
            for key, pr in result["data"]["repository"].items():
                if pr:
                    events[int(key[1:])] = [timestamp(node["createdAt"]) for node in pr["timelineItems"]["nodes"]]
        except (subprocess.CalledProcessError, KeyError, TypeError, ValueError):
            print("Warning: some queue-admission timelines are unavailable.", file=sys.stderr)
    return events


def run_sample(repo, run):
    try:
        rows = api(f"repos/{repo}/actions/runs/{run['id']}/attempts/{run['run_attempt']}/jobs?per_page=100")
    except (subprocess.CalledProcessError, ValueError):
        return run, [], None
    jobs = rows["jobs"]
    if rows["total_count"] > len(jobs):  # Do not compare a truncated matrix.
        return run, [], None
    version = next((job for job in jobs if job["name"] == "Resolve the build version"), None)
    scope = None
    if version:
        try:
            log = subprocess.check_output(
                ["gh", "api", f"repos/{repo}/actions/jobs/{version['id']}/logs"],
                text=True, errors="replace", stderr=subprocess.DEVNULL,
            )
            scope = observation(log, run["head_sha"])
        except subprocess.CalledProcessError:
            pass
    return run, jobs, scope


def failed_steps(jobs):
    """Name each failed job with its first failed step. The gate only repeats them."""
    names = []
    for job in jobs:
        if job["name"] == "OX merge check" or job.get("conclusion") not in FAILURES:
            continue
        step = next((step["name"] for step in job.get("steps") or [] if step.get("conclusion") in FAILURES), None)
        names.append(f"{job['name']} / {step or 'no failed step reported'}")
    return names


def replacements(samples):
    """Count candidate runs and failed runs, and how many runs each pull request needed."""
    per_pr, failed, causes = Counter(), 0, Counter()
    for run, jobs, _ in samples:
        if (number := pr_number(run)) is not None:
            per_pr[number] += 1
        if run.get("conclusion") in FAILURES:
            failed += 1
            causes.update(failed_steps(jobs) or ["no failed job reported"])
    return Counter(per_pr.values()), failed, causes


def summarize(samples, events):
    durations = defaultdict(lambda: ([], []))
    to_ci, to_verdict = [], []
    verdicts, critical, workflow_classes, scope_gains = Counter(), Counter(), Counter(), defaultdict(list)
    for run, jobs, scope in samples:
        run_start = timestamp(run["created_at"])
        admitted = [t for t in events.get(pr_number(run), []) if t <= run_start]
        if admitted:
            to_ci.append((run_start - max(admitted)).total_seconds())
        if not jobs:
            verdicts["jobs unavailable"] += 1
            continue
        verdict, omitted, saved = compare_scope(jobs, scope)
        verdicts[verdict] += 1
        if scope:
            plan = ("docs" if scope["docs_only"] else "full" if scope["full"] else " + ".join(
                ["base"] + [key for key in ("packages", "native", "mobile", "corrections") if scope.get(key)]
                + (["focused"] if scope["focused"] else [])))
            workflow_classes[plan] += 1
            if saved is not None:
                scope_gains[plan].append(saved)
        if verdict == "miss":
            print(f"MISS {run['html_url']}: {', '.join(omitted)}")
        gate = next((j for j in jobs if j["name"] == "OX merge check"), {})
        if gate.get("started_at") and gate.get("completed_at") and gate["conclusion"] in ("success", "failure"):
            to_verdict.append((timestamp(gate["completed_at"]) - run_start).total_seconds())
            done = [job for job in jobs if job.get("completed_at") and
                    job["conclusion"] in ("success", "failure") and
                    job["name"] not in ("OX merge check", "Check the release asset list") and
                    timestamp(job["completed_at"]) <= timestamp(gate["started_at"])]
            if done:
                critical[max(done, key=lambda job: job["completed_at"])["name"]] += 1
        for job in jobs:
            if job["conclusion"] not in ("success", "failure") or not job.get("started_at") or not job.get("completed_at"):
                continue
            waits, executions = durations[job["name"]]
            start = timestamp(job["started_at"])
            if job.get("created_at"):
                waits.append((start - timestamp(job["created_at"])).total_seconds())
            executions.append((timestamp(job["completed_at"]) - start).total_seconds())
    print(f"Completed candidate runs sampled: {len(samples)}")
    print(f"Queue admission -> CI creation p50/p90 min: {minutes(to_ci)} (n={len(to_ci)})")
    print(f"CI creation -> required verdict p50/p90 min: {minutes(to_verdict)} (n={len(to_verdict)})")
    print("Last substantive job before verdict:", dict(critical.most_common()))
    runs_per_pr, failed, causes = replacements(samples)
    # One failure rebuilds every candidate behind it, so a pull request can pay for several runs.
    print("Candidate runs per pull request (runs: pull requests):", dict(sorted(runs_per_pr.items())))
    print(f"Failed candidate runs: {failed} of {len(samples)}")
    print("Failed job / first failed step | runs")
    for cause, count in causes.most_common():
        print(f"{cause} | {count}")
    print("Counterfactual verdicts:", dict(verdicts))
    print("Observed scope frequencies:", dict(workflow_classes))
    print("Scope | measured green pairs | median estimated minutes saved | sampled minutes saved")
    for plan, values in sorted(scope_gains.items(), key=lambda row: -sum(row[1])):
        print(f"{plan} | {len(values)} | {percentile(values, .5):.1f} | {sum(values) / 60:.1f}")
    print("Job | n executed | n queued | runner wait p50/p90 min | execution p50/p90 min")
    for name, (waits, execution) in sorted(durations.items(), key=lambda row: -percentile(row[1][1], .9)):
        print(f"{name} | {len(execution)} | {len(waits)} | {minutes(waits)} | {minutes(execution)}")


def report_recent(repo, count):
    runs = api(f"repos/{repo}/actions/workflows/ci.yml/runs?event=merge_group&status=completed&per_page={count}")[
        "workflow_runs"
    ]
    with ThreadPoolExecutor(max_workers=6) as pool:
        samples = list(pool.map(lambda run: run_sample(repo, run), runs))
    summarize(samples, admission_times(repo, runs))


def report_snapshot(directory):
    runs = json.loads((directory / "runs.json").read_text())["workflow_runs"]
    samples = []
    for run in runs:
        if (path := directory / f"{run['id']}.json").is_file():
            jobs = json.loads(path.read_text())["jobs"]
            samples.append((run, jobs, None))
    summarize(samples, {})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("run_id", type=int, nargs="?")
    mode.add_argument("--recent", type=int, metavar="N")
    mode.add_argument("--snapshot", type=Path, metavar="DIR")
    parser.add_argument("--repo", default="oxstack/ox")
    args = parser.parse_args()
    if args.recent is not None:
        if not 1 <= args.recent <= 100:
            parser.error("--recent must be between 1 and 100")
        report_recent(args.repo, args.recent)
    elif args.snapshot is not None:
        report_snapshot(args.snapshot)
    else:
        report(args.repo, args.run_id)
