#!/usr/bin/env bash
# Build the desktop editor and wrap it in the macOS release app bundle (bundle identifier
# net.reyin.macos). The bundle is ad-hoc signed and NOT notarized: it is published as an
# unsigned build, and Gatekeeper blocks its first launch (see the README).
#
# Usage: scripts/bundle-macos-release.sh [--no-build]
# Prints the bundle path. Package it with:
#   ditto -c -k --keepParent target/release/Reyin.app Reyin-<version>-macos.zip
#   shasum -a 256 Reyin-<version>-macos.zip
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="$ROOT/target/release/Reyin.app"
BIN="$ROOT/target/release/reyin-editor-ui"
ICON="$ROOT/packaging/icons/macos/Reyin.icns"
IDENTIFIER="net.reyin.macos"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/crates/reyin-editor-ui/Cargo.toml" | head -1)"
FULL_VERSION="$VERSION"
# Apple's bundle version keys take numbers only: drop the pre-release part (0.1.0-alpha.1 -> 0.1.0).
VERSION="${VERSION%%-*}"

case "${1:-}" in
  "" | --no-build) ;;
  *) echo "usage: $0 [--no-build]" >&2; exit 2 ;;
esac

if [[ "${1:-}" != "--no-build" ]]; then
  cargo build --release --locked -p reyin-editor-ui --features desktop --manifest-path "$ROOT/Cargo.toml"
fi
[[ -x "$BIN" ]] || { echo "missing $BIN (build first)" >&2; exit 1; }
[[ -f "$ICON" ]] || { echo "missing $ICON" >&2; exit 1; }
command -v codesign >/dev/null || { echo "codesign is required" >&2; exit 1; }

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/Reyin"
cp "$ICON" "$APP/Contents/Resources/Reyin.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Reyin</string>
  <key>CFBundleDisplayName</key><string>Reyin</string>
  <key>CFBundleExecutable</key><string>Reyin</string>
  <key>CFBundleIconFile</key><string>Reyin</string>
  <key>CFBundleIdentifier</key><string>${IDENTIFIER}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleGetInfoString</key><string>Reyin ${FULL_VERSION} (unsigned build)</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSBluetoothAlwaysUsageDescription</key><string>Reyin looks for Bluetooth label printers when you ask it to.</string>
  <key>NSLocalNetworkUsageDescription</key><string>Reyin looks for label printers on your network when you ask it to.</string>
  <key>NSBonjourServices</key><array><string>_pdl-datastream._tcp</string><string>_printer._tcp</string></array>
</dict>
</plist>
PLIST

plutil -lint "$APP/Contents/Info.plist" >/dev/null
# The release gate: the identifier must be a real reverse-domain name, never a placeholder.
(cd "$ROOT" && cargo xtask release-check bundle "$APP/Contents/Info.plist") || {
  rm -rf "$APP"
  echo "refusing: the bundle identifier failed the release gate" >&2
  exit 1
}
# Ad-hoc signature only ("-"): no signing identity and no notarization.
codesign --force --sign - "$APP"
codesign --verify --strict "$APP"
codesign -dv "$APP" 2>&1 | grep -E '^(Identifier|Signature)='
echo "$APP"
