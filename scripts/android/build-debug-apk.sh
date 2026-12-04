#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only

set -euo pipefail

if [[ ${1:-} == --help ]]; then
    printf 'Usage: %s [Android Rust target, default aarch64-linux-android]\n' "$0"
    exit 0
fi
if [[ $# -gt 1 ]]; then
    printf 'Expected one Android Rust target at most.\n' >&2
    exit 2
fi

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."
target=${1:-aarch64-linux-android}
features=${TERMERA_ANDROID_FEATURES:-shell}
sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}
if [[ -z $sdk || $(cargo apk version) != 'cargo-apk 0.10.0' ]]; then
    printf 'Set ANDROID_HOME or ANDROID_SDK_ROOT and install cargo-apk 0.10.0.\n' >&2
    exit 1
fi
tools="$sdk/build-tools/36.0.0"
platform="$sdk/platforms/android-35/android.jar"
target_dir=$(cargo metadata --locked --format-version 1 --no-deps |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
apk_dir="$target_dir/debug/apk"

cargo fetch --locked
CARGO_NET_OFFLINE=true cargo apk build -p termera-native --features "$features" \
    --target "$target" --target-dir "$target_dir" --lib

work_dir=$(mktemp -d)
trap 'rm -rf -- "$work_dir"' EXIT
mkdir "$work_dir/classes" "$work_dir/dex"
java_src=crates/termera-native/android/src/org/termera/app/TermeraActivity.java
javac --release 8 -classpath "$platform" -d "$work_dir/classes" "$java_src"
"$tools/d8" --min-api 26 --lib "$platform" --output "$work_dir/dex" \
    "$work_dir/classes/org/termera/app/TermeraActivity.class"

# Cargo APK 0.10.0 leaves the unsigned archive with the native libraries.
cp "$apk_dir/termera-native-base-unaligned.apk" "$work_dir/unsigned.apk"
(
    cd "$work_dir/dex"
    "$tools/aapt" add "$work_dir/unsigned.apk" classes.dex
)
"$tools/zipalign" -f -P 16 4 "$work_dir/unsigned.apk" "$work_dir/aligned.apk"

if [[ -n ${CARGO_APK_DEV_KEYSTORE:-} ]]; then
    debug_key=$CARGO_APK_DEV_KEYSTORE
    export TERMERA_ANDROID_SIGNING_PASSWORD=${CARGO_APK_DEV_KEYSTORE_PASSWORD:-android}
else
    android_user_dir=${ANDROID_USER_HOME:-"$HOME/.android"}
    if [[ -n ${ANDROID_SDK_HOME:-} ]]; then
        android_user_dir="$ANDROID_SDK_HOME/.android"
    fi
    debug_key="$android_user_dir/debug.keystore"
    export TERMERA_ANDROID_SIGNING_PASSWORD=android
fi
"$tools/apksigner" sign --ks "$debug_key" --ks-pass env:TERMERA_ANDROID_SIGNING_PASSWORD \
    --out "$work_dir/termera-native.apk" "$work_dir/aligned.apk"
"$tools/apksigner" verify "$work_dir/termera-native.apk"
mv -- "$work_dir/termera-native.apk" "$apk_dir/termera-native.apk"
printf 'Debug APK ready at %s\n' "$apk_dir/termera-native.apk"
