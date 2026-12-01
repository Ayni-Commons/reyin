#!/bin/sh
# Build the Reyin Dart glue for mobile and macOS targets and place the libraries in
# the plugin. No binary is committed; every target builds from source.
#
# Android: requires ANDROID_NDK (27.x tested) with the cargo targets installed:
#   arm64-v8a (aarch64-linux-android), x86_64 (x86_64-linux-android).
# iOS: requires Xcode (DEVELOPER_DIR) and an installed Rust iOS target; the
#   simulator slice is built last so local verification uses it.
# macOS: builds a framework for the installed Apple targets (arm64 and/or x86_64).
#
# Usage: tool/build_mobile.sh [all|android|ios|macos]
set -eu
mode="$1"
if [ -z "$mode" ]; then mode=all; fi
cd "$(dirname "$0")/.."
cd ../../..

if [ "$mode" = all ] || [ "$mode" = android ]; then
  if [ -z "${ANDROID_NDK:-}" ]; then
    echo "set ANDROID_NDK to an Android NDK (27.x tested)" >&2
    exit 1
  fi
  host=$(uname -s)
  if [ "$host" = Darwin ]; then hostdir=darwin-x86_64; else hostdir=linux-x86_64; fi
  BIN="$ANDROID_NDK/toolchains/llvm/prebuilt/$hostdir/bin"
  for pair in arm64-v8a:aarch64-linux-android x86_64:x86_64-linux-android; do
    dir=$(echo "$pair" | cut -d: -f1)
    target=$(echo "$pair" | cut -d: -f2)
    cc="$BIN/$(echo "$target" | sed 's/-linux-android/-linux-android21-clang/')"
    ccenv=$(echo "$target" | tr '-' '_')
    up=$(echo "$target" | tr 'a-z' 'A-Z' | tr '-' '_')
    env "CC_$ccenv=$cc" "CXX_$ccenv=$cc++" "AR_$ccenv=$BIN/llvm-ar" "CARGO_TARGET_$up""_LINKER=$cc" cargo build --locked -p reyin-dart-glue --target "$target"
    mkdir -p "bindings/dart/reyin/android/src/main/jniLibs/$dir"
    cp "target/$target/debug/libreyin_dart.so" "bindings/dart/reyin/android/src/main/jniLibs/$dir/libreyin_dart.so"
  done
fi

if [ "$mode" = all ] || [ "$mode" = ios ]; then
  if [ -z "${DEVELOPER_DIR:-}" ]; then
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
    export DEVELOPER_DIR
  fi
  if [ ! -d "$DEVELOPER_DIR" ]; then
    echo "Xcode is required for iOS builds (set DEVELOPER_DIR)" >&2
    exit 1
  fi
  built=0
  for target in aarch64-apple-ios aarch64-apple-ios-sim; do
    if ! rustup target list --installed | grep -qx "$target"; then
      echo "skipping missing rust target $target" >&2
      continue
    fi
    IPHONEOS_DEPLOYMENT_TARGET=15.0 cargo build --locked -p reyin-dart-glue --target "$target"
    framework_dir="bindings/dart/reyin/ios/reyin_dart.framework"
    mkdir -p "$framework_dir"
    cp "target/$target/debug/libreyin_dart.dylib" "$framework_dir/reyin_dart"
    install_name_tool -id @rpath/reyin_dart.framework/reyin_dart "$framework_dir/reyin_dart"
    cat > "$framework_dir/Info.plist" <<'PLIST'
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
    codesign --force --sign - "$framework_dir" 2>/dev/null || true
    built=1
  done
  if [ "$built" = 0 ]; then
    echo "no iOS Rust target is installed" >&2
    exit 1
  fi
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
