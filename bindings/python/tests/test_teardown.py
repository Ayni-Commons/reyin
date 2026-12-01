"""Interpreter and event-loop teardown behavior."""

from __future__ import annotations

import asyncio
import pathlib
import subprocess
import sys
import textwrap

import pytest

import reyin


def test_interpreter_exit_with_unclosed_manager(
    tmp_path: pathlib.Path, png_fixture: pathlib.Path
) -> None:
    script = textwrap.dedent(
        """
        import asyncio
        import sys

        import reyin

        async def main():
            manager = await reyin.Manager.create(sys.argv[1], simulator=True)
            printers = await manager.discover(timeout=1.0)
            printer = await manager.printer(printers[0].id)
            job = await printer.submit(reyin.Document.png(sys.argv[2]))
            assert (await job.wait()).state == "completed"
            # Deliberately do not close the manager: interpreter teardown must
            # reclaim the runtime without hanging or crashing.

        asyncio.run(main())
        print("teardown-ok")
        """
    )
    result = subprocess.run(
        [
            sys.executable,
            "-c",
            script,
            str(tmp_path / "data"),
            str(png_fixture),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert result.returncode == 0, result.stderr
    assert "teardown-ok" in result.stdout


def test_multiple_event_loops(tmp_path: pathlib.Path) -> None:
    async def run(name: str) -> None:
        manager = await reyin.Manager.create(tmp_path / name, simulator=True)
        try:
            assert await manager.discover(timeout=1.0)
        finally:
            await manager.close()

    asyncio.run(run("first"))
    asyncio.run(run("second"))


async def test_close_with_live_handles(
    tmp_path: pathlib.Path, png_fixture: pathlib.Path
) -> None:
    manager = await reyin.Manager.create(tmp_path / "data", simulator=True)
    printers = await manager.discover(timeout=1.0)
    printer = await manager.printer(printers[0].id)
    job = await printer.submit(reyin.Document.png(png_fixture))
    await asyncio.wait_for(job.wait(), timeout=20)
    await manager.close()
    with pytest.raises(reyin.ReyinError):
        await job.info()
    with pytest.raises(reyin.ReyinError):
        await printer.status()


async def test_cancelled_event_iterator_does_not_hang(
    tmp_path: pathlib.Path,
) -> None:
    manager = await reyin.Manager.create(tmp_path / "data", simulator=True)
    try:
        async def consume() -> None:
            async for _ in manager.events():
                pass

        task = asyncio.create_task(consume())
        await asyncio.sleep(0.05)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
    finally:
        await manager.close()


async def test_event_iterator_finishes_when_manager_closes(
    tmp_path: pathlib.Path,
) -> None:
    manager = await reyin.Manager.create(tmp_path / "data", simulator=True)
    iterator = manager.events()
    finished = asyncio.Event()

    async def consume() -> None:
        async for _ in iterator:
            pass
        finished.set()

    task = asyncio.create_task(consume())
    await asyncio.sleep(0.05)
    await manager.close()
    await asyncio.wait_for(finished.wait(), timeout=5)
    await asyncio.wait_for(task, timeout=5)
