#!/usr/bin/env bash
# Build the desktop editor and wrap it in the macOS release app bundle (bundle identifier
# net.reyin.macos). The bundle is ad-hoc signed and NOT notarized: it is published as an
# unsigned build, and Gatekeeper blocks its first launch (see the README).
#
# The binary is built with the home folder, the source checkout, the cargo home and the
# rustup home mapped to neutral names, and its linker debug records (which hold the path of
# every object file) are stripped before the ad-hoc signature, so the bundle carries no
# local path. `strip -S` is used instead of `[profile.release] strip = "debuginfo"` because
# it works on any binary (also with --no-build), does not change the profile of other
# builds, and leaves the result checkable here: the script refuses to finish while the
# binary still holds a local path.
#
# Usage: scripts/bundle-macos-release.sh [--no-build] [--zip <file.zip>]
# Prints the zip path (with --zip) and the bundle path. Package it with (no hidden `._` AppleDouble
# files, no extended attributes):
#   scripts/bundle-macos-release.sh --zip Reyin-<version>-macos.zip
# or by hand:
#   COPYFILE_DISABLE=1 ditto -c -k --norsrc --noextattr --noacl --keepParent target/release/Reyin.app Reyin-<version>-macos.zip
#   shasum -a 256 Reyin-<version>-macos.zip
# Then scan the folder that holds the zip: python3 -I release/export.py scan-assets --dir <folder> --reports <reports>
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

NO_BUILD=0
ZIP=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-build) NO_BUILD=1; shift ;;
    --zip) [[ $# -ge 2 ]] || { echo "usage: $0 [--no-build] [--zip <file.zip>]" >&2; exit 2; }; ZIP="$2"; shift 2 ;;
    *) echo "usage: $0 [--no-build] [--zip <file.zip>]" >&2; exit 2 ;;
  esac
done

if [[ "$NO_BUILD" -eq 0 ]]; then
  # shellcheck source=release-remap.sh
  source "$ROOT/scripts/release-remap.sh"
  release_remap_flags "$ROOT"
  cargo build --release --locked -p reyin-editor-ui --features desktop --manifest-path "$ROOT/Cargo.toml"
fi
[[ -x "$BIN" ]] || { echo "missing $BIN (build first)" >&2; exit 1; }
[[ -f "$ICON" ]] || { echo "missing $ICON" >&2; exit 1; }
command -v codesign >/dev/null || { echo "codesign is required" >&2; exit 1; }

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/Reyin"
# Drop the linker's debug records: they name every object file by its build path. The strip
# invalidates the signature, which is made again below.
command -v strip >/dev/null || { echo "strip is required" >&2; exit 1; }
strip -S "$APP/Contents/MacOS/Reyin"
cp "$ICON" "$APP/Contents/Resources/Reyin.icns"
# The licences and the third-party notices travel with the binary, as in the Linux archives.
for notice in LICENSE-MIT LICENSE-APACHE THIRD_PARTY_NOTICES; do
  [[ -f "$ROOT/$notice" ]] || { echo "missing $ROOT/$notice" >&2; exit 1; }
  cp "$ROOT/$notice" "$APP/Contents/Resources/$notice"
done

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
# The build folder, the home folder and the tool folders must not be in the shipped binary. (The copied
# notices are text files from the repository; `export.py scan-assets` reads them in the zip.)
for forbidden in "$ROOT" "$(cd "$ROOT" && pwd -P)" "${HOME:-}" "${CARGO_HOME:-${HOME:-}/.cargo}" \
    "${RUSTUP_HOME:-${HOME:-}/.rustup}" "${TMPDIR:-}" "${CARGO_TARGET_DIR:-}"; do
  forbidden="${forbidden%/}"
  [[ -n "$forbidden" ]] || continue
  if LC_ALL=C grep -aqF -- "$forbidden" "$APP/Contents/MacOS/Reyin"; then
    rm -rf "$APP"
    echo "refusing: the binary still holds the local path $forbidden" >&2
    exit 1
  fi
done
codesign -dv "$APP" 2>&1 | grep -E '^(Identifier|Signature)='
if [[ -n "$ZIP" ]]; then
  # No `._*` AppleDouble members, no `.DS_Store`, no extended attributes or ACLs in the archive.
  find "$APP" \( -name '._*' -o -name '.DS_Store' \) -delete
  rm -f "$ZIP"
  COPYFILE_DISABLE=1 ditto -c -k --norsrc --noextattr --noacl --keepParent "$APP" "$ZIP"
  LISTING="$(unzip -Z1 "$ZIP")" || { rm -f "$ZIP"; echo "refusing: cannot list $ZIP" >&2; exit 1; }
  if printf '%s\n' "$LISTING" | grep -Eq '(^|/)(\._[^/]*|\.DS_Store|__MACOSX)(/|$)'; then
    rm -f "$ZIP"
    echo "refusing: the archive holds AppleDouble or desktop metadata entries" >&2
    exit 1
  fi
  echo "$ZIP"
fi
echo "$APP"
