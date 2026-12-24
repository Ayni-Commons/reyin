#!/usr/bin/env bash
# Local gate harness — the subset of CI that runs on a single host.
#
# Runs the local gates plus the
# REUSE compliance check, so a change can be checked locally without
# hosted CI. Run a single stage (fast) or "all" (the full gate).
#
# Usage: scripts/ci-local.sh [fmt|clippy|test|doc|deny|diagrams|reuse|profiles|release|channels|docs|vendor|names|notices|mobile|all]
#
# "mobile" is not part of "all": it needs the aarch64-apple-ios-sim and aarch64-linux-android targets
# of the pinned toolchain (rustup target add ...) and is run by hand until a mobile gate exists.
set -euo pipefail

cd "$(dirname "$0")/.."

run_fmt()      { echo "== fmt ==";      cargo fmt --all --check; }
run_clippy()   { echo "== clippy ==";   cargo clippy --workspace --all-targets -- -D warnings; }
run_test()     { echo "== test ==";     cargo test --workspace --all-features; cargo test --workspace --doc; }
run_doc()      { echo "== doc ==";      RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features; }
run_deny()     { echo "== deny ==";     cargo deny check; cargo deny --manifest-path fuzz/Cargo.toml check; }
run_diagrams() { echo "== diagrams =="; [ -x scripts/render-diagrams.sh ] || { echo "diagrams are not part of this source tree; skipped"; return 0; }; scripts/render-diagrams.sh --check; }
run_reuse()    { echo "== reuse ==";    reuse lint; }
run_profiles() { echo "== profiles =="; cargo xtask check-profiles; }
run_release()  { echo "== release gates =="; cargo xtask release-check features; }
run_channels() { echo "== channels =="; python3 -I scripts/check-channels; }
run_vendor()   { echo "== vendor ==";   python3 -I scripts/check-vendor-diagnostics.py --copies-only; }
# Every tracked path must check out on Windows: no device names such as `nul`, no trailing dots.
run_names()    { echo "== names ==";    python3 -I scripts/check-file-names.py --self-test && python3 -I scripts/check-file-names.py; }
# Some crates ship their licence with CR LF line ends; the kept file has LF.
run_notices()  { echo "== notices ==";  cargo about generate --all-features about.hbs | tr -d "\r" | diff -u THIRD_PARTY_NOTICES -; }
# The phone builds must not carry the framework's developer-server client (it dials 127.0.0.1:8080
# at start, where any app on the device could answer); the desktop build keeps hot reload.
run_mobile()   {
  echo "== mobile =="
  local target tree
  for target in aarch64-apple-ios-sim aarch64-linux-android; do
    tree=$(cargo tree -p reyin-editor-ui --no-default-features --features mobile --target "$target" -e normal --prefix none)
    if grep -q '^dioxus-devtools ' <<<"$tree"; then echo "$target: the mobile build links dioxus-devtools" >&2; return 1; fi
  done
  tree=$(cargo tree -p reyin-editor-ui --no-default-features --features desktop -e features -i dioxus-desktop --prefix none)
  grep -q 'dioxus-desktop feature "devtools"' <<<"$tree" || { echo "the desktop build lost hot reload" >&2; return 1; }
  cargo check -p reyin-editor-ui --no-default-features --features mobile --target aarch64-apple-ios-sim
  # The C parts of dependencies are built with the NDK's clang, as the app build does.
  local ndk="${ANDROID_NDK_HOME:-/opt/homebrew/share/android-commandlinetools/ndk/28.2.13676358}"
  local bin="$ndk/toolchains/llvm/prebuilt/darwin-x86_64/bin"
  CC_aarch64_linux_android="$bin/aarch64-linux-android31-clang" AR_aarch64_linux_android="$bin/llvm-ar" \
    cargo check -p reyin-editor-ui --no-default-features --features mobile --target aarch64-linux-android
}
run_docs()     { echo "== docs ==";     [ -f scripts/check-docs.py ] || { echo "docs check is not part of this source tree; skipped"; return 0; }; python3 -I scripts/check-docs.py --self-test && python3 -I scripts/check-docs.py; }

run_all() {
  run_fmt
  run_clippy
  run_test
  run_doc
  run_deny
  run_diagrams
  run_reuse
  run_profiles
  run_release
  run_channels
  run_docs
  run_vendor
  run_names
  run_notices
}

case "${1:-all}" in
  fmt)      run_fmt ;;
  clippy)   run_clippy ;;
  test)     run_test ;;
  doc)      run_doc ;;
  deny)     run_deny ;;
  diagrams) run_diagrams ;;
  reuse)    run_reuse ;;
  profiles) run_profiles ;;
  release)  run_release ;;
  channels) run_channels ;;
  docs)     run_docs ;;
  vendor)   run_vendor ;;
  names)    run_names ;;
  notices)  run_notices ;;
  mobile)   run_mobile ;;
  all)      run_all ;;
  *) echo "unknown stage: ${1:-all}" >&2; exit 2 ;;
esac
