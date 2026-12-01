#!/bin/sh
# Install one wheel in a throwaway venv and run the full API example.
#
#   scripts/verify-wheel.sh path/to/reyin-*.whl
set -eu

wheel="$1"
case "$wheel" in
    /*) ;;
    *) wheel="$(pwd)/$wheel" ;;
esac
if [ ! -f "$wheel" ]; then
    echo "no such wheel: $wheel" >&2
    exit 1
fi

here="$(cd "$(dirname "$0")/.." && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

python3 -m venv "$scratch/venv"
"$scratch/venv/bin/python" -m pip install --quiet --upgrade pip
"$scratch/venv/bin/python" -m pip install --quiet "$wheel"

echo "== installed $wheel"
"$scratch/venv/bin/python" -c 'import reyin; print("version:", reyin.version())'
"$scratch/venv/bin/python" "$here/examples/full_api.py"
echo "wheel verification ok"
