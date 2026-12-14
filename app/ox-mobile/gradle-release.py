#!/usr/bin/env python3
"""Choose the official Gradle release that the Android FCM pilot builds with.

`select` reads Gradle's own release metadata
(https://services.gradle.org/versions/all) and picks the newest official
stable release of each minor line (8.14, 9.5, ...) that Gradle reports as
built at least `--min-age-hours` ago (24 by default). It refuses a release
whose download URL is not the official gradle.org HTTPS distribution for
that exact version, so a line break or another host never reaches curl.

build-android-fcm.sh then reads the archive's HTTP Last-Modified date from
the final response after redirects (services.gradle.org sends the download
to GitHub and its release storage), downloads it, verifies the SHA-256 Gradle
publishes next to it, unpacks it and probes `--dry-run :app:assembleDebug`.
A stable Gradle that cannot configure the pinned Android Gradle Plugin is
rejected in favour of the newest stable release of the next older line; the
plugin version is never raised to chase Gradle.

Everything here is local: the caller fetches the metadata, the archive and
the checksum. These commands read local files or strings and print only to
stdout, so the static checks exercise the rules with no network or Gradle.
"""

import argparse
import datetime
import email.utils
import hashlib
import json
import os
import re
import sys
import urllib.parse

# 8.14, 8.14.3 and 9 are release versions; 9.0-rc-1 and 9.0-milestone-1 are not.
RELEASE_VERSION = re.compile(r"[0-9]+\.[0-9]+(?:\.[0-9]+)?")
SHA256_HEX = re.compile(r"[0-9a-fA-F]{64}")

# Gradle publishes builds as https://services.gradle.org/distributions/... It
# once had downloads.gradle.org serve the same paths, so both official hosts
# are accepted for a metadata URL.
OFFICIAL_HOSTS = ("services.gradle.org", "downloads.gradle.org")

# Gradle publishes buildTime as yyyyMMddHHmmssZ (for example 20250807104512+0000).
BUILD_TIME_FORMATS = ("%Y%m%d%H%M%S%z", "%Y%m%d%H%M%S", "%Y-%m-%dT%H:%M:%S%z", "%Y-%m-%d %H:%M:%S%z")

# Android Studio's AGP compatibility table gives the minimum Gradle release for
# each AGP minor. Gradle's upgrade guide records that Gradle 9.6 removed the
# internal Problems API that AGP 8.x uses and names 9.5 as its last line. A
# recognized pair narrows the download walk to releases that can plausibly
# configure the pinned plugin; the dry-run probe still decides.
AGP_MIN_GRADLE = {
    "8.0": "8.0",
    "8.1": "8.0",
    "8.2": "8.2",
    "8.3": "8.4",
    "8.4": "8.6",
    "8.5": "8.7",
    "8.6": "8.7",
    "8.7": "8.9",
    "8.8": "8.10.2",
    "8.9": "8.11.1",
    "8.10": "8.11.1",
    "8.11": "8.13",
    "8.12": "8.13",
    "8.13": "8.13",
}
AGP_8_LAST_GRADLE_LINE = (9, 5)


def note(message):
    print(f"gradle-release.py: {message}", file=sys.stderr)


def parse_build_time(value):
    """Return the build time as epoch seconds, or None when it is unusable."""
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if not isinstance(value, str) or not value.strip():
        return None
    text = value.strip()
    if text.isdigit():
        return int(text)
    if text.endswith("Z"):
        text = text[:-1] + "+0000"
    for pattern in BUILD_TIME_FORMATS:
        try:
            parsed = datetime.datetime.strptime(text, pattern)
        except ValueError:
            continue
        if parsed.tzinfo is None:
            parsed = parsed.replace(tzinfo=datetime.timezone.utc)
        return int(parsed.timestamp())
    return None


def parse_http_date(value):
    """Return an HTTP date (IMF-fixdate and the older forms) as epoch seconds."""
    if not isinstance(value, str) or not value:
        return None
    if any(character in value for character in "\r\n"):
        return None
    try:
        parsed = email.utils.parsedate_to_datetime(value)
    except (TypeError, ValueError):
        return None
    if parsed is None:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=datetime.timezone.utc)
    return int(parsed.timestamp())


def distribution_url_problem(url, version):
    """Describe why url is not this version's official distribution, or None.

    The version in the file name is checked against the release the URL was
    taken from, so a metadata record cannot point at a different archive. A
    line break is refused before the URL reaches a command line.
    """
    if not isinstance(url, str) or not url:
        return "is missing"
    if any(character in url for character in "\r\n") or url != url.strip():
        return "contains a line break"
    try:
        parts = urllib.parse.urlsplit(url)
        port = parts.port
    except ValueError:
        return "is not a valid URL"
    if parts.scheme != "https" or parts.hostname not in OFFICIAL_HOSTS:
        return "is not an official gradle.org https URL"
    if parts.username or parts.password or port not in (None, 443):
        return "is not an official gradle.org https URL"
    if parts.query or parts.fragment:
        return "is not an official gradle.org https URL"
    if parts.path != f"/distributions/gradle-{version}-bin.zip":
        return "does not name this release"
    return None


def version_key(version):
    parts = [int(part) for part in version.split(".")]
    while len(parts) < 3:
        parts.append(0)
    return tuple(parts)


def line_key(version):
    """The minor line a release belongs to: 9.5.1 is in the 9.5 line."""
    parts = [int(part) for part in version.split(".")]
    parts += [0] * (2 - len(parts))
    return tuple(parts[:2])


def gradle_lines_for_agp(agp_version):
    """Return the inclusive Gradle minor lines a recognized AGP supports."""
    if not isinstance(agp_version, str) or not RELEASE_VERSION.fullmatch(agp_version):
        return None
    major, minor = agp_version.split(".")[:2]
    if major != "8":
        return None
    minimum = AGP_MIN_GRADLE.get(f"{major}.{minor}")
    if minimum is None:
        return None
    return line_key(minimum), AGP_8_LAST_GRADLE_LINE


def load_releases(path):
    try:
        with open(path, encoding="utf-8") as handle:
            document = json.load(handle)
    except OSError as exc:
        raise SystemExit(f"gradle-release.py: cannot read {path}: {exc.strerror}")
    except ValueError:
        raise SystemExit(f"gradle-release.py: {path} is not valid Gradle release metadata (JSON)")
    entries = document.get("versions") if isinstance(document, dict) else document
    if not isinstance(entries, list):
        raise SystemExit(f"gradle-release.py: {path} does not hold a list of Gradle releases")
    return entries


def stable_entry(entry):
    """Return (version, line) when the record is a usable stable release name."""
    if not isinstance(entry, dict):
        return None
    version = entry.get("version")
    if not isinstance(version, str) or not RELEASE_VERSION.fullmatch(version):
        return None
    if entry.get("snapshot") or entry.get("nightly") or entry.get("releaseNightly"):
        return None
    if entry.get("activeRc") or entry.get("rcFor") or entry.get("milestoneFor"):
        return None
    return version, line_key(version)


def release_candidate(entry, now, cutoff):
    """Return (candidate, reason, dated) for a stable release record.

    `dated` says whether the record carried a usable buildTime, which tells a
    too-young release (expected: nothing selected yet) apart from release
    metadata whose build time format is unreadable (a broken selector).
    """
    stable = stable_entry(entry)
    if stable is None:
        return None, None, False
    version, line = stable
    built = parse_build_time(entry.get("buildTime"))
    dated = built is not None
    if entry.get("broken"):
        return None, "marked broken in the release metadata", dated
    if built is None:
        return None, "no usable buildTime in the release metadata", False
    if built > now:
        return None, "its buildTime is in the future", True
    if built > cutoff:
        return None, "younger than the minimum age", True

    download_url = entry.get("downloadUrl")
    problem = distribution_url_problem(download_url, version)
    if problem is not None:
        return None, f"its distribution URL {problem}", True

    checksum = entry.get("checksum")
    if checksum in (None, ""):
        # The .sha256 Gradle publishes next to the archive stays required.
        checksum = "-"
    elif not isinstance(checksum, str) or not SHA256_HEX.fullmatch(checksum.strip()):
        return None, "its published checksum is not a SHA-256 digest", True
    else:
        checksum = checksum.strip().lower()

    return {
        "version": version,
        "line": line,
        "built": built,
        "download_url": download_url,
        "checksum": checksum,
    }, None, True


def select(args):
    now = int(args.now)
    cutoff = now - int(float(args.min_age_hours) * 3600)
    entries = load_releases(args.metadata)

    # One candidate per minor line: the newest stable patch of that line that
    # is old enough. Patch releases of a line share its Gradle API surface, so
    # a line is probed once instead of every patch, and a rejected line does
    # not make the build download its older patches.
    per_line = {}
    stable_seen = 0
    dated_seen = 0
    for entry in entries:
        candidate, reason, dated = release_candidate(entry, now, cutoff)
        if candidate is not None:
            stable_seen += 1
            dated_seen += 1
            current = per_line.get(candidate["line"])
            if current is None or version_key(candidate["version"]) > version_key(current["version"]):
                per_line[candidate["line"]] = candidate
            elif (
                version_key(candidate["version"]) == version_key(current["version"])
                and candidate["built"] > current["built"]
            ):
                per_line[candidate["line"]] = candidate
        elif reason is not None:
            stable_seen += 1
            if dated:
                dated_seen += 1
            note(f"skipping {entry['version']}: {reason}")

    limited = args.limit is not None and args.limit > 0
    if args.agp_version and per_line:
        supported = gradle_lines_for_agp(args.agp_version)
        if supported is None:
            note(f"AGP {args.agp_version} is not in the recognized compatibility table; probing the newest releases")
        else:
            lowest, highest = supported
            supported_lines = {line for line in per_line if lowest <= line <= highest}
            if supported_lines:
                excluded = set(per_line) - supported_lines
                if excluded:
                    note(
                        f"AGP {args.agp_version} supports the Gradle lines "
                        f"{lowest[0]}.{lowest[1]} through {highest[0]}.{highest[1]}; "
                        f"skipping {len(excluded)} other lines"
                    )
                per_line = {line: per_line[line] for line in supported_lines}
                # The recognized range is already a small bound. Truncating it
                # as well could drop the line an earlier run accepted.
                limited = False
            else:
                note(f"no Gradle release is inside the recognized range for AGP {args.agp_version}; probing the newest releases")

    candidates = [per_line[line] for line in sorted(per_line, reverse=True)]
    if limited:
        # Keep the release an earlier probe accepted inside the cap: it is the
        # one shortcut still allowed while it stays eligible, and a run that
        # stops below its line would never reach it.
        kept_line = None
        if args.keep_version and RELEASE_VERSION.fullmatch(args.keep_version):
            kept_line = line_key(args.keep_version)
        limit = args.limit
        if kept_line is None or any(candidate["line"] == kept_line for candidate in candidates[: args.limit]):
            candidates = candidates[:limit]
        else:
            kept = [candidate for candidate in candidates if candidate["line"] == kept_line]
            rest = [candidate for candidate in candidates if candidate["line"] != kept_line]
            chosen = {candidate["version"] for candidate in kept + rest[: max(0, limit - len(kept))]}
            candidates = [candidate for candidate in candidates if candidate["version"] in chosen]

    for candidate in candidates:
        print("\t".join((candidate["version"], candidate["download_url"], candidate["checksum"])))

    if stable_seen and not dated_seen:
        raise SystemExit(
            "gradle-release.py: no stable Gradle release in the metadata had a usable buildTime; "
            "the release metadata format may have changed"
        )
    return 0


def cached(args):
    """Print the Gradle versions the cache can still verify without a network.

    That is an unpacked installation whose .ox-verified file records the
    digest it was verified against, or a version whose archive and its
    published .sha256 are both cached so they can be verified before use. An
    archive without its checksum and an unpacked tree without a verification
    record are left out: the build never executes an unverified distribution.
    """
    names = set()
    try:
        children = os.listdir(args.root)
    except OSError as exc:
        raise SystemExit(f"gradle-release.py: cannot list {args.root}: {exc.strerror}")
    for child in children:
        if not child.startswith("gradle-"):
            continue
        name = child[len("gradle-"):]
        if name.endswith("-bin.zip.sha256"):
            continue
        if name.endswith("-bin.zip"):
            name = name[: -len("-bin.zip")]
        if not RELEASE_VERSION.fullmatch(name):
            continue
        names.add(name)

    versions = []
    for name in names:
        binary = os.path.join(args.root, f"gradle-{name}", "bin", "gradle")
        archive = os.path.join(args.root, f"gradle-{name}-bin.zip")
        checksum = archive + ".sha256"
        stamp = os.path.join(args.root, f"gradle-{name}", ".ox-verified")
        if os.access(binary, os.X_OK) and is_sha256_file(stamp):
            versions.append(name)
        elif (
            os.path.isfile(archive)
            and os.path.getsize(archive)
            and os.path.isfile(checksum)
            and os.path.getsize(checksum)
        ):
            versions.append(name)
    for version in sorted(versions, key=version_key, reverse=True):
        print(version)
    return 0


def is_sha256_file(path):
    try:
        with open(path, encoding="utf-8") as handle:
            return SHA256_HEX.fullmatch(handle.read().strip()) is not None
    except OSError:
        return False


def file_sha256(path):
    digest = hashlib.sha256()
    try:
        with open(path, "rb") as handle:
            for block in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(block)
    except OSError as exc:
        raise SystemExit(f"gradle-release.py: cannot read {path}: {exc.strerror}")
    return digest.hexdigest()


def verify(args):
    expected = args.expected.strip().lower()
    if not SHA256_HEX.fullmatch(expected):
        raise SystemExit("gradle-release.py: the expected checksum is not a SHA-256 digest")
    actual = file_sha256(args.file)
    if actual != expected:
        note(f"checksum mismatch for {os.path.basename(args.file)}: expected {expected}, got {actual}")
        return 1
    return 0


def parse_checksum(args):
    try:
        with open(args.file, encoding="utf-8") as handle:
            text = handle.read()
    except OSError as exc:
        raise SystemExit(f"gradle-release.py: cannot read {args.file}: {exc.strerror}")
    match = SHA256_HEX.search(text)
    if not match:
        raise SystemExit(f"gradle-release.py: {args.file} holds no SHA-256 digest")
    print(match.group(0).lower())
    return 0


def fingerprint(args):
    """Print one digest over the files that decide Gradle compatibility.

    The build records the Gradle version an earlier probe accepted under this
    digest, so that verdict is not trusted for a different Android Gradle
    Plugin or a changed build script: editing any file changes the digest and
    a distribution is probed again.
    """
    digest = hashlib.sha256()
    for path in args.file:
        digest.update(f"file\t{os.path.basename(path)}\n".encode())
        digest.update(file_sha256(path).encode())
    print(digest.hexdigest())
    return 0


def http_date(args):
    """Print the date as epoch seconds when it is usable and old enough."""
    epoch = parse_http_date(args.value)
    if epoch is None:
        note("no usable HTTP date")
        return 1
    now = int(args.now)
    if epoch > now:
        note("the archive date is in the future")
        return 1
    cutoff = now - int(float(args.min_age_hours) * 3600)
    if epoch > cutoff:
        note(f"the archive is younger than the minimum age of {args.min_age_hours} hours")
        return 1
    print(epoch)
    return 0


def check_url(args):
    if not RELEASE_VERSION.fullmatch(args.version):
        note(f"{args.version!r} is not a Gradle release version")
        return 1
    problem = distribution_url_problem(args.url, args.version)
    if problem is not None:
        note(f"{args.url!r} {problem}")
        return 1
    return 0


def probe_failure(args):
    """Keep Gradle properties, project paths and repository URLs out of CI logs."""
    with open(args.file, encoding="utf-8", errors="replace") as log:
        report = log.read()
    categories = (
        ("No space left on device", "out of disk space"),
        ("OutOfMemoryError|Java heap space", "out of memory"),
        ("a Gradle internal API that was removed", "plugin uses a removed Gradle API"),
        ("timed out|Connection reset|UnknownHostException", "repository connection failed"),
        ("Could not resolve|Could not download|was not found in any of the following sources",
         "dependency or plugin resolution failed"),
        ("SDK location not found|Failed to find target|Failed to install the following Android SDK",
         "Android SDK unavailable"),
        ("daemon disappeared", "Gradle daemon disappeared"),
    )
    status = re.search(r"Received status code ([45][0-9]{2})\b", report)
    if status:
        print(f"repository returned HTTP {status[1]}")
    else:
        print(next((label for pattern, label in categories if re.search(pattern, report, re.I)),
                   "unclassified configuration failure"))
    return 0


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)

    probe_parser = commands.add_parser("probe-failure", help="summarize a failed Gradle dry run")
    probe_parser.add_argument("--file", required=True)
    probe_parser.set_defaults(handler=probe_failure)

    select_parser = commands.add_parser("select", help="print usable Gradle release candidates, newest line first")
    select_parser.add_argument("--now", required=True, help="current time as epoch seconds (injected for deterministic checks)")
    select_parser.add_argument("--min-age-hours", default="24", help="minimum age of the release (default: 24)")
    select_parser.add_argument("--limit", type=int, default=None,
                               help="try at most this many minor lines when the AGP range is unknown")
    select_parser.add_argument("--agp-version", default=None,
                               help="the pinned Android Gradle Plugin, to skip Gradle lines it cannot support")
    select_parser.add_argument("--keep-version", default=None,
                               help="keep this eligible release's line inside --limit")
    select_parser.add_argument("metadata", help="Gradle versions/all JSON file, or - for stdin")
    select_parser.set_defaults(handler=select)

    cached_parser = commands.add_parser("cached", help="print the verified Gradle versions already in a cache")
    cached_parser.add_argument("--root", required=True)
    cached_parser.set_defaults(handler=cached)

    verify_parser = commands.add_parser("verify", help="check a file against an expected SHA-256")
    verify_parser.add_argument("--file", required=True)
    verify_parser.add_argument("--expected", required=True)
    verify_parser.set_defaults(handler=verify)

    checksum_parser = commands.add_parser("parse-checksum", help="print the SHA-256 digest of a published .sha256 file")
    checksum_parser.add_argument("--file", required=True)
    checksum_parser.set_defaults(handler=parse_checksum)

    sha_parser = commands.add_parser("sha256", help="print a file's SHA-256")
    sha_parser.add_argument("--file", required=True)
    sha_parser.set_defaults(handler=lambda args: print(file_sha256(args.file)) or 0)

    fingerprint_parser = commands.add_parser(
        "fingerprint", help="print one digest over the files that decide Gradle compatibility"
    )
    fingerprint_parser.add_argument("--file", action="append", required=True)
    fingerprint_parser.set_defaults(handler=fingerprint)

    date_parser = commands.add_parser("http-date", help="print an HTTP date as epoch when it is old enough")
    date_parser.add_argument("--now", required=True, help="current time as epoch seconds")
    date_parser.add_argument("--min-age-hours", default="24")
    date_parser.add_argument("value", help="an HTTP Last-Modified value")
    date_parser.set_defaults(handler=http_date)

    url_parser = commands.add_parser("check-url", help="refuse anything but the official distribution for a version")
    url_parser.add_argument("--url", required=True)
    url_parser.add_argument("--version", required=True)
    url_parser.set_defaults(handler=check_url)

    args = parser.parse_args(argv)
    if args.command == "select" and args.metadata == "-":
        args.metadata = "/dev/stdin"
    return args.handler(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
