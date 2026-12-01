//! Date element support: offsets, timezones and a Unicode TR35 field subset.
//!
//! Full locale-aware TR35 formatting lives in `reyin-templates` (for `{{date …}}`
//! expressions); a label document's `Date` elements only need the common date/time
//! fields, so this module implements that subset directly on `time` types. Supported
//! fields: `G y M L d E a h H m s S x X z Z` (TR35 length semantics; English month and
//! weekday names). Anything else — week dates, quarters, `b`/`B`, `O` — is a layout
//! error naming the field, not a silent mis-render.

use time::OffsetDateTime;
use time_tz::{Offset, TimeZone};

use crate::error::RenderError;

/// Parse a Date element `offset` such as `+3d` or `-2w+1d`: one or more
/// `[+-]n[d|w|m|y]` terms applied left to right.
pub(crate) fn parse_offset(s: &str) -> Result<Vec<(i64, char)>, RenderError> {
    let err = || RenderError::date(format!("bad offset `{s}` (expected terms like +3d, -2w)"));
    let mut terms = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    if chars.is_empty() {
        return Err(err());
    }
    while i < chars.len() {
        let sign = match chars[i] {
            '+' => 1i64,
            '-' => -1,
            _ => return Err(err()),
        };
        i += 1;
        let start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        if start == i {
            return Err(err());
        }
        let n: i64 = s[start..i]
            .parse()
            .map_err(|_| RenderError::date(format!("offset term out of range in `{s}`")))?;
        let unit = chars.get(i).copied().ok_or_else(err)?;
        if !matches!(unit, 'd' | 'w' | 'm' | 'y') {
            return Err(err());
        }
        i += 1;
        let n = n.checked_mul(sign).ok_or_else(err)?;
        terms.push((n, unit));
    }
    Ok(terms)
}

/// Apply offset terms to `dt` in its own timezone (the caller already converted to
/// the element's zone, so DST transitions use that zone's rules).
pub(crate) fn apply_offset(
    dt: OffsetDateTime,
    terms: &[(i64, char)],
) -> Result<OffsetDateTime, RenderError> {
    let mut out = dt;
    for &(n, unit) in terms {
        out = match unit {
            'd' => out
                .checked_add(time::Duration::days(n))
                .ok_or_else(|| RenderError::date("offset leaves the representable range"))?,
            'w' => out
                .checked_add(time::Duration::weeks(n))
                .ok_or_else(|| RenderError::date("offset leaves the representable range"))?,
            'm' => add_months(out, n)?,
            'y' => add_months(
                out,
                n.checked_mul(12)
                    .ok_or_else(|| RenderError::date("offset term out of range"))?,
            )?,
            _ => unreachable!("parse_offset only yields d/w/m/y"),
        };
    }
    Ok(out)
}

fn add_months(dt: OffsetDateTime, months: i64) -> Result<OffsetDateTime, RenderError> {
    let total = i64::from(u8::from(dt.month())) - 1 + months;
    let year = i64::from(dt.year()) + total.div_euclid(12);
    let month = (total.rem_euclid(12) + 1) as u8;
    if !(0..=9999).contains(&year) {
        return Err(RenderError::date("offset leaves years 0..=9999"));
    }
    // Clamp the day to the target month's length (Jan 31 + 1 month = Feb 28/29).
    let month =
        time::Month::try_from(month).map_err(|_| RenderError::date("internal month error"))?;
    let dim = month.length(year as i32);
    let day = dt.day().min(dim);
    let date = time::Date::from_calendar_date(year as i32, month, day)
        .map_err(|e| RenderError::date(format!("offset produced an invalid date: {e}")))?;
    Ok(dt.replace_date(date))
}

/// Convert `now` into the element's IANA timezone; `None` keeps `now`'s own zone.
pub(crate) fn in_timezone(
    now: OffsetDateTime,
    tz: Option<&str>,
) -> Result<OffsetDateTime, RenderError> {
    let Some(name) = tz else {
        return Ok(now);
    };
    let zone = time_tz::timezones::get_by_name(name)
        .ok_or_else(|| RenderError::date(format!("unknown IANA time zone `{name}`")))?;
    let offset = zone.get_offset_utc(&now).to_utc();
    Ok(now.to_offset(offset))
}

const MONTHS_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTHS_LONG: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS_SHORT: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const DAYS_LONG: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// Format `dt` with a TR35 pattern (the supported subset, see module docs).
pub(crate) fn format_tr35(dt: OffsetDateTime, pattern: &str) -> Result<String, RenderError> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            // Quoted literal, either '…' or the doubled '' escape.
            i += 1;
            if i < chars.len() && chars[i] == '\'' {
                out.push('\'');
                i += 1;
                continue;
            }
            while i < chars.len() && chars[i] != '\'' {
                out.push(chars[i]);
                i += 1;
            }
            if i >= chars.len() {
                return Err(RenderError::date(format!(
                    "unterminated quote in `{pattern}`"
                )));
            }
            i += 1; // closing quote
            continue;
        }
        if c.is_ascii_alphabetic() {
            let mut len = 1;
            while i + len < chars.len() && chars[i + len] == c {
                len += 1;
            }
            i += len;
            field(dt, c, len, &mut out)
                .map_err(|e| RenderError::date(format!("pattern `{pattern}`: {e}")))?;
        } else {
            out.push(c);
            i += 1;
        }
    }
    Ok(out)
}

fn field(dt: OffsetDateTime, c: char, len: usize, out: &mut String) -> Result<(), String> {
    match c {
        'G' => out.push_str(match len {
            1..=3 => "AD",
            4 => "Anno Domini",
            _ => "A",
        }),
        'y' => {
            let year = dt.year();
            match len {
                1 => out.push_str(&year.to_string()),
                2 => out.push_str(&format!("{year:02}")),
                _ => out.push_str(&format!("{year:0len$}")),
            }
        }
        'M' | 'L' => {
            let m = dt.month() as usize - 1;
            match len {
                1 => out.push_str(&(m + 1).to_string()),
                2 => out.push_str(&format!("{:02}", m + 1)),
                3 => out.push_str(MONTHS_SHORT[m]),
                4 => out.push_str(MONTHS_LONG[m]),
                _ => out.push_str(&MONTHS_SHORT[m][..1]),
            }
        }
        'd' => match len {
            1 => out.push_str(&dt.day().to_string()),
            _ => out.push_str(&format!("{:02}", dt.day())),
        },
        'E' => {
            let w = dt.weekday().number_days_from_monday() as usize;
            match len {
                1..=3 => out.push_str(DAYS_SHORT[w]),
                4 => out.push_str(DAYS_LONG[w]),
                5 => out.push_str(&DAYS_SHORT[w][..1]),
                _ => out.push_str(DAYS_SHORT[w]),
            }
        }
        'a' => out.push_str(if dt.hour() < 12 { "AM" } else { "PM" }),
        'h' => {
            let hour = dt.hour();
            let h12 = if hour.is_multiple_of(12) {
                12
            } else {
                hour % 12
            };
            match len {
                1 => out.push_str(&h12.to_string()),
                _ => out.push_str(&format!("{h12:02}")),
            }
        }
        'H' => match len {
            1 => out.push_str(&dt.hour().to_string()),
            _ => out.push_str(&format!("{:02}", dt.hour())),
        },
        'm' => match len {
            1 => out.push_str(&dt.minute().to_string()),
            _ => out.push_str(&format!("{:02}", dt.minute())),
        },
        's' => match len {
            1 => out.push_str(&dt.second().to_string()),
            _ => out.push_str(&format!("{:02}", dt.second())),
        },
        'S' => {
            let nanos = dt.nanosecond();
            let digits = 9usize.min(len);
            let frac = format!("{nanos:09}");
            let shown = &frac[..digits];
            if len <= 9 {
                out.push_str(shown);
            } else {
                out.push_str(shown);
                for _ in 0..len - 9 {
                    out.push('0');
                }
            }
        }
        'x' | 'X' => push_zone(dt, c, len, out)?,
        'z' => push_zone(dt, 'x', 3, out)?,
        _ => {
            return Err(format!(
                "unsupported TR35 field `{c}` (supported: G y M L d E a h H m s S x X z Z)"
            ));
        }
    }
    Ok(())
}

/// ISO offsets: `x` = +01 / +0130 / +01:30 by length; `X` renders `Z` for UTC.
fn push_zone(dt: OffsetDateTime, kind: char, len: usize, out: &mut String) -> Result<(), String> {
    let off = dt.offset().whole_minutes();
    // ISO 8601 (uppercase X) renders the zero offset as `Z`; the numeric
    // forms (lowercase x, and z) keep the digits.
    if kind == 'X' && off == 0 {
        out.push('Z');
        return Ok(());
    }
    let sign = if off < 0 { '-' } else { '+' };
    let abs = off.unsigned_abs();
    let h = abs / 60;
    let m = abs % 60;
    let s = dt.offset().whole_seconds().unsigned_abs() % 60;
    match len {
        1 => out.push_str(&format!("{sign}{h:02}")),
        2 => out.push_str(&format!("{sign}{h:02}{m:02}")),
        3 => out.push_str(&format!("{sign}{h:02}:{m:02}")),
        _ => out.push_str(&format!("{sign}{h:02}:{m:02}:{s:02}")),
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn offsets_parse() {
        assert_eq!(parse_offset("+3d").unwrap(), vec![(3, 'd')]);
        assert_eq!(parse_offset("-2w+1d").unwrap(), vec![(-2, 'w'), (1, 'd')]);
        assert!(parse_offset("").is_err());
        assert!(parse_offset("3d").is_err());
        assert!(parse_offset("+3x").is_err());
        assert!(parse_offset("+").is_err());
        assert!(parse_offset("+99999999999999999999d").is_err());
    }

    #[test]
    fn offset_applies_in_order() {
        let dt = datetime!(2026-01-31 12:00 UTC);
        let plus3 = apply_offset(dt, &parse_offset("+3d").unwrap()).unwrap();
        assert_eq!(plus3.day(), 3);
        assert_eq!(plus3.month(), time::Month::February);
        // Month arithmetic clamps to the shorter month.
        let plus1m = apply_offset(dt, &parse_offset("+1m").unwrap()).unwrap();
        assert_eq!(
            (plus1m.year(), plus1m.month(), plus1m.day()),
            (2026, time::Month::February, 28)
        );
    }

    #[test]
    fn timezones_resolve() {
        let now = datetime!(2026-07-01 12:00 UTC);
        let sp = in_timezone(now, Some("Europe/Madrid")).unwrap();
        assert_eq!(sp.hour(), 14);
        assert!(in_timezone(now, Some("Nowhere/Special")).is_err());
        assert_eq!(in_timezone(now, None).unwrap(), now);
    }

    #[test]
    fn tr35_common_patterns() {
        let dt = datetime!(2026-03-05 15:07:09.123456789 +01:00);
        assert_eq!(format_tr35(dt, "dd/MM/yyyy").unwrap(), "05/03/2026");
        assert_eq!(
            format_tr35(dt, "yyyy-MM-dd HH:mm:ss").unwrap(),
            "2026-03-05 15:07:09"
        );
        assert_eq!(format_tr35(dt, "EEE").unwrap(), "Thu");
        assert_eq!(format_tr35(dt, "EEEE").unwrap(), "Thursday");
        assert_eq!(format_tr35(dt, "MMM").unwrap(), "Mar");
        assert_eq!(format_tr35(dt, "MMMM").unwrap(), "March");
        assert_eq!(format_tr35(dt, "h a").unwrap(), "3 PM");
        assert_eq!(format_tr35(dt, "SSS").unwrap(), "123");
        assert_eq!(format_tr35(dt, "x").unwrap(), "+01");
        assert_eq!(format_tr35(dt, "XXX").unwrap(), "+01:00");
        assert_eq!(format_tr35(dt, "z").unwrap(), "+01:00");
        assert_eq!(
            format_tr35(dt, "'best by' dd.MM.").unwrap(),
            "best by 05.03."
        );
        // UTC renders as Z under X, numerically under x.
        let utc = datetime!(2026-03-05 12:00 UTC);
        assert_eq!(format_tr35(utc, "XXX").unwrap(), "Z");
        assert_eq!(format_tr35(utc, "XX").unwrap(), "Z");
        assert_eq!(format_tr35(utc, "xx").unwrap(), "+0000");
    }

    #[test]
    fn tr35_rejects_unsupported_fields() {
        let dt = datetime!(2026-03-05 12:00 UTC);
        for p in ["QQQQ", "ww", "YY", "bb", "O"] {
            assert!(format_tr35(dt, p).is_err(), "{p} must be rejected");
        }
        assert!(format_tr35(dt, "'unterminated").is_err());
    }
}
