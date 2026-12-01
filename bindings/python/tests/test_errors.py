"""Error-contract tests."""

from __future__ import annotations

import pytest

import reyin


@pytest.mark.parametrize("timeout", [1e20, float("inf"), float("nan"), -1.0])
def test_huge_or_invalid_timeout_is_a_value_error(
    sync_manager: reyin.sync.Manager, timeout: float
) -> None:
    with pytest.raises(ValueError):
        sync_manager.discover(timeout=timeout)


@pytest.mark.parametrize("timeout", [1e20, float("inf"), float("nan"), -1.0])
def test_event_stream_timeout_is_a_value_error(
    sync_manager: reyin.sync.Manager, timeout: float
) -> None:
    stream = sync_manager._native.events()
    try:
        with pytest.raises(ValueError):
            stream.recv(timeout)
    finally:
        stream.close()


def test_reyin_error_round_trips_like_before(sync_manager: reyin.sync.Manager) -> None:
    with pytest.raises(reyin.ReyinError) as caught:
        sync_manager.printer("missing")
    assert caught.value.code == "E_PRINTER_NOT_FOUND"
    assert caught.value.retryable is False
