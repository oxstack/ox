#!/bin/sh
# Refresh only Ubuntu's own package index. The runner image also lists
# third-party sources (Microsoft and others) that these jobs install nothing
# from, and one of them answering 403 failed a job that needed only bubblewrap.
# Extra arguments go to apt-get update.
set -eu
ubuntu=/etc/apt/sources.list.d/ubuntu.sources
if [ -f "$ubuntu" ]; then
    # ARM64 runners can see a new signed InRelease and old Packages files
    # while ports.ubuntu.com is syncing. Use one Ubuntu snapshot for both
    # update and install. Later refreshes on this runner keep that timestamp.
    if [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] && [ "${RUNNER_ARCH:-}" = ARM64 ]; then
        snapshot="https://snapshot.ubuntu.com/ubuntu/$(date -u +%Y%m%dT%H%M%SZ)/"
        sudo sed -Ei "s|^(URIs:[[:space:]]+)https?://ports\.ubuntu\.com/ubuntu-ports/?([[:space:]]*)$|\1${snapshot}\2|" "$ubuntu"
        # The build installs packages by name and needs no translated descriptions.
        set -- -o Acquire::Languages=none "$@"
    fi
    # List-Cleanup=0 keeps the other sources' cached lists instead of deleting them.
    set -- -o "Dir::Etc::sourcelist=$ubuntu" -o Dir::Etc::sourceparts=- -o APT::Get::List-Cleanup=0 "$@"
fi
sudo apt-get update -o Acquire::Retries=3 -o APT::Update::Error-Mode=any "$@"
