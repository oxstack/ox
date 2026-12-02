"""Check the local links and heading anchors in the repository's Markdown guides."""
import os
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import unquote, urlsplit


def prose(path):
    fence = ""
    for number, line in enumerate(path.read_text().splitlines(), 1):
        marker = re.match(r"^ {0,3}(`{3,}|~{3,})", line)
        if marker:
            token = marker[1]
            if not fence:
                fence = token
            elif token.startswith(fence) and not line[marker.end():].strip():
                fence = ""
            continue
        if not fence:
            yield number, line


def check(root):
    paths = subprocess.check_output(["git", "ls-files", "-z", "*.md"], cwd=root)
    guides = {}
    for name in paths.split(b"\0"):
        if name:
            path = (root / os.fsdecode(name)).resolve()
            guides[path] = list(prose(path))

    anchors = {}
    for path, lines in guides.items():
        found = set()
        for _, line in lines:
            heading = re.match(r"^ {0,3}#{1,6}\s+(.+)", line)
            if heading:
                title = re.sub(r"\[([^]]+)\]\([^)]+\)", r"\1", heading[1])
                slug = re.sub(r"[^\w -]", "", title.lower()).strip().replace(" ", "-")
                anchor = slug
                suffix = 0
                while anchor in found:
                    suffix += 1
                    anchor = f"{slug}-{suffix}"
                found.add(anchor)
        anchors[path] = found

    errors = []
    for path, lines in guides.items():
        for number, line in lines:
            links = re.findall(r"\]\(<?([^\s)>]+)>?(?:\s+[\"'][^\"']*[\"'])?\)", line)
            ref = re.match(r"^ {0,3}\[[^]]+\]:\s*<?([^\s>]+)", line)
            if ref:
                links.append(ref[1])
            for link in links:
                url = urlsplit(link)
                if url.scheme or url.netloc:
                    continue
                # publish-dev substitutes the release download URL in this template.
                if path == root / "desktop/packaging/macos-download.md" and url.path.startswith("RELEASE_DOWNLOAD/"):
                    continue
                target = (path.parent / unquote(url.path)).resolve() if url.path else path
                if not target.exists() or (url.fragment and target in anchors and unquote(url.fragment) not in anchors[target]):
                    errors.append(f"{path.relative_to(root)}:{number}: {link}")
    return errors


if __name__ == "__main__":
    failures = check(Path.cwd())
    if failures:
        sys.exit("\n".join(failures))
