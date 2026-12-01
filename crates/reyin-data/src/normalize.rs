//! Name normalisation and the header fingerprint (spec F2-020, F2-021, F2-030).
//!
//! One definition serves every name comparison: a table header against a
//! variable key or label, an alias, a signature header. The **spaced form** is
//! computed in the order of F2-020 and never panics, whatever the text.
//!
//! Bounds: only the first [`MAX_INPUT_CHARS`] characters of the input are read
//! (the spaced form is cut to [`MAX_SPACED_CHARS`] anyway, so the bound only
//! matters for text with thousands of leading separators), and the work is
//! linear in that prefix.
//!
//! **Unicode data versions (V-F2-1).** Normalisation comes from
//! `unicode-normalization` and general categories from
//! `unicode-general-category`; their Unicode versions are pinned by
//! `Cargo.lock`. Case folding uses the full lower-case mapping of the standard
//! library plus the explicit folds that differ from lower-casing (`ß`, `ẞ`,
//! `ς`, `ſ`). Folds that NFKC or the mark removal of step 4 already perform
//! (ligatures, `ŉ`, Greek with accents) need no table. The remaining known
//! difference to the CaseFolding file is Greek letters with ypogegrammeni
//! (`ᾀ`), which fold to the base letter without the iota; no vector depends on
//! it.

use sha2::{Digest, Sha256};
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

/// The spaced form is cut to this many characters (F2-020 step 7).
pub const MAX_SPACED_CHARS: usize = 128;
/// At most this many characters of the input are read.
pub const MAX_INPUT_CHARS: usize = 4096;

/// A name in its two comparison forms.
///
/// ```
/// use reyin_data::Normalized;
/// let n = Normalized::new("Preço Unitário");
/// assert_eq!(n.spaced, "preco unitario");
/// assert_eq!(n.compact, "precounitario");
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Normalized {
    /// The spaced form (F2-020).
    pub spaced: String,
    /// The spaced form without spaces.
    pub compact: String,
}

impl Normalized {
    /// Normalise `text`.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let spaced = spaced_form(text);
        let compact = spaced.replace(' ', "");
        Self { spaced, compact }
    }

    /// Whether the name is empty (never matches anything, F2-021).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.spaced.is_empty()
    }
}

/// Step 1 of F2-020: split camel case and letter-digit borders.
fn split_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut prev: Option<char> = None;
    for c in text.chars().take(MAX_INPUT_CHARS) {
        if let Some(p) = prev {
            let lower_upper = p.is_ascii_lowercase() && c.is_ascii_uppercase();
            let letter_digit = p.is_ascii_alphabetic() && c.is_ascii_digit();
            let digit_letter = p.is_ascii_digit() && c.is_ascii_alphabetic();
            if lower_upper || letter_digit || digit_letter {
                out.push(' ');
            }
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// Step 4b of F2-020: a space between an ASCII letter and an adjacent ASCII digit.
fn split_letter_digit(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 4);
    let mut prev: Option<char> = None;
    for c in text.chars() {
        if let Some(p) = prev
            && ((p.is_ascii_alphabetic() && c.is_ascii_digit())
                || (p.is_ascii_digit() && c.is_ascii_alphabetic()))
        {
            out.push(' ');
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// Step 3 of F2-020: full case folding.
fn fold_into(c: char, out: &mut String) {
    match c {
        '\u{00DF}' | '\u{1E9E}' => out.push_str("ss"),
        '\u{03C2}' => out.push('\u{03C3}'),
        '\u{017F}' => out.push('s'),
        _ => out.extend(c.to_lowercase()),
    }
}

fn is_letter_or_number(c: char) -> bool {
    use GeneralCategory as G;
    matches!(
        get_general_category(c),
        G::UppercaseLetter
            | G::LowercaseLetter
            | G::TitlecaseLetter
            | G::ModifierLetter
            | G::OtherLetter
            | G::DecimalNumber
            | G::LetterNumber
            | G::OtherNumber
    )
}

/// The **spaced form** of a string (F2-020).
///
/// ```
/// use reyin_data::spaced_form;
/// assert_eq!(spaced_form("unitPrice"), "unit price");
/// assert_eq!(spaced_form("Größe"), "grosse");
/// assert_eq!(spaced_form("  A--B  "), "a b");
/// assert_eq!(spaced_form("address1"), "address 1");
/// assert_eq!(spaced_form(""), "");
/// ```
#[must_use]
pub fn spaced_form(text: &str) -> String {
    // (1) word borders, (2) NFKC, (3) case folding.
    let mut folded = String::new();
    for c in split_words(text).nfkc() {
        fold_into(c, &mut folded);
    }
    // (4) NFD, drop nonspacing marks, recompose.
    let stripped: String = folded
        .nfd()
        .filter(|&c| get_general_category(c) != GeneralCategory::NonspacingMark)
        .nfc()
        .collect();
    // (4b) Letters and digits that became adjacent through steps 2 to 4
    // (`Endereço1`, `m²`, `CO₂`) are split like those of step 1, so the result
    // is the same for `Endereço1` and `endereco1` (idempotence).
    let stripped = split_letter_digit(&stripped);
    // (5) to (7) runs of other characters become one space; trim; cut.
    let mut out = String::with_capacity(stripped.len());
    let mut chars = 0usize;
    let mut pending_space = false;
    for c in stripped.chars() {
        if is_letter_or_number(c) {
            if pending_space && !out.is_empty() {
                if chars >= MAX_SPACED_CHARS {
                    break;
                }
                out.push(' ');
                chars += 1;
            }
            pending_space = false;
            if chars >= MAX_SPACED_CHARS {
                break;
            }
            out.push(c);
            chars += 1;
        } else {
            pending_space = true;
        }
    }
    // A cut can end on a space only through the loop above; keep the result trimmed.
    let trimmed = out.trim_end_matches(' ').len();
    out.truncate(trimmed);
    out
}

/// The **compact form** of a string: the spaced form without spaces (F2-020).
///
/// ```
/// use reyin_data::compact_form;
/// assert_eq!(compact_form("Unit_Price"), "unitprice");
/// ```
#[must_use]
pub fn compact_form(text: &str) -> String {
    spaced_form(text).replace(' ', "")
}

/// The fingerprint of a list of headers (F2-030): `sha256:` and the lower-case
/// hex SHA-256 of each header's spaced form followed by byte 0x1F. Headers are
/// normalised here, so the final header names can be passed as they are.
///
/// ```
/// use reyin_data::fingerprint;
/// assert_eq!(
///     fingerprint(["sku", "name", "price"]),
///     "sha256:862492eb9bd1614730b43bc3ec33cfa064d0ae97b08c01222ff7507810f36856"
/// );
/// assert_eq!(
///     fingerprint(std::iter::empty::<&str>()),
///     "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
/// );
/// ```
#[must_use]
pub fn fingerprint<I, S>(headers: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut h = Sha256::new();
    for header in headers {
        h.update(spaced_form(header.as_ref()).as_bytes());
        h.update([0x1F]);
    }
    format!("sha256:{}", hex(&h.finalize()))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_vectors() {
        for (input, spaced, compact) in [
            ("Unit_Price", "unit price", "unitprice"),
            ("unitPrice", "unit price", "unitprice"),
            ("UnitPrice", "unit price", "unitprice"),
            ("PRE\u{00C7}O", "preco", "preco"),
            (
                "Pre\u{00E7}o Unit\u{00E1}rio",
                "preco unitario",
                "precounitario",
            ),
            ("N\u{00BA} Pedido", "no pedido", "nopedido"),
            ("Gr\u{00F6}\u{00DF}e", "grosse", "grosse"),
            ("Code (SKU)", "code sku", "codesku"),
            ("address1", "address 1", "address1"),
            ("  A--B  ", "a b", "ab"),
            (
                "\u{FF21}\u{FF44}\u{FF44}\u{FF52}\u{FF45}\u{FF53}\u{FF53}",
                "address",
                "address",
            ),
            ("", "", ""),
        ] {
            assert_eq!(spaced_form(input), spaced, "{input:?}");
            assert_eq!(compact_form(input), compact, "{input:?}");
        }
    }

    #[test]
    fn hostile_text_never_panics_and_is_bounded() {
        let long = "\u{202E}\u{0000}a\u{0301}".repeat(100_000);
        let s = spaced_form(&long);
        assert!(s.chars().count() <= MAX_SPACED_CHARS);
        assert_eq!(spaced_form(&s), s);
        assert_eq!(spaced_form("\u{FFFF}\u{10FFFF}\u{0}\u{200B}"), "");
        // Thousands of separators in front do not hide the text beyond the bound.
        let lead = format!("{}x", " ".repeat(10_000));
        assert_eq!(spaced_form(&lead), "");
    }

    #[test]
    fn accent_and_symbol_digit_borders_are_split_once() {
        for (a, b) in [
            ("Endere\u{00E7}o1", "endereco 1"),
            ("endereco1", "endereco 1"),
            ("m\u{00B2}", "m 2"),
            ("CO\u{2082}", "co 2"),
            ("\u{00C0}0", "a 0"),
        ] {
            assert_eq!(spaced_form(a), b, "{a:?}");
            assert_eq!(spaced_form(b), b);
        }
    }

    #[test]
    fn cut_never_leaves_a_trailing_space() {
        let s = format!("{} b", "a".repeat(127));
        let n = spaced_form(&s);
        assert_eq!(n.chars().count(), 127);
        assert!(!n.ends_with(' '));
    }

    #[test]
    fn fingerprint_vectors() {
        assert_eq!(
            fingerprint(["sku", "nome", "preco"]),
            "sha256:f7cb0a6a449acf92130a82cb8c36ad4f468bd21b73def2a1eeb29ee0968d7255"
        );
        assert_eq!(
            fingerprint(["sku", "name", "price", "copies"]),
            "sha256:f26735f6abffd96e344bcd8421fbb687e437a43a184e051b8ce4729d8287b2ff"
        );
        // Normalised on the way in: the raw headers give the same value.
        assert_eq!(
            fingerprint(["SKU", "Name", "Price"]),
            fingerprint(["sku", "name", "price"])
        );
    }
}
