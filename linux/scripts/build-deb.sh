#!/usr/bin/env bash
# Builds the package for Ubuntu. Run it on the oldest Ubuntu that it shall work on (24.04), as a package
# from a newer one asks for newer libraries.
#
# usage: scripts/build-deb.sh [VERSION]        such as 1.1.0
# needs: sudo apt install build-essential pkg-config cmake libgtk-4-dev libadwaita-1-dev \
#          desktop-file-utils appstream
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION="${1:-0.0.0~dev}"
VERSION="${VERSION#v}"
ARCH="$(dpkg --print-architecture)"
OUT="target/deb"
ROOT="$OUT/opsdesk-drive_${VERSION}_${ARCH}"

DRIVE_VERSION="$VERSION" cargo build --release --locked -p opsdesk-drive -p opsdesk-drive-sync

rm -rf "$ROOT"
for program in opsdesk-drive opsdesk-drive-sync; do
  install -Dm755 "target/release/$program" "$ROOT/usr/bin/$program"
  strip --strip-unneeded "$ROOT/usr/bin/$program"
done
# Off until somebody turns it on in the app, which then starts it at each login.
install -Dm644 data/opsdesk-drive-sync.service -t "$ROOT/usr/lib/systemd/user"
install -Dm644 data/com.opsdesk.Drive.desktop -t "$ROOT/usr/share/applications"
install -Dm644 data/com.opsdesk.Drive.metainfo.xml -t "$ROOT/usr/share/metainfo"
(cd data/icons && find . -name '*.svg' -exec install -Dm644 {} "$OLDPWD/$ROOT/usr/share/icons/{}" \;)
install -Dm644 ../LICENSE "$ROOT/usr/share/doc/opsdesk-drive/copyright"
desktop-file-validate "$ROOT/usr/share/applications/com.opsdesk.Drive.desktop"
appstreamcli validate --no-net "$ROOT/usr/share/metainfo/com.opsdesk.Drive.metainfo.xml"

# Which libraries of the system it needs, and in which version. This wants a debian/control next to it.
mkdir -p "$OUT/shlibs/debian"
touch "$OUT/shlibs/debian/control"
NEEDS="$(cd "$OUT/shlibs" && dpkg-shlibdeps -O "$OLDPWD/$ROOT/usr/bin/opsdesk-drive" "$OLDPWD/$ROOT/usr/bin/opsdesk-drive-sync" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')"

# desktop-file-utils tells the system about the links of invitations, whenever an app comes or goes.
mkdir -p "$ROOT/DEBIAN"
cat >"$ROOT/DEBIAN/control" <<CONTROL
Package: opsdesk-drive
Version: $VERSION
Architecture: $ARCH
Maintainer: OpsDesk <108747930+mrzta@users.noreply.github.com>
Installed-Size: $(du -ks "$ROOT/usr" | cut -f1)
Depends: $NEEDS, ca-certificates, desktop-file-utils, librsvg2-common
Recommends: gnome-keyring | libsecret-1-0, xdg-desktop-portal
Section: net
Priority: optional
Homepage: https://github.com/mrzta/opsdesk-drive
Description: Your own encrypted cloud for files and photos
 The files and photos of your own OpsDesk Drive server on the desktop. All of it
 is encrypted on this computer before it is sent. You need the address of a
 server, and an account that its admin made for you.
CONTROL
dpkg-deb --build --root-owner-group "$ROOT" "$OUT" >/dev/null
echo "$ROOT.deb"
