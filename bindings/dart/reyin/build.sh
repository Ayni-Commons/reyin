#!/bin/sh
# Build the Reyin Dart glue cdylib for the host platform and place it next to the
# Dart package so dart run/flutter test can load it (or set REYIN_DART_LIB_PATH).
set -eu
cd "$(dirname "$0")"
cd ../../..
cargo build --locked -p reyin-dart-glue
rm -f bindings/dart/reyin/libreyin_dart.dylib \
      bindings/dart/reyin/libreyin_dart.so \
      bindings/dart/reyin/reyin_dart.dll
if [ -f target/debug/libreyin_dart.dylib ]; then
  cp target/debug/libreyin_dart.dylib bindings/dart/reyin/libreyin_dart.dylib
elif [ -f target/debug/libreyin_dart.so ]; then
  cp target/debug/libreyin_dart.so bindings/dart/reyin/libreyin_dart.so
elif [ -f target/debug/reyin_dart.dll ]; then
  cp target/debug/reyin_dart.dll bindings/dart/reyin/reyin_dart.dll
else
  echo "reyin-dart-glue cdylib not found" >&2
  exit 1
fi
