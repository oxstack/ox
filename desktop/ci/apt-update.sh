#!/bin/sh
# Refresh only Ubuntu's own package index. The runner image also lists
# third-party sources (Microsoft and others) that these jobs install nothing
# from, and one of them answering 403 failed a job that needed only bubblewrap.
# Extra arguments go to apt-get update.
set -eu
ubuntu=/etc/apt/sources.list.d/ubuntu.sources
ports='^(URIs:[[:space:]]+)https?://ports\.ubuntu\.com/ubuntu-ports/?([[:space:]]*)$'
ports_fallback='# OX ARM64 CI: the Ubuntu ports archive replaced an unavailable snapshot'

# A runner keeps its snapshot or ports fallback for later package operations.
# Only the first refresh can switch them.
snapshot=
if [ -f "$ubuntu" ]; then
    # ARM64 runners can see a new signed InRelease and old Packages files
    # while ports.ubuntu.com is syncing. Use one Ubuntu snapshot for both
    # update and install. Later refreshes on this runner keep that timestamp.
    if [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] && [ "${RUNNER_ARCH:-}" = ARM64 ]; then
        if ! grep -Fxq "$ports_fallback" "$ubuntu" && grep -Eq "$ports" "$ubuntu"; then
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
update "$@" >"$log" 2>&1 || status=$?
cat "$log"
if [ "$status" -eq 0 ]; then
    exit 0
fi
# Only the snapshot host answering 502/503/504 for this exact pin is transient.
if ! grep -F -- "$snapshot" "$log" | grep -Eq '[[:space:]]50[234][[:space:]]'; then
    exit "$status"
fi

# The snapshot service can fail across timestamps. Switch the whole Ubuntu
# source to the canonical ARM archive and keep its existing signing key.
fallback=https://ports.ubuntu.com/ubuntu-ports/
echo "::warning::snapshot.ubuntu.com answered 502/503/504; retrying at ${fallback}" >&2
pin=$(printf '%s\n' "$snapshot" | sed 's/[.]/\\./g')
sudo sed -i -e "s|${pin}|${fallback}|g" -e "\$a\\${ports_fallback}" "$ubuntu"
if grep -Fq -- "$snapshot" "$ubuntu"; then
    echo "::error::could not switch every Ubuntu source from ${snapshot} to ${fallback}" >&2
    exit 1
fi
update "$@"
