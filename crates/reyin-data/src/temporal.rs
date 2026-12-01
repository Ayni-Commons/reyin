//! Date, datetime and time parsing (F1-072) into the canonical forms of C1-081.
//!
//! Canonical forms: `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM:SS[.mmm][offset]` and
//! `HH:MM:SS[.mmm]`. ISO 8601 text needs no locale; other numeric dates use
//! the declared locale's order and separator. Everything is ASCII, bounded
//! (cells over 64 bytes are rejected at once) and linear.

use crate::error::codes;
use crate::locale::{DateOrder, LocaleTag};

/// What a successful parse found.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Temporal {
    Date,
    DateTime,
    Time,
}

/// Why a parse failed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Fail {
    /// A per-cell error code (`E-DATE-FORMAT`, `E-DATE-YEAR2`).
    Code(&'static str),
    /// The text is a valid shape that depends on the locale and none is declared.
    NeedsLocale,
}

const FORMAT: Fail = Fail::Code(codes::DATE_FORMAT);
const MAX_LEN: usize = 64;

/// What the parse may assume.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Ctx {
    pub locale: Option<LocaleTag>,
    /// Two-digit years up to this value are 20yy, above it 19yy.
    pub pivot: Option<u8>,
}

const fn leap(y: u32) -> bool {
    (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400)
}

const fn days_in(y: u32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if leap(y) {
                29
            } else {
                28
            }
        }
    }
}

fn valid_date(y: u32, m: u32, d: u32) -> bool {
    (1..=9999).contains(&y) && (1..=12).contains(&m) && d >= 1 && d <= days_in(y, m)
}

/// Digits at `b[i..i + n]`, as a number.
fn digits(b: &[u8], i: usize, n: usize) -> Option<u32> {
    let s = b.get(i..i + n)?;
    s.iter()
        .all(u8::is_ascii_digit)
        .then(|| s.iter().fold(0, |a, d| a * 10 + u32::from(d - b'0')))
}

fn push2(out: &mut String, v: u32) {
    out.push(char::from(b'0' + (v / 10) as u8));
    out.push(char::from(b'0' + (v % 10) as u8));
}

fn push_date(out: &mut String, y: u32, m: u32, d: u32) {
    push2(out, y / 100);
    push2(out, y % 100);
    out.push('-');
    push2(out, m);
    out.push('-');
    push2(out, d);
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Meridiem {
    /// 12-hour clocks (`AM` or `PM`) may be used.
    Allowed,
    /// Only 24-hour clocks.
    Forbidden,
    /// 12-hour text is valid but the locale is not declared.
    NeedsLocale,
}

fn ampm_policy(locale: Option<LocaleTag>) -> Meridiem {
    match locale {
        None => Meridiem::NeedsLocale,
        Some(LocaleTag::Auto) => Meridiem::Allowed,
        Some(l) => match l.rules() {
            Some(r) if r.twelve_hour => Meridiem::Allowed,
            _ => Meridiem::Forbidden,
        },
    }
}

/// Parse a clock `H:MM[:SS[.f]]` (one to nine fraction digits) plus, per
/// `policy`, an `AM`/`PM` suffix and, when `offset_ok`, an RFC 3339 offset;
/// append `HH:MM:SS[.mmm][offset]`.
fn clock(
    s: &str,
    strict_hour: bool,
    offset_ok: bool,
    policy: Meridiem,
    out: Option<&mut String>,
) -> Result<(), Fail> {
    let b = s.as_bytes();
    let hl = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if !(1..=2).contains(&hl) || (strict_hour && hl != 2) {
        return Err(FORMAT);
    }
    let mut h = digits(b, 0, hl).ok_or(FORMAT)?;
    let mut i = hl;
    if b.get(i) != Some(&b':') {
        return Err(FORMAT);
    }
    i += 1;
    let mi = digits(b, i, 2).ok_or(FORMAT)?;
    i += 2;
    let mut sec = 0;
    let mut frac: Option<u32> = None;
    if b.get(i) == Some(&b':') {
        i += 1;
        sec = digits(b, i, 2).ok_or(FORMAT)?;
        i += 2;
        if matches!(b.get(i), Some(b'.' | b',')) {
            i += 1;
            let n = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
            if !(1..=9).contains(&n) {
                return Err(FORMAT);
            }
            // Pad or truncate to milliseconds (C1-081).
            let ms = (0..3).fold(0u32, |a, k| {
                a * 10
                    + b.get(i + k)
                        .filter(|_| k < n)
                        .map_or(0, |d| u32::from(d - b'0'))
            });
            frac = Some(ms);
            i += n;
        }
    }
    let rest = &s[i..];
    let mut offset: Option<&str> = None;
    let mut pm: Option<bool> = None;
    let trimmed = rest.trim_start_matches(' ');
    let up = trimmed.to_ascii_uppercase();
    if up == "AM" || up == "PM" {
        match policy {
            Meridiem::Forbidden => return Err(FORMAT),
            Meridiem::NeedsLocale => return Err(Fail::NeedsLocale),
            Meridiem::Allowed => pm = Some(up == "PM"),
        }
    } else if offset_ok && !rest.is_empty() {
        offset = Some(rest);
    } else if !rest.is_empty() {
        return Err(FORMAT);
    }
    if let Some(is_pm) = pm {
        if !(1..=12).contains(&h) {
            return Err(FORMAT);
        }
        h = h % 12 + if is_pm { 12 } else { 0 };
    }
    if h > 23 || mi > 59 || sec > 59 {
        return Err(FORMAT);
    }
    let mut off_text = "";
    if let Some(o) = offset {
        off_text = match o {
            "Z" | "z" => "Z",
            _ => {
                let ob = o.as_bytes();
                let sign_ok = matches!(ob.first(), Some(b'+' | b'-'));
                let ok = o.len() == 6
                    && sign_ok
                    && ob[3] == b':'
                    && digits(ob, 1, 2).is_some_and(|x| x <= 23)
                    && digits(ob, 4, 2).is_some_and(|x| x <= 59);
                if !ok {
                    return Err(FORMAT);
                }
                o
            }
        };
    }
    if let Some(out) = out {
        push2(out, h);
        out.push(':');
        push2(out, mi);
        out.push(':');
        push2(out, sec);
        if let Some(ms) = frac {
            out.push('.');
            out.push(char::from(b'0' + (ms / 100) as u8));
            out.push(char::from(b'0' + (ms / 10 % 10) as u8));
            out.push(char::from(b'0' + (ms % 10) as u8));
        }
        out.push_str(off_text);
    }
    Ok(())
}

/// Parse `text` as a date, datetime or time. With `out`, the canonical text is
/// written to it.
pub(crate) fn parse_temporal(
    text: &str,
    ctx: Ctx,
    mut out: Option<&mut String>,
) -> Result<Temporal, Fail> {
    if let Some(o) = out.as_deref_mut() {
        o.clear();
    }
    if !text.is_ascii() || text.len() > MAX_LEN || text.is_empty() {
        return Err(FORMAT);
    }
    let b = text.as_bytes();
    // ISO 8601 date, with an optional time: no locale needed.
    if b.len() >= 10 && b[4] == b'-' && b[7] == b'-' {
        let (y, m, d) = match (digits(b, 0, 4), digits(b, 5, 2), digits(b, 8, 2)) {
            (Some(y), Some(m), Some(d)) => (y, m, d),
            _ => return Err(FORMAT),
        };
        if !valid_date(y, m, d) {
            return Err(FORMAT);
        }
        if b.len() == 10 {
            if let Some(o) = out {
                push_date(o, y, m, d);
            }
            return Ok(Temporal::Date);
        }
        if !matches!(b[10], b'T' | b't' | b' ') {
            return Err(FORMAT);
        }
        // ISO times are 24-hour with a two-digit hour.
        let mut tail = String::new();
        clock(
            &text[11..],
            true,
            true,
            Meridiem::Forbidden,
            Some(&mut tail),
        )?;
        if let Some(o) = out {
            push_date(o, y, m, d);
            o.push('T');
            o.push_str(&tail);
        }
        return Ok(Temporal::DateTime);
    }
    // A clock on its own.
    let lead = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if (1..=2).contains(&lead) && b.get(lead) == Some(&b':') {
        let mut tail = String::new();
        clock(text, false, false, ampm_policy(ctx.locale), Some(&mut tail))?;
        if let Some(o) = out {
            o.push_str(&tail);
        }
        return Ok(Temporal::Time);
    }
    // A numeric date `a<sep>b<sep>c`.
    if !(1..=2).contains(&lead) {
        return Err(FORMAT);
    }
    let sep = *b.get(lead).ok_or(FORMAT)?;
    if !matches!(sep, b'/' | b'.') {
        return Err(FORMAT);
    }
    let a = digits(b, 0, lead).ok_or(FORMAT)?;
    let mut i = lead + 1;
    let ml = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    if !(1..=2).contains(&ml) {
        return Err(FORMAT);
    }
    let bb = digits(b, i, ml).ok_or(FORMAT)?;
    i += ml;
    if b.get(i) != Some(&sep) {
        return Err(FORMAT);
    }
    i += 1;
    let yl = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    if yl != 2 && yl != 4 {
        return Err(FORMAT);
    }
    let yraw = digits(b, i, yl).ok_or(FORMAT)?;
    i += yl;
    let time_part = match b.get(i) {
        None => None,
        Some(b' ') => Some(&text[i + 1..]),
        Some(_) => return Err(FORMAT),
    };
    // The shape is a numeric date: it needs a locale.
    let Some(locale) = ctx.locale else {
        // Needs a locale only when some concrete locale reads it (RR-08).
        let readable = crate::locale::DEFAULT_LOCALES.iter().any(|l| {
            let c = Ctx {
                locale: Some(*l),
                pivot: ctx.pivot,
            };
            matches!(
                parse_temporal(text, c, None),
                Ok(_) | Err(Fail::Code(codes::DATE_YEAR2))
            )
        });
        return Err(if readable { Fail::NeedsLocale } else { FORMAT });
    };
    let order = match locale.rules() {
        Some(r) => {
            if u8::try_from(r.date_sep).ok() != Some(sep) {
                return Err(FORMAT);
            }
            r.order
        }
        // `auto`: the part larger than 12 names the day; a dot means day first;
        // two small, different parts are ambiguous and never guessed.
        None => {
            if sep == b'.' || (a > 12 && bb <= 12) || a == bb {
                DateOrder::DayMonthYear
            } else if bb > 12 && a <= 12 {
                DateOrder::MonthDayYear
            } else {
                return Err(FORMAT);
            }
        }
    };
    let (m, d) = match order {
        DateOrder::MonthDayYear => (a, bb),
        DateOrder::DayMonthYear => (bb, a),
    };
    let y = if yl == 2 {
        match ctx.pivot {
            Some(p) => {
                if yraw <= u32::from(p) {
                    2000 + yraw
                } else {
                    1900 + yraw
                }
            }
            None => {
                // Only a calendar-valid day and month is a two-digit-year problem.
                let ok = (1..=12).contains(&m) && d >= 1 && d <= days_in(2000, m);
                return Err(if ok {
                    Fail::Code(codes::DATE_YEAR2)
                } else {
                    FORMAT
                });
            }
        }
    } else {
        yraw
    };
    if !valid_date(y, m, d) {
        return Err(FORMAT);
    }
    match time_part {
        None => {
            if let Some(o) = out {
                push_date(o, y, m, d);
            }
            Ok(Temporal::Date)
        }
        Some(t) => {
            let mut tail = String::new();
            clock(t, false, false, ampm_policy(Some(locale)), Some(&mut tail))?;
            if let Some(o) = out {
                push_date(o, y, m, d);
                o.push('T');
                o.push_str(&tail);
            }
            Ok(Temporal::DateTime)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(t: &str, l: Option<LocaleTag>) -> Result<(Temporal, String), Fail> {
        let mut s = String::new();
        parse_temporal(
            t,
            Ctx {
                locale: l,
                pivot: None,
            },
            Some(&mut s),
        )
        .map(|k| (k, s))
    }

    #[test]
    fn iso_needs_no_locale_and_is_canonical() {
        assert_eq!(p("2026-01-05", None).unwrap().1, "2026-01-05");
        assert_eq!(
            p("2026-01-05 07:08", None).unwrap().1,
            "2026-01-05T07:08:00"
        );
        assert_eq!(
            p("2026-01-05t07:08:09.5", None).unwrap().1,
            "2026-01-05T07:08:09.500"
        );
        assert_eq!(
            p("2026-01-05T07:08:09.123456789Z", None).unwrap().1,
            "2026-01-05T07:08:09.123Z"
        );
        assert_eq!(
            p("2026-01-05T07:08:09+02:00", None).unwrap().1,
            "2026-01-05T07:08:09+02:00"
        );
        assert!(p("2026-01-05T07:08:09+0200", None).is_err());
        assert!(p("2026-02-31", None).is_err());
        assert!(p("2028-02-29", None).is_ok());
        assert!(p("2027-02-29", None).is_err());
        assert!(p("2026-01-05 25:00", None).is_err());
        assert!(p("2026-01-05T07:08:60", None).is_err());
    }

    #[test]
    fn ambiguous_numeric_date_by_locale() {
        use LocaleTag::*;
        assert_eq!(p("05/01/2026", Some(En)).unwrap().1, "2026-05-01");
        assert_eq!(p("05/01/2026", Some(PtBr)).unwrap().1, "2026-01-05");
        assert_eq!(p("05/01/2026", Some(Fr)).unwrap().1, "2026-01-05");
        assert_eq!(p("05/01/2026", Some(Es)).unwrap().1, "2026-01-05");
        assert_eq!(p("05.01.2026", Some(De)).unwrap().1, "2026-01-05");
        assert_eq!(p("5/1/2026", Some(En)).unwrap().1, "2026-05-01");
        // The wrong separator for the locale is a format error.
        assert_eq!(p("05.01.2026", Some(En)), Err(FORMAT));
        assert_eq!(p("05/01/2026", Some(De)), Err(FORMAT));
        // No locale: valid numeric shape needs one.
        assert_eq!(p("05/01/2026", None), Err(Fail::NeedsLocale));
        assert_eq!(p("05/01/26", None), Err(Fail::NeedsLocale));
        // Text no locale accepts is a format error, not a locale request.
        assert_eq!(p("31/02/2026", None), Err(FORMAT));
        assert_eq!(p("99/99/2026", None), Err(FORMAT));
        assert_eq!(p("99/99/26", Some(En)), Err(FORMAT));
        assert_eq!(p("31/02/2026", Some(PtBr)), Err(FORMAT));
        assert_eq!(p("05/01/26", Some(En)), Err(Fail::Code(codes::DATE_YEAR2)));
        assert_eq!(p("hello", None), Err(FORMAT));
    }

    #[test]
    fn pivot_expands_two_digit_years() {
        let ctx = Ctx {
            locale: Some(LocaleTag::PtBr),
            pivot: Some(49),
        };
        let mut s = String::new();
        parse_temporal("05/01/26", ctx, Some(&mut s)).unwrap();
        assert_eq!(s, "2026-01-05");
        parse_temporal("05/01/75", ctx, Some(&mut s)).unwrap();
        assert_eq!(s, "1975-01-05");
    }

    #[test]
    fn auto_never_guesses_ambiguous_dates() {
        use LocaleTag::Auto;
        assert_eq!(p("25/12/2026", Some(Auto)).unwrap().1, "2026-12-25");
        assert_eq!(p("12/25/2026", Some(Auto)).unwrap().1, "2026-12-25");
        assert_eq!(p("05/05/2026", Some(Auto)).unwrap().1, "2026-05-05");
        assert_eq!(p("05/01/2026", Some(Auto)), Err(FORMAT));
        assert_eq!(p("05.01.2026", Some(Auto)).unwrap().1, "2026-01-05");
    }

    #[test]
    fn clocks_and_meridiem() {
        use LocaleTag::*;
        assert_eq!(
            p("13:05", None).unwrap(),
            (Temporal::Time, "13:05:00".into())
        );
        assert_eq!(p("1:05 PM", Some(En)).unwrap().1, "13:05:00");
        assert_eq!(p("12:00 AM", Some(En)).unwrap().1, "00:00:00");
        assert_eq!(p("12:30pm", Some(En)).unwrap().1, "12:30:00");
        assert_eq!(p("1:05 PM", None), Err(Fail::NeedsLocale));
        assert_eq!(p("1:05 PM", Some(De)), Err(FORMAT));
        assert_eq!(p("13:05 PM", Some(En)), Err(FORMAT));
        assert_eq!(
            p("05/01/2026 1:05 PM", Some(En)).unwrap().1,
            "2026-05-01T13:05:00"
        );
        assert_eq!(
            p("05.01.2026 13:05:09", Some(De)).unwrap().1,
            "2026-01-05T13:05:09"
        );
    }

    #[test]
    fn hostile_text_is_an_error_not_a_panic() {
        let long = "9".repeat(500);
        for t in [
            "",
            " ",
            "-",
            "--",
            "2026-",
            "2026-01-0",
            "0000-01-01",
            "1/1/",
            "/1/2026",
            "1//2026",
            "99:99",
            ":",
            "1:",
            "é/1/2026",
            "2026-01-05T",
            "2026-01-05T07:08:09.",
            "١/١/٢٠٢٦",
            "\u{0}",
            long.as_str(),
        ] {
            for l in [None, Some(LocaleTag::En), Some(LocaleTag::Auto)] {
                let _ = p(t, l);
            }
        }
    }
}
