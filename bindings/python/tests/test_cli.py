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


def test_print_pdf_needs_the_pdf_input_flag(
    tmp_path: pathlib.Path, capsys: CaptureFixture[str]
) -> None:
    """SE-AR1: --pdf-input turns PDF input on; without it the PDF is refused."""
    pdf = pathlib.Path(__file__).resolve().parents[3] / "tests/fixtures/inputs/vector_2x1in.pdf"
    args = ["print", str(pdf), "--format", "pdf"]
    args += ["--media-width-mm", "51", "--media-length-mm", "25"]
    off = main(["--data-dir", str(tmp_path / "off"), "--simulator", *args])
    assert off != 0
    assert "PDF input is off" in capsys.readouterr().err
    on = main(["--data-dir", str(tmp_path / "on"), "--simulator", "--pdf-input", *args])
    assert on == 0
    assert capsys.readouterr().out.strip().split("\t")[1] == "completed"
