"""Shared fixtures for the reyin pytest suite."""

from __future__ import annotations

import pathlib
from typing import AsyncIterator, Iterator

import pytest

import reyin

REPO_ROOT = pathlib.Path(__file__).resolve().parents[3]
PNG_FIXTURE = REPO_ROOT / "tests" / "fixtures" / "inputs" / "gradient_400x300.png"
GENERATOR = pathlib.Path(__file__).resolve().parents[1] / "generate_dataclasses.py"


@pytest.fixture()
def data_dir(tmp_path: pathlib.Path) -> pathlib.Path:
    return tmp_path / "reyin-data"


@pytest.fixture()
def png_fixture() -> pathlib.Path:
    assert PNG_FIXTURE.is_file(), f"missing fixture {PNG_FIXTURE}"
    return PNG_FIXTURE


@pytest.fixture()
def sync_manager(data_dir: pathlib.Path) -> Iterator[reyin.sync.Manager]:
    manager = reyin.sync.Manager(data_dir, simulator=True)
    try:
        yield manager
    finally:
        manager.close()


@pytest.fixture()
def simulator_printer(sync_manager: reyin.sync.Manager) -> reyin.sync.Printer:
    printers = sync_manager.discover(timeout=1.0)
    assert printers, "the simulator printer must be discovered"
    return sync_manager.printer(printers[0].id)


@pytest.fixture()
async def async_manager(data_dir: pathlib.Path) -> AsyncIterator[reyin.Manager]:
    manager = await reyin.Manager.create(data_dir, simulator=True)
    try:
        yield manager
    finally:
        await manager.close()


@pytest.fixture()
async def async_printer(async_manager: reyin.Manager) -> reyin.Printer:
    printers = await async_manager.discover(timeout=1.0)
    assert printers, "the simulator printer must be discovered"
    return await async_manager.printer(printers[0].id)
