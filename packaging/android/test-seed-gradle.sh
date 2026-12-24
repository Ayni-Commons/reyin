#!/bin/bash
# Tests build.sh's seed_gradle on a throw-away Gradle home (it downloads Gradle, about 130 MB).
#
#   packaging/android/test-seed-gradle.sh
#
# Case 1: a distribution already unpacked from a download nobody checked must be replaced by a
#         checked one (the pinned checksum has to be applied, not skipped).
# Case 2: a download that does not match the pin must stop the run and leave no file.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
home="$(mktemp -d)"
trap 'rm -rf "$home"' EXIT
export GRADLE_USER_HOME="$home"

# The two functions and the two variables they need, taken from build.sh itself.
{
  grep -E '^gradle_(url|sha256)=' "$here/build.sh"
  sed -n '/^wrapper_hash()/,/^}/p;/^seed_gradle()/,/^}/p' "$here/build.sh"
} > "$home/seed.sh"

dir_of() { echo "$home/wrapper/dists/gradle-9.1.0-bin/$(. "$home/seed.sh"; wrapper_hash "$gradle_url")"; }

# Case 1: planted state, as the wrapper leaves it after unpacking (no zip, an .ok file).
dir="$(dir_of)"
mkdir -p "$dir/gradle-9.1.0"
touch "$dir/gradle-9.1.0-bin.zip.ok" "$dir/gradle-9.1.0/unchecked-marker"
( . "$home/seed.sh"; seed_gradle )
[[ -e "$dir/gradle-9.1.0/unchecked-marker" ]] && { echo "FAIL: an unchecked unpacked distribution was kept"; exit 1; }
[[ -f "$dir/gradle-9.1.0-bin.zip" ]] || { echo "FAIL: no checked download in place"; exit 1; }
echo "ok   unchecked unpacked distribution replaced by a checked download"

# Case 2: the same run with a wrong pin must fail and delete the download.
rm -rf "$dir"
sed -i.bak 's/^gradle_sha256=.*/gradle_sha256="0000"/' "$home/seed.sh"
if ( . "$home/seed.sh"; seed_gradle ) 2> "$home/err"; then
  echo "FAIL: a mismatching download was accepted"; exit 1
fi
grep -q "does not match" "$home/err" || { echo "FAIL: no mismatch message"; exit 1; }
ls "$dir"/*.zip* >/dev/null 2>&1 && { echo "FAIL: the mismatching download was kept"; exit 1; }
echo "ok   a mismatching download stops the run and is deleted"
