#!/usr/bin/env bash
# Build the reyin-ffi C library and run the C ABI smoke harness end to end.
#
# The harness (crates/reyin-ffi/tests/c/smoke.c) exercises the public C ABI
# against the simulator: create a manager, discover a printer, read
# capabilities, submit a PNG job with copies, wait for completion and reject
# stale handles. This is the foreign-call path that pure Rust tests do not
# cover (QA-07). Set REYIN_ASAN=1 to build both sides with AddressSanitizer
# (needs the nightly toolchain) for the sanitizer variant.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

CC="${CC:-cc}"
FIXTURE="${1:-tests/fixtures/inputs/grey16_400x300.png}"
# Honour CARGO_TARGET_DIR so the build and the C link step agree on the output folder.
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
DATA_DIR="$(mktemp -d)"
trap 'rm -rf "$DATA_DIR"' EXIT

if [[ "${REYIN_ASAN:-0}" == "1" ]]; then
    # `-Zsanitizer` is nightly-only; rust-toolchain.toml pins stable, so select the
    # nightly rustc explicitly (the Homebrew cargo is not a rustup proxy and
    # `rustup run` is overridden by the directory pin). Full ASan still needs a
    # per-crate sanitizer flag because proc-macro crates reject RUSTFLAGS sanitizers.
    RUSTC="$(rustup which rustc --toolchain nightly)" RUSTFLAGS="-Zsanitizer=address" cargo build -p reyin-ffi --features sim
    SAN="-fsanitize=address"
else
    cargo build -p reyin-ffi --features sim
    SAN=""
fi

# shellcheck disable=SC2086
$CC -Wall -Wextra -Werror $SAN \
    -Icrates/reyin-ffi/include \
    -o "$TARGET/c-smoke" \
    crates/reyin-ffi/tests/c/smoke.c \
    -L"$TARGET/debug" -lreyin_ffi \
    -Wl,-rpath,"$TARGET/debug"

# The rpath covers Linux; macOS SIP can strip DYLD_* for some launchers, so set
# both search paths for the run as well.
LIB_DIR="$TARGET/debug"
LD_LIBRARY_PATH="$LIB_DIR${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
DYLD_LIBRARY_PATH="$LIB_DIR${DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}" \
    "$TARGET/c-smoke" "$DATA_DIR" "$FIXTURE"

# The shipped example (a template with two records) is built and run the same way.
# shellcheck disable=SC2086
$CC -Wall -Wextra -Werror $SAN \
    -Icrates/reyin-ffi/include \
    -o "$TARGET/c-example" \
    crates/reyin-ffi/examples/print_template.c \
    -L"$TARGET/debug" -lreyin_ffi \
    -Wl,-rpath,"$TARGET/debug"
LD_LIBRARY_PATH="$LIB_DIR${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
DYLD_LIBRARY_PATH="$LIB_DIR${DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}" \
    "$TARGET/c-example" "$DATA_DIR" crates/reyin-ffi/examples/hello-template.json
