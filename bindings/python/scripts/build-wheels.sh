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

mkdir -p dist
for target in $targets; do
    echo "== maturin build --release --target $target"
    maturin build --release --target "$target" --out dist
done

echo "== maturin sdist"
maturin sdist --out dist
echo "artifacts:"
ls -1 dist
