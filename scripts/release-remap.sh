#!/usr/bin/env bash
# Source this file in the same shell that runs `cargo build` (the exported variable is not
# passed back from a subshell); it does not run anything by itself.
#
#   source "$ROOT/scripts/release-remap.sh"
#   release_remap_flags "$ROOT"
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
  flags+=("--remap-path-prefix=$src=/build/reyin")
  # The physical and the logical spelling of a path can differ (symbolic links, /private on macOS).
  for prefix in "${TMPDIR:-}" "${CARGO_TARGET_DIR:-}"; do
    [[ -n "$prefix" && "$prefix" != "/" ]] && flags+=("--remap-path-prefix=${prefix%/}=/build/tmp")
  done
  local existing="${CARGO_ENCODED_RUSTFLAGS:-}"
  if [[ -z "$existing" && -n "${RUSTFLAGS:-}" ]]; then
    existing="${RUSTFLAGS// /$sep}"
  fi
  local joined="" f
  for f in "${flags[@]}"; do joined+="${joined:+$sep}$f"; done
  export CARGO_ENCODED_RUSTFLAGS="${existing:+$existing$sep}$joined"
  unset RUSTFLAGS
}
