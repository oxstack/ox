#!/bin/sh
set -eu
set -- clang cmake pkg-config libssl-dev libfontconfig-dev \
    libfreetype-dev libglib2.0-dev libwayland-dev libx11-xcb-dev libxcb1-dev \
    libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-x11-dev \
    libxkbcommon-dev libvulkan-dev libasound2-dev mesa-vulkan-drivers xvfb xauth xdotool "$@"
here=$(dirname "$0")
"$here/apt-update.sh"
install() {
    if [ "${OX_CACHE_PACKAGE_DEBS:-}" = 1 ]; then
        archives="${RUNNER_TEMP:?}/ox-package-debs"
        python3 "$here/apt_archives.py" "$@"
        set -- -o "Dir::Cache::archives=$archives" -o APT::Keep-Downloaded-Packages=true "$@"
    fi
    sudo apt-get install -y -o Acquire::Retries=3 "$@"
}
# An index main saved (apt-update.sh) can name an archive its source no longer
# serves. Then, and only then, refresh from the archive and install again.
if ! install "$@"; then
    [ -f "${OX_APT_INDEX:-/nonexistent}/used" ] || exit 1
    echo "::warning::the install from the saved package index failed; refreshing the index" >&2
    "$here/apt-update.sh" --fresh
    install "$@"
fi
