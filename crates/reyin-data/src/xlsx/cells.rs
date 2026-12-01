//! Cell values as typed cells (F1-032 to F1-036, F1-170): numbers, dates and
//! the number-format rules. Pure functions over the raw `v` text; nothing here
//! reads a file.

use super::numfmt::NumClass;
use crate::table::SourceKind;

/// A per-cell problem; the cell stays in its row and the row carries the error (F1-169).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Issue {
    /// A cell error value (`E-CELL-ERROR`); the cell text is the literal.
    Error,
    /// A formula with no cached value (`E-CELL-FORMULA-NOVALUE`).
    NoValue,
    /// A serial that names no real date (`E-DATE-SERIAL`).
    DateSerial,
    /// A malformed ISO text of a `t="d"` cell (`E-DATE-FORMAT`).
    DateFormat,
    /// A value that is not valid for its type (`E-XLSX-CELL-VALUE`).
    Value,
}

/// A warning a conversion raised (counted per sheet).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Notes {
    pub zero_format: bool,
    pub zero_skipped: bool,
    pub time_dropped: bool,
}

pub(super) struct Converted {
    pub text: String,
    pub kind: SourceKind,
    pub issue: Option<Issue>,
    pub notes: Notes,
}

impl Converted {
    pub(super) fn ok(text: String, kind: SourceKind) -> Self {
        Self {
            text,
            kind,
            issue: None,
            notes: Notes::default(),
        }
    }

    pub(super) fn bad(text: String, issue: Issue) -> Self {
        Self {
            text,
            kind: SourceKind::Text,
            issue: Some(issue),
            notes: Notes::default(),
        }
    }
}

/// The shortest decimal text that round-trips the value, never in a locale
/// format and never rounded for display (F1-036).
pub(super) fn float_text(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 9.0e15 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// Parse the stored text of a numeric cell: only `0-9 . e E + -`, at most 64
/// bytes, finite (F1-036).
pub(super) fn parse_number(raw: &str) -> Option<f64> {
    if raw.is_empty()
        || raw.len() > 64
        || !raw
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        return None;
    }
    raw.parse::<f64>().ok().filter(|f| f.is_finite())
}

/// Whether the stored text of a number carries leading zeros (`007`, `00.5`).
fn has_leading_zeros(raw: &str) -> bool {
    let t = raw.trim_start_matches(['+', '-']);
    let b = t.as_bytes();
    b.len() >= 2 && b[0] == b'0' && b[1].is_ascii_digit()
}

pub(super) const fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    }
}

/// `(year, month, day)` of a count of days since 1970-01-01 (proleptic Gregorian).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Milliseconds of the day for a fraction of a day: truncated, never rounded
/// (no carry into the next second or day), except that float noise below one
/// microsecond is first snapped to the whole millisecond it is the noise of
/// (0.6 days is 14:24:00.000, not 14:23:59.999).
fn millis_of_day(frac: f64) -> u32 {
    let ms = frac * 86_400_000.0;
    let nearest = ms.round();
    let v = if (ms - nearest).abs() < 1e-3 && nearest < 86_400_000.0 {
        nearest
    } else {
        ms.floor()
    };
    (v as u32).min(86_399_999)
}

fn time_text(ms: u32) -> String {
    let (h, rem) = (ms / 3_600_000, ms % 3_600_000);
    let (m, rem) = (rem / 60_000, rem % 60_000);
    let (s, milli) = (rem / 1_000, rem % 1_000);
    if milli == 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}.{milli:03}")
    }
}

/// An Excel serial as ISO 8601 under the class of the cell's format (F1-035).
///
/// `None` is a serial that names no real date: not finite, negative, at or
/// above 2,958,466 (1900) or 2,957,004 (1904), and serial 60 of the 1900 system.
pub(super) fn date_cell(serial: f64, class: NumClass, is_1904: bool) -> Option<Converted> {
    let limit = if is_1904 { 2_957_004.0 } else { 2_958_466.0 };
    if !serial.is_finite() || serial < 0.0 || serial >= limit {
        return None;
    }
    let days = serial.floor();
    // The 1900 leap-day artefact names no date; a time-only format shows none.
    if !is_1904 && days == 60.0 && class != NumClass::Time {
        return None;
    }
    let ms = millis_of_day(serial - days);
    let day_no = days as i64;
    // Day zero of the 1900 system is no date; of the 1904 system it is 1904-01-01.
    let date = if is_1904 {
        Some(civil_from_days(day_no - 24_107))
    } else if day_no == 0 {
        None
    } else if day_no < 60 {
        Some(civil_from_days(day_no - 25_568))
    } else {
        Some(civil_from_days(day_no - 25_569))
    };
    let date_text =
        |d: Option<(i64, u32, u32)>| d.map(|(y, m, dd)| format!("{y:04}-{m:02}-{dd:02}"));
    let mut notes = Notes::default();
    let (text, kind) = match class {
        NumClass::Date => {
            let d = date_text(date)?;
            notes.time_dropped = ms != 0;
            (d, SourceKind::Date)
        }
        NumClass::DateTime => {
            let d = date_text(date)?;
            (format!("{d}T{}", time_text(ms)), SourceKind::DateTime)
        }
        NumClass::Time => {
            // The day part is dropped by a time-only format.
            notes.time_dropped = day_no >= 1;
            (time_text(ms), SourceKind::Time)
        }
        _ => return None,
    };
    Some(Converted {
        text,
        kind,
        issue: None,
        notes,
    })
}

/// A numeric cell (`t` absent or `n`) with stored text `raw` under `class`.
pub(super) fn number_cell(raw: &str, class: NumClass, is_1904: bool) -> Converted {
    let Some(f) = parse_number(raw) else {
        return Converted::bad(String::new(), Issue::Value);
    };
    match class {
        NumClass::Plain | NumClass::Ambiguous | NumClass::Mixed => {
            Converted::ok(float_text(f), SourceKind::Number)
        }
        NumClass::ZeroLoss => {
            let mut c = Converted::ok(float_text(f), SourceKind::Number);
            c.notes.zero_skipped = true;
            c
        }
        NumClass::Duration => Converted::ok(float_text(f), SourceKind::Duration),
        NumClass::Date | NumClass::DateTime | NumClass::Time => date_cell(f, class, is_1904)
            .unwrap_or_else(|| Converted::bad(float_text(f), Issue::DateSerial)),
        NumClass::Text => {
            let mut c = Converted::ok(float_text(f), SourceKind::Text);
            c.notes.zero_format = has_leading_zeros(raw);
            c
        }
        NumClass::ZeroPad(width) => {
            let width = usize::from(width);
            let integral = f.fract() == 0.0 && (0.0..9.0e15).contains(&f);
            if integral {
                let digits = format!("{}", f as u64);
                if digits.len() <= width {
                    let mut c = Converted::ok(format!("{digits:0>width$}"), SourceKind::Text);
                    c.notes.zero_format = true;
                    return c;
                }
            }
            let mut c = Converted::ok(float_text(f), SourceKind::Number);
            c.notes.zero_skipped = true;
            c
        }
    }
}

/// A `t="d"` cell: strict ISO 8601, no offset (F1-035).
pub(super) fn iso_date_cell(raw: &str) -> Converted {
    let bad = || Converted::bad(String::new(), Issue::DateFormat);
    let b = raw.as_bytes();
    let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    if b.len() < 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !digits(&b[..4])
        || !digits(&b[5..7])
        || !digits(&b[8..10])
    {
        return bad();
    }
    let (Ok(y), Ok(m), Ok(d)) = (
        raw[..4].parse::<i64>(),
        raw[5..7].parse::<u32>(),
        raw[8..10].parse::<u32>(),
    ) else {
        return bad();
    };
    if y == 0 || !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
        return bad();
    }
    let date = format!("{y:04}-{m:02}-{d:02}");
    if b.len() == 10 {
        return Converted::ok(date, SourceKind::Date);
    }
    // `T` and `hh:mm:ss`, then optional fractional digits.
    if b.get(10) != Some(&b'T') || b.len() < 19 || b[13] != b':' || b[16] != b':' {
        return bad();
    }
    if !digits(&b[11..13]) || !digits(&b[14..16]) || !digits(&b[17..19]) {
        return bad();
    }
    let (Ok(h), Ok(mi), Ok(s)) = (
        raw[11..13].parse::<u32>(),
        raw[14..16].parse::<u32>(),
        raw[17..19].parse::<u32>(),
    ) else {
        return bad();
    };
    if h > 23 || mi > 59 || s > 59 {
        return bad();
    }
    let mut milli = 0u32;
    if b.len() > 19 {
        if b[19] != b'.' || b.len() == 20 || b.len() > 29 || !digits(&b[20..]) {
            return bad();
        }
        // Truncate to whole milliseconds.
        let frac = &raw[20..];
        let three: String = frac.chars().chain("000".chars()).take(3).collect();
        milli = three.parse().unwrap_or(0);
    }
    let ms = (h * 3_600 + mi * 60 + s) * 1_000 + milli;
    Converted::ok(format!("{date}T{}", time_text(ms)), SourceKind::DateTime)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(serial: &str, class: NumClass, is_1904: bool) -> Converted {
        number_cell(serial, class, is_1904)
    }

    #[test]
    fn excel_dates_become_iso_strings() {
        let c = dt("45292", NumClass::Date, false);
        assert_eq!((c.text.as_str(), c.kind), ("2024-01-01", SourceKind::Date));
        assert_eq!(
            dt("45292.5", NumClass::DateTime, false).text,
            "2024-01-01T12:00:00"
        );
        assert_eq!(dt("0.5", NumClass::Time, false).text, "12:00:00");
        assert_eq!(dt("0", NumClass::Time, false).text, "00:00:00");
        assert_eq!(
            dt("45292.5000057870", NumClass::DateTime, false).text,
            "2024-01-01T12:00:00.499"
        );
        // Microsoft's example: 35981 is 5 July 1998 (1900) and 34519 in 1904 [R-7].
        assert_eq!(dt("35981", NumClass::Date, false).text, "1998-07-05");
        assert_eq!(dt("34519", NumClass::Date, true).text, "1998-07-05");
    }

    #[test]
    fn leap_day_artefact_and_epoch_edges() {
        assert_eq!(dt("1", NumClass::Date, false).text, "1900-01-01");
        assert_eq!(dt("59", NumClass::Date, false).text, "1900-02-28");
        assert_eq!(dt("61", NumClass::Date, false).text, "1900-03-01");
        assert_eq!(dt("2958465", NumClass::Date, false).text, "9999-12-31");
        assert_eq!(dt("2957003", NumClass::Date, true).text, "9999-12-31");
        assert_eq!(dt("0", NumClass::Date, true).text, "1904-01-01");
        assert_eq!(dt("60", NumClass::Date, true).text, "1904-03-01");
        assert_eq!(dt("25569", NumClass::Date, false).text, "1970-01-01");
    }

    #[test]
    fn invalid_serials_are_per_cell_errors() {
        for (s, b) in [
            ("60", false),
            ("60.5", false),
            ("-1", false),
            ("2958466", false),
            ("0", false),
            ("2957004", true),
            ("99999999999", false),
        ] {
            let c = dt(s, NumClass::Date, b);
            assert_eq!(c.issue, Some(Issue::DateSerial), "{s} {b}");
        }
        assert_eq!(dt("1e999", NumClass::Date, false).issue, Some(Issue::Value));
    }

    #[test]
    fn time_is_truncated_never_rounded() {
        // 23:59:59.9996 stays 23:59:59.999 and never carries into the next day.
        let frac = 86_399.999_6 / 86_400.0;
        let c = dt(&format!("{frac}"), NumClass::Time, false);
        assert_eq!(c.text, "23:59:59.999");
        let c = dt(&format!("{}", 45292.0 + frac), NumClass::DateTime, false);
        assert_eq!(c.text, "2024-01-01T23:59:59.999");
        // Float noise snaps to the millisecond it belongs to.
        assert_eq!(dt("0.6", NumClass::Time, false).text, "14:24:00");
        assert_eq!(
            dt("45292.6", NumClass::DateTime, false).text,
            "2024-01-01T14:24:00"
        );
    }

    #[test]
    fn format_decides_what_is_dropped() {
        let c = dt("45292.5", NumClass::Date, false);
        assert_eq!(c.text, "2024-01-01");
        assert!(c.notes.time_dropped);
        let c = dt("45292.5", NumClass::Time, false);
        assert_eq!(c.text, "12:00:00");
        assert!(c.notes.time_dropped);
        let c = dt("0.5", NumClass::Time, false);
        assert!(!c.notes.time_dropped);
        // A date-time format keeps midnight.
        assert_eq!(
            dt("45292", NumClass::DateTime, false).text,
            "2024-01-01T00:00:00"
        );
    }

    #[test]
    fn durations_keep_their_serial() {
        let c = dt("1.5", NumClass::Duration, false);
        assert_eq!((c.text.as_str(), c.kind), ("1.5", SourceKind::Duration));
    }

    #[test]
    fn numbers_render_shortest_round_trip() {
        assert_eq!(number_cell("12.5", NumClass::Plain, false).text, "12.5");
        assert_eq!(number_cell("3.0", NumClass::Plain, false).text, "3");
        assert_eq!(number_cell("-0", NumClass::Plain, false).text, "0");
        assert_eq!(
            number_cell("0.30000000000000004", NumClass::Plain, false).text,
            "0.30000000000000004"
        );
        assert_eq!(
            number_cell("1E+21", NumClass::Plain, false).text,
            "1000000000000000000000"
        );
        for bad in [
            "",
            "abc",
            "1e999",
            "NaN",
            "inf",
            "1 2",
            "0x10",
            "1_0",
            &"1".repeat(65),
            "--1",
            "e5",
            ".",
        ] {
            assert_eq!(
                number_cell(bad, NumClass::Plain, false).issue,
                Some(Issue::Value),
                "{bad}"
            );
        }
    }

    #[test]
    fn text_and_zero_formats_keep_the_digits() {
        let c = number_cell("123", NumClass::ZeroPad(5), false);
        assert_eq!(
            (c.text.as_str(), c.kind, c.notes.zero_format),
            ("00123", SourceKind::Text, true)
        );
        // Never truncated or rounded.
        for (raw, want) in [("123.4", "123.4"), ("-42", "-42"), ("123456", "123456")] {
            let c = number_cell(raw, NumClass::ZeroPad(5), false);
            assert_eq!(c.text, want);
            assert!(c.notes.zero_skipped && !c.notes.zero_format, "{raw}");
        }
        let c = number_cell("7", NumClass::Text, false);
        assert_eq!(
            (c.text.as_str(), c.kind, c.notes.zero_format),
            ("7", SourceKind::Text, false)
        );
        let c = number_cell("007", NumClass::Text, false);
        assert_eq!((c.text.as_str(), c.notes.zero_format), ("7", true));
    }

    #[test]
    fn iso_cells_are_strict() {
        assert_eq!(iso_date_cell("2024-02-29").kind, SourceKind::Date);
        assert_eq!(
            iso_date_cell("2024-02-29T10:20:30").text,
            "2024-02-29T10:20:30"
        );
        assert_eq!(
            iso_date_cell("2024-02-29T10:20:30.123456").text,
            "2024-02-29T10:20:30.123"
        );
        for bad in [
            "2023-02-29",
            "2024-13-01",
            "2024-00-10",
            "24-01-01",
            "2024-01-01T25:00:00",
            "2024-01-01 10:00:00",
            "2024-01-01T10:00:00Z",
            "2024-01-01T10:00",
            "2024-01-01T10:00:00.",
            "0000-01-01",
            "",
        ] {
            assert_eq!(iso_date_cell(bad).issue, Some(Issue::DateFormat), "{bad}");
        }
    }

    #[test]
    fn leap_years() {
        assert_eq!(days_in_month(2000, 2), 29);
        assert_eq!(days_in_month(1900, 2), 28);
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2023, 2), 28);
    }
}
