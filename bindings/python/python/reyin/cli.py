"""The reyin console script.

A small, scriptable front end over the blocking API: list printers, print a
file or label document, and report the engine version. It is implemented in
Python over the public binding so one wheel works on every platform.
"""

from __future__ import annotations

import argparse
import sys
from typing import Sequence

from . import __version__, sync
from ._document import Document
from ._errors import ReyinError
from ._types import MediaSize, PrintOptions


def _document(path: str, format: str) -> Document:
    if format == "raw":
        return Document.raw(path)
    if format == "png":
        return Document.png(path)
    if format == "jpeg":
        return Document.jpeg(path)
    if format == "pdf":
        return Document.pdf(path)
    if format == "pwg-raster":
        return Document.pwg(path)
    if format == "urf":
        return Document.urf(path)
    raise ValueError(f"unknown format: {format}")


def _printers(manager: sync.Manager) -> list[str]:
    return [printer.id for printer in manager.printers()]


def main(argv: Sequence[str] | None = None) -> int:
    """Run the reyin console script; returns a process exit code."""
    parser = argparse.ArgumentParser(prog="reyin", description="Reyin label printing")
    parser.add_argument("--data-dir", default="~/.reyin", help="engine data directory")
    parser.add_argument(
        "--simulator",
        action="store_true",
        help="use the in-process ZPL simulator instead of real transports",
    )
    parser.add_argument(
        "--pdf-input",
        action="store_true",
        help="accept PDF files (off by default: PDF is parsed with no sandbox, a documented known issue)",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("version", help="print the binding version")
    discover = sub.add_parser("discover", help="discover printers")
    discover.add_argument("--timeout", type=float, default=5.0)
    sub.add_parser("printers", help="list journaled printers")

    print_cmd = sub.add_parser("print", help="print one document")
    print_cmd.add_argument("path", help="document path")
    print_cmd.add_argument(
        "--format",
        default="png",
        choices=("png", "jpeg", "pdf", "pwg-raster", "urf", "raw"),
        help="document format (default: png)",
    )
    print_cmd.add_argument("--printer", help="printer id (default: first discovered)")
    print_cmd.add_argument("--copies", type=int, default=1)
    print_cmd.add_argument("--darkness", type=int, help="darkness percentage 0..100")
    print_cmd.add_argument("--media-width-mm", type=float)
    print_cmd.add_argument("--media-length-mm", type=float)
    print_cmd.add_argument("--timeout", type=float, default=5.0)

    args = parser.parse_args(argv)
    if args.command == "version":
        print(__version__)
        return 0

    try:
        manager = sync.Manager(
            args.data_dir, simulator=args.simulator, pdf_input=args.pdf_input
        )
        try:
            if args.command == "discover":
                found = manager.discover(timeout=args.timeout)
                for item in found:
                    print(f"{item.id}\t{item.name}\t{item.state}")
                return 0

            if args.command == "printers":
                for item in manager.printers():
                    print(f"{item.id}\t{item.name}\t{item.state}")
                return 0

            printer_id = args.printer
            if printer_id is None:
                found = manager.discover(timeout=args.timeout)
                if not found:
                    print("reyin: no printers discovered", file=sys.stderr)
                    return 1
                printer_id = found[0].id
            media_size = None
            if args.media_width_mm is not None:
                length_um = (
                    int(args.media_length_mm * 1000)
                    if args.media_length_mm is not None
                    else None
                )
                media_size = MediaSize(
                    width_um=int(args.media_width_mm * 1000), length_um=length_um
                )
            options = PrintOptions(
                copies=args.copies,
                darkness_pct=args.darkness,
                media_size=media_size,
            )
            printer = manager.printer(printer_id)
            info = printer.print(
                _document(args.path, args.format), options
            )
            print(f"{info.id}\t{info.state}")
            return 0 if info.state == "completed" else 1
        finally:
            manager.close()
    except ReyinError as error:
        print(f"reyin: {error.code}: {error}", file=sys.stderr)
        return 1
    except (OSError, ValueError) as error:
        print(f"reyin: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
