"""Allocate the shared dev version once per main SHA, before any release work."""
import os
import re
import subprocess
import sys

NUMBER = r"(?:0|[1-9][0-9]*)"
STABLE = rf"{NUMBER}\.{NUMBER}\.{NUMBER}"
CONTEXT = "delivery/release-version"


def api(repo, path, *args):
    return subprocess.check_output(["gh", "api", f"repos/{repo}/{path}", *args], text=True).strip()


def dev_version(repo, run_number):
    tags = api(repo, "releases?per_page=100", "--paginate", "--jq",
               ".[] | select((.draft or .prerelease) | not) | .tag_name")
    versions = (tuple(map(int, tag[1:].split("."))) for tag in tags.splitlines()
                if re.fullmatch("v" + STABLE, tag))
    major, minor, patch = max(versions, default=(0, 0, 0))
    return f"{major}.{minor}.{patch + 1}-dev.{run_number}"


def main_identity(repo, sha):
    # Main push and dispatch share a non-cancelling CI concurrency group. A
    # durable commit status survives artifact expiration and a lost POST reply.
    records = api(repo, f"commits/{sha}/statuses?per_page=100", "--paginate", "--jq",
                  f'.[] | select(.context == "{CONTEXT}" and .state == "success" and '
                  '.creator.login == "github-actions[bot]") | .description')
    if records:
        values = set(records.splitlines())
        if len(values) != 1:
            raise ValueError(f"Conflicting release identities for {sha}")
        record = values.pop()
        match = re.fullmatch(rf"({STABLE}-dev\.[1-9][0-9]*) ([1-9][0-9]*)", record)
        if not match:
            raise ValueError(f"Invalid recorded release identity for {sha}")
        return match[1], int(match[2])

    # A recovery may be the first run to get this far. Order Play codes by the
    # original push, even if a newer SHA reached the release jobs first.
    numbers = api(repo, f"actions/workflows/ci.yml/runs?branch=main&event=push&head_sha={sha}&per_page=100",
                  "--paginate", "--jq", ".workflow_runs[].run_number")
    if not numbers:
        raise ValueError(f"Cannot find the original main CI push run for {sha}")
    number = min(int(n) for n in numbers.splitlines())
    code = number * 1000 + 1
    version = dev_version(repo, number)
    api(repo, f"statuses/{sha}", "--silent", "-f", "state=success", "-f", f"context={CONTEXT}",
        "-f", f"description={version} {code}")
    return version, code


if __name__ == "__main__":
    repo = os.environ["GITHUB_REPOSITORY"]
    if sys.argv[1:] == ["--main"]:
        version, code = main_identity(repo, os.environ["GITHUB_SHA"])
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            print(f"version={version}\nplay_code={code}", file=out)
    else:
        print(dev_version(repo, int(os.environ["GITHUB_RUN_NUMBER"])))
