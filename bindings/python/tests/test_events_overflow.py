"""Event-stream bounds and overflow behavior."""

from __future__ import annotations

import asyncio
import pathlib
import threading
import time

import pytest

import reyin
from reyin import _async as async_module
from reyin import _native
from reyin import sync as sync_module
from reyin._async import _AsyncStream
from reyin._errors import stream_overflow_error

# The core bus holds 1024 events; each tiny simulator job emits four events
# (queued, progress, completed, plus one more status update), so this produces
# comfortably more than one bus capacity.
_FLOOD_JOBS = 320


class _FakeStream:
    """A native-EventStream-shaped test double.

    Like the native stream it reports closure after the scripted events are
    exhausted; a timeout while events remain would be a different state.
    """

    def __init__(self, events: list[dict[str, object]]) -> None:
        self.events = list(events)
        self.closed = False
        self.lagged = False

    def recv(self, timeout: float | None = None) -> dict[str, object] | None:
        if self.closed:
            return None
        if self.events:
            return self.events.pop(0)
        time.sleep(min(timeout or 0.0, 0.05))
        self.closed = True
        return None

    def close(self) -> None:
        self.closed = True


def _consume_in_thread(iterator: object, result: dict[str, object]) -> None:
    try:
        count = 0
        last: object = None
        for event in iterator:  # type: ignore[union-attr]
            count += 1
            last = event
        result["count"] = count
        result["last"] = last
    except BaseException as error:  # noqa: BLE001 - the test asserts the type
        result["error"] = error


def test_manager_event_overflow_terminates_instead_of_blocking(
    sync_manager: reyin.sync.Manager,
    simulator_printer: reyin.sync.Printer,
) -> None:
    document = reyin.Document.raw_bytes(b"^XA^XZ", language="zpl")
    events = sync_manager.events()
    for _ in range(_FLOOD_JOBS):
        simulator_printer.submit(document)

    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        terminal = len(
            sync_manager.jobs(
                states=["completed", "failed", "canceled"], limit=_FLOOD_JOBS + 10
            )
        )
        if terminal >= _FLOOD_JOBS:
            break
        time.sleep(0.1)
    assert terminal >= _FLOOD_JOBS, "the flood did not finish printing"

    result: dict[str, object] = {}
    thread = threading.Thread(target=_consume_in_thread, args=(events, result), daemon=True)
    thread.start()
    thread.join(timeout=20)
    assert not thread.is_alive(), "manager event iterator blocked after bus overflow"
    error = result.get("error")
    assert isinstance(error, reyin.ReyinError), result
    assert error.code == "E_INTERNAL"
    assert "overflow" in str(error).lower()


def test_job_native_stream_lags_instead_of_growing(
    sync_manager: reyin.sync.Manager,
    simulator_printer: reyin.sync.Printer,
) -> None:
    """The per-job broadcast receiver follows the same bounded policy."""
    document = reyin.Document.raw_bytes(b"^XA^XZ", language="zpl")
    held = simulator_printer.submit(document, hold=True)
    stream = held._native.events()  # type: ignore[attr-defined]
    try:
        for _ in range(_FLOOD_JOBS):
            simulator_printer.submit(document)
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            terminal = len(
                sync_manager.jobs(
                    states=["completed", "failed", "canceled"], limit=_FLOOD_JOBS + 10
                )
            )
            if terminal >= _FLOOD_JOBS:
                break
            time.sleep(0.1)
        assert terminal >= _FLOOD_JOBS, "the flood did not finish printing"
        assert stream.recv(0.1) is None
        assert stream.lagged is True
        assert stream.closed is True
    finally:
        stream.close()
        held.cancel()
        try:
            held.wait()
        except reyin.ReyinError:
            pass


def test_job_events_synthesizes_terminal_after_overflow(
    simulator_printer: reyin.sync.Printer,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A lagged job stream must not hide a job that finished in the journal."""
    from reyin import sync as sync_module
    from reyin._errors import stream_overflow_error

    document = reyin.Document.raw_bytes(b"^XA^XZ", language="zpl")
    held = simulator_printer.submit(document, hold=True)
    original = sync_module._SyncStream.__next__

    def overflow_after_cancel(self: object) -> object:
        held.cancel()
        held.wait()
        raise stream_overflow_error()

    monkeypatch.setattr(sync_module._SyncStream, "__next__", overflow_after_cancel)
    try:
        seen = list(held.events())
    finally:
        monkeypatch.setattr(sync_module._SyncStream, "__next__", original)
    assert seen
    assert isinstance(seen[-1], (reyin.JobCanceled, reyin.JobCompleted, reyin.JobFailed))


def test_job_events_reraises_overflow_for_a_running_job(
    simulator_printer: reyin.sync.Printer,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from reyin import sync as sync_module
    from reyin._errors import stream_overflow_error

    document = reyin.Document.raw_bytes(b"^XA^XZ", language="zpl")
    held = simulator_printer.submit(document, hold=True)
    original = sync_module._SyncStream.__next__

    def overflow(self: object) -> object:
        raise stream_overflow_error()

    monkeypatch.setattr(sync_module._SyncStream, "__next__", overflow)
    try:
        with pytest.raises(reyin.ReyinError) as caught:
            list(held.events())
        assert "overflow" in str(caught.value).lower()
    finally:
        monkeypatch.setattr(sync_module._SyncStream, "__next__", original)
        held.cancel()
        try:
            held.wait()
        except reyin.ReyinError:
            pass


def test_native_try_recv_and_zero_timeout_observe_queued_events(
    tmp_path: pathlib.Path,
) -> None:
    manager = _native.Manager.create(str(tmp_path / "data"), True)
    try:
        printer = manager.printer(manager.discover(1.0)[0]["id"])
        stream = manager.events()
        try:
            document = reyin.Document.raw_bytes(b"^XA^XZ", language="zpl")
            printer.submit(document._native, "{}")
            deadline = time.monotonic() + 10
            event = None
            while event is None and time.monotonic() < deadline:
                event = stream.try_recv()
                if event is None:
                    time.sleep(0.005)
            assert event is not None, "try_recv never returned a queued event"
            assert event["type"] == "job-queued"

            printer.submit(document._native, "{}")
            found = None
            while found is None and time.monotonic() < deadline:
                found = stream.recv(0.0)
                if found is None:
                    time.sleep(0.005)
            assert found is not None, "recv(0.0) never returned a queued event"
            assert stream.lagged is False
        finally:
            stream.close()
    finally:
        manager.close()


async def test_async_stream_queue_is_bounded_and_overflow_is_explicit() -> None:
    fake = _FakeStream(
        [{"type": "printer-added", "id": f"printer-{index}"} for index in range(10_000)]
    )
    stream = _AsyncStream(fake, capacity=4)  # type: ignore[arg-type]

    async def drain() -> None:
        while True:
            await stream.__anext__()

    try:
        with pytest.raises(reyin.ReyinError) as caught:
            await asyncio.wait_for(drain(), timeout=10)
        assert "overflow" in str(caught.value).lower()
        assert stream._state.queue.qsize() <= 4
    finally:
        await stream.aclose()


async def test_async_stream_consumes_a_bounded_batch() -> None:
    fake = _FakeStream(
        [{"type": "printer-added", "id": f"printer-{index}"} for index in range(10)]
    )
    stream = _AsyncStream(fake)  # type: ignore[arg-type]
    try:
        seen = [event async for event in stream]
        assert len(seen) == 10
        assert stream._state.queue.qsize() <= 1024
    finally:
        await stream.aclose()


async def test_async_stream_reports_unknown_event_types() -> None:
    fake = _FakeStream([{"type": "not-a-real-event"}])
    stream = _AsyncStream(fake)  # type: ignore[arg-type]
    try:
        with pytest.raises(reyin.ReyinError) as caught:
            await asyncio.wait_for(stream.__anext__(), timeout=10)
        assert "event" in str(caught.value).lower()
    finally:
        await stream.aclose()



async def test_async_manager_events_survive_idle_gaps(
    async_manager: reyin.Manager,
    async_printer: reyin.Printer,
    png_fixture: pathlib.Path,
) -> None:
    """A 100 ms poll timeout is not end-of-stream."""
    iterator = async_manager.events()
    task = asyncio.create_task(iterator.__anext__())
    try:
        await asyncio.sleep(1.2)
        assert not task.done(), "an idle timeout ended the async event stream"
        await async_printer.submit(reyin.Document.png(png_fixture))
        event = await asyncio.wait_for(task, timeout=15)
        assert isinstance(event, reyin.ReyinEvent)
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        await iterator.aclose()


async def test_async_job_events_survive_idle_gaps(
    async_printer: reyin.Printer,
    png_fixture: pathlib.Path,
) -> None:
    """A held job's event stream waits through idle gaps."""
    held = await async_printer.submit(reyin.Document.png(png_fixture), hold=True)
    iterator = held.events()
    task = asyncio.create_task(iterator.__anext__())
    try:
        await asyncio.sleep(1.2)
        assert not task.done(), "an idle timeout ended the job event stream"
        await held.cancel()
        event = await asyncio.wait_for(task, timeout=15)
        assert isinstance(event, reyin.ReyinEvent)
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        await iterator.aclose()


def test_sync_job_events_recheck_after_subscribe(
    simulator_printer: reyin.sync.Printer,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A job finishing between info() and subscribe must not hang."""
    document = reyin.Document.raw_bytes(b"^XA^XZ", language="zpl")
    held = simulator_printer.submit(document, hold=True)
    original_call = sync_module.call
    terminated_before_subscribe = False

    def call_that_finishes_job(function: object, *args: object) -> object:
        nonlocal terminated_before_subscribe
        if (
            not terminated_before_subscribe
            and getattr(function, "__name__", "") == "events"
        ):
            terminated_before_subscribe = True
            held.cancel()
            held.wait()
        return original_call(function, *args)  # type: ignore[arg-type]

    monkeypatch.setattr(sync_module, "call", call_that_finishes_job)

    result: dict[str, object] = {}
    thread = threading.Thread(
        target=_consume_in_thread, args=(held.events(), result), daemon=True
    )
    thread.start()
    thread.join(timeout=10)
    assert terminated_before_subscribe
    assert not thread.is_alive(), "job event iterator blocked on a lost terminal event"
    assert "error" not in result, result
    events = result.get("count")
    assert isinstance(events, int) and events >= 1
    assert isinstance(
        result.get("last"), (reyin.JobCanceled, reyin.JobCompleted, reyin.JobFailed)
    )


async def test_async_job_events_recheck_after_subscribe(
    async_printer: reyin.Printer,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Async variant of the lost-terminal-event race."""
    held = await async_printer.submit(
        reyin.Document.raw_bytes(b"^XA^XZ", language="zpl"), hold=True
    )
    original_call_async = async_module.call_async
    terminated_before_subscribe = False

    async def call_async_that_finishes_job(
        function: object, *args: object
    ) -> object:
        nonlocal terminated_before_subscribe
        if (
            not terminated_before_subscribe
            and getattr(function, "__name__", "") == "events"
        ):
            terminated_before_subscribe = True
            await held.cancel()
            await held.wait()
        return await original_call_async(function, *args)  # type: ignore[arg-type]

    monkeypatch.setattr(async_module, "call_async", call_async_that_finishes_job)

    async def collect() -> list[reyin.ReyinEvent]:
        return [event async for event in held.events()]

    seen = await asyncio.wait_for(collect(), timeout=15)
    assert terminated_before_subscribe
    assert seen
    assert isinstance(seen[-1], (reyin.JobCanceled, reyin.JobCompleted, reyin.JobFailed))


async def test_async_job_events_synthesizes_terminal_after_overflow(
    async_printer: reyin.Printer,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The async public facade must keep a finished job observable on overflow."""
    held = await async_printer.submit(
        reyin.Document.raw_bytes(b"^XA^XZ", language="zpl"), hold=True
    )

    async def overflow_after_cancel(self: object) -> object:
        await held.cancel()
        await held.wait()
        raise stream_overflow_error()

    monkeypatch.setattr(async_module._AsyncStream, "__anext__", overflow_after_cancel)

    seen = [event async for event in held.events()]
    assert seen
    assert isinstance(seen[-1], (reyin.JobCanceled, reyin.JobCompleted, reyin.JobFailed))

