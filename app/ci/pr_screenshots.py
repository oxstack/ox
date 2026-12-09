#!/usr/bin/env python3
"""Fetch the screenshots CI took for a commit and publish PNGs for a pull request.

  pr_screenshots.py fetch SHA DEST
      Download the iOS simulator and Android emulator artifacts that CI saved
      for SHA into DEST/ios and DEST/android, and list their PNGs.
  pr_screenshots.py publish PR FILE...
      Commit the files to the `pr-screenshots` branch under PR/ and print
      Markdown for the pull request description. Files named
      `before-<name>.png` and `after-<name>.png` are paired in a table.

GitHub uploads images only from its web editor. The branch keeps images that
`gh pr edit --body-file` can embed, after CI artifacts expire. Nothing runs on
a push to it. See docs/verification.md#screenshots-for-ui-changes.
"""

import argparse
import base64
import json
import os
from pathlib import Path
import re
import subprocess
import sys

BRANCH = "pr-screenshots"
ARTIFACTS = {"ios": ("mobile-ios-launch", "mobile-ios-launch-retry"), "android": ("mobile-android-debug",)}


def repository():
    return os.environ.get("GH_REPO", "oxstack/ox")


def gh(*args, payload=None):
    command = ["gh", "api", *args]
    if payload is not None:
        command += ["--input", "-"]
    result = subprocess.run(command, input=None if payload is None else json.dumps(payload),
                            text=True, capture_output=True)
    if result.returncode:
        raise RuntimeError(f"gh api {' '.join(args)}: {result.stderr.strip() or result.stdout.strip()}")
    return json.loads(result.stdout) if result.stdout.strip() else None


def fetch(sha, dest):
    """Each platform's artifact from the newest run of SHA that kept it.

    `main`'s push run builds only the iPhone app; the merge queue run of the
    same commit also has Android. A pull request's runs carry its head SHA.
    """
    repo = repository()
    runs = gh(f"repos/{repo}/actions/runs?head_sha={sha}&per_page=100")["workflow_runs"]
    found = {}
    for run in sorted(runs, key=lambda r: r["created_at"], reverse=True):
        names = {a["name"] for a in gh(f"repos/{repo}/actions/runs/{run['id']}/artifacts?per_page=100")["artifacts"]
                 if not a["expired"]}
        for platform, candidates in ARTIFACTS.items():
            name = next((n for n in candidates if n in names), None)
            if platform in found or name is None:
                continue
            target = Path(dest) / platform
            target.mkdir(parents=True, exist_ok=True)
            subprocess.run(["gh", "run", "download", str(run["id"]), "-R", repo, "-n", name, "-D", str(target)],
                           check=True)
            found[platform] = run["html_url"]
    for platform in ARTIFACTS:
        if platform not in found:
            print(f"No unexpired {platform} screenshots for {sha}; is its CI run still going?", file=sys.stderr)
            continue
        print(f"{platform}: {found[platform]}")
        for png in sorted((Path(dest) / platform).rglob("*.png")):
            print(f"  {png}")
    return found


def markdown(pr, names, repo):
    """A before/after table for paired names, then any unpaired image."""
    def url(name):
        return f"https://github.com/{repo}/blob/{BRANCH}/{pr}/{name}?raw=true"

    pairs, rest = {}, []
    for name in names:
        match = re.fullmatch(r"(before|after)-(.+)\.png", name)
        if match:
            pairs.setdefault(match[2], {})[match[1]] = name
        else:
            rest.append(name)
    lines = []
    if pairs:
        lines += ["| Screen | Before (`main`) | After (this PR) |", "| --- | --- | --- |"]
        for label, pair in pairs.items():
            cells = [f'<img src="{url(pair[side])}" width="300">' if side in pair else "not captured"
                     for side in ("before", "after")]
            lines.append(f"| {label} | {cells[0]} | {cells[1]} |")
    lines += [f'<img src="{url(name)}" width="300" alt="{name}">' for name in rest]
    return "\n".join(lines)


def publish(pr, files, message=None):
    repo = repository()
    try:
        parent = gh(f"repos/{repo}/git/ref/heads/{BRANCH}")["object"]["sha"]
        base_tree = gh(f"repos/{repo}/git/commits/{parent}")["tree"]["sha"]
    except RuntimeError as error:
        if "Not Found" not in str(error):
            raise
        parent = base_tree = None
    entries = []
    for file in files:
        blob = gh(f"repos/{repo}/git/blobs", payload={
            "content": base64.b64encode(Path(file).read_bytes()).decode(), "encoding": "base64"})
        entries.append({"path": f"{pr}/{Path(file).name}", "mode": "100644", "type": "blob", "sha": blob["sha"]})
    tree = gh(f"repos/{repo}/git/trees", payload={"tree": entries, **({"base_tree": base_tree} if base_tree else {})})
    commit = gh(f"repos/{repo}/git/commits", payload={
        "message": message or f"Screenshots for #{pr}", "tree": tree["sha"], "parents": [parent] if parent else []})
    if parent:
        gh("-X", "PATCH", f"repos/{repo}/git/refs/heads/{BRANCH}", payload={"sha": commit["sha"]})
    else:
        gh(f"repos/{repo}/git/refs", payload={"ref": f"refs/heads/{BRANCH}", "sha": commit["sha"]})
    return markdown(pr, [Path(f).name for f in files], repo)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    fetch_command = commands.add_parser("fetch")
    fetch_command.add_argument("sha")
    fetch_command.add_argument("dest", type=Path)
    publish_command = commands.add_parser("publish")
    publish_command.add_argument("pr", type=int)
    publish_command.add_argument("files", nargs="+", type=Path)
    args = parser.parse_args(argv)
    if args.command == "fetch":
        if not fetch(args.sha, args.dest):
            return 1
    else:
        for file in args.files:
            if file.read_bytes()[:8] != b"\x89PNG\r\n\x1a\n":
                parser.error(f"{file} is not a PNG")
        print(publish(args.pr, args.files))
    return 0


if __name__ == "__main__":
    sys.exit(main())
