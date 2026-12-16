"""Blocking facade.

Every call detaches the GIL while the Rust engine works, so other Python threads
keep running during discovery, printing and waits. Use the asyncio facade when
the caller itself owns an event loop.
"""

from __future__ import annotations

import json
import os
from collections.abc import Iterator
from typing import Any, Mapping

from . import _native
from ._document import Document
from ._errors import ReyinError, call, stream_overflow_error
from ._types import (
    Capabilities,
    JobCanceled,
    JobCompleted,
    JobFailed,
    JobInfo,
    PrintOptions,
    PrinterInfo,
    PrinterStatus,
    ReyinEvent,
    Roll,
    _roll_wire,
    capabilities_from_native,
    event_from_native,
    event_job_id,
    job_info_from_native,
    media_profile_to_wire,
    printer_info_from_native,
    status_from_native,
    terminal_event,
)

_TERMINAL_EVENTS = (JobCompleted, JobFailed, JobCanceled)


def _options_json(options: PrintOptions | None) -> str:
    return (options or PrintOptions()).to_json()


def _roll_json(roll: Roll) -> str:
    return json.dumps(_roll_wire(roll), separators=(",", ":"))


class _SyncStream:
    """A blocking iterator over native engine events."""

    def __init__(self, stream: _native.EventStream, job: str | None = None) -> None:
        self._stream = stream
        self._job = job

    def __iter__(self) -> _SyncStream:
        return self

    def __next__(self) -> ReyinEvent:
        while True:
            raw = call(self._stream.recv)
            if raw is None:
                if self._stream.lagged:
                    raise stream_overflow_error()
                raise StopIteration
            if self._job is not None and event_job_id(raw) != self._job:
                continue
            try:
                return event_from_native(raw)
            except Exception as error:
                raise ReyinError(
                    "E_INTERNAL", f"native event could not be decoded: {error}"
                ) from None

    def close(self) -> None:
        self._stream.close()

    def __del__(self) -> None:
        try:
            self.close()
        except Exception:
            pass


class Manager:
    """A blocking Reyin manager.

    The constructor opens the engine immediately::

        mgr = reyin.sync.Manager(data_dir="~/.reyin")
    """

    def __init__(
        self,
        data_dir: str | os.PathLike[str] = "~/.reyin",
        *,
        simulator: bool = False,
        pdf_input: bool = False,
    ) -> None:
        # pdf_input=True accepts PDF documents. It is off by default: PDF is
        # parsed in this process with no sandbox (a documented known issue).
        path = os.path.expanduser(os.fspath(data_dir))
        self._native = call(_native.Manager.create, path, simulator, pdf_input)

    def discover(self, timeout: float = 5.0) -> list[PrinterInfo]:
        """Discover printers, waiting up to timeout seconds."""
        raw = call(self._native.discover, timeout)
        return [printer_info_from_native(item) for item in raw]

    def printers(self) -> list[PrinterInfo]:
        """Every printer in the journal, present or not."""
        raw = call(self._native.printers)
        return [printer_info_from_native(item) for item in raw]

    def printer(self, id: str) -> Printer:
        """Resolve a known printer by id."""
        return Printer(call(self._native.printer, id))

    def job(self, id: str) -> Job:
        """Resolve a journaled job by id."""
        return Job(call(self._native.job, id))

    def jobs(
        self,
        *,
        printer: str | None = None,
        states: list[str] | None = None,
        limit: int = 50,
        before: str | None = None,
    ) -> list[JobInfo]:
        """Query journaled jobs, newest first."""
        raw = call(self._native.jobs, printer, states, limit, before)
        return [job_info_from_native(item) for item in raw]

    def job_info(self, id: str) -> JobInfo:
        """One job snapshot without waiting."""
        return job_info_from_native(call(self._native.job_info, id))

    def job_wait(self, id: str) -> JobInfo:
        """Wait until the job reaches a terminal state."""
        return job_info_from_native(call(self._native.job_wait, id))

    def job_cancel(self, id: str) -> None:
        """Cancel a journaled job."""
        call(self._native.job_cancel, id)

    def job_hold(self, id: str) -> None:
        """Hold a journaled job."""
        call(self._native.job_hold, id)

    def job_release(self, id: str) -> None:
        """Release a held job."""
        call(self._native.job_release, id)

    def job_resume(
        self, id: str, from_label: int | None = None, *, skip: bool = False
    ) -> None:
        """Resume a paused job from the first unconfirmed label, a label, or after it."""
        call(self._native.job_resume, id, from_label, skip)

    def events(self) -> Iterator[ReyinEvent]:
        """Engine events (printer and job lifecycle), as a blocking iterator.

        The subscription is created immediately, so events published after this
        call are not lost; call close() on the iterator (or iterate to
        exhaustion) to release it.
        """
        return _SyncStream(call(self._native.events))

    def close(self) -> None:
        """Shut the engine down. Repeated calls are safe."""
        call(self._native.close)

    def __enter__(self) -> Manager:
        return self

    def __exit__(
        self,
        exc_type: object,
        exc_value: object,
        traceback: object,
    ) -> None:
        self.close()


class Printer:
    """A blocking printer handle."""

    def __init__(self, native: _native.Printer) -> None:
        self._native = native

    @property
    def id(self) -> str:
        """The stable printer id."""
        return self._native.id

    def info(self) -> PrinterInfo:
        """Name, profile, address and last known state."""
        return printer_info_from_native(call(self._native.info))

    def status(self) -> PrinterStatus:
        """Live status, or the last known one when the link is down."""
        return status_from_native(call(self._native.status))

    def capabilities(self) -> Capabilities:
        """Resolve effective driver and profile capabilities."""
        return capabilities_from_native(call(self._native.capabilities))

    def active_media(self, roll: Roll = "main") -> dict[str, Any] | None:
        """The media profile assigned to a roll, if any."""
        return call(self._native.active_media, _roll_json(roll))

    def set_media(
        self, media: Mapping[str, Any] | Any, *, roll: Roll = "main"
    ) -> None:
        """Assign and persist a media profile (a schema MediaProfile or its dict)."""
        call(self._native.set_media, _roll_json(roll), media_profile_to_wire(media))

    def apply_settings(self, options: PrintOptions) -> None:
        """Resolve, write and persist printer settings."""
        call(self._native.apply_settings, options.to_json())

    def calibrate(self) -> int | None:
        """Calibrate media sensors; the measured label length in micrometres."""
        return call(self._native.calibrate)

    def identify(self) -> None:
        """Print an identify label or flash a light."""
        call(self._native.identify)

    def submit(
        self,
        document: Document,
        options: PrintOptions | None = None,
        *,
        title: str = "",
        hold: bool = False,
    ) -> Job:
        """Submit a document and return the queued job."""
        return Job(
            call(
                self._native.submit,
                document._native,
                _options_json(options),
                title,
                hold,
            )
        )

    def print(
        self, document: Document, options: PrintOptions | None = None
    ) -> JobInfo:
        """Submit a document and wait until the job is terminal."""
        return job_info_from_native(
            call(self._native.print, document._native, _options_json(options))
        )


class Job:
    """A blocking job handle."""

    def __init__(self, native: _native.Job) -> None:
        self._native = native

    @property
    def id(self) -> str:
        """The job id."""
        return self._native.id

    def info(self) -> JobInfo:
        """The current snapshot."""
        return job_info_from_native(call(self._native.info))

    def wait(self) -> JobInfo:
        """Wait until the job reaches a terminal state."""
        return job_info_from_native(call(self._native.wait))

    def cancel(self) -> None:
        """Cancel the job."""
        call(self._native.cancel)

    def hold(self) -> None:
        """Hold the job."""
        call(self._native.hold)

    def release(self) -> None:
        """Release a held job."""
        call(self._native.release)

    def resume(
        self, from_label: int | None = None, *, skip: bool = False
    ) -> None:
        """Resume a paused job from the first unconfirmed label, a label, or after it."""
        call(self._native.resume, from_label, skip)

    def events(self) -> Iterator[ReyinEvent]:
        """This job's lifecycle events, as a blocking iterator.

        If the job is already terminal the iterator yields one synthetic terminal
        event and stops, so a subscriber never hangs on a finished job.
        """
        return self._events()

    def _events(self) -> Iterator[ReyinEvent]:
        info = self.info()
        if info.terminal:
            yield terminal_event(info)
            return
        iterator = _SyncStream(call(self._native.events), self.id)
        try:
            # The broadcast bus has no replay: a terminal event published between
            # the first snapshot and this subscription would be lost, so re-check
            # after subscribing before waiting for live events.
            subscribed_info = self.info()
            if subscribed_info.terminal:
                yield terminal_event(subscribed_info)
                return
            for event in iterator:
                yield event
                if isinstance(event, _TERMINAL_EVENTS):
                    return
            terminal = self._terminal_snapshot()
            if terminal is not None:
                yield terminal
        except ReyinError:
            # Bus overflow closes the stream; the journal is the durable record,
            # so a synthetic terminal event keeps a finished job observable.
            terminal = self._terminal_snapshot()
            if terminal is not None:
                yield terminal
                return
            raise
        finally:
            iterator.close()

    def _terminal_snapshot(self) -> ReyinEvent | None:
        try:
            info = self.info()
        except ReyinError:
            return None
        return terminal_event(info) if info.terminal else None
