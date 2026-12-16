"""Asyncio facade.

Every native call is blocking and detaches the GIL, so the facade runs it on a
worker thread with asyncio.to_thread. That keeps the event loop responsive and
means cancellation abandons the wait but cannot interrupt a call already inside
the Rust engine. Event streams use a small daemon pump thread and an asyncio
queue; closing the iterator (or the enclosing async for) closes the native
subscription.
"""

from __future__ import annotations

import asyncio
import json
import os
import threading
from collections.abc import AsyncIterator
from typing import Any, Mapping, cast

from . import _native
from ._document import Document
from ._errors import ReyinError, _translate, call_async, stream_overflow_error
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
# The core event bus is bounded at 1024 events; the asyncio bridge keeps the
# same bound so a slow consumer cannot turn it into unbounded memory.
_EVENT_QUEUE_CAPACITY = 1024


def _options_json(options: PrintOptions | None) -> str:
    return (options or PrintOptions()).to_json()


def _roll_json(roll: Roll) -> str:
    return json.dumps(_roll_wire(roll), separators=(",", ":"))


class _PumpState:
    """State shared by the pump thread and the event loop."""

    __slots__ = (
        "stream",
        "job",
        "loop",
        "queue",
        "stop",
        "ended",
        "failed",
        "overflow",
    )

    def __init__(
        self,
        stream: _native.EventStream,
        job: str | None,
        loop: asyncio.AbstractEventLoop,
        queue: "asyncio.Queue[object]",
        stop: threading.Event,
    ) -> None:
        self.stream = stream
        self.job = job
        self.loop = loop
        self.queue = queue
        self.stop = stop
        self.ended = False
        self.failed: ReyinError | None = None
        self.overflow = False


def _enqueue(state: _PumpState, item: object) -> None:
    """Event-loop callback: put one event, terminating explicitly on overflow."""
    if state.failed is not None or state.ended:
        return
    try:
        state.queue.put_nowait(item)
    except asyncio.QueueFull:
        state.overflow = True
        state.failed = stream_overflow_error()
        state.stop.set()
        try:
            state.stream.close()
        except Exception:
            pass


def _finish(state: _PumpState) -> None:
    """Event-loop callback: the pump stopped for good."""
    if state.failed is None and getattr(state.stream, "lagged", False):
        state.failed = stream_overflow_error()
    state.ended = True


def _pump_events(state: _PumpState) -> None:
    def offer(item: object) -> None:
        try:
            state.loop.call_soon_threadsafe(_enqueue, state, item)
        except RuntimeError:
            # The event loop closed while the pump was draining; nothing to do.
            pass

    try:
        while not state.stop.is_set():
            raw = state.stream.recv(0.1)
            if raw is None:
                # recv() returns None for a timeout as well as for closure; only
                # closure/lag stops the pump, otherwise idle periods would end
                # the stream after one poll slice.
                if state.stop.is_set():
                    break
                if state.stream.lagged:
                    state.failed = stream_overflow_error()
                    break
                if state.stream.closed:
                    break
                continue
            if state.job is not None and event_job_id(raw) != state.job:
                continue
            try:
                event = event_from_native(raw)
            except Exception as error:
                state.failed = ReyinError(
                    "E_INTERNAL", f"native event could not be decoded: {error}"
                )
                break
            offer(event)
    except _native.ReyinError as error:
        state.failed = _translate(error)
    except Exception as error:
        state.failed = ReyinError("E_INTERNAL", f"event pump failed: {error}")
    finally:
        try:
            state.loop.call_soon_threadsafe(_finish, state)
        except RuntimeError:
            pass


class _AsyncStream:
    """An async iterator over native engine events with bounded buffering."""

    def __init__(
        self,
        stream: _native.EventStream,
        job: str | None = None,
        *,
        capacity: int = _EVENT_QUEUE_CAPACITY,
    ) -> None:
        self._state = _PumpState(
            stream,
            job,
            asyncio.get_running_loop(),
            asyncio.Queue(maxsize=capacity),
            threading.Event(),
        )
        self._thread = threading.Thread(
            target=_pump_events,
            args=(self._state,),
            name="reyin-events",
            daemon=True,
        )
        self._thread.start()

    def __aiter__(self) -> _AsyncStream:
        return self

    async def __anext__(self) -> ReyinEvent:
        state = self._state
        while True:
            if state.failed is not None:
                raise state.failed
            if state.ended and state.queue.empty():
                raise StopAsyncIteration
            try:
                item = await asyncio.wait_for(state.queue.get(), timeout=0.1)
            except asyncio.TimeoutError:
                continue
            return cast(ReyinEvent, item)

    async def aclose(self) -> None:
        self._state.stop.set()
        await asyncio.to_thread(self._state.stream.close)
        if self._thread.is_alive():
            await asyncio.to_thread(self._thread.join, 2.0)

    def __del__(self) -> None:
        try:
            self._state.stop.set()
            self._state.stream.close()
        except Exception:
            pass


class Manager:
    """An asynchronous Reyin manager.

    Create it with await Manager.create(data_dir, simulator=False). Use it as an
    async context manager to guarantee shutdown.
    """

    def __init__(self, native: _native.Manager) -> None:
        self._native = native

    @classmethod
    async def create(
        cls,
        data_dir: str | os.PathLike[str] = "~/.reyin",
        *,
        simulator: bool = False,
        pdf_input: bool = False,
    ) -> Manager:
        """Open the engine, journal and providers under data_dir.

        simulator=True registers one in-process ZPL printer and is meant for
        tests and demos. pdf_input=True accepts PDF documents; it is off by
        default because PDF is parsed in this process with no sandbox (a
        known limitation).
        """
        path = os.path.expanduser(os.fspath(data_dir))
        native = await call_async(_native.Manager.create, path, simulator, pdf_input)
        return cls(native)

    async def discover(self, *, timeout: float = 5.0) -> list[PrinterInfo]:
        """Discover printers, waiting up to timeout seconds."""
        raw = await call_async(self._native.discover, timeout)
        return [printer_info_from_native(item) for item in raw]

    async def printers(self) -> list[PrinterInfo]:
        """Every printer in the journal, present or not."""
        raw = await call_async(self._native.printers)
        return [printer_info_from_native(item) for item in raw]

    async def printer(self, id: str) -> Printer:
        """Resolve a known printer by id."""
        native = await call_async(self._native.printer, id)
        return Printer(native)

    async def job(self, id: str) -> Job:
        """Resolve a journaled job by id."""
        native = await call_async(self._native.job, id)
        return Job(native)

    async def jobs(
        self,
        *,
        printer: str | None = None,
        states: list[str] | None = None,
        limit: int = 50,
        before: str | None = None,
    ) -> list[JobInfo]:
        """Query journaled jobs, newest first."""
        raw = await call_async(self._native.jobs, printer, states, limit, before)
        return [job_info_from_native(item) for item in raw]

    async def job_info(self, id: str) -> JobInfo:
        """One job snapshot without waiting."""
        return job_info_from_native(await call_async(self._native.job_info, id))

    async def job_wait(self, id: str) -> JobInfo:
        """Wait until the job reaches a terminal state."""
        return job_info_from_native(await call_async(self._native.job_wait, id))

    async def job_cancel(self, id: str) -> None:
        """Cancel a journaled job."""
        await call_async(self._native.job_cancel, id)

    async def job_hold(self, id: str) -> None:
        """Hold a journaled job."""
        await call_async(self._native.job_hold, id)

    async def job_release(self, id: str) -> None:
        """Release a held job."""
        await call_async(self._native.job_release, id)

    async def job_resume(
        self, id: str, from_label: int | None = None, *, skip: bool = False
    ) -> None:
        """Resume a paused job from the first unconfirmed label, a label, or after it."""
        await call_async(self._native.job_resume, id, from_label, skip)

    def events(self) -> AsyncIterator[ReyinEvent]:
        """Engine events (printer and job lifecycle), as an async iterator.

        The subscription is created immediately, so events published after this
        call are not lost; close the iterator (or let the async for finish) to
        release it.
        """
        return _AsyncStream(self._native.events())

    async def close(self) -> None:
        """Shut the engine down. Repeated calls are safe."""
        await call_async(self._native.close)

    async def __aenter__(self) -> Manager:
        return self

    async def __aexit__(
        self,
        exc_type: object,
        exc_value: object,
        traceback: object,
    ) -> None:
        await self.close()


class Printer:
    """An asynchronous printer handle."""

    def __init__(self, native: _native.Printer) -> None:
        self._native = native

    @property
    def id(self) -> str:
        """The stable printer id."""
        return self._native.id

    async def info(self) -> PrinterInfo:
        """Name, profile, address and last known state."""
        return printer_info_from_native(await call_async(self._native.info))

    async def status(self) -> PrinterStatus:
        """Live status, or the last known one when the link is down."""
        return status_from_native(await call_async(self._native.status))

    async def capabilities(self) -> Capabilities:
        """Resolve effective driver and profile capabilities."""
        return capabilities_from_native(await call_async(self._native.capabilities))

    async def active_media(self, roll: Roll = "main") -> dict[str, Any] | None:
        """The media profile assigned to a roll, if any."""
        return await call_async(self._native.active_media, _roll_json(roll))

    async def set_media(
        self, media: Mapping[str, Any] | Any, *, roll: Roll = "main"
    ) -> None:
        """Assign and persist a media profile (a schema MediaProfile or its dict)."""
        await call_async(
            self._native.set_media, _roll_json(roll), media_profile_to_wire(media)
        )

    async def apply_settings(self, options: PrintOptions) -> None:
        """Resolve, write and persist printer settings."""
        await call_async(self._native.apply_settings, options.to_json())

    async def calibrate(self) -> int | None:
        """Calibrate media sensors; the measured label length in micrometres."""
        return await call_async(self._native.calibrate)

    async def identify(self) -> None:
        """Print an identify label or flash a light."""
        await call_async(self._native.identify)

    async def submit(
        self,
        document: Document,
        options: PrintOptions | None = None,
        *,
        title: str = "",
        hold: bool = False,
    ) -> Job:
        """Submit a document and return the queued job."""
        native = await call_async(
            self._native.submit,
            document._native,
            _options_json(options),
            title,
            hold,
        )
        return Job(native)

    async def print(
        self, document: Document, options: PrintOptions | None = None
    ) -> JobInfo:
        """Submit a document and wait until the job is terminal."""
        return job_info_from_native(
            await call_async(self._native.print, document._native, _options_json(options))
        )


class Job:
    """An asynchronous job handle."""

    def __init__(self, native: _native.Job) -> None:
        self._native = native

    @property
    def id(self) -> str:
        """The job id."""
        return self._native.id

    async def info(self) -> JobInfo:
        """The current snapshot."""
        return job_info_from_native(await call_async(self._native.info))

    async def wait(self) -> JobInfo:
        """Wait until the job reaches a terminal state."""
        return job_info_from_native(await call_async(self._native.wait))

    async def cancel(self) -> None:
        """Cancel the job."""
        await call_async(self._native.cancel)

    async def hold(self) -> None:
        """Hold the job."""
        await call_async(self._native.hold)

    async def release(self) -> None:
        """Release a held job."""
        await call_async(self._native.release)

    async def resume(
        self, from_label: int | None = None, *, skip: bool = False
    ) -> None:
        """Resume a paused job from the first unconfirmed label, a label, or after it."""
        await call_async(self._native.resume, from_label, skip)

    def events(self) -> AsyncIterator[ReyinEvent]:
        """This job's lifecycle events, as an async iterator.

        If the job is already terminal the iterator yields one synthetic terminal
        event and stops, so a subscriber never hangs on a finished job.
        """
        return self._events()

    async def _events(self) -> AsyncIterator[ReyinEvent]:
        info = await self.info()
        if info.terminal:
            yield terminal_event(info)
            return
        iterator = _AsyncStream(await call_async(self._native.events), self.id)
        try:
            # The broadcast bus has no replay: a terminal event published between
            # the first snapshot and this subscription would be lost, so re-check
            # after subscribing before waiting for live events.
            subscribed_info = await self.info()
            if subscribed_info.terminal:
                yield terminal_event(subscribed_info)
                return
            async for event in iterator:
                yield event
                if isinstance(event, _TERMINAL_EVENTS):
                    return
            terminal = await self._terminal_snapshot()
            if terminal is not None:
                yield terminal
        except ReyinError:
            # Bus overflow closes the stream; the journal is the durable record,
            # so a synthetic terminal event keeps a finished job observable.
            terminal = await self._terminal_snapshot()
            if terminal is not None:
                yield terminal
                return
            raise
        finally:
            await iterator.aclose()

    async def _terminal_snapshot(self) -> ReyinEvent | None:
        try:
            info = await self.info()
        except ReyinError:
            return None
        return terminal_event(info) if info.terminal else None
