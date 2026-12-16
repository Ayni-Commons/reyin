#!/usr/bin/env bash
# Source this file in the same shell that runs `cargo build` (the exported variable is not
# passed back from a subshell):
#
#   source "$ROOT/scripts/release-remap.sh"
#   release_remap_flags "$ROOT"
#
# or run it as a wrapper, for build tools that start cargo themselves (the npm pack, maturin):
#
#   bash "$ROOT/scripts/release-remap.sh" "$ROOT" cargo build --release -p reyin-node
#
# It adds `--remap-path-prefix` flags to CARGO_ENCODED_RUSTFLAGS so that the compiler
# writes no home folder, no source checkout, no cargo registry and no toolchain
# folder into panic messages, debug records or file names of a release binary. The flags
# are an addition: flags already in CARGO_ENCODED_RUSTFLAGS stay. (RUSTFLAGS is ignored by
# cargo when CARGO_ENCODED_RUSTFLAGS is set, so a RUSTFLAGS value is folded in here.)
#
# The compiler is not the only writer of paths: the macOS linker also records the path
# of every object file in the symbol table. `scripts/bundle-macos-release.sh` strips
# those records after the build. Always scan the finished release files for local paths
# before publishing them, with the `scan-assets` command of the export tool.

release_remap_flags() {
  local src="$1"
  [[ -d "$src" ]] || { echo "release_remap_flags: no such folder: $src" >&2; return 1; }
  src="$(cd "$src" && pwd -P)"
  local home="${HOME:-}"
  local cargo_home="${CARGO_HOME:-$home/.cargo}"
  local rustup_home="${RUSTUP_HOME:-$home/.rustup}"
  local sep=$'\x1f' flags=() prefix
  # Later flags win when two prefixes match, so the broad one (the home folder) comes first.
  [[ -n "$home" && "$home" != "/" ]] && flags+=("--remap-path-prefix=$home=/home")
  flags+=("--remap-path-prefix=$cargo_home=/cargo" "--remap-path-prefix=$rustup_home=/rustup")
  # A toolchain outside rustup (a system package) has its standard library sources elsewhere.
  local sysroot
  sysroot="$("${RUSTC:-rustc}" --print sysroot 2>/dev/null)" || sysroot=""
  [[ -n "$sysroot" && "$sysroot" != "/" ]] && flags+=("--remap-path-prefix=$sysroot=/rustup/toolchain")
  flags+=("--remap-path-prefix=$src=/build/reyin")
  # The physical and the logical spelling of a path can differ (symbolic links, /private on macOS).
  for prefix in "${TMPDIR:-}" "${CARGO_TARGET_DIR:-}"; do
    [[ -n "$prefix" && "$prefix" != "/" ]] && flags+=("--remap-path-prefix=${prefix%/}=/build/tmp")
  done
  # Under Git Bash on Windows the compiler sees C:\... paths, not /c/...: add those spellings.
  if command -v cygpath >/dev/null 2>&1; then
    local f from
    for f in "${flags[@]}"; do
      from="${f#--remap-path-prefix=}"
      flags+=("--remap-path-prefix=$(cygpath -w "${from%=*}")=${from##*=}")
    done
  fi
  local existing="${CARGO_ENCODED_RUSTFLAGS:-}"
  if [[ -z "$existing" && -n "${RUSTFLAGS:-}" ]]; then
    existing="${RUSTFLAGS// /$sep}"
  fi
  local joined="" f
  for f in "${flags[@]}"; do joined+="${joined:+$sep}$f"; done
  export CARGO_ENCODED_RUSTFLAGS="${existing:+$existing$sep}$joined"
  unset RUSTFLAGS
}

# Run as a command rather than sourced: set the flags, then run the rest of the line.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  set -euo pipefail
  [[ $# -ge 2 ]] || { echo "usage: $0 <source folder> <command...>" >&2; exit 2; }
  release_remap_flags "$1"
  shift
  exec "$@"
fi
