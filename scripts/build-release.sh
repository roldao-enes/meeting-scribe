#!/usr/bin/env bash
# Builds the desktop app for the OS you are on and leaves ONE executable in dist/<platform>/.
# CI runs exactly this, so what you build locally is what gets published.
#
#   ./scripts/build-release.sh              # native build, e.g. dist/macos/<bin>
#   UNIVERSAL=1 ./scripts/build-release.sh  # macOS only: arm64 + x86_64 in one file (needs both
#                                           # rust targets: rustup target add aarch64-apple-darwin x86_64-apple-darwin)
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib.sh

case "$(uname -s)" in
  Darwin) platform=macos; exe="$APP_BIN" ;;
  Linux)
    case "$(uname -m)" in
      x86_64) platform=linux-x64 ;;
      aarch64 | arm64) platform=linux-arm64 ;;
      *) echo "Unsupported CPU: $(uname -m)" >&2; exit 1 ;;
    esac
    exe="$APP_BIN" ;;
  MINGW* | MSYS* | CYGWIN*) platform=windows-x64; exe="$APP_BIN.exe" ;;
  *) echo "Unsupported OS: $(uname -s)" >&2; exit 1 ;;
esac

out="dist/$platform"
rm -rf "$out"
mkdir -p "$out"
target_dir="${CARGO_TARGET_DIR:-target}"

if [ "$platform" = macos ] && [ "${UNIVERSAL:-0}" = 1 ]; then
  for target in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --release --locked -p "$APP_UI_CRATE" --bin "$APP_BIN" --target "$target"
  done
  lipo -create -output "$out/$exe" \
    "$target_dir/aarch64-apple-darwin/release/$APP_BIN" \
    "$target_dir/x86_64-apple-darwin/release/$APP_BIN"
else
  cargo build --release --locked -p "$APP_UI_CRATE" --bin "$APP_BIN"
  cp "$target_dir/release/$exe" "$out/$exe"
fi
chmod +x "$out/$exe"

# The executable must start and write its data with no window.
data="$(mktemp -d)"
trap 'rm -rf "$data"' EXIT
"$out/$exe" --self-check "$data"
test -f "$data/state.json" || { echo "Self-check left no data file: the executable did not run." >&2; exit 1; }
[ "$("$out/$exe" --version)" = "$APP_VERSION" ] || { echo "--version does not match Cargo.toml." >&2; exit 1; }

echo "---- $out/$exe"
ls -l "$out/$exe"
case "$platform" in
  macos) file "$out/$exe"; otool -L "$out/$exe" | tail -n +2 ;;
  linux-*)
    ldd "$out/$exe"
    if ldd "$out/$exe" | grep -q "not found"; then echo "Missing shared libraries." >&2; exit 1; fi ;;
esac
if command -v shasum >/dev/null; then shasum -a 256 "$out/$exe"; else sha256sum "$out/$exe"; fi
