//! Date rules such as `today+3d` or `now-1w`.
//!
//! Grammar: `("today" | "now") { ("+" | "-") digits ("d" | "w" | "m" | "y") }`.
//! `today` is midnight local time in the context time zone; day and week offsets are
//! exact 24/168 h spans on the pinned offset, while month and year offsets shift the
//! civil date (clamping the day of month) and re-resolve the local offset for the
//! shifted date. Ambiguous local times resolve to the earlier candidate; a local time
//! that does not exist (a DST gap) falls back to the zone's primary offset.

use time::OffsetDateTime;
use time_tz::Offset;
use time_tz::OffsetResult;
use time_tz::TimeZone;
use time_tz::Tz;

/// Upper bound for a single day/week offset term (guards allocation-free arithmetic).
pub(crate) const MAX_RULE_SPAN_DAYS: i64 = 1_000_000;

/// Evaluate a date rule against the pinned `now`.
pub(crate) fn eval_date_rule(
    rule: &str,
    now: OffsetDateTime,
    tz: &Tz,
) -> Result<OffsetDateTime, String> {
    let rule = rule.trim();
    let (base, rest) = if let Some(rest) = rule.strip_prefix("today") {
        if boundary_ok(rest) {
            let offset = tz.get_offset_utc(&now).to_utc();
            let local_midnight = now
                .to_offset(offset)
                .date()
                .midnight()
                .assume_offset(offset);
            let offset = attach_local(tz, local_midnight);
            (local_midnight.to_offset(offset), rest)
        } else {
            return Err(format!("unknown date rule `{rule}`"));
        }
    } else if let Some(rest) = rule.strip_prefix("now") {
        if boundary_ok(rest) {
            (now, rest)
        } else {
            return Err(format!("unknown date rule `{rule}`"));
        }
    } else {
        return Err(format!(
            "date rule must start with `today` or `now`, got `{rule}`"
        ));
    };

    apply_offset(base, tz, rest)
}

/// Apply `+3d`-style terms to a datetime (used for date element offsets).
pub(crate) fn apply_offset(
    mut dt: OffsetDateTime,
    tz: &Tz,
    offset: &str,
) -> Result<OffsetDateTime, String> {
    let mut s = offset.trim();
    while !s.is_empty() {
        let (next, rest) = apply_term(s, dt, tz)?;
        dt = next;
        s = rest;
    }
    Ok(dt)
}

/// The pinned "now" of a date element: `now` in the element's time zone, plus the
/// element's optional offset.
pub(crate) fn eval_date_element(
    now: OffsetDateTime,
    tz: &Tz,
    offset: Option<&str>,
) -> Result<OffsetDateTime, String> {
    let local = now.to_offset(tz.get_offset_utc(&now).to_utc());
    match offset {
        None => Ok(local),
        Some(o) => apply_offset(local, tz, o),
    }
}

/// The offset `tz` uses for a local wall time, exposed for user-input date parsing.
pub(crate) fn attach_local(tz: &Tz, probe: OffsetDateTime) -> time::UtcOffset {
    attach(tz, probe)
}

fn boundary_ok(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with(['+', '-'])
}

/// Apply one `+Nd`/`-2w`/`+1m`/`-1y` term, returning the new time and the rest.
fn apply_term<'a>(
    s: &'a str,
    dt: OffsetDateTime,
    tz: &Tz,
) -> Result<(OffsetDateTime, &'a str), String> {
    let bytes = s.as_bytes();
    let sign = match bytes.first() {
        Some(b'+') => 1i64,
        Some(b'-') => -1i64,
        _ => return Err(format!("expected `+` or `-` in date rule, got `{s}`")),
    };
    let digits_end = s[1..]
        .find(|c: char| !c.is_ascii_digit())
        .map(|i| i + 1)
        .unwrap_or(s.len());
    if digits_end == 1 {
        return Err(format!("missing number in date rule term `{s}`"));
    }
    let n: i64 = s[1..digits_end]
        .parse()
        .map_err(|_| "date rule number is out of range".to_string())?;
    if digits_end >= s.len() {
        return Err(format!(
            "missing unit in date rule term `{s}` (use d, w, m or y)"
        ));
    }
    let unit = s.as_bytes()[digits_end] as char;
    let rest = &s[digits_end + 1..];
    let n = n
        .checked_mul(sign)
        .ok_or_else(|| "date rule number is out of range".to_string())?;
    match unit {
        'd' => {
            if n.unsigned_abs() > MAX_RULE_SPAN_DAYS as u64 {
                return Err(format!(
                    "date rule offset exceeds {MAX_RULE_SPAN_DAYS} days"
                ));
            }
            let days = time::Duration::days(n);
            dt.checked_add(days)
                .ok_or_else(|| "date rule result is out of range".to_string())
                .map(|d| (d, rest))
        }
        'w' => {
            let weeks = n
                .checked_mul(7)
                .ok_or_else(|| "date rule result is out of range".to_string())?;
            if weeks.unsigned_abs() > MAX_RULE_SPAN_DAYS as u64 {
                return Err(format!(
                    "date rule offset exceeds {MAX_RULE_SPAN_DAYS} days"
                ));
            }
            let days = time::Duration::days(weeks);
            dt.checked_add(days)
                .ok_or_else(|| "date rule result is out of range".to_string())
                .map(|d| (d, rest))
        }
        'm' => shift_months(dt, tz, n).map(|d| (d, rest)),
        'y' => shift_months(dt, tz, n.saturating_mul(12)).map(|d| (d, rest)),
        _ => Err(format!(
            "unknown date rule unit `{unit}` (use d, w, m or y)"
        )),
    }
}

/// Shift the civil date by `months` (negative backwards), clamping the day of month,
/// and re-resolve the local offset for the shifted wall time.
fn shift_months(dt: OffsetDateTime, tz: &Tz, months: i64) -> Result<OffsetDateTime, String> {
    let total = i64::from(dt.year())
        .checked_mul(12)
        .and_then(|y| y.checked_add(i64::from(u8::from(dt.month())) - 1))
        .and_then(|m| m.checked_add(months))
        .ok_or_else(|| "date rule result is out of range".to_string())?;
    let year = i32::try_from(total.div_euclid(12)).map_err(|_| "date out of range".to_string())?;
    let month0 = total.rem_euclid(12);
    let month = u8::try_from(month0 + 1).expect("0..=11 + 1 fits u8");
    let last_day = last_day_of_month(year, month);
    let day = dt.day().min(last_day);
    let date = time::Date::from_calendar_date(
        year,
        time::Month::try_from(month).map_err(|e| e.to_string())?,
        day,
    )
    .map_err(|e| e.to_string())?;
    let naive = date.with_time(dt.time());
    let offset = attach_local(tz, naive.assume_offset(dt.offset()));
    Ok(naive.assume_offset(offset))
}

fn last_day_of_month(year: i32, month: u8) -> u8 {
    // Civil-calendar leap rule (proleptic Gregorian), matching `time`.
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

/// Resolve the offset `tz` uses for the local wall time `probe`, deterministically:
/// the unique offset, the earlier candidate when ambiguous, and the zone's primary
/// offset when the wall time does not exist.
fn attach(tz: &Tz, probe: OffsetDateTime) -> time::UtcOffset {
    match tz.get_offset_local(&probe) {
        OffsetResult::Some(offset) | OffsetResult::Ambiguous(offset, _) => offset.to_utc(),
        OffsetResult::None => tz.get_offset_primary().to_utc(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use time::macros::datetime;
    use time_tz::timezones;

    fn utc() -> &'static Tz {
        timezones::get_by_name("UTC").expect("UTC is in the database")
    }

    #[test]
    fn now_rule() {
        let now = datetime!(2026-11-01 10:00:00 UTC);
        assert_eq!(eval_date_rule("now", now, utc()).unwrap(), now);
        assert_eq!(
            eval_date_rule("now+3d", now, utc()).unwrap(),
            datetime!(2026-11-04 10:00:00 UTC)
        );
        assert_eq!(
            eval_date_rule("now-1w", now, utc()).unwrap(),
            datetime!(2026-10-25 10:00:00 UTC)
        );
    }

    #[test]
    fn today_is_local_midnight() {
        let now = datetime!(2026-11-01 10:00:00 UTC);
        let utc_midnight = eval_date_rule("today", now, utc()).unwrap();
        assert_eq!(utc_midnight, datetime!(2026-11-01 00:00:00 UTC));
        let lisbon = timezones::get_by_name("Europe/Lisbon").unwrap();
        let local = eval_date_rule("today", now, lisbon).unwrap();
        // Lisbon is UTC+0 after the last Sunday of October.
        assert_eq!(local, datetime!(2026-11-01 00:00:00 UTC));
    }

    #[test]
    fn today_plus_month_clamps_day() {
        let now = datetime!(2026-01-31 10:00:00 UTC);
        let dt = eval_date_rule("today+1m", now, utc()).unwrap();
        assert_eq!(dt, datetime!(2026-02-28 00:00:00 UTC));
        let leap = eval_date_rule("today+1m", datetime!(2024-01-31 10:00:00 UTC), utc()).unwrap();
        assert_eq!(leap, datetime!(2024-02-29 00:00:00 UTC));
    }

    #[test]
    fn chained_terms() {
        let now = datetime!(2026-11-10 10:00:00 UTC);
        let dt = eval_date_rule("today+1w+2d", now, utc()).unwrap();
        assert_eq!(dt, datetime!(2026-11-19 00:00:00 UTC));
    }

    #[test]
    fn rejects_garbage() {
        let now = datetime!(2026-11-01 10:00:00 UTC);
        assert!(eval_date_rule("", now, utc()).is_err());
        assert!(eval_date_rule("tomorrow", now, utc()).is_err());
        assert!(eval_date_rule("now+", now, utc()).is_err());
        assert!(eval_date_rule("now+3", now, utc()).is_err());
        assert!(eval_date_rule("now+3h", now, utc()).is_err());
        assert!(eval_date_rule("nowadays", now, utc()).is_err());
    }
}
