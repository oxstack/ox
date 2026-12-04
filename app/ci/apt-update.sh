#!/bin/sh
# Refresh only Ubuntu's own package index. The runner image also lists
# third-party sources (Microsoft and others) that these jobs install nothing
# from, and one of them answering 403 failed a job that needed only bubblewrap.
# Extra arguments go to apt-get update.
#
# On a hosted ARM64 runner the index comes from one of three places, in order:
#
# 1. The index main saved today or yesterday (UTC), when OX_APT_INDEX names
#    the directory .github/actions/apt-index restored. Nothing is downloaded.
#    A day-old index is not the newest packages; it is one consistent set,
#    which the install takes from the cached archives or the same source.
# 2. A snapshot of the archive at this moment, for at most
#    OX_APT_SNAPSHOT_SECONDS (120). ports.ubuntu.com can show a new signed
#    InRelease beside old Packages files while it syncs; a snapshot cannot.
# 3. ports.ubuntu.com, when the snapshot service answers 500/502/503/504 or
#    runs out of time. On 2026-12-04 it served 13 MB in nine minutes and then
#    failed; ports served the same index in two seconds.
#
# Whichever of 2 and 3 succeeded is copied to OX_APT_INDEX for main to save.
# `apt-update.sh --fresh` skips 1 and starts over from the ports source; the
# caller uses it when an install from a saved index failed.
set -eu
ubuntu=/etc/apt/sources.list.d/ubuntu.sources
lists=/var/lib/apt/lists
keyring=/usr/share/keyrings/ubuntu-archive-keyring.gpg
index=${OX_APT_INDEX:-}
limit=${OX_APT_SNAPSHOT_SECONDS:-120}
fresh=0
if [ "${1:-}" = --fresh ]; then
    fresh=1
    shift
fi
ports='^(URIs:[[:space:]]+)https?://ports\.ubuntu\.com/ubuntu-ports/?([[:space:]]*)$'
ports_fallback='# OX ARM64 CI: the Ubuntu ports archive replaced an unavailable snapshot'

# Print the stamp of a saved index that may be used: saved today or yesterday
# from a known source, with at least one InRelease, each signed by the Ubuntu
# archive key. apt checks the package lists against InRelease when it
# downloads them, not when it reads them, so those are trusted as far as the
# cache is: only main writes it.
saved_index() {
    [ "$fresh" -eq 0 ] && [ -n "$index" ] && [ -f "$index/stamp" ] && [ -f "$index/source" ] || return 1
    saved=$(cat "$index/stamp")
    case "$saved" in
        [0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]T[0-9][0-9][0-9][0-9][0-9][0-9]Z) ;;
        *) return 1 ;;
    esac
    day=${saved%%T*}
    [ "$day" = "$(date -u +%Y%m%d)" ] || [ "$day" = "$(date -u -d yesterday +%Y%m%d)" ] || return 1
    case "$(cat "$index/source")" in
        snapshot) prefix="snapshot.ubuntu.com_ubuntu_${saved}_" ;;
        ports) prefix="ports.ubuntu.com_ubuntu-ports_" ;;
        *) return 1 ;;
    esac
    found=0
    for release in "$index/lists/${prefix}dists_"*_InRelease; do
        [ -f "$release" ] || return 1
        gpgv --quiet --keyring "$keyring" "$release" 2>/dev/null || return 1
        found=1
    done
    [ "$found" -eq 1 ] || return 1
    printf '%s\n' "$saved"
}

# save_index SOURCE STAMP: keep the index just downloaded for main to save.
save_index() {
    [ -n "$index" ] || return 0
    case "$1" in
        snapshot) prefix="snapshot.ubuntu.com_ubuntu_$2_" ;;
        ports) prefix="ports.ubuntu.com_ubuntu-ports_" ;;
    esac
    rm -rf "$index"
    mkdir -p "$index/lists"
    if cp "$lists/$prefix"* "$index/lists/" 2>/dev/null; then
        printf '%s\n' "$1" > "$index/source"
        printf '%s\n' "$2" > "$index/stamp"
    else
        rm -rf "$index"
    fi
}

# A runner keeps its snapshot or ports fallback for later package operations.
# Only the first refresh can switch them.
snapshot=
if [ -f "$ubuntu" ]; then
    # ARM64 runners can see a new signed InRelease and old Packages files
    # while ports.ubuntu.com is syncing. Use one Ubuntu snapshot for both
    # update and install. Later refreshes on this runner keep that timestamp.
    if [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] && [ "${RUNNER_ARCH:-}" = ARM64 ]; then
        if [ "$fresh" -eq 1 ]; then
            # Back to the image's source, as on a new runner.
            sudo sed -Ei -e 's|https://snapshot\.ubuntu\.com/ubuntu/[0-9TZ]+/|https://ports.ubuntu.com/ubuntu-ports/|' \
                -e "/^${ports_fallback}\$/d" "$ubuntu"
        fi
        if ! grep -Fxq "$ports_fallback" "$ubuntu" && grep -Eq "$ports" "$ubuntu"; then
            if saved=$(saved_index); then
                if [ "$(cat "$index/source")" = snapshot ]; then
                    sudo sed -Ei "s|${ports}|\\1https://snapshot.ubuntu.com/ubuntu/${saved}/\\2|" "$ubuntu"
                else
                    sudo sed -i "\$a\\${ports_fallback}" "$ubuntu"
                fi
                sudo cp "$index/lists/"* "$lists/"
                : > "$index/used"
                echo "Using the Ubuntu package index main saved at ${saved} ($(cat "$index/source")); the archive was not contacted."
                exit 0
            fi
            stamp=$(date -u +%Y%m%dT%H%M%SZ)
            snapshot="https://snapshot.ubuntu.com/ubuntu/${stamp}/"
            sudo sed -Ei "s|${ports}|\\1${snapshot}\\2|" "$ubuntu"
        fi
        # The build installs packages by name and needs no translated descriptions.
        set -- -o Acquire::Languages=none "$@"
    fi
    # List-Cleanup=0 keeps the other sources' cached lists instead of deleting them.
    set -- -o "Dir::Etc::sourcelist=$ubuntu" -o Dir::Etc::sourceparts=- -o APT::Get::List-Cleanup=0 "$@"
fi

update() {
    sudo apt-get update -o Acquire::Retries=3 -o APT::Update::Error-Mode=any "$@"
}

if [ -z "$snapshot" ]; then
    update "$@"
    exit
fi

# Keep the first attempt's output so a transient snapshot response can be told
# apart from an auth, signature or index error.
log=$(mktemp)
trap 'rm -f "$log"' EXIT
status=0
limited() {
    sudo timeout -k 10 "$limit" apt-get update -o Acquire::Retries=3 -o APT::Update::Error-Mode=any "$@"
}
limited "$@" >"$log" 2>&1 || status=$?
cat "$log"
if [ "$status" -eq 0 ]; then
    save_index snapshot "$stamp"
    exit 0
fi
# Only the snapshot host answering 500/502/503/504 for this exact pin, or not
# finishing in time, is transient.
if [ "$status" -eq 124 ] || [ "$status" -eq 137 ]; then
    reason="did not finish in ${limit} seconds"
elif grep -F -- "$snapshot" "$log" | grep -Eq '[[:space:]]50[0234][[:space:]]'; then
    reason="answered 500/502/503/504"
else
    exit "$status"
fi

# The snapshot service can fail across timestamps. Switch the whole Ubuntu
# source to the canonical ARM archive and keep its existing signing key.
fallback=https://ports.ubuntu.com/ubuntu-ports/
echo "::warning::snapshot.ubuntu.com ${reason}; retrying at ${fallback}" >&2
pin=$(printf '%s\n' "$snapshot" | sed 's/[.]/\\./g')
sudo sed -i -e "s|${pin}|${fallback}|g" -e "\$a\\${ports_fallback}" "$ubuntu"
if grep -Fq -- "$snapshot" "$ubuntu"; then
    echo "::error::could not switch every Ubuntu source from ${snapshot} to ${fallback}" >&2
    exit 1
fi
update "$@"
save_index ports "$stamp"
