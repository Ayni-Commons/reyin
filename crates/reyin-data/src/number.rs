//! Strict, allocation-free-by-default number scanning (F1-070, F1-071).
//!
//! One scanner serves inference (no output buffer) and typing (canonical
//! text out). It is linear in the cell length, never panics and never
//! indexes outside the string.

use crate::locale::LocaleTag;

const NBSP: char = '\u{00A0}';
const NNBSP: char = '\u{202F}';

/// The separators one scan accepts.
#[derive(Copy, Clone, Debug)]
pub(crate) struct NumSpec<'a> {
    pub decimal: Option<char>,
    pub groups: &'a [char],
}

/// Plain numbers: `.` decimal mark, no grouping (JSON and workbook numbers).
pub(crate) const PLAIN: NumSpec<'static> = NumSpec {
    decimal: Some('.'),
    groups: &[],
};

const SPACES: [char; 3] = [' ', NBSP, NNBSP];
const DOT_AND_SPACES: [char; 4] = ['.', ' ', NBSP, NNBSP];
const COMMA_AND_SPACES: [char; 4] = [',', ' ', NBSP, NNBSP];

/// The result of a successful scan.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shape {
    /// No decimal mark and no exponent.
    pub integral: bool,
    /// The exact value of an integral number (always within `i64`).
    pub int_value: Option<i64>,
}

/// Why a scan failed; the caller maps both to `E-NUM-FORMAT`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Malformed;

/// Characters that make a number locale dependent.
pub(crate) fn is_separator(c: char) -> bool {
    matches!(c, '.' | ',' | ' ' | NBSP | NNBSP | '\'')
}

/// Whether `text` could only be a number: digits, sign, exponent and separators.
pub(crate) fn has_number_alphabet(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | 'e' | 'E') || is_separator(c))
}

fn group_len(rest: &str, groups: &[char]) -> Option<usize> {
    let c = rest.chars().next()?;
    groups.contains(&c).then(|| c.len_utf8())
}

/// Scan `text` against `spec`; when `out` is given, push the canonical text
/// (`-`, digits, `.`, digits, `e`, exponent) into it.
///
/// Rules (F1-070): optional sign; integer digits that are ungrouped or grouped
/// as a leading 1 to 3 digits then groups of exactly three; no leading zero
/// except a lone `0`; an optional decimal mark followed by at least one digit;
/// an optional exponent of one to four digits. Anything else is malformed.
/// Integral values must fit `i64` (F1-071).
pub(crate) fn scan_number(
    text: &str,
    spec: &NumSpec<'_>,
    mut out: Option<&mut String>,
) -> Result<Shape, Malformed> {
    let mut s = text;
    let mut neg = false;
    if let Some(r) = s.strip_prefix('-') {
        neg = true;
        s = r;
    } else if let Some(r) = s.strip_prefix('+') {
        s = r;
    }
    if let Some(o) = &mut out {
        o.clear();
        if neg {
            o.push('-');
        }
    }
    let b = s.as_bytes();
    let mut i = 0usize;
    let mut first_len = 0usize;
    let mut int_digits = 0usize;
    let mut mag: Option<u64> = Some(0);
    let mut first_run = true;
    loop {
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let len = i - start;
        if len == 0 {
            return Err(Malformed);
        }
        if first_run {
            first_len = len;
            // No leading zero except a lone `0`; a lone `0` cannot lead a group.
            if len > 1 && b[start] == b'0' {
                return Err(Malformed);
            }
        } else if len != 3 {
            return Err(Malformed);
        }
        for &d in &b[start..i] {
            mag = mag
                .and_then(|m| m.checked_mul(10))
                .and_then(|m| m.checked_add(u64::from(d - b'0')));
            if let Some(o) = &mut out {
                o.push(char::from(d));
            }
        }
        int_digits += len;
        match group_len(&s[i..], spec.groups) {
            Some(n) => {
                if first_run && (first_len > 3 || (first_len == 1 && b[start] == b'0')) {
                    return Err(Malformed);
                }
                i += n;
                first_run = false;
            }
            None => break,
        }
    }
    let mut integral = true;
    if let Some(dm) = spec.decimal
        && s[i..].starts_with(dm)
    {
        i += dm.len_utf8();
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return Err(Malformed);
        }
        integral = false;
        if let Some(o) = &mut out {
            o.push('.');
            o.push_str(&s[start..i]);
        }
    }
    let mut exp: i64 = 0;
    if i < b.len() && matches!(b[i], b'e' | b'E') {
        i += 1;
        let mut eneg = false;
        if i < b.len() && matches!(b[i], b'+' | b'-') {
            eneg = b[i] == b'-';
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let n = i - start;
        if n == 0 || n > 4 {
            return Err(Malformed);
        }
        for &d in &b[start..i] {
            exp = exp * 10 + i64::from(d - b'0');
        }
        if eneg {
            exp = -exp;
        }
        integral = false;
        if let Some(o) = &mut out {
            o.push('e');
            if eneg {
                o.push('-');
            }
            o.push_str(&s[start..i]);
        }
    }
    if i != b.len() {
        return Err(Malformed);
    }
    if integral {
        let m = mag.ok_or(Malformed)?;
        let value = if neg {
            if m > (i64::MAX as u64) + 1 {
                return Err(Malformed);
            }
            0i64.wrapping_sub(m as i64)
        } else {
            i64::try_from(m).map_err(|_| Malformed)?
        };
        Ok(Shape {
            integral: true,
            int_value: Some(value),
        })
    } else {
        // Keep the value representable as a finite f64 without parsing it: the
        // decimal exponent (digits - 1 + exp) stays at or below 308. Values that
        // underflow to 0.0 keep their exact `canonical` text.
        let int_len = i64::try_from(int_digits).unwrap_or(i64::MAX);
        if !(-400..=400).contains(&exp) || int_len.saturating_add(exp) > 309 {
            return Err(Malformed);
        }
        Ok(Shape {
            integral: false,
            int_value: None,
        })
    }
}

/// The scan specification of a concrete locale.
pub(crate) fn locale_spec(tag: LocaleTag) -> Option<NumSpec<'static>> {
    tag.rules().map(|r| NumSpec {
        decimal: Some(r.decimal),
        groups: r.groups,
    })
}

/// The per-cell specification of the explicit `auto` mode, and whether the
/// reading is ambiguous (a single separator followed by exactly three digits
/// after a one to three digit integer, like `1,234`). Ambiguous values are read
/// in the English convention (`,` groups, `.` is a decimal mark).
pub(crate) fn auto_spec(text: &str) -> (NumSpec<'static>, bool) {
    let dots = text.matches('.').count();
    let commas = text.matches(',').count();
    if dots > 0 && commas > 0 {
        let last_dot = text.rfind('.').unwrap_or(0);
        let last_comma = text.rfind(',').unwrap_or(0);
        return if last_dot > last_comma {
            (
                NumSpec {
                    decimal: Some('.'),
                    groups: &COMMA_AND_SPACES,
                },
                false,
            )
        } else {
            (
                NumSpec {
                    decimal: Some(','),
                    groups: &DOT_AND_SPACES,
                },
                false,
            )
        };
    }
    let (sep, n) = if dots > 0 {
        ('.', dots)
    } else if commas > 0 {
        (',', commas)
    } else {
        return (
            NumSpec {
                decimal: None,
                groups: &SPACES,
            },
            false,
        );
    };
    let groups: &'static [char] = if sep == '.' {
        &DOT_AND_SPACES
    } else {
        &COMMA_AND_SPACES
    };
    if n > 1 {
        return (
            NumSpec {
                decimal: None,
                groups,
            },
            false,
        );
    }
    let idx = text.find(sep).unwrap_or(0);
    let before = text[..idx].trim_start_matches(['+', '-']);
    let after = &text[idx + 1..];
    let after_digits = after.bytes().take_while(u8::is_ascii_digit).count();
    let tail_ok = after[after_digits..].is_empty() || after[after_digits..].starts_with(['e', 'E']);
    // A leading zero can never start a thousands group, so `0,125` is plain.
    let ambiguous = (1..=3).contains(&before.len())
        && before != "0"
        && before.bytes().all(|b| b.is_ascii_digit())
        && after_digits == 3
        && tail_ok;
    if ambiguous {
        // English reading: `,` is a group mark, `.` the decimal mark.
        let spec = if sep == ',' {
            NumSpec {
                decimal: None,
                groups: &COMMA_AND_SPACES,
            }
        } else {
            NumSpec {
                decimal: Some('.'),
                groups: &SPACES,
            }
        };
        return (spec, true);
    }
    (
        NumSpec {
            decimal: Some(sep),
            groups: &SPACES,
        },
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canon(t: &str, spec: &NumSpec<'_>) -> Option<(String, Shape)> {
        let mut s = String::new();
        scan_number(t, spec, Some(&mut s)).ok().map(|sh| (s, sh))
    }

    fn en() -> NumSpec<'static> {
        locale_spec(LocaleTag::En).unwrap()
    }
    fn de() -> NumSpec<'static> {
        locale_spec(LocaleTag::De).unwrap()
    }
    fn fr() -> NumSpec<'static> {
        locale_spec(LocaleTag::Fr).unwrap()
    }

    #[test]
    fn locale_vectors() {
        assert_eq!(canon("1,234.5", &en()).unwrap().0, "1234.5");
        assert_eq!(canon("1.234,5", &de()).unwrap().0, "1234.5");
        assert_eq!(canon("1\u{202F}234,5", &fr()).unwrap().0, "1234.5");
        assert_eq!(canon("1\u{00A0}234,5", &fr()).unwrap().0, "1234.5");
        assert_eq!(canon("1 234,5", &fr()).unwrap().0, "1234.5");
        assert_eq!(canon("-0,5", &de()).unwrap().0, "-0.5");
        assert_eq!(canon("1.234.567,89", &de()).unwrap().0, "1234567.89");
        assert_eq!(canon("1234567,89", &de()).unwrap().0, "1234567.89");
    }

    #[test]
    fn strictness() {
        for bad in [
            "",
            "-",
            "+",
            "1,23,456",
            "12,3456",
            ",5",
            "5,",
            "0,123.4",
            "01",
            "1 2",
            "1e",
            "1e12345",
            "1.5e999",
            "9223372036854775808",
            "$5",
            "5%",
            "1..2",
            "١٢",
            "1,,234",
        ] {
            assert!(scan_number(bad, &en(), None).is_err(), "{bad}");
        }
        // en: `.` is the decimal mark, so 1.234 is a decimal, not a group.
        assert_eq!(canon("1.234", &en()).unwrap().0, "1.234");
        // de: 1.234 is one thousand two hundred thirty-four.
        assert_eq!(canon("1.234", &de()).unwrap().1.int_value, Some(1234));
        assert_eq!(canon("1,234", &de()).unwrap().0, "1.234");
        assert!(scan_number("1.23", &de(), None).is_err());
    }

    #[test]
    fn i64_bounds() {
        let p = PLAIN;
        assert_eq!(
            scan_number("9223372036854775807", &p, None)
                .unwrap()
                .int_value,
            Some(i64::MAX)
        );
        assert_eq!(
            scan_number("-9223372036854775808", &p, None)
                .unwrap()
                .int_value,
            Some(i64::MIN)
        );
        assert!(scan_number("-9223372036854775809", &p, None).is_err());
    }

    #[test]
    fn q03_leading_zero_decimals_are_not_ambiguous_in_auto() {
        for (t, want) in [("0,125", "0.125"), ("-0,125", "-0.125"), ("0.125", "0.125")] {
            let (s, amb) = auto_spec(t);
            assert!(!amb, "{t}");
            assert_eq!(canon(t, &s).unwrap().0, want);
        }
        assert!(auto_spec("1,125").1);
    }

    #[test]
    fn q06_finite_f64_range_is_accepted() {
        assert!(scan_number("1e308", &PLAIN, None).is_ok());
        assert!(scan_number("1.797e308", &PLAIN, None).is_ok());
        assert!(scan_number("1e309", &PLAIN, None).is_err());
    }

    #[test]
    fn auto_flags_ambiguity() {
        let (s, amb) = auto_spec("1,234");
        assert!(amb);
        assert_eq!(canon("1,234", &s).unwrap().0, "1234");
        let (s, amb) = auto_spec("1.234");
        assert!(amb);
        assert_eq!(canon("1.234", &s).unwrap().0, "1.234");
        let (s, amb) = auto_spec("12,5");
        assert!(!amb);
        assert_eq!(canon("12,5", &s).unwrap().0, "12.5");
        let (s, amb) = auto_spec("1.234,56");
        assert!(!amb);
        assert_eq!(canon("1.234,56", &s).unwrap().0, "1234.56");
        let (s, _) = auto_spec("1,234,567");
        assert_eq!(canon("1,234,567", &s).unwrap().0, "1234567");
    }
}
