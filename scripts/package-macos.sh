#!/usr/bin/env bash
# Packages the app for macOS (run on a Mac). Produces in dist/macos/:
#   <Display Name>.app, <bin>-<version>-macos.zip and <bin>-<version>-macos.dmg
# UNIVERSAL=1 makes it run on Apple silicon and Intel (see build-release.sh).
# Signing is ad hoc (no Apple developer account). See docs/releasing.md for notarisation.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib.sh
[ "$(uname -s)" = Darwin ] || { echo "This script packages for macOS and must run on a Mac." >&2; exit 1; }

./scripts/build-release.sh
out=dist/macos
app="$out/$APP_DISPLAY_NAME.app"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$out/$APP_BIN" "$app/Contents/MacOS/$APP_BIN"
cp packaging/macos/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
cp LICENSE "$app/Contents/Resources/LICENSE.txt"
sed -e "s|@VERSION@|$APP_VERSION|g" -e "s|@NAME@|$APP_DISPLAY_NAME|g" \
    -e "s|@BUNDLE_ID@|$APP_BUNDLE_ID|g" -e "s|@BIN@|$APP_BIN|g" \
    packaging/macos/Info.plist.in > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

# Ad-hoc signature: Apple silicon refuses unsigned code.
codesign --force --deep --sign "${MACOS_SIGN_IDENTITY:--}" "$app"
codesign --verify --deep --strict "$app"

data="$(mktemp -d)"; trap 'rm -rf "$data"' EXIT
"$app/Contents/MacOS/$APP_BIN" --self-check "$data"

zip="$out/$APP_BIN-$APP_VERSION-macos.zip"
dmg="$out/$APP_BIN-$APP_VERSION-macos.dmg"
rm -f "$zip" "$dmg"
ditto -c -k --keepParent "$app" "$zip"
stage="$(mktemp -d)"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
hdiutil create -quiet -volname "$APP_DISPLAY_NAME" -srcfolder "$stage" -format UDZO "$dmg"
rm -rf "$stage"

echo "---- packaged:"
ls -ld "$app" "$zip" "$dmg"
