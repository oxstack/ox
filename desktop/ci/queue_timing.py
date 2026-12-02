"""Report the queue entry represented by one completed merge-group CI run."""
import argparse
import json
import re
import subprocess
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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run_id", type=int)
    parser.add_argument("--repo", default="oxstack/ox")
    args = parser.parse_args()
    report(args.repo, args.run_id)
