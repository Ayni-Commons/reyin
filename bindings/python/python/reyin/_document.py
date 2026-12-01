"""Job documents: image, PDF, raw-command and label-document inputs."""

from __future__ import annotations

import builtins
import json
import os
from typing import Any, Mapping, Sequence

from . import _native
from ._errors import call
from ._generated import LabelDocument


class Document:
    """A job document.

    Build one with png(), jpeg(), pdf(), pwg(), urf(), raw(), bytes(),
    detect() or label(). The instance is opaque; submit it with a printer.
    """

    __slots__ = ("_native",)

    def __init__(self, native: _native.Document) -> None:
        self._native = native

    def __repr__(self) -> str:
        return repr(self._native)

    @staticmethod
    def png(path: str | os.PathLike[str]) -> Document:
        """A PNG file."""
        return Document(call(_native.Document.path, "png", os.fspath(path)))

    @staticmethod
    def jpeg(path: str | os.PathLike[str]) -> Document:
        """A JPEG file."""
        return Document(call(_native.Document.path, "jpeg", os.fspath(path)))

    @staticmethod
    def pdf(path: str | os.PathLike[str]) -> Document:
        """A PDF file."""
        return Document(call(_native.Document.path, "pdf", os.fspath(path)))

    @staticmethod
    def pwg(path: str | os.PathLike[str]) -> Document:
        """A PWG Raster file."""
        return Document(call(_native.Document.path, "pwg-raster", os.fspath(path)))

    @staticmethod
    def urf(path: str | os.PathLike[str]) -> Document:
        """An Apple URF raster file."""
        return Document(call(_native.Document.path, "urf", os.fspath(path)))

    @staticmethod
    def detect(path: str | os.PathLike[str]) -> Document:
        """A file whose format is detected from its content."""
        return Document(call(_native.Document.detect, os.fspath(path)))

    @staticmethod
    def raw(path: str | os.PathLike[str], language: str = "zpl") -> Document:
        """A file of raw printer commands (zpl, epl, tspl, cpcl, escpos, ...)."""
        return Document(call(_native.Document.raw, os.fspath(path), language))

    @staticmethod
    def bytes(data: builtins.bytes, format: str = "png") -> Document:
        """In-memory bytes with an explicit format (png, jpeg, pwg-raster, urf, pdf)."""
        return Document(call(_native.Document.bytes, format, data))

    @staticmethod
    def raw_bytes(data: builtins.bytes, language: str = "zpl") -> Document:
        """In-memory raw printer commands."""
        return Document(call(_native.Document.raw_bytes, language, data))

    @staticmethod
    def label(
        document: LabelDocument | Mapping[str, Any],
        data: Sequence[Mapping[str, Any]] | None = None,
    ) -> Document:
        """A label document (label.json) and optional data-merge records.

        Pass a generated reyin.schema.LabelDocument or a wire-shaped mapping;
        each record becomes one label.
        """
        if isinstance(document, LabelDocument):
            document_json = document.to_json()
        else:
            document_json = json.dumps(dict(document), separators=(",", ":"))
        records_json: str | None = None
        if data is not None:
            records_json = json.dumps(
                [dict(record) for record in data], separators=(",", ":")
            )
        return Document(call(_native.Document.label, document_json, records_json))
