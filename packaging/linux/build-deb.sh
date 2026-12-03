#!/usr/bin/env bash
# Build the Linux .deb (Linux Mint 22.x / Ubuntu 24.04 and later, amd64).
#
#   packaging/linux/build-deb.sh            # builds the release binary, then the package
#   packaging/linux/build-deb.sh --no-build # packages target/release/poni as it is
#
# Needs: Rust (1.88+), pkg-config, libgtk-3-dev, libdbus-1-dev, dpkg-dev.
set -euo pipefail
cd "$(dirname "$0")/../.."
ROOT=$(pwd)

if [ "${1:-}" != "--no-build" ]; then
  cargo build --release -p poni
fi
BIN="$ROOT/target/release/poni"
[ -x "$BIN" ] || { echo "no binary at $BIN"; exit 1; }

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
ARCH=$(dpkg --print-architecture)
NAME=oyenza-studio
# Set MAINTAINER="Your Name <you@example.com>" when you build.
PKG="${NAME}_${VERSION}_${ARCH}"
OUT="$ROOT/target/deb"
TREE="$OUT/$PKG"

rm -rf "$TREE" && mkdir -p "$TREE/DEBIAN" "$TREE/usr/bin" "$TREE/usr/share/applications" \
  "$TREE/usr/share/doc/$NAME" "$TREE/usr/share/man/man1"

install -m755 "$BIN" "$TREE/usr/bin/$NAME"
install -m644 packaging/linux/oyenza-studio.desktop "$TREE/usr/share/applications/$NAME.desktop"
for d in packaging/linux/icons/*; do
  size=$(basename "$d")
  install -Dm644 "$d/oyenza-studio.png" "$TREE/usr/share/icons/hicolor/$size/apps/$NAME.png"
done
install -m644 LICENSE "$TREE/usr/share/doc/$NAME/copyright"
install -m644 packaging/linux/README.md "$TREE/usr/share/doc/$NAME/README.md"
[ -f crates/poni/res/fonts/OFL.txt ] && install -m644 crates/poni/res/fonts/OFL.txt "$TREE/usr/share/doc/$NAME/OFL-Outfit.txt"

cat > "$TREE/usr/share/man/man1/$NAME.1" <<'MAN'
.TH OYENZA-STUDIO 1 "" "Oyenza Studio" "User Commands"
.SH NAME
oyenza-studio \- a living notch (Dynamic Island) for the top of the screen
.SH SYNOPSIS
.B oyenza-studio
[\fB\-\-version\fR]
.SH DESCRIPTION
Runs in the background and sits at the top centre of the primary screen.
Hover it to open. Right-click it, or use its tray icon, for the menu
(Start at login, Settings, Quit). Settings and data live in
~/.local/share/oyenza-studio, the log in ~/.local/state/oyenza-studio.
MAN
gzip -9n "$TREE/usr/share/man/man1/$NAME.1"

SIZE=$(du -sk "$TREE/usr" | cut -f1)
cat > "$TREE/DEBIAN/control" <<CTL
Package: $NAME
Version: $VERSION
Section: utils
Priority: optional
Architecture: $ARCH
Installed-Size: $SIZE
Depends: libc6 (>= 2.39), libgtk-3-0t64 | libgtk-3-0, libcairo2, libpango-1.0-0, libpangocairo-1.0-0, libgdk-pixbuf-2.0-0, libdbus-1-3, curl, ca-certificates
Recommends: pulseaudio-utils, gstreamer1.0-tools | mpv | ffmpeg, libcanberra-gtk3-module
Suggests: playerctl
Maintainer: ${MAINTAINER:-Oyenza Studio Linux port <noreply@example.com>}
Homepage: https://github.com/lucacadalora/oyenza-studio
Description: Dynamic Island for Linux Mint Cinnamon and other X11 desktops
 Oyenza Studio is a living notch at the top of your screen. Hover it to open:
 now playing from any MPRIS player (Spotify, browsers, VLC, Rhythmbox) with
 synced lyrics and album art, a timer, a Shelf for files you drag in, prayer
 times with the adzan, volume and battery notices, system stats, tasks and
 more. Written in Rust with GTK and cairo; it idles at zero CPU.
CTL

cat > "$TREE/DEBIAN/postinst" <<'PI'
#!/bin/sh
set -e
if [ "$1" = "configure" ]; then
  command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor 2>/dev/null || true
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q /usr/share/applications 2>/dev/null || true
fi
exit 0
PI
cat > "$TREE/DEBIAN/prerm" <<'PR'
#!/bin/sh
set -e
# Stop a running copy before its file goes.
if [ "$1" = "remove" ] || [ "$1" = "upgrade" ]; then
  pkill -x oyenza-studio 2>/dev/null || true
fi
exit 0
PR
cat > "$TREE/DEBIAN/postrm" <<'PO'
#!/bin/sh
set -e
if [ "$1" = "remove" ] || [ "$1" = "purge" ]; then
  command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor 2>/dev/null || true
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q /usr/share/applications 2>/dev/null || true
fi
exit 0
PO
chmod 755 "$TREE/DEBIAN/postinst" "$TREE/DEBIAN/prerm" "$TREE/DEBIAN/postrm"
find "$TREE" -type d -exec chmod 755 {} +

dpkg-deb --build --root-owner-group "$TREE" "$OUT/$PKG.deb" >/dev/null
echo "Built $OUT/$PKG.deb"
echo "Install:  sudo apt install $OUT/$PKG.deb"
