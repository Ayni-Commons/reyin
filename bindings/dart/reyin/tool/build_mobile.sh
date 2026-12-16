#!/bin/sh
# Build the Reyin Dart glue for mobile and macOS targets and place the libraries in
# the plugin. No binary is committed; every target builds from source.
#
# Android: delegates to scripts/build-android-jnilibs.sh (an NDK, 27.x or 28.x, and the
#   Rust targets aarch64-linux-android and x86_64-linux-android).
# iOS: delegates to scripts/build-ios-xcframework.sh (Xcode, both Rust iOS targets).
# macOS: builds a framework for the installed Apple targets (arm64 and/or x86_64).
#
# Usage: tool/build_mobile.sh [all|android|ios|macos]
set -eu
mode="${1:-}"
if [ -z "$mode" ]; then mode=all; fi
cd "$(dirname "$0")/.."
cd ../../..

if [ "$mode" = all ] || [ "$mode" = android ]; then
  # ANDROID_NDK (older name) still works; the script reads ANDROID_NDK_HOME first.
  PROFILE=debug ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-${ANDROID_NDK:-}}" \
    ABIS="arm64-v8a x86_64" scripts/build-android-jnilibs.sh
fi

if [ "$mode" = all ] || [ "$mode" = ios ]; then
  PROFILE=debug scripts/build-ios-xcframework.sh
fi

if [ "$mode" = all ] || [ "$mode" = macos ]; then
  for target in aarch64-apple-darwin x86_64-apple-darwin; do
    if rustup target list --installed | grep -qx "$target"; then
      cargo build --locked -p reyin-dart-glue --target "$target"
    fi
  done
  framework_dir="bindings/dart/reyin/macos/reyin_dart.framework"
  # macOS frameworks are versioned bundles (Xcode rejects shallow ones).
  rm -rf "$framework_dir"
  mkdir -p "$framework_dir/Versions/A/Resources"
  arm="target/aarch64-apple-darwin/debug/libreyin_dart.dylib"
  intel="target/x86_64-apple-darwin/debug/libreyin_dart.dylib"
  if [ -f "$arm" ] && [ -f "$intel" ]; then
    lipo -create "$arm" "$intel" -output "$framework_dir/Versions/A/reyin_dart"
  elif [ -f "$arm" ]; then
    cp "$arm" "$framework_dir/Versions/A/reyin_dart"
  else
    echo "macOS glue dylib not found" >&2
    exit 1
  fi
  ln -s A "$framework_dir/Versions/Current"
  ln -s Versions/Current/reyin_dart "$framework_dir/reyin_dart"
  ln -s Versions/Current/Resources "$framework_dir/Resources"
  cat > "$framework_dir/Versions/A/Resources/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>reyin_dart</string>
<key>CFBundleIdentifier</key><string>dev.reyin.reyin-dart-macos</string>
<key>CFBundlePackageType</key><string>FMWK</string>
<key>CFBundleShortVersionString</key><string>0.1.0</string>
<key>MinimumOSVersion</key><string>12.0</string>
</dict></plist>
PLIST
  install_name_tool -id @rpath/reyin_dart.framework/Versions/A/reyin_dart "$framework_dir/Versions/A/reyin_dart"
  codesign --force --sign - "$framework_dir" 2>/dev/null || true
fi
