#!/usr/bin/env bash
# Build the desktop editor and wrap it in a local macOS app bundle so the Dock and
# Cmd+Tab show the Reyin icon and name (a plain `cargo run` shows the binary name
# and a generic icon, because macOS takes the icon from the bundle, not the window).
#
# This is a LOCAL development bundle only: ad-hoc signed, not notarised, with the
# dev-only bundle identifier local.reyin.editor.dev so it never collides with the
# release bundle (net.reyin.macos, made by scripts/bundle-macos-release.sh). Usage: scripts/bundle-macos-dev.sh [--no-build]   then: open <printed path>
# A plain `cargo run` still shows the binary name ("exec") in the Dock; only the bundle
# shows the Reyin icon. If the old icon sticks, it is the Dock cache: relaunch the Dock.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="$ROOT/target/release/Reyin.app"
BIN="$ROOT/target/release/reyin-editor-ui"
ICON="$ROOT/packaging/icons/macos/Reyin.icns"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/crates/reyin-editor-ui/Cargo.toml" | head -1)"

# Apple's bundle version keys take numbers only: drop the pre-release part (0.1.0-alpha.1 -> 0.1.0).
VERSION="${VERSION%%-*}"

case "${1:-}" in
  "" | --no-build) ;;
  *) echo "usage: $0 [--no-build]" >&2; exit 2 ;;
esac

if [[ "${1:-}" != "--no-build" ]]; then
  cargo build --release -p reyin-editor-ui --features desktop --manifest-path "$ROOT/Cargo.toml"
fi
[[ -x "$BIN" ]] || { echo "missing $BIN (build first)" >&2; exit 1; }
[[ -f "$ICON" ]] || { echo "missing $ICON" >&2; exit 1; }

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
  <key>CFBundleIdentifier</key><string>local.reyin.editor.dev</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION:-0.1.0}</string>
  <key>CFBundleVersion</key><string>${VERSION:-0.1.0}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSBluetoothAlwaysUsageDescription</key><string>Reyin looks for Bluetooth label printers when you ask it to.</string>
  <key>NSLocalNetworkUsageDescription</key><string>Reyin looks for label printers on your network when you ask it to.</string>
  <key>NSBonjourServices</key><array><string>_pdl-datastream._tcp</string><string>_printer._tcp</string></array>
</dict>
</plist>
PLIST

plutil -lint "$APP/Contents/Info.plist" >/dev/null
# This script only makes a local development bundle. Asked to make a release or
# signed one, it refuses (the gate fails closed on the dev identifier): use
# scripts/bundle-macos-release.sh.
if [[ -n "${REYIN_RELEASE:-}" || -n "${REYIN_SIGN_IDENTITY:-}" ]]; then
  (cd "$ROOT" && cargo xtask release-check all "$APP") || {
    rm -rf "$APP"
    echo "refusing: this is the dev bundle; use scripts/bundle-macos-release.sh" >&2
    exit 1
  }
fi
if command -v codesign >/dev/null; then
  codesign --force --sign - "$APP" || echo "note: ad-hoc signing failed; the app may still run" >&2
fi
echo "$APP"
