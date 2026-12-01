//! Value conversion helpers of `map` (spec C1-081, C1-122, section 5.1).
//!
//! Pure functions on one value: JSON numbers from typed cells, `Choice`
//! lookup and the `Image` reference check. Nothing here reads a file, a URL or
//! a path: an image cell is only ever a `sha256:` reference.

use std::collections::HashMap;

use serde_json::{Number, Value};

use crate::typing::Typed;

/// The JSON value of a typed number (C1-081): integers up to 2^63-1 exact,
/// integral values beyond `i64` refused (`None`, never rounded), anything with
/// a fractional part through `f64` (F1-071). An integral decimal such as
/// `1e3` or `10.0` becomes the integer, as the legacy `import::map` did.
pub(crate) fn number_value(t: &Typed) -> Option<Value> {
    match t {
        Typed::Integer(i) => Some(Value::from(*i)),
        Typed::Decimal { canonical, value } => match integral_of(canonical)? {
            Integral::Int(i) => Some(Value::from(i)),
            Integral::TooLarge => None,
            Integral::Fraction => Number::from_f64(*value).map(Value::Number),
        },
        _ => None,
    }
}

enum Integral {
    Int(i64),
    TooLarge,
    Fraction,
}

/// Classify the canonical decimal text (`-`? digits (`.` digits)? (`e` `-`?
/// digits)?, as written by the number scanner) without a big-number type.
/// `None` for text that is not in that form.
fn integral_of(canonical: &str) -> Option<Integral> {
    let (neg, rest) = match canonical.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, canonical),
    };
    let (mant, exp) = match rest.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i64>().ok()?),
        None => (rest, 0),
    };
    if !(-1_000..=1_000).contains(&exp) {
        return None;
    }
    let (ip, fp) = mant.split_once('.').unwrap_or((mant, ""));
    if ip.is_empty()
        || !ip.bytes().all(|b| b.is_ascii_digit())
        || !fp.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let all = format!("{ip}{fp}");
    let digits = all.trim_start_matches('0');
    if digits.is_empty() {
        return Some(Integral::Int(0));
    }
    let e10 = exp - i64::try_from(fp.len()).ok()?;
    let int_digits: &str = if e10 >= 0 {
        digits
    } else {
        let drop = usize::try_from(-e10).ok()?;
        let zeros = digits.len() - digits.trim_end_matches('0').len();
        if zeros < drop {
            return Some(Integral::Fraction);
        }
        &digits[..digits.len() - drop]
    };
    let shift = usize::try_from(e10.max(0)).ok()?;
    // i64 has at most 19 digits: anything longer is too large without building it.
    if int_digits.len().saturating_add(shift) > 19 {
        return Some(Integral::TooLarge);
    }
    let mut text = String::with_capacity(int_digits.len() + shift + 1);
    if neg {
        text.push('-');
    }
    text.push_str(int_digits);
    text.extend(std::iter::repeat_n('0', shift));
    Some(match text.parse::<i64>() {
        Ok(i) => Integral::Int(i),
        Err(_) => Integral::TooLarge,
    })
}

/// How a cell matched the options of a `Choice` variable.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ChoiceMatch {
    /// Equal to an option, case-sensitive: the option index.
    Exact(usize),
    /// Equal only ignoring case and surrounding spaces, and to one option only.
    Folded(usize),
    /// No option matches.
    None,
    /// Several options match ignoring case: refused, not guessed.
    Ambiguous,
}

/// The options of one `Choice` variable, indexed once so that a lookup costs
/// one hash probe per cell however many options there are.
pub(crate) struct ChoiceIndex<'a> {
    exact: HashMap<&'a str, usize>,
    folded: HashMap<String, Vec<usize>>,
}

fn fold(s: &str) -> String {
    s.trim().to_lowercase()
}

impl<'a> ChoiceIndex<'a> {
    pub(crate) fn new(options: &'a [String]) -> Self {
        let mut exact = HashMap::with_capacity(options.len());
        let mut folded: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, o) in options.iter().enumerate() {
            exact.entry(o.as_str()).or_insert(i);
            let v = folded.entry(fold(o)).or_default();
            // Two identical option texts are one option, not an ambiguity.
            if !v.iter().any(|&j| options[j] == *o) {
                v.push(i);
            }
        }
        Self { exact, folded }
    }

    pub(crate) fn lookup(&self, text: &str) -> ChoiceMatch {
        if let Some(&i) = self.exact.get(text) {
            return ChoiceMatch::Exact(i);
        }
        match self.folded.get(&fold(text)).map(Vec::as_slice) {
            Some([i]) => ChoiceMatch::Folded(*i),
            Some([_, _, ..]) => ChoiceMatch::Ambiguous,
            _ => ChoiceMatch::None,
        }
    }
}

/// `sha256:` followed by 64 hex digits (C1-072), returned in lower case, or
/// `None`. A path, a URL or any other text is never an image (C1-122).
pub(crate) fn image_reference(text: &str) -> Option<String> {
    let hex = text.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("sha256:{}", hex.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(c: &str) -> Typed {
        Typed::Decimal {
            canonical: c.to_owned(),
            value: c.parse().unwrap(),
        }
    }

    #[test]
    fn integral_decimals_become_integers() {
        assert_eq!(number_value(&dec("10.0")), Some(Value::from(10)));
        assert_eq!(number_value(&dec("1e3")), Some(Value::from(1000)));
        assert_eq!(number_value(&dec("-1.5e1")), Some(Value::from(-15)));
        assert_eq!(number_value(&dec("0.000")), Some(Value::from(0)));
        assert_eq!(number_value(&dec("0e-400")), Some(Value::from(0)));
        assert_eq!(number_value(&dec("120e-1")), Some(Value::from(12)));
    }

    #[test]
    fn fractions_go_through_f64() {
        assert_eq!(number_value(&dec("1.5")), Some(Value::from(1.5)));
        assert_eq!(number_value(&dec("1e-5")), Some(Value::from(0.00001)));
        assert_eq!(number_value(&dec("12.25e0")), Some(Value::from(12.25)));
    }

    #[test]
    fn integral_beyond_i64_is_refused_not_rounded() {
        assert_eq!(number_value(&dec("1e19")), None);
        assert_eq!(number_value(&dec("1e300")), None);
        assert_eq!(number_value(&dec("9223372036854775808.0")), None);
        assert_eq!(
            number_value(&dec("9223372036854775807.0")),
            Some(Value::from(i64::MAX))
        );
        assert_eq!(
            number_value(&dec("-9223372036854775808.0")),
            Some(Value::from(i64::MIN))
        );
        assert_eq!(number_value(&Typed::Integer(7)), Some(Value::from(7)));
    }

    #[test]
    fn malformed_canonical_text_is_refused() {
        for bad in ["", "-", "e5", ".5", "1e", "1e99999", "x", "1..2"] {
            let t = Typed::Decimal {
                canonical: bad.to_owned(),
                value: 1.0,
            };
            assert_eq!(number_value(&t), None, "{bad}");
        }
    }

    #[test]
    fn choice_lookup_rules() {
        let o: Vec<String> = ["Red", "green", "Blue", "BLUE"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let ix = ChoiceIndex::new(&o);
        assert_eq!(ix.lookup("Red"), ChoiceMatch::Exact(0));
        assert_eq!(ix.lookup(" red "), ChoiceMatch::Folded(0));
        assert_eq!(ix.lookup("GREEN"), ChoiceMatch::Folded(1));
        assert_eq!(ix.lookup("blue"), ChoiceMatch::Ambiguous);
        assert_eq!(ix.lookup("Blue"), ChoiceMatch::Exact(2));
        assert_eq!(ix.lookup("pink"), ChoiceMatch::None);
        assert_eq!(ix.lookup(""), ChoiceMatch::None);
    }

    #[test]
    fn duplicate_options_are_not_ambiguous() {
        let o = vec!["A".to_owned(), "A".to_owned()];
        assert_eq!(ChoiceIndex::new(&o).lookup("a"), ChoiceMatch::Folded(0));
    }

    #[test]
    fn image_reference_is_a_hash_only() {
        let h = "a".repeat(64);
        assert_eq!(
            image_reference(&format!("sha256:{h}")),
            Some(format!("sha256:{h}"))
        );
        assert_eq!(
            image_reference(&format!("sha256:{}", "AB".repeat(32))),
            Some(format!("sha256:{}", "ab".repeat(32)))
        );
        for bad in [
            "",
            "sha256:",
            "sha256:abc",
            "file:///etc/passwd",
            "http://example.com/a.png",
            "/tmp/a.png",
            "C:\\a.png",
            "../a.png",
            "data:image/png;base64,AAAA",
        ] {
            assert_eq!(image_reference(bad), None, "{bad}");
        }
        assert_eq!(
            image_reference(&format!("sha256:{}g", "a".repeat(63))),
            None
        );
        assert_eq!(image_reference(&format!(" sha256:{h}")), None);
    }
}
