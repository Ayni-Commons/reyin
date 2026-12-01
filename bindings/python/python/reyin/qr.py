"""QR payloads, fitting and rendering.

Payloads are structured dataclasses that serialize to the exact string a phone
expects; the Rust engine validates them and refuses text that cannot be encoded.
ECC level L is available (smallest symbol, largest modules for a dense payload) but may not scan reliably; the default is M.
"""

from __future__ import annotations

import json
import math
from dataclasses import dataclass
from typing import Any, Mapping, TypeAlias

from . import _native
from ._errors import call

_ECC_LEVELS = frozenset({"L", "M", "Q", "H"})


class _Payload:
    """Base class for structured QR payloads."""

    def to_wire(self) -> dict[str, Any]:
        raise NotImplementedError

    def to_json(self) -> str:
        """The serde-shaped payload JSON the native layer accepts."""
        return json.dumps(self.to_wire(), separators=(",", ":"))


@dataclass(frozen=True)
class Url(_Payload):
    """A URL, printed as given."""

    url: str

    def to_wire(self) -> dict[str, Any]:
        return {"format": "url", "url": self.url}


@dataclass(frozen=True)
class Text(_Payload):
    """Free UTF-8 text."""

    text: str

    def to_wire(self) -> dict[str, Any]:
        return {"format": "text", "text": self.text}


@dataclass(frozen=True)
class Wifi(_Payload):
    """Wi-Fi network join configuration (ZXing convention).

    security is "wpa" (WPA/WPA2/WPA3), "wep" or "nopass"; it defaults to "wpa"
    when a password is given and "nopass" otherwise.
    """

    ssid: str
    password: str | None = None
    security: str | None = None
    hidden: bool = False

    def security_name(self) -> str:
        """The effective security token."""
        if self.security is not None:
            if self.security not in {"wpa", "wep", "nopass"}:
                raise ValueError("wifi security must be 'wpa', 'wep' or 'nopass'")
            return self.security
        return "nopass" if self.password is None else "wpa"

    def to_wire(self) -> dict[str, Any]:
        security = self.security_name()
        if security != "nopass" and not self.password:
            raise ValueError("a password is required unless security is 'nopass'")
        wire: dict[str, Any] = {
            "format": "wifi",
            "ssid": self.ssid,
            "security": security,
            "hidden": self.hidden,
        }
        if self.password is not None:
            wire["password"] = self.password
        return wire


@dataclass(frozen=True)
class Contact:
    """A contact for vCard and MeCard payloads."""

    first_name: str = ""
    last_name: str = ""
    organization: str | None = None
    title: str | None = None
    phones: tuple[str, ...] = ()
    emails: tuple[str, ...] = ()
    urls: tuple[str, ...] = ()
    addresses: tuple[str, ...] = ()
    note: str | None = None

    def to_wire(self) -> dict[str, Any]:
        wire: dict[str, Any] = {
            "first_name": self.first_name,
            "last_name": self.last_name,
            "phones": list(self.phones),
            "emails": list(self.emails),
            "urls": list(self.urls),
            "addresses": list(self.addresses),
        }
        if self.organization is not None:
            wire["organization"] = self.organization
        if self.title is not None:
            wire["title"] = self.title
        if self.note is not None:
            wire["note"] = self.note
        return wire


@dataclass(frozen=True)
class VCard(_Payload):
    """A vCard contact (version 3.0 or 4.0)."""

    contact: Contact
    version: str = "4.0"

    def to_wire(self) -> dict[str, Any]:
        normalized = "V3" if self.version.strip().startswith("3") else "V4"
        return {
            "format": "vcard",
            "version": normalized,
            "contact": self.contact.to_wire(),
        }


@dataclass(frozen=True)
class MeCard(_Payload):
    """A MeCard contact (the compact fallback when vCard does not fit)."""

    contact: Contact

    def to_wire(self) -> dict[str, Any]:
        return {"format": "mecard", "contact": self.contact.to_wire()}


@dataclass(frozen=True)
class Email(_Payload):
    """An email draft (mailto:)."""

    to: str
    subject: str | None = None
    body: str | None = None

    def to_wire(self) -> dict[str, Any]:
        wire: dict[str, Any] = {"format": "email", "to": self.to}
        if self.subject is not None:
            wire["subject"] = self.subject
        if self.body is not None:
            wire["body"] = self.body
        return wire


@dataclass(frozen=True)
class Phone(_Payload):
    """A phone number (tel:), E.164 preferred."""

    number: str

    def to_wire(self) -> dict[str, Any]:
        return {"format": "phone", "number": self.number}


@dataclass(frozen=True)
class Sms(_Payload):
    """An SMS draft."""

    number: str
    message: str | None = None

    def to_wire(self) -> dict[str, Any]:
        wire: dict[str, Any] = {"format": "sms", "number": self.number}
        if self.message is not None:
            wire["message"] = self.message
        return wire


@dataclass(frozen=True)
class Whatsapp(_Payload):
    """A WhatsApp click-to-chat link."""

    number: str
    message: str | None = None

    def to_wire(self) -> dict[str, Any]:
        wire: dict[str, Any] = {"format": "whatsapp", "number": self.number}
        if self.message is not None:
            wire["message"] = self.message
        return wire


@dataclass(frozen=True)
class Geo(_Payload):
    """A geographic position (RFC 5870)."""

    lat: float
    lon: float
    query: str | None = None

    def to_wire(self) -> dict[str, Any]:
        wire: dict[str, Any] = {"format": "geo", "lat": self.lat, "lon": self.lon}
        if self.query is not None:
            wire["query"] = self.query
        return wire


@dataclass(frozen=True)
class CalendarEvent:
    """A calendar event; start and end are ISO-8601 local date-times."""

    summary: str
    start: str
    end: str
    utc: bool = False
    location: str | None = None
    description: str | None = None

    def to_wire(self) -> dict[str, Any]:
        wire: dict[str, Any] = {
            "summary": self.summary,
            "start": self.start,
            "end": self.end,
            "utc": self.utc,
        }
        if self.location is not None:
            wire["location"] = self.location
        if self.description is not None:
            wire["description"] = self.description
        return wire


@dataclass(frozen=True)
class Event(_Payload):
    """A calendar event payload."""

    event: CalendarEvent

    def to_wire(self) -> dict[str, Any]:
        return {"format": "event", "event": self.event.to_wire()}


@dataclass(frozen=True)
class Pix(_Payload):
    """A Pix static QR (Banco Central do Brasil). amount is a decimal string."""

    key: str
    name: str
    city: str
    amount: str | None = None
    txid: str | None = None
    description: str | None = None

    def to_wire(self) -> dict[str, Any]:
        wire: dict[str, Any] = {
            "format": "pix",
            "key": self.key,
            "name": self.name,
            "city": self.city,
        }
        if self.amount is not None:
            wire["amount"] = self.amount
        if self.txid is not None:
            wire["txid"] = self.txid
        if self.description is not None:
            wire["description"] = self.description
        return wire


@dataclass(frozen=True)
class Epc(_Payload):
    """A SEPA credit transfer (EPC069-12 GiroCode). amount is a decimal string."""

    name: str
    iban: str
    bic: str | None = None
    amount: str | None = None
    purpose: str | None = None
    reference: str | None = None
    text: str | None = None

    def to_wire(self) -> dict[str, Any]:
        wire: dict[str, Any] = {"format": "epc", "name": self.name, "iban": self.iban}
        for key, value in (
            ("bic", self.bic),
            ("amount", self.amount),
            ("purpose", self.purpose),
            ("reference", self.reference),
            ("text", self.text),
        ):
            if value is not None:
                wire[key] = value
        return wire


@dataclass(frozen=True)
class Crypto(_Payload):
    """A cryptocurrency payment URI (bitcoin: or ethereum:)."""

    scheme: str
    address: str
    amount: str | None = None
    label: str | None = None

    def to_wire(self) -> dict[str, Any]:
        if self.scheme not in {"bitcoin", "ethereum"}:
            raise ValueError("crypto scheme must be 'bitcoin' or 'ethereum'")
        wire: dict[str, Any] = {
            "format": "crypto",
            "scheme": self.scheme,
            "address": self.address,
        }
        if self.amount is not None:
            wire["amount"] = self.amount
        if self.label is not None:
            wire["label"] = self.label
        return wire


@dataclass(frozen=True)
class Raw(_Payload):
    """Raw bytes, printed as-is."""

    data: bytes

    def to_wire(self) -> dict[str, Any]:
        return {"format": "raw", "data": list(self.data)}


QrPayload: TypeAlias = (
    Url
    | Text
    | Wifi
    | VCard
    | MeCard
    | Email
    | Phone
    | Sms
    | Whatsapp
    | Geo
    | Event
    | Pix
    | Epc
    | Crypto
    | Raw
)


@dataclass(frozen=True)
class ShorterFormat:
    """Use a shorter payload format instead."""

    format: str


@dataclass(frozen=True)
class DropFields:
    """Drop these optional, long fields."""

    fields: tuple[str, ...]


@dataclass(frozen=True)
class LargerArea:
    """Enlarge the area; the shortest side needed is min_side_um."""

    min_side_um: int


@dataclass(frozen=True)
class HigherDpi:
    """Print at a higher resolution."""

    dpi: int


Suggestion: TypeAlias = ShorterFormat | DropFields | LargerArea | HigherDpi


@dataclass(frozen=True)
class Fits:
    """The payload fits, at the requested ECC or the strongest weaker level that does."""

    version: int
    ecc: str
    module_dots: int
    module_um: int
    size_um: int


@dataclass(frozen=True)
class FitsOnlyAtL:
    """No longer returned: a payload that fits only at ECC L comes back as Fits with ecc "L"."""

    suggestions: tuple[Suggestion, ...]


@dataclass(frozen=True)
class TooLarge:
    """The payload does not fit the area at all."""

    bytes_over: int
    suggestions: tuple[Suggestion, ...]


FitResult: TypeAlias = Fits | FitsOnlyAtL | TooLarge


def _as_int(value: Any, key: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"native field {key!r} is not an integer")
    return int(value)


def _as_str(value: Any, key: str) -> str:
    if not isinstance(value, str):
        raise ValueError(f"native field {key!r} is not a string")
    return value


def _suggestion_from_wire(data: Mapping[str, Any]) -> Suggestion:
    kind = _as_str(data.get("kind"), "kind")
    if kind == "shorter-format":
        return ShorterFormat(format=_as_str(data.get("format"), "format"))
    if kind == "drop-fields":
        fields = data.get("fields")
        values = fields if isinstance(fields, list) else []
        return DropFields(fields=tuple(item for item in values if isinstance(item, str)))
    if kind == "larger-area":
        return LargerArea(min_side_um=_as_int(data.get("min_side_um"), "min_side_um"))
    if kind == "higher-dpi":
        return HigherDpi(dpi=_as_int(data.get("dpi"), "dpi"))
    raise ValueError(f"unknown QR fit suggestion: {kind!r}")


def _fit_result_from_wire(data: Mapping[str, Any]) -> FitResult:
    result = _as_str(data.get("result"), "result")
    suggestions_raw = data.get("suggestions")
    suggestions = tuple(
        _suggestion_from_wire(item)
        for item in (suggestions_raw if isinstance(suggestions_raw, list) else [])
        if isinstance(item, dict)
    )
    if result == "fits":
        return Fits(
            version=_as_int(data.get("version"), "version"),
            ecc=_as_str(data.get("ecc"), "ecc"),
            module_dots=_as_int(data.get("module_dots"), "module_dots"),
            module_um=_as_int(data.get("module_um"), "module_um"),
            size_um=_as_int(data.get("size_um"), "size_um"),
        )
    if result == "fits_only_at_l":
        return FitsOnlyAtL(suggestions=suggestions)
    if result == "too_large":
        return TooLarge(
            bytes_over=_as_int(data.get("bytes_over"), "bytes_over"),
            suggestions=suggestions,
        )
    raise ValueError(f"unknown QR fit result: {result!r}")


def _dpi_pair(dpi: int | tuple[int, int]) -> tuple[int, int]:
    if isinstance(dpi, tuple):
        x, y = dpi
        if x <= 0 or y <= 0:
            raise ValueError("dpi must be positive")
        return x, y
    if dpi <= 0:
        raise ValueError("dpi must be positive")
    return dpi, dpi


def mm_to_dots(mm: float, dpi: int) -> int:
    """Convert millimetres to whole dots, rounding half away from zero."""
    if mm <= 0:
        raise ValueError("size must be positive")
    return max(1, math.floor(mm * 1000.0 * dpi / 25400.0 + 0.5))


def fit(
    payload: QrPayload,
    *,
    size_mm: float | None = None,
    width_mm: float | None = None,
    height_mm: float | None = None,
    dpi: int | tuple[int, int] = 203,
    ecc_min: str = "M",
    min_module_um: int | None = None,
    version: int | None = None,
) -> FitResult:
    """Fit a payload into an area at the requested ECC, or the strongest weaker level that fits.

    Give a square size_mm, or width_mm and height_mm. dpi is one value or an
    (x, y) pair. Returns Fits or TooLarge with actionable
    suggestions.
    """
    ecc = ecc_min.upper()
    if ecc not in _ECC_LEVELS:
        raise ValueError("ecc_min must be 'L', 'M', 'Q' or 'H'")
    dpi_x, dpi_y = _dpi_pair(dpi)
    if size_mm is not None:
        width_mm = size_mm
        height_mm = size_mm
    if width_mm is None or height_mm is None:
        raise ValueError("give size_mm, or both width_mm and height_mm")
    raw = call(
        _native.qr_fit,
        payload.to_json(),
        mm_to_dots(width_mm, dpi_x),
        mm_to_dots(height_mm, dpi_y),
        dpi_x,
        dpi_y,
        ecc,
        min_module_um,
        version,
    )
    return _fit_result_from_wire(raw)


def to_svg(payload: QrPayload, *, module_px: float = 8.0, quiet: int = 4) -> str:
    """Render the payload as an SVG symbol."""
    return call(_native.qr_to_svg, payload.to_json(), module_px, quiet)


def to_png(
    payload: QrPayload, *, dpi: int = 203, module_um: int = 330
) -> bytes:
    """Render the payload as a grayscale PNG symbol."""
    return call(_native.qr_to_png, payload.to_json(), dpi, module_um)
