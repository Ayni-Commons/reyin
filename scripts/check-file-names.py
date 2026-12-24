#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Local gate: every tracked path can be checked out on Windows.

Windows refuses some names, or quietly turns them into something else, so a checkout there
fails or drops the file. The gate fails when any part of a path tracked by git

- has a device name as its stem (the part before the first dot), in any case: CON, PRN, AUX,
  NUL, COM0 to COM9, LPT0 to LPT9 and the superscript forms COM1-3 and LPT1-3
  (`nul.csv` opens the null device),
- ends in a dot or a space,
- holds one of the characters < > : " | ? * or a backslash, or a control character.

Source: Microsoft, "Naming Files, Paths, and Namespaces".

Usage: python3 -I scripts/check-file-names.py [--self-test]
Exit status 0 means clean.
"""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

DEVICES = {"CON", "PRN", "AUX", "NUL"} | {
    f"{kind}{n}" for kind in ("COM", "LPT") for n in [*"0123456789", "\u00b9", "\u00b2", "\u00b3"]
}
FORBIDDEN = set('<>:"|?*\\')


def problem(part: str) -> str | None:
    """Why Windows cannot hold this one path part, or None when it can."""
    if part.split(".", 1)[0].upper() in DEVICES:
        return "a device name"
    if part.endswith((".", " ")):
        return "ends in a dot or a space"
    if any(c in FORBIDDEN or ord(c) < 32 for c in part):
        return "a character Windows does not allow"
    return None


def findings(paths: list[str]) -> list[str]:
    out = []
    for path in paths:
        for part in path.split("/"):
            why = problem(part)
            if why:
                out.append(f"{path!r}: {part!r} is {why}")
                break
    return out


def self_test() -> None:
    bad = ["a/nul.csv", "NUL", "x/Com1.txt", "lpt\u00b9", "a./b", "b ", "q?.md", "c:d", "a\\b", "t\tab"]
    good = ["a/null.csv", "nul-byte.csv", "console.rs", "com10.txt", "a/.hidden", "auxiliary/x"]
    assert len(findings(bad)) == len(bad), findings(bad)
    assert findings(good) == [], findings(good)


def main() -> int:
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        print("file names: self-test passed")
        return 0
    root = Path(__file__).resolve().parent.parent
    listed = subprocess.run(
        ["git", "ls-files", "-z"], cwd=root, check=True, capture_output=True
    ).stdout.decode("utf-8", "surrogateescape")
    found = findings([p for p in listed.split("\0") if p])
    for line in found:
        print(f"file names: {line}", file=sys.stderr)
    if found:
        return 1
    print("file names: every tracked path can be checked out on Windows")
    return 0


if __name__ == "__main__":
    sys.exit(main())
