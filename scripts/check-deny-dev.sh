#!/bin/sh
# Second supply-chain run over the DEV graph: `deny.toml` excludes development
# dependencies (F1-172), so advisories and sources of dev-only crates are checked here with
# `deny-dev.toml`. The run must pass with the dated ignore of RUSTSEC-2026-0542, and without that
# ignore the only advisory reported must be RUSTSEC-2026-0542 (a new dev-only advisory fails).
# Local only; hosted CI is not used.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
manifest="$root/Cargo.toml"
cargo deny --manifest-path "$manifest" --config "$root/deny-dev.toml" check advisories sources
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
grep -v 'RUSTSEC-2026-0542' "$root/deny-dev.toml" > "$tmp"
ids=$(cargo deny --manifest-path "$manifest" --config "$tmp" check advisories 2>&1 | grep -Eo 'RUSTSEC-[0-9]{4}-[0-9]{4}' | sort -u | tr '\n' ' ') || true
case "$ids" in
  "RUSTSEC-2026-0542 "|"") echo "check-deny-dev: ok (the only dev-graph advisory is the known RUSTSEC-2026-0542)" ;;
  *) echo "check-deny-dev: FAIL, advisories other than RUSTSEC-2026-0542: $ids" >&2; exit 1 ;;
esac
