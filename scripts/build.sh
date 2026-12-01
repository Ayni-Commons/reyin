#!/usr/bin/env bash
# Guided build script: pick the target and run the matching build (owner D4.2/D4.3).
# No target flag means the default server build.
set -euo pipefail

TARGET="server"
DRY=false
INTERACTIVE=false

list_targets() {
  echo "server   local Rust backend (default)"
  echo "macos    native macOS desktop (arm64)"
  echo "windows  native Windows desktop"
  echo "linux    native Linux desktop"
  echo "web      WASM static site (reyin webpage)"
  echo "docker   OCI image of server"
  echo "wasm-public   public browser editor without automations"
}

usage() {
  echo "Usage: scripts/build.sh [target] [--dry-run] [--list] [--help] [--interactive]"
  list_targets
}

for arg in "$@"; do
  case "$arg" in
    --list|-l) list_targets; exit 0 ;;
    --help|-h) usage; exit 0 ;;
    --dry-run) DRY=true ;;
    --interactive) INTERACTIVE=true ;;
    server|macos|windows|linux|web|docker|wasm-public) TARGET="$arg" ;;
    *) echo "unknown argument: $arg" >&2; usage >&2; exit 2 ;;
  esac
done

if $INTERACTIVE; then
  list_targets
  read -r -p "pick a target (1-7): " choice
  case "$choice" in
    1) TARGET=server ;; 2) TARGET=macos ;; 3) TARGET=windows ;;
    4) TARGET=linux ;; 5) TARGET=web ;; 6) TARGET=docker ;; 7) TARGET=wasm-public ;;
    *) echo "invalid choice" >&2; exit 2 ;;
  esac
fi

# Wrong host for a desktop target is a readable error, not a silent fallback (D4.2).
case "$TARGET" in
  macos)   [[ "$(uname -s)" == "Darwin" ]] || { echo "error: macos target requires macOS" >&2; exit 1; } ;;
  linux)   [[ "$(uname -s)" == "Linux" ]] || { echo "error: linux target requires Linux" >&2; exit 1; } ;;
  windows) case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) ;; *) echo "error: windows target requires Windows" >&2; exit 1 ;; esac ;;
esac

run() {
  if $DRY; then echo "$*"; else "$@" || exit 1; fi
}

# A release or public build (REYIN_RELEASE set) must not contain PDFium (AR-1). The
# bundle identifier gate runs where a bundle is made: `cargo xtask release-check
# bundle <path>` (a release gate).
if [[ -n "${REYIN_RELEASE:-}" ]]; then
  run cargo xtask release-check features
fi

case "$TARGET" in
  server)              run cargo build -p reyind ;;
  macos|windows|linux) run cargo build -p reyin-editor-ui --no-default-features --features desktop ;;
  web)                 run bash -c 'cd crates/reyin-editor-ui && PATH="$(dirname "$(rustup which rustc --toolchain 1.99.1)")":$PATH dx build --release' ;;
  wasm-public)         run bash -c 'cd crates/reyin-editor-ui && toolchain_bin="$(dirname "$(rustup which rustc --toolchain 1.99.1)")" && PATH="$toolchain_bin:$PATH" CARGO_TARGET_DIR="$(pwd)/../../target/wasm-public" dx build --release --platform web --no-default-features --features wasm-public' ;;
  docker)              run docker build -t reyin . ;;
esac
