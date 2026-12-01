//! Exact decimal comparison. No floating point is used anywhere in the evaluators.
//!
//! A decimal is read from its text (`-12`, `0.5`, `1.5e3`) into digits and a magnitude, so
//! `2`, `2.0` and `2e0` are equal and `1.9999999999999999999999` is below `2`. The text is
//! bounded before anything is allocated.

use std::cmp::Ordering;

/// Longest decimal text the evaluators read, in bytes. A JSON number from a payload is far
/// shorter; a longer text is `None` (an error one level up), never a large allocation.
pub(crate) const MAX_DECIMAL_TEXT: usize = 1024;

/// `0.<digits> x 10^mag`, digits without leading or trailing zeros (empty for zero).
struct Dec {
    neg: bool,
    digits: Vec<u8>,
    mag: i128,
}

fn parse(s: &str) -> Option<Dec> {
    if s.len() > MAX_DECIMAL_TEXT {
        return None;
    }
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let (mantissa, exp) = match rest.find(['e', 'E']) {
        Some(i) => {
            let e = &rest[i + 1..];
            let e = e.strip_prefix('+').unwrap_or(e);
            let digits = e.strip_prefix('-').unwrap_or(e);
            if e.len() > 15 || digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (&rest[..i], e.parse::<i128>().ok()?)
        }
        None => (rest, 0),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    let all: Vec<u8> = int_part
        .bytes()
        .chain(frac_part.bytes())
        .map(|b| b.is_ascii_digit().then(|| b - b'0'))
        .collect::<Option<_>>()?;
    let leading = all.iter().take_while(|d| **d == 0).count();
    if leading == all.len() {
        return Some(Dec {
            neg: false,
            digits: Vec::new(),
            mag: 0,
        });
    }
    let trailing = all.iter().rev().take_while(|d| **d == 0).count();
    let digits = all[leading..all.len() - trailing].to_vec();
    let mag =
        i128::try_from(all.len() - leading).ok()? + exp - i128::try_from(frac_part.len()).ok()?;
    Some(Dec { neg, digits, mag })
}

fn cmp_dec(a: &Dec, b: &Dec) -> Ordering {
    match (a.digits.is_empty(), b.digits.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => {
            return if b.neg {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        (false, true) => {
            return if a.neg {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        _ => {}
    }
    if a.neg != b.neg {
        return if a.neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let by_size = a.mag.cmp(&b.mag).then_with(|| a.digits.cmp(&b.digits));
    if a.neg { by_size.reverse() } else { by_size }
}

/// Compares the exact decimal `text` with the integer `n`. `None` when `text` is not a
/// decimal or is longer than the bound.
pub(crate) fn cmp_with_int(text: &str, n: i64) -> Option<Ordering> {
    let a = parse(text)?;
    let b = parse(&n.to_string())?;
    Some(cmp_dec(&a, &b))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn decimals_compare_exactly() {
        let c = |a: &str, n: i64| cmp_with_int(a, n).unwrap();
        assert_eq!(c("2", 2), Ordering::Equal);
        assert_eq!(c("2.0", 2), Ordering::Equal);
        assert_eq!(c("2.5", 2), Ordering::Greater);
        assert_eq!(c("1.9999999999999999999999", 2), Ordering::Less);
        assert_eq!(c("-0.5", 0), Ordering::Less);
        assert_eq!(c("-0", 0), Ordering::Equal);
        assert_eq!(c("1.5e3", 1500), Ordering::Equal);
        assert_eq!(c("1e2", 99), Ordering::Greater);
        assert_eq!(c("1e-2", 1), Ordering::Less);
        assert_eq!(c("-2.5", -3), Ordering::Greater);
        assert_eq!(c("9223372036854775807.5", i64::MAX), Ordering::Greater);
        assert_eq!(c("-9223372036854775808", i64::MIN), Ordering::Equal);
        assert!(cmp_with_int("x", 1).is_none());
        assert!(cmp_with_int("1e", 1).is_none());
        assert!(cmp_with_int("1e99999999999999999999", 1).is_none());
        assert!(cmp_with_int(&"9".repeat(MAX_DECIMAL_TEXT + 1), 1).is_none());
    }
}
