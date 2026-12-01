"""Dataclass, schema-model and QR tests."""

from __future__ import annotations

import dataclasses
import json
import pathlib
import subprocess
import sys

import pytest

import reyin

GENERATOR: pathlib.Path = pathlib.Path(__file__).resolve().parents[1] / "generate_dataclasses.py"


def test_print_options_serialize_to_the_wire_shape() -> None:
    options = reyin.PrintOptions(
        copies=2,
        darkness_pct=70,
        media_size=reyin.MediaSize(width_um=50_000, length_um=40_000),
        resolution=reyin.Dpi(203, 203),
        roll=2,
        dither=reyin.ThresholdDither(128),
        orientation=90,
        media_tracking="gap",
        scaling="fit",
    )
    wire = json.loads(options.to_json())
    assert wire == {
        "copies": 2,
        "darknessPct": 70,
        "mediaSize": {"width": 50_000, "length": 40_000},
        "resolution": {"x": 203, "y": 203},
        "roll": {"index": 2},
        "dither": {"threshold": {"level": 128}},
        "orientation": 90,
        "mediaTracking": "gap",
        "scaling": "fit",
    }


@pytest.mark.parametrize(
    "values",
    [
        {"darkness_pct": 101},
        {"darkness_pct": -1},
        {"copies": 0},
        {"orientation": 45},
        {"label_mode": "nope"},
        {"roll": True},
    ],
)
def test_print_options_reject_invalid_values(values: dict[str, object]) -> None:
    with pytest.raises(ValueError):
        reyin.PrintOptions(**values)  # type: ignore[arg-type]


def test_media_size_validation() -> None:
    with pytest.raises(ValueError):
        reyin.MediaSize(width_um=0)
    with pytest.raises(ValueError):
        reyin.MediaSize(width_um=10, length_um=0)


def test_reyin_error_fields() -> None:
    error = reyin.ReyinError("E_TEST", "boom", True)
    assert error.code == "E_TEST"
    assert error.retryable is True
    assert str(error) == "boom"


def test_generated_module_is_current() -> None:
    result = subprocess.run(
        [sys.executable, str(GENERATOR), "--check"],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert result.returncode == 0, result.stderr


def test_generated_models_are_frozen_and_wire_shaped() -> None:
    media = reyin.schema.LabelMedia(
        size=reyin.schema.MediaSize(width=50_000),
        kind="die-cut",
        dpi="use-printer",
    )
    document = reyin.schema.LabelDocument(
        schema_version=1,
        id="01ARZ3NDEKTSV4RRFFQ69G5FAV",
        name="Example",
        media=media,
        meta=reyin.schema.DocumentMeta(
            created="2026-01-01T00:00:00Z",
            modified="2026-01-01T00:00:00Z",
        ),
    )
    wire = document.to_dict()
    assert wire["schemaVersion"] == 1
    assert wire["media"] == {
        "size": {"width": 50_000},
        "kind": "die-cut",
        "dpi": "use-printer",
    }
    assert json.loads(document.to_json()) == wire
    with pytest.raises(dataclasses.FrozenInstanceError):
        media.kind = "continuous"  # type: ignore[misc]


def test_document_label_accepts_generated_models(tmp_path: pathlib.Path) -> None:
    document = reyin.schema.LabelDocument(
        schema_version=1,
        id="01ARZ3NDEKTSV4RRFFQ69G5FAV",
        name="Example",
        media=reyin.schema.LabelMedia(
            size=reyin.schema.MediaSize(width=50_000, length=40_000),
            kind="die-cut",
            dpi="use-printer",
        ),
        meta=reyin.schema.DocumentMeta(
            created="2026-01-01T00:00:00Z",
            modified="2026-01-01T00:00:00Z",
        ),
    )
    native = reyin.Document.label(document)
    assert repr(native)


def test_qr_fit_returns_a_typed_result() -> None:
    result = reyin.qr.fit(
        reyin.qr.Wifi(ssid="Office", password="secret123"), size_mm=25, dpi=203
    )
    assert isinstance(result, reyin.qr.Fits)
    assert result.version >= 1
    assert result.ecc in {"L", "M", "Q", "H"}
    assert result.module_dots >= 3
    assert result.size_um > 0


def test_qr_fit_reports_too_large_with_suggestions() -> None:
    payload = reyin.qr.Text("x" * 1200)
    result = reyin.qr.fit(payload, size_mm=10, dpi=203)
    assert isinstance(result, (reyin.qr.TooLarge, reyin.qr.FitsOnlyAtL))
    assert result.suggestions


def test_qr_payload_validation_is_reported() -> None:
    with pytest.raises(reyin.ReyinError) as caught:
        reyin.qr.fit(reyin.qr.Wifi(ssid="Office", password="short"), size_mm=25)
    assert caught.value.code == "E_INVALID_DOCUMENT"


def test_qr_rendering_exports_svg_and_png() -> None:
    payload = reyin.qr.Url("https://example.com/labels")
    svg = reyin.qr.to_svg(payload)
    assert svg.startswith("<svg")
    png = reyin.qr.to_png(payload)
    assert png.startswith(b"\x89PNG\r\n\x1a\n")


def test_qr_ecc_l_is_accepted() -> None:
    result = reyin.qr.fit(reyin.qr.Text("hello"), size_mm=25, ecc_min="L")
    assert isinstance(result, reyin.qr.Fits)
    assert result.ecc == "L"
    with pytest.raises(ValueError):
        reyin.qr.fit(reyin.qr.Text("hello"), size_mm=25, ecc_min="X")
