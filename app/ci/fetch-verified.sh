#!/bin/sh
# Usage: fetch-verified.sh SHA256 OUTPUT URL [URL...]
#        fetch-verified.sh --finish
#
# Writes the file with that SHA-256 to OUTPUT. A copy kept by an earlier run
# is used when it still has that digest; otherwise each URL is tried in turn.
# Nothing is written to OUTPUT, or kept, unless its digest matches, so a kept
# copy is trusted exactly as far as the digest the caller pinned or read.
#
# On 2026-12-03 a pull request's required job failed downloading a pinned
# Claude Code release: curl's --retry does not cover the HTTP/2 stream error
# the host returned. A pinned release never changes, so after the first run
# on main no merge candidate needs the host at all.
#
#   OX_DOWNLOAD_CACHE  directory of kept copies, named by digest. Without it
#                      every call downloads.
#
# --finish, once after a job's last download, drops kept copies the job did
# not ask for, so a saved set does not grow with every upstream release, and
# writes save=true to $GITHUB_OUTPUT when the set gained a file.
set -eu
if [ "${1:-}" = --finish ]; then
    cache=${OX_DOWNLOAD_CACHE:?}
    [ -f "$cache/used" ] || exit 0
    for file in "$cache"/*; do
        name=${file##*/}
        case "$name" in
            used | changed) ;;
            *) grep -qxF "$name" "$cache/used" || rm -f "$file" ;;
        esac
    done
    if [ -e "$cache/changed" ]; then echo "save=true" >> "${GITHUB_OUTPUT:?}"; fi
    rm -f "$cache/used" "$cache/changed"
    exit 0
fi
if [ "$#" -lt 3 ]; then
    echo "usage: fetch-verified.sh SHA256 OUTPUT URL [URL...]" >&2
    exit 2
fi
sha256=$1
output=$2
shift 2
case "$sha256" in
    *[!0-9a-f]* | "") echo "fetch-verified.sh: not a SHA-256: $sha256" >&2; exit 2 ;;
esac
[ "${#sha256}" -eq 64 ] || { echo "fetch-verified.sh: not a SHA-256: $sha256" >&2; exit 2; }
matches() {
    [ -f "$1" ] || return 1
    if command -v sha256sum >/dev/null 2>&1; then
        echo "$sha256  $1" | sha256sum --check --strict --status
    else
        actual=$(shasum -a 256 < "$1") || return 1
        [ "${actual%% *}" = "$sha256" ]
    fi
}

partial="$output.partial"
cache=${OX_DOWNLOAD_CACHE:-}
if [ -n "$cache" ]; then
    mkdir -p "$cache"
    echo "$sha256" >> "$cache/used"
    if [ -f "$cache/$sha256" ] && cp "$cache/$sha256" "$partial" && matches "$partial"; then
        mv "$partial" "$output"
        echo "Using the kept copy of ${sha256}"
        exit 0
    fi
    rm -f "$cache/$sha256" "$partial"
fi
for url in "$@"; do
    # --retry-all-errors: a dropped HTTP/2 stream is not one of the errors --retry repeats.
    if curl --proto '=https' --fail --silent --show-error --location --connect-timeout 10 --max-time 300 \
        --retry 3 --retry-all-errors --output "$partial" "$url" && matches "$partial"; then
        mv "$partial" "$output"
        if [ -n "$cache" ]; then
            cached=$(mktemp "$cache/.$sha256.XXXXXX")
            if ! cp "$output" "$cached" || ! mv "$cached" "$cache/$sha256"; then
                rm -f "$cached"
                exit 1
            fi
            : > "$cache/changed"
        fi
        echo "Downloaded ${sha256} from ${url}"
        exit 0
    fi
    echo "::warning::${url} did not provide ${sha256}"
    rm -f "$partial"
done
echo "::error::no source provided a file with SHA-256 ${sha256}" >&2
exit 1
