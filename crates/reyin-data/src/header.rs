//! Header naming and automatic detection (F1-024, F1-025, RR-08).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::budget::BudgetClock;
use crate::error::DataError;

use crate::table::{Diagnostic, HeaderDecision, HeaderMode, HeaderReason, Severity};

/// Names for `column_N` (1-based).
pub(crate) fn generated(width: usize) -> Vec<String> {
    (1..=width).map(|n| format!("column_{n}")).collect()
}

/// Trim, name empty cells `column_N` and rename duplicates `name`, `name_2`,
/// `name_3` (F1-025). Returns the names and the number of renamed duplicates.
///
/// Linear in the total name length: the next free suffix is tracked per name,
/// and a suffixed name can only collide with an original name (a numeric
/// suffix has no underscore, so two different bases never give the same
/// candidate). The clock is checked once per name (F1-089).
pub(crate) fn clean_names(
    raw: &[String],
    clock: &BudgetClock,
) -> Result<(Vec<String>, u64), DataError> {
    let trimmed: Vec<Cow<'_, str>> = raw
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let t = h.trim();
            if t.is_empty() {
                Cow::Owned(format!("column_{}", i + 1))
            } else {
                Cow::Borrowed(t)
            }
        })
        .collect();
    // Every original name is reserved, so a suffixed name never steals a
    // name that appears later in the row.
    let reserved: HashSet<&str> = trimmed.iter().map(Cow::as_ref).collect();
    let mut first_seen: HashSet<&str> = HashSet::with_capacity(trimmed.len());
    let mut next_suffix: HashMap<&str, u64> = HashMap::new();
    let mut out = Vec::with_capacity(raw.len());
    let mut dups = 0u64;
    for name in &trimmed {
        clock.check()?;
        if first_seen.insert(name.as_ref()) {
            out.push(name.to_string());
            continue;
        }
        dups += 1;
        let n = next_suffix.entry(name.as_ref()).or_insert(2);
        loop {
            let candidate = format!("{name}_{n}");
            *n += 1;
            if !reserved.contains(candidate.as_str()) {
                out.push(candidate);
                break;
            }
        }
    }
    Ok((out, dups))
}

/// The `W-HEADER-DUP` warning.
pub(crate) fn dup_warning(count: u64) -> Diagnostic {
    let mut d = Diagnostic::new("W-HEADER-DUP", Severity::Warning, None);
    d.count = count;
    d
}

/// Case and space insensitive form used to compare header cells (F1-024).
pub(crate) fn fold(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_digit_sep(c: char) -> bool {
    matches!(c, '.' | ',' | '\'' | ' ' | '\u{a0}' | '\u{202f}')
}

/// A coarse "looks like a number in some supported locale" test.
pub(crate) fn looks_numeric(s: &str) -> bool {
    let t = s.trim();
    let t = t.strip_prefix(['+', '-']).unwrap_or(t);
    let (mantissa, exponent) = match t.find(['e', 'E']) {
        Some(i) => (&t[..i], Some(&t[i + 1..])),
        None => (t, None),
    };
    if let Some(e) = exponent {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        if e.is_empty() || !e.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }
    let Some(first) = mantissa.chars().next() else {
        return false;
    };
    let last = mantissa.chars().next_back().unwrap_or(first);
    mantissa.chars().any(|c| c.is_ascii_digit())
        && mantissa
            .chars()
            .all(|c| c.is_ascii_digit() || is_digit_sep(c))
        && !is_digit_sep(first)
        && !is_digit_sep(last)
}

/// A coarse "looks like a date" test: ISO `YYYY-MM-DD` or three numeric parts
/// split by `/`, `.` or `-` (day, month, year in any order), optionally
/// followed by a time.
pub(crate) fn looks_date(s: &str) -> bool {
    let t = s.trim();
    let date = t.split([' ', 'T']).next().unwrap_or(t);
    let parts: Vec<&str> = date.split(['/', '.', '-']).collect();
    if parts.len() != 3 {
        return false;
    }
    let lens_ok = parts
        .iter()
        .all(|p| !p.is_empty() && p.len() <= 4 && p.chars().all(|c| c.is_ascii_digit()));
    lens_ok && parts.iter().any(|p| p.len() == 4 || p.len() == 2)
}

fn numeric_or_date(s: &str) -> bool {
    looks_numeric(s) || looks_date(s)
}

/// Decide the header for `HeaderMode::Auto` (F1-024).
///
/// `second` is the first data candidate after the first row, when there is one.
pub(crate) fn decide_auto(
    first: &[String],
    second: Option<&[String]>,
    hints: &[String],
) -> HeaderDecision {
    let decision = |value, reason, needs_confirmation| HeaderDecision {
        value,
        reason,
        needs_confirmation,
    };
    let non_empty: Vec<String> = first
        .iter()
        .map(|c| fold(c))
        .filter(|c| !c.is_empty())
        .collect();
    let unique = non_empty.iter().collect::<HashSet<_>>().len() == non_empty.len();
    let any_typed = first.iter().any(|c| numeric_or_date(c));
    if !unique || any_typed || non_empty.is_empty() {
        return decision(HeaderMode::Absent, HeaderReason::Heuristic, true);
    }
    if !hints.is_empty() {
        let hinted: HashSet<String> = hints.iter().map(|h| fold(h)).collect();
        return if non_empty.iter().any(|c| hinted.contains(c)) {
            decision(HeaderMode::Present, HeaderReason::Hints, false)
        } else {
            decision(HeaderMode::Absent, HeaderReason::Hints, true)
        };
    }
    let second_typed = second.is_some_and(|r| r.iter().any(|c| numeric_or_date(c)));
    if second_typed || second.is_none() {
        decision(HeaderMode::Present, HeaderReason::Heuristic, true)
    } else {
        decision(HeaderMode::Absent, HeaderReason::Heuristic, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Budget;

    fn clock() -> BudgetClock {
        Budget::default().start()
    }

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn duplicate_and_empty_names() {
        let (n, d) =
            clean_names(&v(&["name", " name ", "", "name", "column_3_x"]), &clock()).unwrap();
        assert_eq!(n, ["name", "name_2", "column_3", "name_3", "column_3_x"]);
        assert_eq!(d, 2);
    }

    #[test]
    fn suffixed_name_never_steals_a_later_name() {
        let (n, _) = clean_names(&v(&["a", "a", "a_2"]), &clock()).unwrap();
        assert_eq!(n, ["a", "a_3", "a_2"]);
    }

    #[test]
    fn numeric_and_date_shapes() {
        for s in [
            "12", "-5", "+49", "1,234.50", "12,50", "1 234,5", "1e5", "2.5E-3",
        ] {
            assert!(looks_numeric(s), "{s}");
        }
        for s in ["", "abc", "12abc", "$5", "1,", ",5", "e5", "1e", "-"] {
            assert!(!looks_numeric(s), "{s}");
        }
        for s in [
            "2026-01-05",
            "05/01/2026",
            "05.01.2026",
            "5/1/26",
            "2026-01-05T10:00:00",
        ] {
            assert!(looks_date(s), "{s}");
        }
        for s in ["2026", "a/b/c", "1/2", "name", "12345-1-1"] {
            assert!(!looks_date(s), "{s}");
        }
    }

    #[test]
    fn auto_with_hint_match_is_confirmed_present() {
        let d = decide_auto(&v(&["SKU", "Name"]), None, &v(&["sku"]));
        assert_eq!(d.value, HeaderMode::Present);
        assert_eq!(d.reason, HeaderReason::Hints);
        assert!(!d.needs_confirmation);
    }

    #[test]
    fn auto_second_row_heuristic_needs_confirmation() {
        let d = decide_auto(&v(&["sku", "price"]), Some(&v(&["A-1", "12.5"])), &[]);
        assert_eq!(d.value, HeaderMode::Present);
        assert!(d.needs_confirmation);
        let d = decide_auto(&v(&["sku", "price"]), Some(&v(&["A-1", "x"])), &[]);
        assert_eq!(d.value, HeaderMode::Absent);
        assert!(d.needs_confirmation);
    }

    #[test]
    fn auto_numeric_or_duplicate_first_row_is_data() {
        let d = decide_auto(&v(&["1", "2"]), Some(&v(&["3", "4"])), &[]);
        assert_eq!(d.value, HeaderMode::Absent);
        // Generated headers always need confirmation (C1 section 4).
        assert!(d.needs_confirmation);
        let d = decide_auto(&v(&["a", "A "]), Some(&v(&["3", "4"])), &v(&["a"]));
        assert_eq!(d.value, HeaderMode::Absent);
    }
}
