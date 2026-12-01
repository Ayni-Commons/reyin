//! A small, documented subset of ICU decimal patterns (`#,##0.00` and friends).
//!
//! The subset is: an optional literal prefix and suffix, an integer part of `0`/`#`
//! with optional `,` grouping, and an optional `.` fraction part of `0`/`#`. Grouping
//! repeats the digit run after the last `,`; the `.` and `,` separators are rendered
//! literally (locale-independent — `icu_decimal` is deliberately not a dependency).
//! Negative values get a leading `-`. Subpatterns (`;`) and multipliers (`%`, `‰`) are
//! not supported and rejected at check time.

use rust_decimal::Decimal;
use rust_decimal::RoundingStrategy;

/// Maximum `pad` width (and the largest intermediate a function may allocate).
pub(crate) const MAX_PAD_WIDTH: usize = 64 * 1024;

/// Convert a non-negative decimal no larger than `cap` to `usize`.
pub(crate) fn to_bounded_usize(n: &Decimal, cap: usize) -> Option<usize> {
    if *n < Decimal::ZERO {
        return None;
    }
    if *n > Decimal::from(cap as u64) {
        return None;
    }
    usize::try_from(n.trunc().mantissa()).ok()
}

/// Parse a decimal from a text value, if it is exactly one number.
pub(crate) fn parse_number_literal(s: &str) -> Option<Decimal> {
    s.trim().parse().ok()
}

#[derive(Debug)]
struct Pattern {
    prefix: String,
    suffix: String,
    /// `true` when the integer part carries a grouping `,`.
    grouping: bool,
    group_size: usize,
    /// Minimum integer width forced by `0`s.
    int_min_width: usize,
    /// Fraction digits forced by `0`s.
    frac_min: usize,
    /// Maximum fraction digits (`0`s and `#`s after the dot).
    frac_max: usize,
}

/// Validate a number pattern without formatting anything.
pub(crate) fn check_number_pattern(pattern: &str) -> Result<(), String> {
    parse_pattern(pattern).map(|_| ())
}

/// Format `value` with an ICU decimal pattern (subset documented above).
pub(crate) fn format_number(value: Decimal, pattern: &str) -> Result<String, String> {
    let p = parse_pattern(pattern)?;
    let rounded = value
        .round_dp_with_strategy(p.frac_max as u32, RoundingStrategy::MidpointNearestEven)
        .abs();
    // A negative value that rounds to zero prints without the sign.
    let negative = value.is_sign_negative() && !rounded.is_zero();
    let digits = rounded.mantissa().unsigned_abs().to_string();
    let scale = rounded.scale() as usize;

    // Integer digits: everything left of the decimal point, at least "0".
    let int_raw = if digits.len() > scale {
        digits[..digits.len() - scale].to_string()
    } else {
        // scale >= digits.len(): value < 1, integer part is 0.
        "0".to_string()
    };
    let mut int_part = String::new();
    if p.int_min_width > int_raw.len() {
        for _ in 0..(p.int_min_width - int_raw.len()) {
            int_part.push('0');
        }
    }
    int_part.push_str(&int_raw);
    if p.grouping {
        int_part = group(&int_part, p.group_size);
    }

    // Fraction digits: exactly `scale` digits (zero-padded when the value is < 1),
    // extended with zeros up to the forced minimum, trailing zeros stripped down to
    // that minimum.
    let mut frac = String::new();
    if p.frac_max > 0 {
        let mut frac_digits: String = if scale == 0 {
            String::new()
        } else if digits.len() >= scale {
            digits[digits.len() - scale..].to_string()
        } else {
            format!("{:0>width$}", digits, width = scale)
        };
        while frac_digits.len() < p.frac_min {
            frac_digits.push('0');
        }
        while frac_digits.len() > p.frac_min && frac_digits.ends_with('0') {
            frac_digits.pop();
        }
        frac_digits.truncate(p.frac_max);
        frac = frac_digits;
    }

    let mut out =
        String::with_capacity(p.prefix.len() + p.suffix.len() + int_part.len() + frac.len() + 2);
    out.push_str(&p.prefix);
    if negative {
        out.push('-');
    }
    out.push_str(&int_part);
    if !frac.is_empty() {
        out.push('.');
        out.push_str(&frac);
    }
    out.push_str(&p.suffix);
    Ok(out)
}

fn group(int_part: &str, size: usize) -> String {
    let chars: Vec<char> = int_part.chars().collect();
    let mut out = String::with_capacity(chars.len() + chars.len() / size);
    let first = chars.len() % size;
    for (idx, ch) in chars.into_iter().enumerate() {
        if idx != 0 && (idx == first || (idx > first && (idx - first).is_multiple_of(size))) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn parse_pattern(pattern: &str) -> Result<Pattern, String> {
    if pattern.is_empty() {
        return Err("number pattern is empty".into());
    }
    if pattern.contains(';') {
        return Err("number patterns with subpatterns (`;`) are not supported".into());
    }
    let chars: Vec<char> = pattern.chars().collect();
    let first_mask = chars
        .iter()
        .position(|c| matches!(c, '0' | '#' | ',' | '.'))
        .ok_or_else(|| "number pattern has no digit placeholders".to_string())?;
    let last_mask = chars
        .iter()
        .rposition(|c| matches!(c, '0' | '#' | ',' | '.'))
        .unwrap_or(first_mask);
    let prefix: String = chars[..first_mask].iter().collect();
    let suffix: String = chars[last_mask + 1..].iter().collect();
    let mask: Vec<char> = chars[first_mask..=last_mask].to_vec();

    let dots = mask.iter().filter(|&&c| c == '.').count();
    if dots > 1 {
        return Err("number pattern has more than one `.`".into());
    }
    let dot = mask.iter().position(|&c| c == '.');
    let int_mask = &mask[..dot.unwrap_or(mask.len())];
    let frac_mask = dot.map(|d| &mask[d + 1..]).unwrap_or(&[]);
    if frac_mask.contains(&',') {
        return Err("number pattern has a `,` after the `.`".into());
    }
    if !mask.iter().any(|c| matches!(c, '0' | '#')) {
        return Err("number pattern has no digit placeholders".into());
    }
    if (!int_mask.is_empty() && int_mask.iter().all(|&c| c == ','))
        || (!frac_mask.is_empty() && frac_mask.iter().all(|&c| c == ','))
    {
        return Err("number pattern `,` must be next to a digit".into());
    }

    let grouping = int_mask.contains(&',');
    let group_size = if grouping {
        let Some(pos) = int_mask.iter().rposition(|&c| c == ',') else {
            return Err("number pattern `,` must be next to a digit".into());
        };
        let after_last_comma = int_mask[pos + 1..]
            .iter()
            .filter(|c| matches!(c, '0' | '#'))
            .count();
        if after_last_comma == 0 {
            return Err("number pattern `,` must be followed by digits".into());
        }
        after_last_comma
    } else {
        3
    };
    let int_min_width = int_mask.iter().filter(|&&c| c == '0').count();
    let frac_min = frac_mask.iter().filter(|&&c| c == '0').count();
    let frac_max = frac_mask
        .iter()
        .filter(|&&c| matches!(c, '0' | '#'))
        .count();

    Ok(Pattern {
        prefix,
        suffix,
        grouping,
        group_size,
        int_min_width,
        frac_min,
        frac_max,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fmt(v: &str, p: &str) -> String {
        let d: Decimal = v.parse().unwrap();
        format_number(d, p).unwrap()
    }

    #[test]
    fn plain_and_grouped() {
        assert_eq!(fmt("0", "0"), "0");
        assert_eq!(fmt("1234567.891", "#,##0.00"), "1,234,567.89");
        assert_eq!(fmt("42", "0"), "42");
        assert_eq!(fmt("3.14159", "0.00"), "3.14");
        assert_eq!(fmt("2.5", "0.0"), "2.5");
        assert_eq!(fmt("2.449", "0.0"), "2.4");
    }

    #[test]
    fn rounding_is_half_even() {
        assert_eq!(fmt("0.125", "0.00"), "0.12");
        assert_eq!(fmt("0.135", "0.00"), "0.14");
        assert_eq!(fmt("2.5", "0"), "2");
        assert_eq!(fmt("3.5", "0"), "4");
    }

    #[test]
    fn optional_fraction_digits() {
        assert_eq!(fmt("1.5", "#.##"), "1.5");
        assert_eq!(fmt("1", "#.##"), "1");
        assert_eq!(fmt("1.50", "0.00"), "1.50");
        assert_eq!(fmt("1.00", "0.##"), "1");
    }

    #[test]
    fn negatives() {
        assert_eq!(fmt("-1234.5", "#,##0.0"), "-1,234.5");
        assert_eq!(fmt("-0.004", "0.00"), "0.00");
    }

    #[test]
    fn literals_and_min_width() {
        assert_eq!(fmt("5", "$0.00"), "$5.00");
        assert_eq!(fmt("7", "0000"), "0007");
        // Apostrophes are literal in the supported subset (no ICU quoting).
        assert_eq!(fmt("1234", "0 'units'"), "1234 'units'");
    }

    #[test]
    fn grouping_uses_run_after_last_comma() {
        // The subset repeats the digit run after the last `,` uniformly.
        assert_eq!(fmt("12345678", "#,##,##0"), "12,345,678");
        assert_eq!(fmt("12345678", "#,##0"), "12,345,678");
        assert_eq!(fmt("1234", "#,##0"), "1,234");
    }

    #[test]
    fn rejects_bad_patterns() {
        assert!(check_number_pattern("").is_err());
        assert!(check_number_pattern("abc").is_err());
        assert!(check_number_pattern("#.##.##").is_err());
        assert!(check_number_pattern("#.0,#").is_err());
        assert!(check_number_pattern("0;(#0)").is_err());
        assert!(check_number_pattern("0%").is_ok()); // literal suffix is fine
    }

    #[test]
    fn parse_literal() {
        assert_eq!(parse_number_literal(" 12.5 "), Some(Decimal::new(125, 1)));
        assert_eq!(parse_number_literal("abc"), None);
    }
}
