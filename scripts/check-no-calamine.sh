#!/bin/sh
# Oracle-leak gate and feature gate (spec F1-172, risk XLSX-02).
#
# 1. No shipped crate may link `calamine` in a normal or build dependency edge. `calamine` is
#    allowed only as a dev-dependency test oracle of the strict XLSX reader (F1-150).
#    The list of shipped crates is derived from `cargo metadata` (every workspace member) minus a
#    named exempt list of test-support crates, so a new member is checked by default. For each
#    member the query `cargo tree -e normal,build -i calamine` runs with all features, with the
#    default features and with no default features, and once for the whole workspace. Only
#    cargo's "did not match any packages" and "nothing to print" messages count as clean (the second
#    is what cargo says when calamine is in the lock file only through a dev-dependency): a misspelt
#    or removed member fails the script instead of passing it. Every query runs with `--target all`,
#    so an edge under `[target.'cfg(...)'.dependencies]` for another platform (Android, iOS, wasm)
#    is seen even on the host that runs the gate. Crates other than the oracle crate
#    are also queried with dev edges, so a test-only use outside the oracle crate fails too.
# 2. The cargo features `xlsx` and `ods` of `reyin-data` shall not be enabled by any default or
#    shipped feature set until F1-049 is met: no workspace member enables them in its default or
#    no-default feature set, and `reyin-data` does not list them in its own `default`.
#
# Usage:
#   scripts/check-no-calamine.sh               strict: every finding fails
#   scripts/check-no-calamine.sh --pending     the findings named in scripts/check-no-calamine.pending
#                                              are reported as PENDING (they end when the deprecated import re-export is removed) and do
#                                              not fail; every other finding still does
#   scripts/check-no-calamine.sh --self-test   prove the gate fails on an injected edge (offline)
#
# Runs locally; hosted CI is not used and is never claimed.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
manifest="${GATE_MANIFEST:-$root/Cargo.toml}"
# Test-support crates that never ship: the counting allocator and the fixtures.
exempt="${GATE_EXEMPT:-reyin-alloc-probe reyin-fixtures}"
pending_file="${GATE_PENDING_FILE:-$root/scripts/check-no-calamine.pending}"
use_pending=0
self_test=0
for a in "$@"; do
  case "$a" in
    --pending) use_pending=1 ;;
    --self-test) self_test=1 ;;
    *) echo "unknown argument: $a" >&2; exit 2 ;;
  esac
done

if [ "$self_test" = 1 ]; then
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  mkdir -p "$tmp/bad/src" "$tmp/good/src" "$tmp/dev/src"
  printf '[workspace]\nmembers = ["bad", "good", "dev"]\nresolver = "3"\n' > "$tmp/Cargo.toml"
  printf '[package]\nname = "gate-bad"\nversion = "0.0.0"\nedition = "2024"\n[dependencies]\ncalamine = "0.38"\n' > "$tmp/bad/Cargo.toml"
  printf '[package]\nname = "gate-good"\nversion = "0.0.0"\nedition = "2024"\n' > "$tmp/good/Cargo.toml"
  printf '[package]\nname = "gate-dev"\nversion = "0.0.0"\nedition = "2024"\n[dev-dependencies]\ncalamine = "0.38"\n' > "$tmp/dev/Cargo.toml"
  mkdir -p "$tmp/android/src"
  printf '[package]\nname = "gate-android"\nversion = "0.0.0"\nedition = "2024"\n[target.'"'"'cfg(target_os = "android")'"'"'.dependencies]\ncalamine = "0.38"\n' > "$tmp/android/Cargo.toml"
  : > "$tmp/android/src/lib.rs"
  : > "$tmp/bad/src/lib.rs"; : > "$tmp/good/src/lib.rs"; : > "$tmp/dev/src/lib.rs"
  (cd "$tmp" && cargo generate-lockfile --offline >/dev/null 2>&1) || {
    echo "self-test: cannot resolve calamine offline; run once online first" >&2
    exit 2
  }
  # A calamine edge for another platform only (Android) must fail the gate on this host:
  printf '[workspace]\nmembers = ["good", "dev", "android"]\nresolver = "3"\n' > "$tmp/Cargo.toml"
  (cd "$tmp" && cargo generate-lockfile --offline >/dev/null 2>&1)
  if GATE_MANIFEST="$tmp/Cargo.toml" GATE_EXEMPT="" CARGO_NET_OFFLINE=true "$0" >/dev/null 2>&1; then
    echo "self-test FAILED: the gate passed with a calamine edge for another platform" >&2
    exit 1
  fi
  printf '[workspace]\nmembers = ["bad", "good", "dev"]\nresolver = "3"\n' > "$tmp/Cargo.toml"
  (cd "$tmp" && cargo generate-lockfile --offline >/dev/null 2>&1)
  # The injected normal edge must fail the gate; a dev-dependency alone must pass it.
  if GATE_MANIFEST="$tmp/Cargo.toml" GATE_EXEMPT="" CARGO_NET_OFFLINE=true "$0" >/dev/null 2>&1; then
    echo "self-test FAILED: the gate passed with a normal calamine edge" >&2
    exit 1
  fi
  # A dev-dependency in the named oracle crate is the allowed shape; elsewhere it fails.
  printf '[workspace]\nmembers = ["good", "dev"]\nresolver = "3"\n' > "$tmp/Cargo.toml"
  (cd "$tmp" && cargo generate-lockfile --offline >/dev/null 2>&1)
  if GATE_MANIFEST="$tmp/Cargo.toml" GATE_EXEMPT="" CARGO_NET_OFFLINE=true "$0" >/dev/null 2>&1; then
    echo "self-test FAILED: a dev-dependency outside the oracle crate passed" >&2
    exit 1
  fi
  if ! GATE_ORACLE_CRATE=gate-dev GATE_MANIFEST="$tmp/Cargo.toml" GATE_EXEMPT="" CARGO_NET_OFFLINE=true "$0" >/dev/null 2>&1; then
    echo "self-test FAILED: the gate failed on a dev-dependency oracle edge" >&2
    exit 1
  fi
  # --pending never hides a default-feature finding: the bad crate links calamine by default.
  printf '[workspace]\nmembers = ["bad", "good"]\nresolver = "3"\n' > "$tmp/Cargo.toml"
  (cd "$tmp" && cargo generate-lockfile --offline >/dev/null 2>&1)
  printf 'gate-bad all-features test entry\n' > "$tmp/pending"
  if GATE_PENDING_FILE="$tmp/pending" GATE_MANIFEST="$tmp/Cargo.toml" GATE_EXEMPT="" CARGO_NET_OFFLINE=true "$0" --pending >/dev/null 2>&1; then
    echo "self-test FAILED: --pending hid a default-feature finding" >&2
    exit 1
  fi
  echo "self-test ok: a normal edge and an Android-only edge fail the gate; a dev-dependency passes only in the oracle crate"
  exit 0
fi

failures=0
pending=0

is_pending() { # member mode
  [ "$use_pending" = 1 ] && [ -f "$pending_file" ] && grep -q "^$1 $2 " "$pending_file"
}

# probe <label> <member-or-empty> <mode> : runs one `cargo tree` query for calamine.
probe() {
  label=$1; member=$2; mode=$3; edges=${4:-normal,build}
  case "$mode" in
    all-features) flags="--all-features" ;;
    default) flags="" ;;
    no-default) flags="--no-default-features" ;;
  esac
  if [ -n "$member" ]; then pkg="-p $member"; else pkg="--workspace"; fi
  out=$(cargo tree --manifest-path "$manifest" --target all $pkg -e "$edges" $flags -i calamine 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 0 ] && echo "$out" | grep -q "nothing to print"; then
    : # calamine is in the lock file (as a dev-dependency oracle) but on no normal or build edge
  elif [ "$rc" = 0 ]; then
    if [ "$edges" = normal,build ] && is_pending "${member:-workspace}" "$mode"; then
      echo "PENDING  $label ($mode): links calamine; named in check-no-calamine.pending"
      pending=$((pending + 1))
    else
      echo "FAIL     $label ($mode): links calamine" >&2
      echo "$out" | sed 's/^/           /' >&2
      failures=$((failures + 1))
    fi
  elif echo "$out" | grep -q "did not match any packages"; then
    :
  else
    echo "FAIL     $label ($mode): cargo tree failed, so nothing was checked:" >&2
    echo "$out" | sed 's/^/           /' >&2
    failures=$((failures + 1))
  fi
}

members=$(cargo metadata --manifest-path "$manifest" --no-deps --format-version 1 | python3 -I -c '
import json, sys
d = json.load(sys.stdin)
print("\n".join(sorted(p["name"] for p in d["packages"])))
')
shipped=""
for m in $members; do
  skip=0
  for e in $exempt; do [ "$m" = "$e" ] && skip=1; done
  [ "$skip" = 0 ] && shipped="$shipped $m"
done
count=0
for m in $shipped; do
  count=$((count + 1))
  for mode in all-features default no-default; do
    probe "$m" "$m" "$mode"
  done
  # Only the oracle crate may reach calamine through a dev-dependency (F1-150).
  # (A member already named as pending for its normal edge is not queried again for the same edge.)
  if [ "$m" != "${GATE_ORACLE_CRATE:-reyin-data}" ] && ! is_pending "$m" all-features; then
    probe "$m (dev edges)" "$m" all-features normal,build,dev
  fi
done
probe "workspace" "" default
probe "workspace" "" all-features

# Feature gate: the features xlsx and ods of reyin-data stay off in every default or shipped feature set.
if cargo metadata --manifest-path "$manifest" --no-deps --format-version 1 | python3 -I -c '
import json, sys
d = json.load(sys.stdin)
bad = []
for p in d["packages"]:
    if p["name"] == "reyin-data":
        default = p["features"].get("default", [])
        bad += [f for f in default if f in ("xlsx", "ods")]
    for dep in p["dependencies"]:
        if dep["name"] == "reyin-data" and dep["kind"] != "dev":
            feats = set(dep.get("features", []))
            if feats & {"xlsx", "ods"}:
                bad.append(p["name"] + " enables " + ",".join(sorted(feats & {"xlsx", "ods"})))
if bad:
    print("FAIL     feature gate: " + "; ".join(bad), file=sys.stderr)
    sys.exit(1)
'; then
  :
else
  failures=$((failures + 1))
fi
for m in $shipped; do
  for flags in "" "--no-default-features"; do
    out=$(cargo tree --manifest-path "$manifest" --target all -p "$m" -e features $flags -i reyin-data 2>&1) && rc=0 || rc=$?
    if [ "$rc" = 0 ] && echo "$out" | grep -Eq 'reyin-data feature "(xlsx|ods)"'; then
      echo "FAIL     feature gate: $m enables a reader feature of reyin-data ($flags)" >&2
      failures=$((failures + 1))
    fi
  done
done

if [ "$failures" -gt 0 ]; then
  echo "check-no-calamine: $failures finding(s) over $count shipped crate(s)" >&2
  exit 1
fi
if [ "$pending" -gt 0 ]; then
  echo "check-no-calamine: ok over $count shipped crate(s), with $pending PENDING finding(s) that end when the deprecated import re-export is removed"
else
  echo "check-no-calamine: calamine is not linked by any of the $count shipped crates; xlsx and ods are off in every default or shipped feature set"
fi
