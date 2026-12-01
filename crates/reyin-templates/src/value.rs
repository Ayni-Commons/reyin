//! Internal value model for expression evaluation.

use std::borrow::Cow;
use std::fmt::Write as _;

use reyin_qr::Payload;
use rust_decimal::Decimal;
use time::OffsetDateTime;
use zeroize::Zeroizing;

/// A resolved variable value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    /// A string (text, multiline, choice, image asset hash).
    Text(String),
    /// A decimal number.
    Num(Decimal),
    /// A boolean.
    Bool(bool),
    /// A pinned date/time.
    Date(OffsetDateTime),
    /// A secret; the wrapped string is zeroized on drop and never logged.
    Secret(Zeroizing<String>),
    /// A structured QR payload.
    Qr(Payload),
}

impl Value {
    /// Truthiness for `#if`/`#unless`/`print_if`: non-empty strings and secrets, non-zero
    /// numbers, `true`, and dates and QR payloads (always shown).
    pub(crate) fn truthy(&self) -> bool {
        match self {
            Value::Text(s) => !s.is_empty(),
            Value::Num(n) => !n.is_zero(),
            Value::Bool(b) => *b,
            Value::Date(_) | Value::Qr(_) => true,
            Value::Secret(s) => !s.is_empty(),
        }
    }

    /// The plain string form used when a value is substituted into text or fed to a
    /// string function. Dates render as RFC 3339; QR payloads render in the exact
    /// serialized form a phone expects.
    pub(crate) fn text(&self) -> Cow<'_, str> {
        match self {
            Value::Text(s) => Cow::Borrowed(s),
            Value::Num(n) => Cow::Owned(n.to_string()),
            Value::Bool(b) => Cow::Borrowed(if *b { "true" } else { "false" }),
            Value::Date(dt) => Cow::Owned(format_rfc3339(dt)),
            Value::Secret(s) => Cow::Borrowed(s.as_str()),
            Value::Qr(p) => Cow::Owned(p.serialize()),
        }
    }

    /// Whether the value holds a secret.
    pub(crate) fn is_secret(&self) -> bool {
        matches!(self, Value::Secret(_))
    }
}

/// Format an [`OffsetDateTime`] as RFC 3339 (used for the bare string form of dates).
pub(crate) fn format_rfc3339(dt: &OffsetDateTime) -> String {
    let mut s = String::with_capacity(32);
    let _ = write!(
        s,
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        dt.year(),
        u8::from(dt.month()),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    );
    let nanos = dt.nanosecond();
    if nanos != 0 {
        let frac = format!("{nanos:09}");
        let frac = frac.trim_end_matches('0');
        let _ = write!(s, ".{frac}");
    }
    let offset = dt.offset();
    let minutes = offset.whole_minutes();
    let sign = if minutes < 0 { '-' } else { '+' };
    let abs = minutes.unsigned_abs();
    let _ = write!(s, "{sign}{:02}:{:02}", abs / 60, abs % 60);
    s
}
