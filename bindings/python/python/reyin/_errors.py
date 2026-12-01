"""Errors raised by the reyin binding."""

from __future__ import annotations

import asyncio
from typing import Callable, TypeVar

from . import _native

_T = TypeVar("_T")


class ReyinError(Exception):
    """A Reyin engine error.

    code is a stable SCREAMING_SNAKE_CASE string such as
    "E_MEDIA_EMPTY"; retryable reports whether retrying the same call can
    succeed.
    """

    code: str
    retryable: bool

    def __init__(self, code: str, message: str, retryable: bool = False) -> None:
        super().__init__(message)
        self.code = code
        self.retryable = retryable


def stream_overflow_error() -> ReyinError:
    """The bounded event bus/queue dropped events for a slow consumer."""
    return ReyinError(
        "E_INTERNAL",
        "event stream overflowed: the consumer fell behind the bounded event bus; "
        "re-read job snapshots and resubscribe",
    )


def _translate(error: _native.ReyinError) -> ReyinError:
    code = getattr(error, "code", "E_INTERNAL")
    retryable = getattr(error, "retryable", False)
    return ReyinError(str(code), str(error), bool(retryable))


def call(function: Callable[..., _T], *args: object) -> _T:
    """Call a native function, translating engine errors into ReyinError."""
    try:
        return function(*args)
    except _native.ReyinError as error:
        raise _translate(error) from None


async def call_async(function: Callable[..., _T], *args: object) -> _T:
    """Call a blocking native function on a worker thread, keeping the GIL free."""
    try:
        return await asyncio.to_thread(function, *args)
    except _native.ReyinError as error:
        raise _translate(error) from None
