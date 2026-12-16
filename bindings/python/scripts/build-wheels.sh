#!/bin/sh
# Build the abi3 wheel and sdist matrix for the reyin Python package.
#
# Only targets with an installed Rust target (or a working cross toolchain) can
# be built. The host target is always built. Usage:
#
#   scripts/build-wheels.sh [target ...]
#
# Without arguments it builds every host target defined in the README matrix.
set -eu

cd "$(dirname "$0")/.."

if [ "$#" -gt 0 ]; then
    targets="$*"
else
    host="$(rustc -vV | sed -n 's/^host: //p')"
    targets=""
    for target in \
        x86_64-unknown-linux-gnu \
        aarch64-unknown-linux-gnu \
        armv7-unknown-linux-gnueabihf \
        x86_64-unknown-linux-musl \
        aarch64-unknown-linux-musl \
        universal2-apple-darwin \
        x86_64-pc-windows-msvc \
        aarch64-pc-windows-msvc \
        aarch64-apple-darwin \
        x86_64-apple-darwin; do
        if rustup target list --installed 2>/dev/null | grep -qx "$target"; then
            targets="$targets $target"
        fi
    done
    targets="$targets $host"
fi

# Each build runs through the shared path-remap wrapper, so the wheels hold no
# home folder, cargo registry or checkout path.
root="$(cd ../.. && pwd)"
# The sdist packs files that lie in the project folder, so it is built first,
# before any wheel is in dist/.
if [ -e dist ]; then
    echo "dist/ exists: move it away first, or the sdist packs it" >&2
    exit 1
fi
echo "== maturin sdist"
maturin sdist --out dist
for target in $targets; do
    echo "== maturin build --release --target $target"
    bash "$root/scripts/release-remap.sh" "$root" maturin build --release --target "$target" --out dist
done
# maturin's SBOM names each workspace crate by its build folder: remap it.
python3 -I "$root/scripts/clean-wheel-sbom.py" "$root" dist/*.whl
echo "artifacts:"
ls -1 dist
