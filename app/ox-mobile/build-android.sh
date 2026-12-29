#!/usr/bin/env bash
# Build the Android APK from the same Rust application used on iOS.
set -euo pipefail
cd "$(dirname "$0")"
: "${ANDROID_HOME:?Set ANDROID_HOME to the Android SDK}"
: "${JAVA_HOME:?Set JAVA_HOME to a JDK}"
export PATH="$JAVA_HOME/bin:$PATH"
ndk="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/29.0.14206865}"
tools="$ANDROID_HOME/build-tools/36.0.0"
android_jar="$ANDROID_HOME/platforms/android-36/android.jar"
if [[ $# -gt 2 ]]; then
    echo 'Usage: build-android.sh [target [--unsigned]]' >&2
    exit 2
fi
target="${1:-x86_64-linux-android}"
mode="${2:-}"
profile=debug
profile_args=()
version_code=1
version_name=0.1.0
case "$mode" in
    '') ;;
    --unsigned)
        profile=release
        profile_args=(--release)
        : "${OX_ANDROID_VERSION_CODE:?Set OX_ANDROID_VERSION_CODE for a release APK}"
        : "${OX_ANDROID_VERSION_NAME:?Set OX_ANDROID_VERSION_NAME for a release APK}"
        version_code="$OX_ANDROID_VERSION_CODE"
        version_name="$OX_ANDROID_VERSION_NAME"
        if [[ ! "$version_code" =~ ^[1-9][0-9]{0,9}$ ]] || (( version_code > 2147483647 )); then
            echo 'The Android version code must be a positive 32-bit integer.' >&2
            exit 2
        fi
        ;;
    *) echo 'Usage: build-android.sh [target [--unsigned]]' >&2; exit 2 ;;
esac
case "$target" in
    x86_64-linux-android) abi=x86_64 ;;
    aarch64-linux-android) abi=arm64-v8a ;;
    *) echo "Unsupported Android target: $target" >&2; exit 2 ;;
esac
case "$(uname -s)" in
    Linux) host=linux-x86_64 ;;
    Darwin) host=darwin-x86_64 ;;
    *) echo "Unsupported Android SDK host" >&2; exit 2 ;;
esac

bin="$ndk/toolchains/llvm/prebuilt/$host/bin"
target_var="${target//-/_}"
linker_var="$(printf 'CARGO_TARGET_%s_LINKER' "$target_var" | tr '[:lower:]' '[:upper:]')"
export "$linker_var=$bin/${target}28-clang"
export "CC_$target_var=$bin/${target}28-clang"
export "AR_$target_var=$bin/llvm-ar"
export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-0}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
export RUST_FONTCONFIG_DLOPEN=on
CARGO_TARGET_DIR="$(mkdir -p "$CARGO_TARGET_DIR" && cd "$CARGO_TARGET_DIR" && pwd)"

cargo_args=(rustc --locked -p ox-mobile --lib --crate-type cdylib --target "$target")
cargo_args+=("${profile_args[@]}")
if [[ "${OX_ANDROID_PAIRING_PROTOTYPE:-0}" == 1 ]]; then
    if [[ "${OX_ANDROID_NATIVE_ONLY:-0}" == 1 ]]; then
        echo "Build the native pairing prototype with build-android.sh so its Java form is packaged." >&2
        exit 2
    fi
    cargo_args+=(--features native-pairing-prototype)
fi
if [[ "${OX_ANDROID_FCM_ADAPTER:-0}" == 1 ]]; then
    # Only build-android-fcm.sh sets this. The normal no-config build leaves
    # the Firebase adapter and its JNI symbols out of the library.
    cargo_args+=(--features android-fcm)
fi
smoke_java=()
smoke_resources=()
if [[ "${OX_PAIRED_TERMINAL_SMOKE:-0}" == 1 ]]; then
    [[ "$profile" == debug ]] || { echo "Paired terminal smoke requires a debug APK." >&2; exit 2; }
    cargo_args+=(--features paired-terminal-smoke)
    smoke_java=(tests/fixtures/PairedTerminalInput.java)
    # The runner signals the checkpoints with adb run-as in app-private storage.
    smoke_resources=(--debug-mode)
fi
cargo "${cargo_args[@]}"
if [[ "${OX_ANDROID_NATIVE_ONLY:-0}" == 1 ]]; then
    # The Firebase pilot stages this library in the Gradle project instead of
    # repackaging the normal APK with a different feature set.
    exit 0
fi
gpui_dir="$(android/gpui-mobile-dir.sh "$target")"
android_app="$gpui_dir/example/android/gradle/app/src/main"
out="$CARGO_TARGET_DIR/$target"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/classes" "$work/dex" "$work/apk/lib/$abi" "$work/apk/assets/fonts"
sh android/stage-gpui-java.sh "$gpui_dir" "$work/java"
java="$work/java/dev/gpui/mobile"
javac -encoding UTF-8 -source 8 -target 8 -bootclasspath "$android_jar:$tools/core-lambda-stubs.jar" -d "$work/classes" \
    android/java/dev/ox/mobile/OxTextScale.java \
    android/java/dev/ox/mobile/OxHaptics.java \
    android/java/dev/ox/mobile/OxBack.java \
    android/java/dev/ox/mobile/OxClipboard.java \
    android/java/dev/ox/mobile/ProviderKeyPrompt.java \
    "$java/GpuiInputActivity.java" "$java/GpuiClipboard.java" "$java/GpuiPathPicker.java" \
    android/java/dev/ox/mobile/OxKeyboardInset.java android/java/dev/ox/mobile/OxSpelling.java \
    android/java/dev/ox/mobile/OXImagePickerActivity.java \
    android/java/dev/ox/mobile/OXQrScanner.java android/java/dev/ox/mobile/OXQrScannerActivity.java \
    android/java/dev/ox/mobile/OXDevicePrompt.java android/java/dev/ox/mobile/OXDevicePromptActivity.java \
    android/java/dev/ox/mobile/NativePairing.java android/java/dev/ox/mobile/NativeTranscript.java \
    "${smoke_java[@]}"
jar cf "$work/glue.jar" -C "$work/classes" .
"$tools/d8" --lib "$android_jar" --min-api 28 --output "$work/dex" "$work/glue.jar"
"$tools/aapt2" compile --dir android/res -o "$work/res.zip"
"$tools/aapt2" link "$work/res.zip" --manifest android/AndroidManifest.xml -I "$android_jar" \
    --min-sdk-version 28 --target-sdk-version 36 --version-code "$version_code" --version-name "$version_name" \
    "${smoke_resources[@]}" -o "$work/resources.apk"
cp "$work/dex/classes.dex" "$work/apk/"
cp "$out/$profile/libox_mobile.so" "$work/apk/lib/$abi/"
cp "$android_app/assets/fonts/NotoColorEmoji.ttf" "$work/apk/assets/fonts/"
cp android/NotoColorEmoji-LICENSE.txt "$work/apk/assets/fonts/"
(cd "$work/apk" && zip -q -r "$work/resources.apk" classes.dex lib assets)
"$tools/zipalign" -f -P 16 4 "$work/resources.apk" "$work/aligned.apk"
if [[ "$mode" == --unsigned ]]; then
    mv "$work/aligned.apk" "$out/OXMobile-unsigned.apk"
    printf 'Built %s\n' "$out/OXMobile-unsigned.apk"
    exit 0
fi
key="$CARGO_TARGET_DIR/ox-android-debug.jks"
if [[ ! -f "$key" ]]; then
    keytool -genkeypair -keystore "$key" -storepass android -keypass android -alias androiddebugkey \
        -dname 'CN=Android Debug,O=Android,C=US' -keyalg RSA -keysize 2048 -validity 10000
fi
"$tools/apksigner" sign --ks "$key" --ks-pass pass:android \
    --out "$out/OXMobile-debug.apk" "$work/aligned.apk"
"$tools/apksigner" verify "$out/OXMobile-debug.apk"
printf 'Built %s\n' "$out/OXMobile-debug.apk"
