#!/usr/bin/env bash
# Packages the app for Ubuntu/Debian: dist/linux-<cpu>/<bin>_<version>_<arch>.deb
# Needs the build packages (scripts/ci/linux-deps.sh). From a Mac, use package-linux-docker.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib.sh
[ "$(uname -s)" = Linux ] || { echo "Run this on Linux (or use scripts/package-linux-docker.sh)." >&2; exit 1; }
command -v dpkg-deb >/dev/null || { echo "dpkg-deb not found: this script is for Debian/Ubuntu." >&2; exit 1; }

./scripts/build-release.sh
case "$(uname -m)" in x86_64) platform=linux-x64 ;; *) platform=linux-arm64 ;; esac
arch="$(dpkg --print-architecture)"
out="dist/$platform"
deb="$out/${APP_BIN}_${APP_VERSION}_${arch}.deb"

root="$(mktemp -d)"; trap 'rm -rf "$root"' EXIT
install -D -m 0755 "$out/$APP_BIN" "$root/usr/bin/$APP_BIN"
sed -e "s|@NAME@|$APP_DISPLAY_NAME|g" -e "s|@BIN@|$APP_BIN|g" packaging/linux/app.desktop.in \
  | install -D -m 0644 /dev/stdin "$root/usr/share/applications/$APP_BIN.desktop"
install -D -m 0644 packaging/icon.svg "$root/usr/share/icons/hicolor/scalable/apps/$APP_BIN.svg"
mkdir -p "$root/usr/share/doc/$APP_BIN"
cat > "$root/usr/share/doc/$APP_BIN/copyright" <<COPYRIGHT
Copyright $APP_ORG.
License: GPL-3.0-or-later (full text: /usr/share/common-licenses/GPL-3)
COPYRIGHT

# Depends: what the executable links to (via ldd) plus libraries the window system loads at run
# time, which ldd cannot see (display servers, OpenGL, fonts).
linked="$(ldd "$out/$APP_BIN" | awk '/=> \//{print $3}' | while read -r lib; do
  dpkg-query -S "$(readlink -f "$lib")" 2>/dev/null | head -1 | cut -d: -f1
done | sort -u)"
glibc="$(ldd --version | head -1 | grep -oE '[0-9]+\.[0-9]+$')"
depends="$( { printf '%s\n' $linked libxkbcommon0 libxkbcommon-x11-0 libwayland-client0 libx11-6 libxcursor1 libxi6 libxrandr2 libgl1 fontconfig; } \
  | grep -v '^libc6$' | sort -u | paste -sd, - | sed 's/,/, /g')"

mkdir -p "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<CONTROL
Package: $APP_BIN
Version: $APP_VERSION
Section: utils
Priority: optional
Architecture: $arch
Installed-Size: $(du -sk "$root" | cut -f1)
Depends: libc6 (>= $glibc), $depends, fonts-dejavu-core | fonts-liberation | fonts-noto-core
Maintainer: $APP_ORG <noreply@invalid.example>
Description: $APP_DESCRIPTION
 $APP_DISPLAY_NAME, built with Slint.
CONTROL

dpkg-deb --root-owner-group --build "$root" "$deb" >/dev/null
echo "---- packaged: $deb"
dpkg-deb --info "$deb" | sed -n '/Package:/,/Depends:/p'
dpkg-deb --contents "$deb"
