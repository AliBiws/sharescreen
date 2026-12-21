#!/usr/bin/env bash
# Builds a standalone Linux AppImage (libraries bundled) plus a plain
# tarball: dist/ShareScreen-<version>-linux-<arch>.AppImage / .tar.gz
#
# Build on the oldest distro you want to support (CI uses Ubuntu 24.04,
# the oldest with PipeWire >= 1.0): the result runs on that glibc and newer.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
ARCH=$(uname -m)            # x86_64 or aarch64
NAME="ShareScreen-${VERSION}-linux-${ARCH}"

cargo build --release --locked
BIN=target/release/sharescreen

rm -rf dist AppDir && mkdir -p dist
TOOLS=${TOOLS_DIR:-.tools}
mkdir -p "$TOOLS"
LD="$TOOLS/linuxdeploy-${ARCH}.AppImage"
if [ ! -x "$LD" ]; then
  curl -fsSL -o "$LD" \
    "https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-${ARCH}.AppImage"
  chmod +x "$LD"
fi

cp assets/icon-256.png "$TOOLS/sharescreen.png"
# No FUSE in containers/CI: run the tool by extracting it.
export APPIMAGE_EXTRACT_AND_RUN=1
export LDAI_OUTPUT="dist/${NAME}.AppImage"
export LINUXDEPLOY_OUTPUT_VERSION="$VERSION"
# PipeWire loads plugins from the system at runtime; a bundled copy would
# not match them, so use the system library (present on every modern desktop).
"$LD" --appdir AppDir \
  --executable "$BIN" \
  --desktop-file packaging/linux/sharescreen.desktop \
  --icon-file "$TOOLS/sharescreen.png" \
  --exclude-library 'libpipewire-0.3.so*' \
  --output appimage

# Plain tarball for people who prefer it (uses system libraries).
STAGE_ROOT=$(mktemp -d)
mkdir -p "$STAGE_ROOT/$NAME"
cp "$BIN" packaging/linux/sharescreen.desktop LICENSE README.md "$STAGE_ROOT/$NAME/"
cp assets/icon-256.png "$STAGE_ROOT/$NAME/sharescreen.png"
tar -C "$STAGE_ROOT" -czf "dist/${NAME}.tar.gz" "$NAME"
rm -rf "$STAGE_ROOT" AppDir

ls -lh dist
