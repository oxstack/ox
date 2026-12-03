"""Delete the stock-client downloads no job restores any more.

.github/actions/stock-client-downloads restores today's and yesterday's (UTC).
GitHub keeps an unread cache for seven more days, about eight days of copies
for each of four platforms, and evicts the least recently used caches of any
kind once the repository's cache budget is full.
"""
import json
import os
import re
import subprocess
import sys
from datetime import date, datetime, timedelta, timezone

KEY = re.compile(r"ox-stock-clients-v1-[A-Za-z0-9]+-[A-Za-z0-9]+-(\d{4}-\d{2}-\d{2})")


def expired(caches, today):
    """Return the caches dated before yesterday. A key this cannot read is kept."""
    old = []
    for cache in caches:
        if not isinstance(cache.get("id"), int) or not (match := KEY.fullmatch(cache.get("key") or "")):
            continue
        try:
            day = date.fromisoformat(match[1])
        except ValueError:
            continue
        if day < today - timedelta(days=1):
            old.append(cache)
    return old


def main(repo):
    listing = subprocess.check_output([
        "gh", "api", "--paginate", f"repos/{repo}/actions/caches?key=ox-stock-clients-v1-&per_page=100",
        "--jq", ".actions_caches[] | {id, key, ref} | @json",
    ], text=True)
    caches = [json.loads(line) for line in listing.splitlines()]
    print(f"Listed {len(caches)} stock-client download caches.")
    for cache in expired(caches, datetime.now(timezone.utc).date()):
        result = subprocess.run(["gh", "api", "--method", "DELETE", f"repos/{repo}/actions/caches/{cache['id']}"],
                                capture_output=True, text=True)
        if result.returncode == 0:
            print(f"Deleted {cache['key']} ({cache.get('ref')})")
        else:  # Another run may have deleted it first. GitHub's own expiry still applies.
            print(f"::warning::could not delete {cache['key']}: {result.stderr.strip()}")


if __name__ == "__main__":
    try:
        main(os.environ["GITHUB_REPOSITORY"])
    except subprocess.CalledProcessError as error:
        # Housekeeping must not turn a release build red.
        print(f"::warning::could not list stock-client downloads: {error}")
        sys.exit(0)
