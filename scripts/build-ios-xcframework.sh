#!/bin/sh
# Build the Reyin Dart glue (crate reyin-dart-glue, the library the Flutter plugin
# loads) for iOS devices and the Apple-silicon simulator, and pack both slices as
# bindings/dart/reyin/ios/reyin_dart.xcframework. The plugin's podspec vendors it.
# No binary is committed (the path is git-ignored); it builds from source.
#
# Needs Xcode and a cargo whose toolchain has the targets aarch64-apple-ios and
# aarch64-apple-ios-sim (set CARGO to pick one; the target check below is then skipped).
# PROFILE=debug|release (default release). Release slices are stripped of local symbols.
#
# Usage: scripts/build-ios-xcframework.sh
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
cargo=${CARGO:-cargo}
# Release debug info is off unless the caller says otherwise (it is most of the size).
export CARGO_PROFILE_RELEASE_DEBUG="${CARGO_PROFILE_RELEASE_DEBUG:-0}"
profile=${PROFILE:-release}
case "$profile" in
  release) flag=--release ;;
  debug) flag= ;;
  *) echo "PROFILE must be debug or release" >&2; exit 1 ;;
esac
# xcodebuild fails when xcode-select points at the Command Line Tools or Xcode is missing.
if ! xcodebuild -version >/dev/null 2>&1; then
  echo "full Xcode is required: install it, or set DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer" >&2
  exit 1
fi
export IPHONEOS_DEPLOYMENT_TARGET=15.0
out=bindings/dart/reyin/ios/reyin_dart.xcframework
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

args=
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
  if [ -z "${CARGO:-}" ] && ! rustup target list --installed | grep -qx "$target"; then
    echo "missing Rust target $target: run 'rustup target add $target'" >&2
    exit 1
  fi
  # shellcheck disable=SC2086
  "$cargo" build --locked -p reyin-dart-glue --target "$target" $flag
  fw="$work/$target/reyin_dart.framework"
  mkdir -p "$fw"
  cp "${CARGO_TARGET_DIR:-target}/$target/$profile/libreyin_dart.dylib" "$fw/reyin_dart"
  install_name_tool -id @rpath/reyin_dart.framework/reyin_dart "$fw/reyin_dart"
  cat > "$fw/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleExecutable</key><string>reyin_dart</string>
<key>CFBundleIdentifier</key><string>dev.reyin.reyin-dart</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>CFBundleName</key><string>reyin_dart</string>
<key>CFBundlePackageType</key><string>FMWK</string>
<key>CFBundleShortVersionString</key><string>0.1.0</string>
<key>CFBundleVersion</key><string>1</string>
<key>MinimumOSVersion</key><string>15.0</string>
</dict></plist>
PLIST
  # -x drops local symbols only; the exported C ABI stays (the glue relies on catch_unwind,
  # so panic=abort is not an option).
  strip -x "$fw/reyin_dart"
  codesign --force --sign - "$fw"
  args="$args -framework $fw"
done

rm -rf "$out"
# shellcheck disable=SC2086
xcodebuild -create-xcframework $args -output "$out"
echo "wrote $out"
