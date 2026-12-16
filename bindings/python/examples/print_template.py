"""Print a template with data-merge records on the in-process simulator.

Run from this package::

    python examples/print_template.py

One label is printed per record; the last line is "template-print: 2 labels completed".
"""

from __future__ import annotations

import json
import pathlib
import tempfile

import reyin

TEMPLATE = pathlib.Path(__file__).resolve().parent / "hello-template.json"


def main() -> None:
    template = json.loads(TEMPLATE.read_text(encoding="utf-8"))
    with tempfile.TemporaryDirectory(prefix="reyin-py-example-") as data_dir:
        manager = reyin.sync.Manager(data_dir, simulator=True)
        try:
            printers = manager.discover(timeout=1.0)
            if not printers:
                raise SystemExit("the simulator discovered no printer")
            printer = manager.printer(printers[0].id)
            info = printer.print(
                reyin.Document.label(
                    template, data=[{"name": "Ada"}, {"name": "Grace"}]
                )
            )
            print(f"template-print: {info.labels_confirmed} labels {info.state}")
            if info.state != "completed" or info.labels_confirmed != 2:
                raise SystemExit(1)
        finally:
            manager.close()


if __name__ == "__main__":
    main()
