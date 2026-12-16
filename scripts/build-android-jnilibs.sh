#!/bin/sh
# Build the Reyin Dart glue (crate reyin-dart-glue, the library the Flutter plugin
# loads) with the Android NDK and place it in the plugin as
# bindings/dart/reyin/android/src/main/jniLibs/<abi>/libreyin_dart.so, where the
# Android Gradle plugin packs it into the app. No binary is committed (the path is
# git-ignored); it builds from source.
#
# Needs an Android NDK (ANDROID_NDK_HOME or ANDROID_NDK; r28 is the version the
# Flutter Gradle plugin pins, r27 also works) and a cargo whose toolchain has the
# Rust targets for the ABIs (set CARGO to pick one; the target check is then skipped).
# ABIS defaults to "arm64-v8a" (phones and Apple-silicon emulators); add "x86_64"
# for Intel emulators: ABIS="arm64-v8a x86_64". PROFILE=debug|release (default
# release); both profiles are stripped, as on iOS.
# 16 KB pages: NDK r28 aligns libraries for them by default; for r27 the script passes
# -Wl,-z,max-page-size=16384 to the linker (harmless on r28).
#
# Usage: scripts/build-android-jnilibs.sh
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
cargo=${CARGO:-cargo}
ndk=${ANDROID_NDK_HOME:-${ANDROID_NDK:-}}
if [ -z "$ndk" ] || [ ! -d "$ndk" ]; then
  echo "set ANDROID_NDK_HOME to an Android NDK directory" >&2
  exit 1
fi
case "$(uname -s)" in
  Darwin) hostdir=darwin-x86_64 ;;
  Linux) hostdir=linux-x86_64 ;;
  *) echo "unsupported build host" >&2; exit 1 ;;
esac
bin="$ndk/toolchains/llvm/prebuilt/$hostdir/bin"
# Release debug info is off unless the caller says otherwise (it is most of the size).
export CARGO_PROFILE_RELEASE_DEBUG="${CARGO_PROFILE_RELEASE_DEBUG:-0}"
profile=${PROFILE:-release}
case "$profile" in
  release) flag=--release ;;
  debug) flag= ;;
  *) echo "PROFILE must be debug or release" >&2; exit 1 ;;
esac
api=21
libs=bindings/dart/reyin/android/src/main/jniLibs

for abi in ${ABIS:-arm64-v8a}; do
  case "$abi" in
    arm64-v8a) target=aarch64-linux-android ;;
    x86_64) target=x86_64-linux-android ;;
    *) echo "unsupported ABI $abi (use arm64-v8a or x86_64)" >&2; exit 1 ;;
  esac
  if [ -z "${CARGO:-}" ] && ! rustup target list --installed | grep -qx "$target"; then
    echo "missing Rust target $target: run 'rustup target add $target'" >&2
    exit 1
  fi
  cc="$bin/$target$api-clang"
  ccenv=$(echo "$target" | tr '-' '_')
  up=$(echo "$target" | tr '[:lower:]' '[:upper:]' | tr '-' '_')
  # shellcheck disable=SC2086
  env "CC_$ccenv=$cc" "CXX_$ccenv=$cc++" "AR_$ccenv=$bin/llvm-ar" \
    "CARGO_TARGET_${up}_LINKER=$cc" \
    "CARGO_TARGET_${up}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384" \
    "$cargo" build --locked -p reyin-dart-glue --target "$target" $flag
  mkdir -p "$libs/$abi"
  cp "${CARGO_TARGET_DIR:-target}/$target/$profile/libreyin_dart.so" "$libs/$abi/libreyin_dart.so"
  # Both profiles are stripped, as on iOS (the exported C ABI stays).
  "$bin/llvm-strip" --strip-unneeded "$libs/$abi/libreyin_dart.so"
  echo "wrote $libs/$abi/libreyin_dart.so"
done
