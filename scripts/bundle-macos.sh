#!/bin/sh
# Build a release "Disk Sweeper.app" so the app opens from Finder/Dock without a
# Terminal window. Output: target/release/bundle/Disk Sweeper.app
# Usage: scripts/bundle-macos.sh [--install]   (--install copies it to ~/Applications)
set -eu

cd "$(dirname "$0")/.."
cargo build --release

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
APP="target/release/bundle/Disk Sweeper.app"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/disk-sweeper "$APP/Contents/MacOS/disk-sweeper"
cp assets/icon.icns "$APP/Contents/Resources/AppIcon.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Disk Sweeper</string>
  <key>CFBundleDisplayName</key><string>Disk Sweeper</string>
  <key>CFBundleIdentifier</key><string>com.ximhear.disk-sweeper</string>
  <key>CFBundleExecutable</key><string>disk-sweeper</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST

# Ad-hoc signature so Gatekeeper/TCC treat it as one stable app.
codesign --force --sign - "$APP" >/dev/null 2>&1 || true

echo "Built: $APP"

if [ "${1:-}" = "--install" ]; then
  mkdir -p "$HOME/Applications"
  rm -rf "$HOME/Applications/Disk Sweeper.app"
  cp -R "$APP" "$HOME/Applications/"
  echo "Installed: $HOME/Applications/Disk Sweeper.app"
fi
