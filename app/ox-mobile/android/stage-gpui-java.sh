#!/bin/sh
# Stage the framework-only GPUI hosts shared by the plain and Firebase builds.
set -eu
gpui_dir="${1:?pass the gpui-mobile checkout}"
out="${2:?pass the destination source root}/dev/gpui/mobile"
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
source="$gpui_dir/example/android/gradle/app/src/main/java/dev/gpui/mobile"

mkdir -p "$out"
patch -f -F 0 -o "$out/GpuiInputActivity.java" \
    "$source/GpuiInputActivity.java" "$here/terminal-ime.patch"
cp "$source/GpuiClipboard.java" "$source/GpuiPathPicker.java" "$out/"
