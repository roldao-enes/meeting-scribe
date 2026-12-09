#!/usr/bin/env bash
# Builds a debug (default) or release APK. Needs: rustup target add aarch64-linux-android,
# ANDROID_NDK_ROOT, the Android SDK platform 36 (ANDROID_HOME) and Gradle 9 on PATH.
#   ./scripts/android.sh            # dist/android/<bin>-<version>-debug.apk
#   ./scripts/android.sh release    # unsigned release APK: sign it as in docs/releasing.md
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib.sh
variant="${1:-debug}"
sdk="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
ndk="${ANDROID_NDK_ROOT:-}"
target=aarch64-linux-android
lib="lib$(echo "$APP_UI_CRATE" | tr - _).so"

[ -n "$ndk" ] || { echo "Set ANDROID_NDK_ROOT to an installed Android NDK." >&2; exit 1; }
[ -d "$sdk/platforms/android-36" ] || { echo "Android SDK platform 36 is required (ANDROID_HOME=$sdk)." >&2; exit 1; }
rustup target list --installed | grep -q "^$target$" || { echo "Run: rustup target add $target" >&2; exit 1; }
command -v gradle >/dev/null || { echo "Gradle 9 is required on PATH." >&2; exit 1; }
clang="$(find "$ndk/toolchains/llvm/prebuilt" -name "$target"26-clang -print -quit 2>/dev/null || true)"
[ -n "$clang" ] || { echo "NDK clang for $target not found under $ndk." >&2; exit 1; }

export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$clang" CC_aarch64_linux_android="$clang" ANDROID_HOME="$sdk"
profile=release; [ "$variant" = debug ] && profile=dev
cargo build --profile "$profile" --locked -p "$APP_UI_CRATE" --lib --target "$target"
built="target/$target/$([ "$profile" = dev ] && echo debug || echo release)/$lib"
mkdir -p android/app/src/main/jniLibs/arm64-v8a
cp "$built" android/app/src/main/jniLibs/arm64-v8a/

code="$(echo "$APP_VERSION" | awk -F. '{ print $1*10000 + $2*100 + $3 }')"
task=assembleDebug; [ "$variant" = release ] && task=assembleRelease
(cd android && gradle ":app:$task" -PappVersionName="$APP_VERSION" -PappVersionCode="$code")

mkdir -p dist/android
apk="$(find android/app/build/outputs/apk -name "*.apk" -path "*$variant*" | head -1)"
cp "$apk" "dist/android/$APP_BIN-$APP_VERSION-$variant.apk"
ls -l dist/android
