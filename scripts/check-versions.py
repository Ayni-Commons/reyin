#!/usr/bin/env python3
"""Check that every binding manifest carries the workspace version.

Run from anywhere: python3 -I scripts/check-versions.py
Standard library only. Exits 1 with one line per mismatch.
"""
import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def pep440(semver: str) -> str:
    """Spell a semver pre-release the PEP 440 way (0.1.0-alpha.1 -> 0.1.0a1)."""
    m = re.fullmatch(r"(\d+\.\d+\.\d+)(?:-(alpha|beta|rc)\.(\d+))?", semver)
    if not m:
        sys.exit(f"error: unsupported workspace version {semver!r}")
    base, tag, num = m.groups()
    if tag is None:
        return base
    return f"{base}{ {'alpha': 'a', 'beta': 'b', 'rc': 'rc'}[tag] }{num}"


def read(path: str) -> str:
    """Read a manifest; a missing or unreadable file is one clear line, not a traceback."""
    try:
        return (ROOT / path).read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as err:
        sys.exit(f"error: cannot read {path}: {err}")


def parse(path: str, loader):
    try:
        return loader(read(path))
    except (ValueError, KeyError) as err:  # JSONDecodeError and TOMLDecodeError are ValueErrors
        sys.exit(f"error: cannot parse {path}: {err}")


def regex_version(path: str, pattern: str) -> str | None:
    text = read(path)
    m = re.search(pattern, text, re.MULTILINE)
    return m.group(1) if m else None


def main() -> int:
    workspace = parse("Cargo.toml", lambda t: tomllib.loads(t)["workspace"]["package"]["version"])
    py_expected = pep440(workspace)

    node = parse("bindings/node/package.json", json.loads)
    lock = parse("bindings/node/package-lock.json", json.loads)
    py = parse("bindings/python/pyproject.toml", tomllib.loads)
    pubspec = r"^version:\s*(\S+)\s*$"
    podspec = r"s\.version\s*=\s*'([^']+)'"

    found = [
        ("bindings/node/package.json (version)", node.get("version"), workspace),
        ("bindings/node/package-lock.json (version)", lock.get("version"), workspace),
        ('bindings/node/package-lock.json (packages[""].version)',
         lock.get("packages", {}).get("", {}).get("version"), workspace),
        ("bindings/python/pyproject.toml (project.version)",
         py.get("project", {}).get("version"), py_expected),
        ("bindings/dart/reyin/pubspec.yaml", regex_version("bindings/dart/reyin/pubspec.yaml", pubspec), workspace),
        ("bindings/dart/reyin_types/pubspec.yaml", regex_version("bindings/dart/reyin_types/pubspec.yaml", pubspec), workspace),
        ("bindings/dart/reyin/ios/reyin.podspec", regex_version("bindings/dart/reyin/ios/reyin.podspec", podspec), workspace),
        ("bindings/dart/reyin/macos/reyin.podspec", regex_version("bindings/dart/reyin/macos/reyin.podspec", podspec), workspace),
    ]
    for name, ver in sorted(node.get("optionalDependencies", {}).items()):
        found.append((f"bindings/node/package.json (optionalDependencies {name})", ver, workspace))

    bad = [(n, got, want) for n, got, want in found if got != want]
    for n, got, want in bad:
        print(f"version mismatch: {n}: found {got!r}, expected {want!r}", file=sys.stderr)
    if bad:
        print(f"{len(bad)} of {len(found)} manifest versions differ from the workspace "
              f"version {workspace} (Cargo.toml).", file=sys.stderr)
        return 1
    print(f"ok: {len(found)} manifest versions match workspace {workspace} (Python {py_expected})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
