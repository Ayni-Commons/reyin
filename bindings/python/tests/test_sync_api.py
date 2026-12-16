"""Blocking facade tests against the in-process simulator."""

from __future__ import annotations

import pathlib

import pytest

import reyin


def test_version_is_exposed() -> None:
    assert reyin.version() == reyin.__version__
    assert isinstance(reyin.version(), str)


def test_discover_reports_the_simulator(sync_manager: reyin.sync.Manager) -> None:
    printers = sync_manager.discover(timeout=1.0)
    assert len(printers) == 1
    info = printers[0]
    assert info.id
    assert info.name
    assert info.profile_id
    assert info.state


def test_printer_info_status_and_capabilities(
    simulator_printer: reyin.sync.Printer,
) -> None:
    info = simulator_printer.info()
    assert info.id == simulator_printer.id
    status = simulator_printer.status()
    assert status.state in {"idle", "processing", "stopped"}
    capabilities = simulator_printer.capabilities()
    assert capabilities.resolutions
    assert capabilities.max_width_dots > 0
    assert isinstance(capabilities.features, tuple)


def test_submit_wait_and_job_query(
    sync_manager: reyin.sync.Manager,
    simulator_printer: reyin.sync.Printer,
    png_fixture: pathlib.Path,
) -> None:
    job = simulator_printer.submit(
        reyin.Document.png(png_fixture), reyin.PrintOptions(copies=2, darkness_pct=70)
    )
    assert job.id
    finished = job.wait()
    assert finished.state == "completed"
    assert finished.id == job.id
    assert finished.labels_sent >= 1
    assert finished.terminal

    listed = sync_manager.jobs()
    assert any(item.id == job.id for item in listed)
    assert sync_manager.job_info(job.id).state == "completed"
    assert sync_manager.job_wait(job.id).state == "completed"


def test_print_blocks_until_complete(
    simulator_printer: reyin.sync.Printer,
    png_fixture: pathlib.Path,
) -> None:
    info = simulator_printer.print(reyin.Document.png(png_fixture))
    assert info.state == "completed"


def test_missing_printer_raises_reyin_error(
    sync_manager: reyin.sync.Manager,
) -> None:
    with pytest.raises(reyin.ReyinError) as caught:
        sync_manager.printer("no-such-printer")
    assert caught.value.code == "E_PRINTER_NOT_FOUND"


def test_missing_document_is_reported(
    simulator_printer: reyin.sync.Printer,
) -> None:
    with pytest.raises(reyin.ReyinError):
        simulator_printer.submit(reyin.Document.png("/no/such/label.png"))


def test_close_is_idempotent_and_blocks_further_use(
    data_dir: pathlib.Path,
) -> None:
    manager = reyin.sync.Manager(data_dir, simulator=True)
    manager.close()
    manager.close()
    with pytest.raises(reyin.ReyinError) as raised:
        manager.discover(timeout=0.1)
    assert raised.value.code == "E_CLOSED"
    assert str(raised.value) == "manager is closed"


def test_context_manager_closes(data_dir: pathlib.Path) -> None:
    with reyin.sync.Manager(data_dir, simulator=True) as manager:
        assert manager.discover(timeout=1.0)
    with pytest.raises(reyin.ReyinError):
        manager.discover(timeout=0.1)


def test_events_include_job_lifecycle(
    sync_manager: reyin.sync.Manager,
    simulator_printer: reyin.sync.Printer,
    png_fixture: pathlib.Path,
) -> None:
    events = sync_manager.events()
    try:
        job = simulator_printer.submit(reyin.Document.png(png_fixture))
        assert job.wait().state == "completed"
        seen: list[reyin.ReyinEvent] = []
        for _ in range(64):
            event = next(events)  # type: ignore[arg-type]
            seen.append(event)
            if isinstance(event, reyin.JobCompleted) and event.job == job.id:
                break
        else:
            pytest.fail("job-completed event not observed")
        assert any(isinstance(event, reyin.JobQueued) for event in seen)
    finally:
        close = getattr(events, "close", None)
        assert callable(close)
        close()


def test_job_events_terminate(
    simulator_printer: reyin.sync.Printer,
    png_fixture: pathlib.Path,
) -> None:
    job = simulator_printer.submit(reyin.Document.png(png_fixture))
    seen = list(job.events())
    assert seen
    assert isinstance(seen[-1], (reyin.JobCompleted, reyin.JobFailed, reyin.JobCanceled))
