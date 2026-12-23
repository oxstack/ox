#!/bin/sh
# Stage the framework-only GPUI hosts shared by the plain and Firebase builds.
set -eu
gpui_dir="${1:?pass the gpui-mobile checkout}"
out="${2:?pass the destination source root}/dev/gpui/mobile"
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
# The crate ships its shared Java hosts beside the Android platform and each
# optional package's helpers in that package's own folder.
shared="$gpui_dir/src/android/java/dev/gpui/mobile"
clipboard="$gpui_dir/src/packages/clipboard/java/dev/gpui/mobile"

mkdir -p "$out"
# The patch keeps its context lines. Without them patch(1) inserts at a line
# number and reports success even when upstream has moved the code.
patch -f -F 0 -o "$out/GpuiInputActivity.java" \
    "$shared/GpuiInputActivity.java" "$here/terminal-ime.patch"
cp "$shared/GpuiPathPicker.java" "$clipboard/GpuiClipboard.java" "$out/"
