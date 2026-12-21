#!/usr/bin/env bash
# Builds ShareScreen.app as a universal binary (Apple Silicon + Intel) and
# packages it as dist/ShareScreen-<version>-macos.dmg and .zip.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
APP=dist/ShareScreen.app
TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)

export MACOSX_DEPLOYMENT_TARGET=12.3   # ScreenCaptureKit needs 12.3+
for t in "${TARGETS[@]}"; do
  rustup target add "$t" >/dev/null
  cargo build --release --locked --target "$t"
done

rm -rf dist && mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create -output "$APP/Contents/MacOS/ShareScreen" \
  target/aarch64-apple-darwin/release/sharescreen \
  target/x86_64-apple-darwin/release/sharescreen
cp assets/icon.icns "$APP/Contents/Resources/icon.icns"
cp LICENSE "$APP/Contents/Resources/LICENSE.txt"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>ShareScreen</string>
  <key>CFBundleDisplayName</key><string>ShareScreen</string>
  <key>CFBundleIdentifier</key><string>app.sharescreen.ShareScreen</string>
  <key>CFBundleExecutable</key><string>ShareScreen</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>12.3</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSLocalNetworkUsageDescription</key>
  <string>ShareScreen finds and connects to shared screens on your local network.</string>
  <key>NSScreenCaptureUsageDescription</key>
  <string>ShareScreen needs to record your screen to share it with others on your network.</string>
</dict>
</plist>
PLIST

# Ad-hoc signature: required for Apple Silicon, and it gives the app a
# stable identity for the Screen Recording permission.
codesign --force --deep --sign - "$APP"
codesign --verify --strict "$APP"

NAME="ShareScreen-${VERSION}-macos-universal"
ditto -c -k --keepParent "$APP" "dist/${NAME}.zip"

STAGE=$(mktemp -d)
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname ShareScreen -srcfolder "$STAGE" -ov -format UDZO "dist/${NAME}.dmg" >/dev/null
rm -rf "$STAGE"

lipo -info "$APP/Contents/MacOS/ShareScreen"
ls -lh dist
