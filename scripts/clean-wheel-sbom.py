#!/usr/bin/env python3
"""Take the build folder out of the SBOM that maturin writes into a wheel.

maturin puts a CycloneDX SBOM of the Rust crates in `<name>.dist-info/sboms/`. It names every
workspace crate by its absolute folder (`path+file:///<build folder>/crates/...`), which the compiler
remap of `scripts/release-remap.sh` does not reach. This script rewrites the workspace folder to
`/build/reyin`, the prefix `release-remap.sh` gives it, and updates the wheel's RECORD to match.
Other wheel members are copied unchanged. Run it on every wheel before `scan-assets`:

  python3 -I scripts/clean-wheel-sbom.py <workspace folder> dist/*.whl

Exit status: 0 done (a wheel already cleaned is left as it is), 1 an SBOM still names an absolute
folder outside the workspace, 2 usage error or a wheel that is missing or cannot be read.
"""

import base64
import hashlib
import os
import re
import sys
import zipfile
from pathlib import Path

REMAPPED = b"/build/reyin"
SBOM = re.compile(r"[^/]+\.dist-info/sboms/[^/]+\.json")
RECORD = re.compile(r"[^/]+\.dist-info/RECORD")
# An absolute file URL that does not start with the remapped folder.
FOREIGN_FOLDER = re.compile(rb"file://(?!" + re.escape(REMAPPED) + rb"(?:[/#\"?]|$))/")


class Unclean(Exception):
    """An SBOM still names an absolute folder after the rewrite."""


def record_line(name: str, data: bytes) -> str:
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
    return f"{name},sha256={digest},{len(data)}"


def clean(wheel: Path, workspace: Path) -> int:
    """Rewrite the SBOMs of `wheel` in place; returns how many members changed."""
    # The logical and the physical spelling (symbolic links, /private on macOS); the longer one first.
    spellings = sorted({os.path.abspath(workspace), str(workspace.resolve())}, key=len, reverse=True)
    folder = re.compile(b"|".join(re.escape(s.encode()) for s in spellings) + rb"(?=[/#\"?]|$)")
    with zipfile.ZipFile(wheel) as z:
        members = [(info, z.read(info)) for info in z.infolist()]
    changed = {}
    for info, data in members:
        if SBOM.fullmatch(info.filename):
            new = folder.sub(REMAPPED, data)
            if FOREIGN_FOLDER.search(new):
                raise Unclean(f"{info.filename} still names an absolute folder outside {workspace}")
            if new != data:
                changed[info.filename] = new
    if not changed:
        return 0
    tmp = wheel.with_name(wheel.name + ".tmp")
    try:
        with zipfile.ZipFile(tmp, "w") as out:
            for info, data in members:
                if info.filename in changed:
                    data = changed[info.filename]
                elif RECORD.fullmatch(info.filename):
                    lines = data.decode().split("\n")
                    lines = [record_line(n, changed[n]) if (n := line.split(",", 1)[0]) in changed else line
                             for line in lines]
                    data = "\n".join(lines).encode()
                out.writestr(info, data)  # keeps each member's name, date, mode and compression
        os.replace(tmp, wheel)
    finally:
        tmp.unlink(missing_ok=True)
    return len(changed)


def main(argv: list[str]) -> int:
    if len(argv) < 2 or not Path(argv[0]).is_dir():
        print("usage: clean-wheel-sbom.py <workspace folder> <wheel>...", file=sys.stderr)
        return 2
    workspace = Path(argv[0])
    for wheel in argv[1:]:
        try:
            n = clean(Path(wheel), workspace)
        except Unclean as err:
            print(f"error: {wheel}: {err}", file=sys.stderr)
            return 1
        except (OSError, zipfile.BadZipFile, UnicodeDecodeError) as err:
            # A shell glob that matched nothing arrives here as a missing file named `dist/*.whl`.
            print(f"error: {wheel}: not a readable wheel ({err})", file=sys.stderr)
            return 2
        print(f"{wheel}: {n} SBOM file(s) rewritten")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
