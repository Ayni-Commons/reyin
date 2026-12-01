"""Typed dataclasses shared by the asyncio and blocking reyin APIs."""

from __future__ import annotations

import json
from dataclasses import dataclass
from typing import Any, Literal, Mapping, TypeAlias

Json: TypeAlias = dict[str, Any]

JobState: TypeAlias = Literal[
    "pending",
    "processing",
    "paused",
    "reconnecting",
    "held",
    "completed",
    "canceled",
    "failed",
    "unknown",  # a future JobState the binding does not know yet
]
PrinterState: TypeAlias = Literal["idle", "processing", "stopped"]

_TERMINAL_STATES = frozenset({"completed", "canceled", "failed"})
_LABEL_MODES = frozenset(
    {
        "tear-off",
        "peel-off",
        "cutter",
        "cutter-delayed",
        "rewind",
        "applicator",
        "kiosk",
    }
)
_MEDIA_TRACKING = frozenset({"gap", "mark", "continuous"})
_PRINT_METHODS = frozenset({"direct-thermal", "thermal-transfer"})
_SCALING = frozenset({"none", "fit", "fill", "auto"})
_DITHERS = frozenset({"ordered", "floyd-steinberg", "atkinson"})


def _str(data: Mapping[str, Any], key: str) -> str:
    value = data.get(key)
    if not isinstance(value, str):
        raise ValueError(f"native field {key!r} is not a string")
    return value


def _opt_str(data: Mapping[str, Any], key: str) -> str | None:
    value = data.get(key)
    return value if isinstance(value, str) else None


def _int(data: Mapping[str, Any], key: str) -> int:
    value = data.get(key)
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"native field {key!r} is not an integer")
    return value


def _opt_int(data: Mapping[str, Any], key: str) -> int | None:
    value = data.get(key)
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"native field {key!r} is not an integer")
    return int(value)


def _bool(data: Mapping[str, Any], key: str) -> bool:
    value = data.get(key)
    if not isinstance(value, bool):
        raise ValueError(f"native field {key!r} is not a boolean")
    return value


def _list(data: Mapping[str, Any], key: str) -> list[Any]:
    value = data.get(key)
    if not isinstance(value, list):
        raise ValueError(f"native field {key!r} is not a list")
    return value


def _str_list(data: Mapping[str, Any], key: str) -> tuple[str, ...]:
    return tuple(item for item in _list(data, key) if isinstance(item, str))


@dataclass(frozen=True)
class Dpi:
    """Resolution in dots per inch; x and y differ on some printers."""

    x: int
    y: int

    def to_wire(self) -> dict[str, Any]:
        return {"x": self.x, "y": self.y}


@dataclass(frozen=True)
class MediaSize:
    """Physical stock size in micrometres; length_um=None means continuous."""

    width_um: int
    length_um: int | None = None

    def __post_init__(self) -> None:
        if self.width_um <= 0:
            raise ValueError("width_um must be positive")
        if self.length_um is not None and self.length_um <= 0:
            raise ValueError("length_um must be positive when set")

    def to_wire(self) -> dict[str, Any]:
        return {"width": self.width_um, "length": self.length_um}


@dataclass(frozen=True)
class IntRange:
    """An inclusive integer range with its default value."""

    min: int
    max: int
    default: int


@dataclass(frozen=True)
class ThresholdDither:
    """Grey levels below level become black."""

    level: int

    def __post_init__(self) -> None:
        if not 0 <= self.level <= 255:
            raise ValueError("threshold level must be within 0..=255")


Dither: TypeAlias = str | ThresholdDither
Roll: TypeAlias = str | int


def _roll_wire(roll: Roll) -> Any:
    if isinstance(roll, bool):
        raise ValueError("roll must be 'main', 'auto' or an index")
    if isinstance(roll, int):
        if roll < 0:
            raise ValueError("roll index must be non-negative")
        return {"index": roll}
    if roll not in {"main", "auto"}:
        raise ValueError("roll must be 'main', 'auto' or an index")
    return roll


def _roll_from_wire(value: Any) -> Roll:
    if isinstance(value, str):
        return value
    if isinstance(value, dict):
        index = value.get("index")
        if isinstance(index, int) and not isinstance(index, bool):
            return index
    raise ValueError(f"invalid roll from native layer: {value!r}")


def _dither_wire(dither: Dither) -> Any:
    if isinstance(dither, ThresholdDither):
        return {"threshold": {"level": dither.level}}
    if dither not in _DITHERS:
        raise ValueError("dither must be 'ordered', 'floyd-steinberg', 'atkinson' or ThresholdDither")
    return dither


@dataclass(frozen=True)
class PrintOptions:
    """Partial print options; every field is optional and layers merge.

    The binding layers these over the printer defaults and the media profile;
    the core resolves and validates the complete set at submit time.
    """

    label_mode: str | None = None
    tear_offset_um: int | None = None
    media_tracking: str | None = None
    media_top_offset_um: int | None = None
    media_left_offset_um: int | None = None
    darkness_pct: int | None = None
    resolution: Dpi | None = None
    roll: Roll | None = None
    speed_ips_x10: int | None = None
    media_size: MediaSize | None = None
    print_method: str | None = None
    copies: int | None = None
    cut_every: int | None = None
    dither: Dither | None = None
    scaling: str | None = None
    orientation: int | None = None

    def __post_init__(self) -> None:
        if self.label_mode is not None and self.label_mode not in _LABEL_MODES:
            raise ValueError(f"unknown label_mode: {self.label_mode!r}")
        if self.media_tracking is not None and self.media_tracking not in _MEDIA_TRACKING:
            raise ValueError(f"unknown media_tracking: {self.media_tracking!r}")
        if self.print_method is not None and self.print_method not in _PRINT_METHODS:
            raise ValueError(f"unknown print_method: {self.print_method!r}")
        if self.scaling is not None and self.scaling not in _SCALING:
            raise ValueError(f"unknown scaling: {self.scaling!r}")
        if self.darkness_pct is not None and not 0 <= self.darkness_pct <= 100:
            raise ValueError("darkness_pct must be within 0..=100")
        if self.copies is not None and self.copies < 1:
            raise ValueError("copies must be >= 1")
        if self.cut_every is not None and self.cut_every < 1:
            raise ValueError("cut_every must be >= 1")
        if self.orientation is not None and self.orientation not in {0, 90, 180, 270}:
            raise ValueError("orientation must be 0, 90, 180 or 270")
        if isinstance(self.roll, bool):
            raise ValueError("roll must be 'main', 'auto' or an index")

    def to_wire(self) -> dict[str, Any]:
        data: dict[str, Any] = {}
        if self.label_mode is not None:
            data["labelMode"] = self.label_mode
        if self.tear_offset_um is not None:
            data["tearOffset"] = self.tear_offset_um
        if self.media_tracking is not None:
            data["mediaTracking"] = self.media_tracking
        if self.media_top_offset_um is not None:
            data["mediaTopOffset"] = self.media_top_offset_um
        if self.media_left_offset_um is not None:
            data["mediaLeftOffset"] = self.media_left_offset_um
        if self.darkness_pct is not None:
            data["darknessPct"] = self.darkness_pct
        if self.resolution is not None:
            data["resolution"] = self.resolution.to_wire()
        if self.roll is not None:
            data["roll"] = _roll_wire(self.roll)
        if self.speed_ips_x10 is not None:
            data["speedIpsX10"] = self.speed_ips_x10
        if self.media_size is not None:
            data["mediaSize"] = self.media_size.to_wire()
        if self.print_method is not None:
            data["printMethod"] = self.print_method
        if self.copies is not None:
            data["copies"] = self.copies
        if self.cut_every is not None:
            data["cutEvery"] = self.cut_every
        if self.dither is not None:
            data["dither"] = _dither_wire(self.dither)
        if self.scaling is not None:
            data["scaling"] = self.scaling
        if self.orientation is not None:
            data["orientation"] = self.orientation
        return data

    def to_json(self) -> str:
        """The serde-shaped JSON string the native layer accepts."""
        return json.dumps(self.to_wire(), separators=(",", ":"))


@dataclass(frozen=True)
class PrinterInfo:
    """A discovered or known printer."""

    id: str
    name: str
    profile_id: str
    address: Json
    state: str
    needs_setup: bool
    last_seen: str | None


@dataclass(frozen=True)
class PauseReason:
    """Why a job is paused; kind is stable, other fields depend on it."""

    kind: str
    reasons: tuple[str, ...] = ()
    doubtful_from: int | None = None
    doubtful_to: int | None = None


@dataclass(frozen=True)
class JobInfo:
    """A job snapshot."""

    id: str
    printer: str
    state: str
    pause_reason: PauseReason | None
    title: str
    origin: Json
    labels_total: int | None
    labels_sent: int
    labels_confirmed: int
    error: str | None
    created: str
    updated: str

    @property
    def terminal(self) -> bool:
        """Whether the job can still change state."""
        return self.state in _TERMINAL_STATES


@dataclass(frozen=True)
class LoadedMedia:
    """Media the printer reports as loaded, when it can tell."""

    width_um: int | None
    length_um: int | None
    kind: str | None
    tracking: str | None
    vendor_code: str | None


@dataclass(frozen=True)
class PrinterStatus:
    """A printer status snapshot."""

    state: str
    reasons: tuple[str, ...]
    media: LoadedMedia | None
    labels_printed: int | None
    batch_remaining: int | None
    page_completed: bool


@dataclass(frozen=True)
class Capabilities:
    """What a printer can do, as its driver and profile report."""

    resolutions: tuple[Dpi, ...]
    max_width_dots: int
    min_length_um: int
    max_length_um: int
    label_modes: tuple[str, ...]
    media_tracking: tuple[str, ...]
    print_methods: tuple[str, ...]
    darkness_pct: IntRange
    speed_ips_x10: IntRange
    tear_offset: IntRange | None
    media_offset: IntRange | None
    rolls: tuple[Roll, ...]
    features: tuple[str, ...]
    bidirectional: bool


def _int_range(value: Any) -> IntRange | None:
    if not isinstance(value, dict):
        return None
    return IntRange(
        min=_int(value, "min"),
        max=_int(value, "max"),
        default=_int(value, "default"),
    )


def _media_from_wire(value: Any) -> LoadedMedia | None:
    if not isinstance(value, dict):
        return None
    return LoadedMedia(
        width_um=_opt_int(value, "width"),
        length_um=_opt_int(value, "length"),
        kind=_opt_str(value, "kind"),
        tracking=_opt_str(value, "tracking"),
        vendor_code=_opt_str(value, "vendorCode"),
    )


def _pause_reason_from_wire(value: Any) -> PauseReason | None:
    if not isinstance(value, dict):
        return None
    reasons = value.get("reasons")
    return PauseReason(
        kind=_str(value, "kind"),
        reasons=tuple(item for item in reasons if isinstance(item, str))
        if isinstance(reasons, list)
        else (),
        doubtful_from=_opt_int(value, "doubtfulFrom"),
        doubtful_to=_opt_int(value, "doubtfulTo"),
    )


def printer_info_from_native(data: Mapping[str, Any]) -> PrinterInfo:
    address = data.get("address")
    return PrinterInfo(
        id=_str(data, "id"),
        name=_str(data, "name"),
        profile_id=_str(data, "profile_id"),
        address=address if isinstance(address, dict) else {},
        state=_str(data, "state"),
        needs_setup=_bool(data, "needs_setup"),
        last_seen=_opt_str(data, "last_seen"),
    )


def job_info_from_native(data: Mapping[str, Any]) -> JobInfo:
    origin = data.get("origin")
    return JobInfo(
        id=_str(data, "id"),
        printer=_str(data, "printer"),
        state=_str(data, "state"),
        pause_reason=_pause_reason_from_wire(data.get("pause_reason")),
        title=_str(data, "title"),
        origin=origin if isinstance(origin, dict) else {},
        labels_total=_opt_int(data, "labels_total"),
        labels_sent=_int(data, "labels_sent"),
        labels_confirmed=_int(data, "labels_confirmed"),
        error=_opt_str(data, "error"),
        created=_str(data, "created"),
        updated=_str(data, "updated"),
    )


def status_from_native(data: Mapping[str, Any]) -> PrinterStatus:
    return PrinterStatus(
        state=_str(data, "state"),
        reasons=_str_list(data, "reasons"),
        media=_media_from_wire(data.get("media")),
        labels_printed=_opt_int(data, "labelsPrinted"),
        batch_remaining=_opt_int(data, "batchRemaining"),
        page_completed=_bool(data, "pageCompleted"),
    )


def capabilities_from_native(data: Mapping[str, Any]) -> Capabilities:
    resolutions = tuple(
        Dpi(x=_int(item, "x"), y=_int(item, "y"))
        for item in _list(data, "resolutions")
        if isinstance(item, dict)
    )
    return Capabilities(
        resolutions=resolutions,
        max_width_dots=_int(data, "maxWidth"),
        min_length_um=_int(data, "minLength"),
        max_length_um=_int(data, "maxLength"),
        label_modes=_str_list(data, "labelModes"),
        media_tracking=_str_list(data, "mediaTracking"),
        print_methods=_str_list(data, "printMethods"),
        darkness_pct=_int_range(data.get("darknessPct")) or IntRange(0, 100, 50),
        speed_ips_x10=_int_range(data.get("speedIpsX10")) or IntRange(0, 0, 0),
        tear_offset=_int_range(data.get("tearOffset")),
        media_offset=_int_range(data.get("mediaOffset")),
        rolls=tuple(_roll_from_wire(item) for item in _list(data, "rolls")),
        features=_str_list(data, "features"),
        bidirectional=_bool(data, "bidirectional"),
    )


# --- events -----------------------------------------------------------------


@dataclass(frozen=True)
class PrinterAdded:
    printer: str

    @property
    def type(self) -> Literal["printer-added"]:
        return "printer-added"


@dataclass(frozen=True)
class PrinterRemoved:
    printer: str

    @property
    def type(self) -> Literal["printer-removed"]:
        return "printer-removed"


@dataclass(frozen=True)
class PrinterStatusEvent:
    printer: str
    status: PrinterStatus

    @property
    def type(self) -> Literal["printer-status"]:
        return "printer-status"


@dataclass(frozen=True)
class JobQueued:
    job: str
    printer: str

    @property
    def type(self) -> Literal["job-queued"]:
        return "job-queued"


@dataclass(frozen=True)
class JobProgress:
    job: str
    sent: int
    confirmed: int
    total: int | None

    @property
    def type(self) -> Literal["job-progress"]:
        return "job-progress"


@dataclass(frozen=True)
class JobPaused:
    job: str
    reason: PauseReason | None

    @property
    def type(self) -> Literal["job-paused"]:
        return "job-paused"


@dataclass(frozen=True)
class JobResumed:
    job: str

    @property
    def type(self) -> Literal["job-resumed"]:
        return "job-resumed"


@dataclass(frozen=True)
class JobReconnecting:
    job: str

    @property
    def type(self) -> Literal["job-reconnecting"]:
        return "job-reconnecting"


@dataclass(frozen=True)
class JobCompleted:
    job: str

    @property
    def type(self) -> Literal["job-completed"]:
        return "job-completed"


@dataclass(frozen=True)
class JobFailed:
    job: str
    error: str

    @property
    def type(self) -> Literal["job-failed"]:
        return "job-failed"


@dataclass(frozen=True)
class JobCanceled:
    job: str

    @property
    def type(self) -> Literal["job-canceled"]:
        return "job-canceled"


ReyinEvent: TypeAlias = (
    PrinterAdded
    | PrinterRemoved
    | PrinterStatusEvent
    | JobQueued
    | JobProgress
    | JobPaused
    | JobResumed
    | JobReconnecting
    | JobCompleted
    | JobFailed
    | JobCanceled
)


def event_from_native(data: Mapping[str, Any]) -> ReyinEvent:
    """Convert the native kebab-case event dictionary into a typed event."""
    kind = _str(data, "type")
    if kind == "printer-added":
        return PrinterAdded(printer=_str(data, "id"))
    if kind == "printer-removed":
        return PrinterRemoved(printer=_str(data, "id"))
    if kind == "printer-status":
        status = data.get("status")
        if not isinstance(status, dict):
            raise ValueError("printer-status event has no status")
        return PrinterStatusEvent(
            printer=_str(data, "id"), status=status_from_native(status)
        )
    if kind == "job-queued":
        return JobQueued(job=_str(data, "job"), printer=_str(data, "printer"))
    if kind == "job-progress":
        return JobProgress(
            job=_str(data, "job"),
            sent=_int(data, "sent"),
            confirmed=_int(data, "confirmed"),
            total=_opt_int(data, "total"),
        )
    if kind == "job-paused":
        return JobPaused(
            job=_str(data, "job"),
            reason=_pause_reason_from_wire(data.get("reason")),
        )
    if kind == "job-resumed":
        return JobResumed(job=_str(data, "job"))
    if kind == "job-reconnecting":
        return JobReconnecting(job=_str(data, "job"))
    if kind == "job-completed":
        return JobCompleted(job=_str(data, "job"))
    if kind == "job-failed":
        return JobFailed(job=_str(data, "job"), error=_str(data, "error"))
    if kind == "job-canceled":
        return JobCanceled(job=_str(data, "job"))
    raise ValueError(f"unknown event type from native layer: {kind!r}")


def event_job_id(data: Mapping[str, Any]) -> str | None:
    """The job an event dictionary refers to, if any."""
    job = data.get("job")
    return job if isinstance(job, str) else None


def terminal_event(info: JobInfo) -> ReyinEvent:
    """A synthetic terminal event for a job that finished before subscription."""
    if info.state == "completed":
        return JobCompleted(job=info.id)
    if info.state == "canceled":
        return JobCanceled(job=info.id)
    return JobFailed(job=info.id, error=info.error or "E_INTERNAL")


def media_profile_to_wire(media: Mapping[str, Any] | Any) -> str:
    """Serialize a schema MediaProfile (or a wire mapping) for the native layer."""
    to_json = getattr(media, "to_json", None)
    if callable(to_json):
        return str(to_json())
    return json.dumps(dict(media), separators=(",", ":"))
