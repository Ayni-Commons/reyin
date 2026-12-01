"""Reyin Python binding: print labels to thermal printers.

The package exposes two facades over one native engine:

* asynchronous: mgr = await reyin.Manager.create(...) then await methods;
* blocking: reyin.sync.Manager(...) for scripts and worker threads.

Errors raise ReyinError(code, message, retryable). The GIL is released during
all blocking Rust work.
"""

from __future__ import annotations

from . import _generated as schema
from . import _native, qr, sync
from ._async import Job, Manager, Printer
from ._document import Document
from ._errors import ReyinError
from ._generated import (
    DeviceProfile,
    LabelDocument,
    MediaProfile,
)
from ._types import (
    Capabilities,
    Dpi,
    Dither,
    IntRange,
    JobCanceled,
    JobCompleted,
    JobFailed,
    JobInfo,
    JobPaused,
    JobProgress,
    JobQueued,
    JobReconnecting,
    JobResumed,
    JobState,
    LoadedMedia,
    MediaSize,
    PauseReason,
    PrintOptions,
    PrinterAdded,
    PrinterInfo,
    PrinterRemoved,
    PrinterState,
    PrinterStatus,
    PrinterStatusEvent,
    ReyinEvent,
    Roll,
    ThresholdDither,
)

__version__: str = _native.__version__


def version() -> str:
    """The binding version."""
    return __version__


__all__ = [
    "Capabilities",
    "DeviceProfile",
    "Dither",
    "Document",
    "Dpi",
    "IntRange",
    "Job",
    "JobCanceled",
    "JobCompleted",
    "JobFailed",
    "JobInfo",
    "JobPaused",
    "JobProgress",
    "JobQueued",
    "JobReconnecting",
    "JobResumed",
    "JobState",
    "LabelDocument",
    "LoadedMedia",
    "Manager",
    "MediaProfile",
    "MediaSize",
    "PauseReason",
    "PrintOptions",
    "Printer",
    "PrinterAdded",
    "PrinterInfo",
    "PrinterRemoved",
    "PrinterState",
    "PrinterStatus",
    "PrinterStatusEvent",
    "ReyinError",
    "ReyinEvent",
    "Roll",
    "ThresholdDither",
    "qr",
    "schema",
    "sync",
    "version",
]
