"""The console script entry point."""

from __future__ import annotations

import pathlib

from pytest import CaptureFixture

import reyin
from reyin.cli import main


def test_version_command(tmp_path: pathlib.Path, capsys: CaptureFixture[str]) -> None:
    code = main(["--data-dir", str(tmp_path / "data"), "version"])
    assert code == 0
    assert capsys.readouterr().out.strip() == reyin.version()


def test_print_command_on_the_simulator(
    tmp_path: pathlib.Path,
    png_fixture: pathlib.Path,
    capsys: CaptureFixture[str],
) -> None:
    code = main(
        [
            "--data-dir",
            str(tmp_path / "data"),
            "--simulator",
            "print",
            str(png_fixture),
        ]
    )
    assert code == 0
    out = capsys.readouterr().out.strip().split("\t")
    assert len(out) == 2
    assert out[1] == "completed"


def test_discover_command_on_the_simulator(
    tmp_path: pathlib.Path, capsys: CaptureFixture[str]
) -> None:
    code = main(
        ["--data-dir", str(tmp_path / "data"), "--simulator", "discover", "--timeout", "1"]
    )
    assert code == 0
    assert capsys.readouterr().out.strip()
