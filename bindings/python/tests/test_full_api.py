"""Documented-API coverage beyond the basic print path."""

from __future__ import annotations

import pathlib

import pytest

import reyin

FIXTURES = pathlib.Path(__file__).resolve().parents[3] / "tests" / "fixtures" / "inputs"


def media_profile() -> reyin.schema.MediaProfile:
    return reyin.schema.MediaProfile(
        schema_version=1,
        id="pytest-50x40",
        name="pytest 50x40",
        kind="die-cut",
        size=reyin.schema.MediaSize(width=50_000, length=40_000),
        labels_across=1,
        column_gap=0,
        corner_radius=0,
        margins=reyin.schema.Margins(top=0, right=0, bottom=0, left=0),
        dpi="use-printer",
        options=reyin.schema.PrintOptions(),
    )


def test_printer_media_settings_and_inspection(
    simulator_printer: reyin.sync.Printer,
) -> None:
    simulator_printer.set_media(media_profile())
    active = simulator_printer.active_media("main")
    assert active is not None
    assert active["name"] == "pytest 50x40"
    assert active["kind"] == "die-cut"

    simulator_printer.apply_settings(
        reyin.PrintOptions(copies=1, media_size=reyin.MediaSize(50_000, 40_000))
    )
    measured = simulator_printer.calibrate()
    assert measured is None or measured > 0
    simulator_printer.identify()
    assert simulator_printer.status().state in {"idle", "processing", "stopped"}


def test_job_control_hold_release_cancel_resume(
    simulator_printer: reyin.sync.Printer,
    png_fixture: pathlib.Path,
) -> None:
    document = reyin.Document.png(png_fixture)
    held = simulator_printer.submit(document, hold=True)
    assert held.info().state == "held"
    held.release()
    assert held.wait().state == "completed"

    cancelled = simulator_printer.submit(document)
    cancelled.cancel()
    assert cancelled.wait().state == "canceled"

    running = simulator_printer.submit(document)
    # resume() is only valid for a paused job; the simulator job is processing
    # or already complete, so the binding must report a typed error either way.
    with pytest.raises(reyin.ReyinError):
        running.resume()
    assert running.wait().state in {"completed", "canceled", "failed"}


def test_all_document_constructors_reach_the_printer(
    simulator_printer: reyin.sync.Printer,
    tmp_path: pathlib.Path,
) -> None:
    raw_path = tmp_path / "label.zpl"
    raw_path.write_bytes(b"^XA^XZ")
    png = FIXTURES / "gradient_400x300.png"
    options = reyin.PrintOptions(copies=1)

    documents = [
        ("png", reyin.Document.png(png)),
        ("jpeg", reyin.Document.jpeg(FIXTURES / "gradient_400x300.jpg")),
        ("pwg", reyin.Document.pwg(FIXTURES / "black1_203dpi_2x1in.pwg")),
        ("detect", reyin.Document.detect(png)),
        ("bytes", reyin.Document.bytes(png.read_bytes(), format="png")),
        ("raw", reyin.Document.raw(raw_path, language="zpl")),
        ("raw_bytes", reyin.Document.raw_bytes(b"^XA^XZ", language="zpl")),
    ]
    for name, document in documents:
        info = simulator_printer.print(document, options)
        assert info.state == "completed", f"{name}: {info.state} {info.error}"

    # URF is 300 dpi; this 203 dpi ZPL simulator cannot render it. The binding
    # must report the failure as a typed job/error code, not crash.
    urf = simulator_printer.print(
        reyin.Document.urf(FIXTURES / "sgray8_300dpi_2x1in.urf"), options
    )
    assert urf.state == "failed"
    assert urf.error == "E_INVALID_DOCUMENT"


def test_pdf_input_is_off_by_default_and_renders_when_turned_on(
    simulator_printer: reyin.sync.Printer,
    tmp_path: pathlib.Path,
) -> None:
    """PDF input is off by default: PDF needs pdf_input=True."""
    pdf = reyin.Document.pdf(FIXTURES / "vector_2x1in.pdf")
    options = reyin.PrintOptions(copies=1)
    with pytest.raises(reyin.ReyinError) as caught:
        simulator_printer.print(pdf, options)
    assert caught.value.code == "E_UNSUPPORTED_FORMAT"
    assert "pdf_input" in str(caught.value)

    manager = reyin.sync.Manager(tmp_path, simulator=True, pdf_input=True)
    try:
        printers = manager.discover(timeout=1.0)
        info = manager.printer(printers[0].id).print(
            reyin.Document.pdf(FIXTURES / "vector_2x1in.pdf"), options
        )
        assert info.state == "completed", f"{info.state} {info.error}"
    finally:
        manager.close()
