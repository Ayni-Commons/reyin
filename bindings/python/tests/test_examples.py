"""The examples end on the simulator: each runs as a script and exits cleanly."""

from __future__ import annotations

import pathlib
import subprocess
import sys

EXAMPLES = pathlib.Path(__file__).resolve().parents[1] / "examples"


def run(name: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(EXAMPLES / name)],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )


def test_full_api_example() -> None:
    result = run("full_api.py")
    assert result.returncode == 0, result.stderr
    assert "full python API ok" in result.stdout


def test_print_template_example() -> None:
    result = run("print_template.py")
    assert result.returncode == 0, result.stderr
    assert "template-print: 2 labels completed" in result.stdout
