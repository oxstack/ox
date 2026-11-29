#!/usr/bin/env bash
# Build the opt-in xtool fixture on a host with a Swift toolchain.
set -euo pipefail

cd "$(dirname "$0")/.."

if ! command -v swift >/dev/null 2>&1; then
  cat >&2 <<'EOF'
No Swift toolchain found.

This prototype imports ActivityKit, WidgetKit and SwiftUI, which are Swift
modules in the iPhoneOS SDK. The Linux Clang + xtool-linker path used by
desktop/ox-mobile/build.sh cannot compile it. Install a Swift toolchain and an
xtool Darwin SDK, or build the package on macOS with Xcode.
EOF
  exit 1
fi

xtool_bin="${XTOOL:-xtool}"
if ! command -v "$xtool_bin" >/dev/null 2>&1; then
  echo "xtool not found. Set XTOOL to the xtool binary." >&2
  exit 1
fi

"$xtool_bin" dev build
