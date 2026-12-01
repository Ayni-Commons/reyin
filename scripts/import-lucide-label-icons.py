#!/usr/bin/env python3
"""Build Reyin's embedded Lucide catalog from the pinned upstream source archive."""
import argparse
import concurrent.futures
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "crates/reyin-editor-ui/assets/label-icons"
SOURCE_REVISION = "44bfe3f3ba0ec3667e1d282aa639e9f1c9bfb975"
CATEGORY_NAMES = {
    "development": "IT",
    "devices": "IT",
    "connectivity": "Networking",
    "food-beverage": "Food",
    "security": "Security",
}


def expand(root: Path, field: str, values: list[str], ancestry: tuple[str, ...] = ()) -> list[str]:
    result = []
    for value in values:
        kind, _, key = value.partition(":")
        if kind not in {"$extends", "$group"}:
            result.append(value)
            continue
        if value in ancestry or not re.fullmatch(r"[a-z0-9-]+", key):
            raise ValueError(f"Invalid metadata reference: {value}")
        folder = "icons" if kind == "$extends" else "groups"
        inherited = json.loads((root / folder / (key + ".json")).read_text()).get(field, [])
        result.extend(expand(root, field, inherited, ancestry + (value,)))
    return list(dict.fromkeys(result))


def convert(svg: Path) -> tuple[str, str, str, str, bytes]:
    slug = svg.stem
    if not re.fullmatch(r"[a-z0-9-]+", slug):
        raise ValueError(f"Invalid icon slug: {slug}")
    icon = json.loads(svg.with_suffix(".json").read_text())
    categories = set()
    for category in expand(svg.parents[1], "categories", icon["categories"]):
        source = svg.parents[1] / "categories" / (category + ".json")
        title = json.loads(source.read_text())["title"]
        categories.add(CATEGORY_NAMES.get(category, title))
    table = "|".join(sorted(categories or {"General"}))
    tags = " ".join(expand(svg.parents[1], "tags", icon["tags"])).lower()
    if any(c in table + tags for c in "\r\n\t"):
        raise ValueError(f"Invalid metadata for {slug}")
    png = subprocess.check_output([
        "rsvg-convert", "--background-color", "white", "--width", "128",
        "--height", "128", str(svg),
    ])
    return slug, slug.replace("-", " ").title(), table, tags, png


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help=f"extracted lucide-{SOURCE_REVISION} directory")
    source = parser.parse_args().source
    if source.name != f"lucide-{SOURCE_REVISION}":
        parser.error(f"extract the pinned upstream archive as lucide-{SOURCE_REVISION}")
    icons = sorted(source.glob("icons/*.svg"))
    if len(icons) != 2151:
        parser.error(f"expected 2,151 pinned icons, found {len(icons)}")
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as threads:
        rows = list(threads.map(convert, icons))
    offset = 0
    with (OUTPUT / "lucide-catalog.tsv").open("w", encoding="utf-8") as index:
        with (OUTPUT / "lucide-catalog.bin").open("wb") as pack:
            for slug, name, categories, tags, png in rows:
                index.write(f"{slug}\t{name}\t{categories}\t{tags}\t{offset}\t{len(png)}\n")
                pack.write(png)
                offset += len(png)
    print(f"{len(rows)} icons, {offset} raster bytes")


if __name__ == "__main__":
    main()
