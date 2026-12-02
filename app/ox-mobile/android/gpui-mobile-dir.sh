#!/bin/sh
# Print the vendored gpui-mobile directory (app/gpui-mobile) that provides the
# Android Java host sources and emoji assets. Shared by the normal APK build and the Firebase pilot.
set -eu
target="${1:?usage: gpui-mobile-dir.sh <rust-target>}"
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cargo metadata --locked --manifest-path "$here/../Cargo.toml" \
    --format-version 1 --filter-platform "$target" | python3 -c '
import json, pathlib, sys
packages = json.load(sys.stdin)["packages"]
print(next(pathlib.Path(p["manifest_path"]).parent for p in packages if p["name"] == "gpui-mobile"))
'
