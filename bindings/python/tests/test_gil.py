"""The GIL must be released while the Rust engine blocks.

The assertions snapshot the ticker counter immediately before and after the
blocking call and require a large delta: a call that held the GIL would starve
the ticker and produce a delta near zero, regardless of how long the ticker ran
beforehand.
"""

from __future__ import annotations

import pathlib
import threading
import time

import reyin
from reyin import _native

_MIN_TICKS = 1_000


class _Ticker:
    """A Python thread that only advances while another thread holds no GIL."""

    def __init__(self) -> None:
        self.count = 0
        self._stop = threading.Event()
        self._started = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def _run(self) -> None:
        self._started.set()
        while not self._stop.is_set():
            self.count += 1

    def start(self) -> None:
        self._thread.start()
        assert self._started.wait(timeout=5)

    def stop(self) -> int:
        self._stop.set()
        self._thread.join(timeout=5)
        return self.count


def _assert_ticks_while(started: int, finished: int) -> None:
    delta = finished - started
    assert delta > _MIN_TICKS, (
        "the GIL was not released during the blocking call: "
        f"{started} -> {finished} ticks"
    )


def test_gil_released_during_a_blocking_native_wait(tmp_path: pathlib.Path) -> None:
    manager = _native.Manager.create(str(tmp_path / "data"), True)
    ticker = _Ticker()
    try:
        stream = manager.events()
        ticker.start()
        before = ticker.count
        started = time.monotonic()
        assert stream.recv(0.5) is None
        elapsed = time.monotonic() - started
        after = ticker.count
        stream.close()
    finally:
        ticker.stop()
        manager.close()
    assert elapsed >= 0.4, elapsed
    _assert_ticks_while(before, after)


def test_gil_released_while_waiting_for_a_held_job(
    sync_manager: reyin.sync.Manager,
    simulator_printer: reyin.sync.Printer,
    png_fixture: pathlib.Path,
) -> None:
    job = simulator_printer.submit(
        reyin.Document.png(png_fixture), reyin.PrintOptions(copies=1), hold=True
    )
    assert job.info().state == "held"

    def release_later() -> None:
        time.sleep(0.4)
        job.release()

    releaser = threading.Thread(target=release_later, daemon=True)
    ticker = _Ticker()
    try:
        releaser.start()
        ticker.start()
        before = ticker.count
        info = job.wait()
        after = ticker.count
    finally:
        ticker.stop()
        releaser.join(timeout=5)
    assert info.state == "completed"
    _assert_ticks_while(before, after)
