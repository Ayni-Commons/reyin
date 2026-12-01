"""Asyncio facade tests against the in-process simulator."""

from __future__ import annotations

import asyncio
import pathlib

import pytest

import reyin


async def test_async_submit_wait_and_queries(
    async_manager: reyin.Manager,
    async_printer: reyin.Printer,
    png_fixture: pathlib.Path,
) -> None:
    job = await async_printer.submit(
        reyin.Document.png(png_fixture), reyin.PrintOptions(copies=1, darkness_pct=80)
    )
    finished = await asyncio.wait_for(job.wait(), timeout=20)
    assert finished.state == "completed"
    assert (await job.info()).state == "completed"
    assert any(item.id == job.id for item in await async_manager.jobs())
    assert (await async_manager.job_info(job.id)).state == "completed"
    assert (await async_manager.job_wait(job.id)).state == "completed"


async def test_async_print(
    async_printer: reyin.Printer,
    png_fixture: pathlib.Path,
) -> None:
    info = await async_printer.print(reyin.Document.png(png_fixture))
    assert info.state == "completed"


async def test_event_loop_stays_responsive(
    async_manager: reyin.Manager,
) -> None:
    ticks = 0

    async def ticker() -> None:
        nonlocal ticks
        while True:
            await asyncio.sleep(0.001)
            ticks += 1

    task = asyncio.create_task(ticker())
    try:
        await async_manager.discover(timeout=1.0)
        await asyncio.sleep(0.01)
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
    assert ticks > 0


async def test_async_errors_are_reyin_errors(async_manager: reyin.Manager) -> None:
    with pytest.raises(reyin.ReyinError) as caught:
        await async_manager.printer("no-such-printer")
    assert caught.value.code == "E_PRINTER_NOT_FOUND"


async def test_async_context_manager_closes(data_dir: pathlib.Path) -> None:
    async with await reyin.Manager.create(data_dir, simulator=True) as manager:
        assert await manager.discover(timeout=1.0)
    with pytest.raises(reyin.ReyinError):
        await manager.discover(timeout=0.1)


async def test_async_job_events_terminate(
    async_printer: reyin.Printer,
    png_fixture: pathlib.Path,
) -> None:
    job = await async_printer.submit(reyin.Document.png(png_fixture))
    await asyncio.wait_for(job.wait(), timeout=20)

    async def collect() -> list[reyin.ReyinEvent]:
        return [event async for event in job.events()]

    seen = await asyncio.wait_for(collect(), timeout=20)
    assert seen
    assert isinstance(seen[-1], (reyin.JobCompleted, reyin.JobFailed, reyin.JobCanceled))


async def test_manager_events_capture_job_lifecycle(
    async_manager: reyin.Manager,
    async_printer: reyin.Printer,
    png_fixture: pathlib.Path,
) -> None:
    events: list[reyin.ReyinEvent] = []

    async def collect() -> None:
        async for event in async_manager.events():
            events.append(event)
            if isinstance(event, reyin.JobCompleted):
                return

    task = asyncio.create_task(collect())
    await asyncio.sleep(0.05)
    job = await async_printer.submit(reyin.Document.png(png_fixture))
    await asyncio.wait_for(job.wait(), timeout=20)
    await asyncio.wait_for(task, timeout=20)
    assert any(
        isinstance(event, reyin.JobCompleted) and event.job == job.id for event in events
    )


async def test_close_stops_event_iterator(async_manager: reyin.Manager) -> None:
    async def collect() -> None:
        async for _ in async_manager.events():
            pass

    task = asyncio.create_task(collect())
    await asyncio.sleep(0.05)
    await async_manager.close()
    await asyncio.wait_for(task, timeout=5)
