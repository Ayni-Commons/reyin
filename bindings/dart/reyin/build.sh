#!/bin/sh
# Build the Reyin Dart glue cdylib for the host platform and place it next to the
# Dart package so dart run/flutter test can load it (or set REYIN_DART_LIB_PATH).
set -eu
cd "$(dirname "$0")"
cd ../../..
cargo build --locked -p reyin-dart-glue
# CARGO_TARGET_DIR, when set, is where cargo wrote the library.
OUT="${CARGO_TARGET_DIR:-target}/debug"
rm -f bindings/dart/reyin/libreyin_dart.dylib \
      bindings/dart/reyin/libreyin_dart.so \
      bindings/dart/reyin/reyin_dart.dll
if [ -f "$OUT/libreyin_dart.dylib" ]; then
  cp "$OUT/libreyin_dart.dylib" bindings/dart/reyin/libreyin_dart.dylib
elif [ -f "$OUT/libreyin_dart.so" ]; then
  cp "$OUT/libreyin_dart.so" bindings/dart/reyin/libreyin_dart.so
elif [ -f "$OUT/reyin_dart.dll" ]; then
  cp "$OUT/reyin_dart.dll" bindings/dart/reyin/reyin_dart.dll
else
  echo "reyin-dart-glue cdylib not found" >&2
  exit 1
fi
