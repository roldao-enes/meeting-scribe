#!/usr/bin/env bash
# Reports which deliverables this machine can build, and the exact command to fix what is missing.
set -uo pipefail
cd "$(dirname "$0")/.."
ok() { printf '  \033[32mok\033[0m   %s\n' "$1"; }
no() { printf '  \033[31mmiss\033[0m %s  ->  %s\n' "$1" "$2"; }
have() { command -v "$1" >/dev/null 2>&1; }
target() { rustup target list --installed 2>/dev/null | grep -q "^$1$"; }

echo "Desktop ($(uname -s))"
have cargo && ok "cargo $(cargo --version | cut -d' ' -f2)" || no cargo "install Rust: https://rustup.rs"
have cargo-deny && ok cargo-deny || no cargo-deny "cargo install cargo-deny   (optional: licence check)"
case "$(uname -s)" in
  Darwin) have hdiutil && ok "dmg tooling" || no hdiutil "macOS only"
          target aarch64-apple-darwin && target x86_64-apple-darwin && ok "universal targets" \
            || no "universal macOS targets" "rustup target add aarch64-apple-darwin x86_64-apple-darwin   (optional)" ;;
  Linux)  have dpkg-deb && ok dpkg-deb || no dpkg-deb "Debian/Ubuntu only; or use ./dev linux"
          pkg-config --exists fontconfig 2>/dev/null && ok "build libraries" || no "build libraries" "./scripts/ci/linux-deps.sh" ;;
esac
have docker && ok docker || no docker "optional: ./dev linux builds the .deb from a Mac"

echo "Android"
[ -n "${ANDROID_NDK_ROOT:-}" ] && ok "ANDROID_NDK_ROOT" || no ANDROID_NDK_ROOT "install the NDK via Android Studio, then export it"
[ -d "${ANDROID_HOME:-$HOME/Library/Android/sdk}/platforms/android-36" ] && ok "SDK platform 36" || no "SDK platform 36" "sdkmanager 'platforms;android-36'"
target aarch64-linux-android && ok "rust target" || no "rust target" "rustup target add aarch64-linux-android"
have gradle && ok gradle || no gradle "install Gradle 9 (brew install gradle)"

exit 0
