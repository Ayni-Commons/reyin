//! The one character policy of mapped text values (spec C1-073, C1-124, F2-017,
//! F1-085, F1-086, round-1 ruling RR-07).
//!
//! [`scan`] classifies every character of one value in one pass and never
//! changes it. The flags (`W-CHAR-*`) are raised for every source. For an
//! untrusted source the same scan also answers the rejecting policy of C1-124,
//! in this order: (1) the control policy of BAT-25, (2) the bidirectional and
//! invisible controls, (3) the binding's allow list ([`Charset`]).

use unicode_general_category::{GeneralCategory, get_general_category};

use crate::charclass::{is_bidi, is_control, is_printer, is_zero_width};
use crate::mapping::Charset;

impl Charset {
    /// Whether `c` is inside the class (F2-017). Classification only: the
    /// control and bidirectional steps of C1-124 run before this one.
    ///
    /// ```
    /// use reyin_data::Charset;
    /// assert!(Charset::Latin.allows('\u{e9}'));
    /// assert!(!Charset::Latin.allows('\u{4e2d}'));
    /// assert!(Charset::AsciiPrintable.allows('~'));
    /// assert!(!Charset::AsciiPrintable.allows('\t'));
    /// assert!(Charset::LettersDigitsSpace.allows('\u{4e2d}'));
    /// assert!(!Charset::LettersDigitsSpace.allows('-'));
    /// assert!(Charset::AnyPrintable.allows('\u{1F600}'));
    /// ```
    #[must_use]
    pub fn allows(self, c: char) -> bool {
        let cp = u32::from(c);
        match self {
            Self::AnyPrintable => true,
            Self::AsciiPrintable => (0x20..=0x7E).contains(&cp),
            Self::Latin => matches!(
                cp,
                0x20..=0x7E | 0xA1..=0xFF | 0x100..=0x24F | 0x2010..=0x2027 | 0x20AC
            ),
            Self::LettersDigitsSpace => {
                c == ' '
                    || matches!(
                        get_general_category(c),
                        GeneralCategory::UppercaseLetter
                            | GeneralCategory::LowercaseLetter
                            | GeneralCategory::TitlecaseLetter
                            | GeneralCategory::ModifierLetter
                            | GeneralCategory::OtherLetter
                            | GeneralCategory::DecimalNumber
                    )
            }
        }
    }
}

/// Most distinct printer characters kept for the `U+XXXX` detail.
const MAX_POINTS: usize = 8;

/// What one value contains. Counts saturate and never overflow.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    /// Control characters (NUL, C0 other than TAB LF CR, DEL, C1): `W-CHAR-CONTROL`.
    pub control: u32,
    /// Bidirectional controls, U+2028 and U+2029: `W-CHAR-BIDI`.
    pub bidi: u32,
    /// U+200B to U+200D and U+FEFF: `W-CHAR-ZWNBSP`.
    pub zero_width: u32,
    /// ESC, GS, FS, DLE, CAN and, for ZPL, `^` and `~`: `W-CHAR-PRINTER`.
    pub printer: u32,
    /// The distinct printer characters found, sorted, at most [`MAX_POINTS`].
    pub printer_points: Vec<char>,
    /// CR and LF characters.
    pub line_breaks: u32,
    /// Step 1 of C1-124 (BAT-25): controls, and line breaks in a single-line value.
    pub reject_control: u32,
    /// Step 2 of C1-124: bidirectional and invisible controls (U+FEFF included).
    pub reject_invisible: u32,
    /// Step 3 of C1-124: characters outside the binding's class.
    pub reject_charset: u32,
    /// The first character outside the class is a combining mark (an NFD hint).
    pub charset_combining: bool,
}

impl Scan {
    /// The first failing step of C1-124 and its character count, if any.
    pub(crate) fn rejection(&self) -> Option<(&'static str, u32)> {
        if self.reject_control > 0 {
            Some(("control", self.reject_control))
        } else if self.reject_invisible > 0 {
            Some(("bidi", self.reject_invisible))
        } else if self.reject_charset > 0 {
            // A combining mark usually means decomposed (NFD) text: say so.
            let word = if self.charset_combining {
                "combining"
            } else {
                "charset"
            };
            Some((word, self.reject_charset))
        } else {
            None
        }
    }

    /// The `U+XXXX` list of the printer characters (never cell text).
    pub(crate) fn printer_detail(&self) -> Option<String> {
        if self.printer_points.is_empty() {
            return None;
        }
        let list: Vec<String> = self
            .printer_points
            .iter()
            .map(|c| format!("U+{:04X}", u32::from(*c)))
            .collect();
        Some(list.join(" "))
    }
}

fn bump(n: &mut u32) {
    *n = n.saturating_add(1);
}

/// Classify `text` in one pass. `multiline` is true for variables declared
/// multi-line (LF and CR are allowed there, BAT-25); `zpl` adds `^` and `~` to
/// the printer flags (F1-086); `enforce` is the allow list to apply (an
/// untrusted source), `None` when it is only advisory.
pub(crate) fn scan(text: &str, multiline: bool, zpl: bool, enforce: Option<Charset>) -> Scan {
    let mut s = Scan::default();
    for c in text.chars() {
        let mut rejected = false;
        if c == '\0' || is_control(c) {
            bump(&mut s.control);
            bump(&mut s.reject_control);
            rejected = true;
            if is_printer(c) {
                note_printer(&mut s, c);
            }
        } else if c == '\n' || c == '\r' {
            bump(&mut s.line_breaks);
            if !multiline {
                bump(&mut s.reject_control);
                rejected = true;
            }
        } else if is_bidi(c) || is_implicit_mark(c) {
            bump(&mut s.bidi);
            bump(&mut s.reject_invisible);
            rejected = true;
        } else if c == '\u{FEFF}' {
            bump(&mut s.zero_width);
            bump(&mut s.reject_invisible);
            rejected = true;
        } else if is_zero_width(c) {
            bump(&mut s.zero_width);
        } else if is_invisible_format(c) {
            // Other invisible format characters (word joiner, soft hyphen, tag
            // characters, ...): flagged like zero-width ones, rejected by step 2.
            bump(&mut s.zero_width);
            bump(&mut s.reject_invisible);
            rejected = true;
        } else if zpl && (c == '^' || c == '~') {
            note_printer(&mut s, c);
        }
        if !rejected
            && let Some(cs) = enforce
            && !cs.allows(c)
        {
            if s.reject_charset == 0 {
                s.charset_combining = matches!(
                    get_general_category(c),
                    GeneralCategory::NonspacingMark
                        | GeneralCategory::SpacingMark
                        | GeneralCategory::EnclosingMark
                );
            }
            bump(&mut s.reject_charset);
        }
    }
    s
}

/// Implicit direction marks that `is_bidi` (the reader's F1-085 class) does not
/// list: LRM, RLM, ALM and the deprecated formatting controls U+206A to U+206F.
const fn is_implicit_mark(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{206A}'..='\u{206F}'
    )
}

/// Invisible format characters (Unicode category Cf) and the whole tag block,
/// beyond the C1-124 list and the three zero-width characters (which are only
/// flagged). Variation selectors are not format characters and are untouched.
fn is_invisible_format(c: char) -> bool {
    matches!(c, '\u{E0000}'..='\u{E007F}') || get_general_category(c) == GeneralCategory::Format
}

/// Whether `c` is a hidden character: one a value may not carry because it is
/// invisible or changes how the text around it reads.
///
/// This is the strict shared predicate. It is the union of the file policy
/// (every character the C1-124 scan rejects or flags as zero-width) and the
/// editor's typed-value check, so it is never looser than either. It holds:
///
/// - every control (Unicode category Cc), **including** tab, line feed and
///   carriage return; a caller that allows a line break (a multi-line value)
///   makes that exception itself;
/// - the bidirectional controls and implicit marks (U+061C, U+200E, U+200F,
///   U+202A to U+202E, U+2066 to U+2069, U+206A to U+206F);
/// - the line and paragraph separators U+2028 and U+2029;
/// - the zero-width characters U+200B to U+200D and U+FEFF;
/// - every other invisible format character (Unicode category Cf: soft hyphen,
///   word joiner, U+180E, annotation anchors, musical formatting, ...) and the
///   whole tag block U+E0000 to U+E007F.
///
/// ```
/// use reyin_data::is_hidden_char;
/// assert!(is_hidden_char('\u{202E}'));
/// assert!(is_hidden_char('\n'));
/// assert!(!is_hidden_char('a'));
/// assert!(!is_hidden_char('\u{e9}'));
/// ```
#[must_use]
pub fn is_hidden_char(c: char) -> bool {
    c.is_control()
        || is_bidi(c)
        || is_implicit_mark(c)
        || is_zero_width(c)
        || matches!(
            c,
            '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}' | '\u{1D173}'..='\u{1D17A}'
        )
        || is_invisible_format(c)
}

fn note_printer(s: &mut Scan, c: char) {
    bump(&mut s.printer);
    if let Err(at) = s.printer_points.binary_search(&c)
        && s.printer_points.len() < MAX_POINTS
    {
        s.printer_points.insert(at, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_and_order() {
        let s = scan("a\u{1B}b\u{202E}c\u{200B}d", false, false, None);
        assert_eq!((s.control, s.bidi, s.zero_width, s.printer), (1, 1, 1, 1));
        assert_eq!(s.rejection(), Some(("control", 1)));
        assert_eq!(s.printer_detail().as_deref(), Some("U+001B"));
    }

    #[test]
    fn zwsp_is_flagged_not_rejected_and_feff_is_rejected() {
        let s = scan(
            "a\u{200B}\u{200D}",
            false,
            false,
            Some(Charset::AnyPrintable),
        );
        assert_eq!(s.zero_width, 2);
        assert_eq!(s.rejection(), None);
        let s = scan("a\u{FEFF}", false, false, None);
        assert_eq!(s.rejection(), Some(("bidi", 1)));
    }

    #[test]
    fn invisible_format_characters_are_step_two() {
        for c in [
            '\u{200E}',
            '\u{200F}',
            '\u{61C}',
            '\u{206A}',
            '\u{2060}',
            '\u{AD}',
            '\u{E0041}',
            '\u{E0000}',
        ] {
            let s = scan(&format!("a{c}b"), false, false, None);
            assert_eq!(s.rejection(), Some(("bidi", 1)), "{c:?}");
            assert_eq!(s.bidi + s.zero_width, 1, "{c:?}");
        }
        // Zero-width joiners stay flag-only; variation selectors are untouched.
        let s = scan(
            "\u{200B}\u{200C}\u{200D}\u{FE0F}\u{E0100}",
            false,
            false,
            None,
        );
        assert_eq!((s.rejection(), s.zero_width), (None, 3));
    }

    #[test]
    fn combining_hint_follows_the_first_offender() {
        let s = scan("e\u{301}", false, false, Some(Charset::AsciiPrintable));
        assert_eq!(s.rejection(), Some(("combining", 1)));
        let s = scan("\u{e9}\u{301}", false, false, Some(Charset::AsciiPrintable));
        assert_eq!(s.rejection(), Some(("charset", 2)));
    }

    #[test]
    fn line_breaks_follow_the_variable() {
        assert_eq!(scan("a\r\nb", true, false, None).rejection(), None);
        assert_eq!(
            scan("a\r\nb", false, false, None).rejection(),
            Some(("control", 2))
        );
        // TAB is allowed everywhere by the control policy.
        assert_eq!(scan("a\tb", false, false, None).rejection(), None);
    }

    #[test]
    fn charset_applies_after_the_first_two_steps() {
        let s = scan("caf\u{e9}", false, false, Some(Charset::AsciiPrintable));
        assert_eq!(s.rejection(), Some(("charset", 1)));
        // A control is counted by step 1 only, not again by step 3.
        let s = scan("\u{7}", false, false, Some(Charset::AsciiPrintable));
        assert_eq!((s.reject_control, s.reject_charset), (1, 0));
    }

    #[test]
    fn zpl_caret_only_for_zpl() {
        assert_eq!(scan("^XA~", false, false, None).printer, 0);
        let s = scan("^XA~^", false, true, None);
        assert_eq!(s.printer, 3);
        assert_eq!(s.printer_detail().as_deref(), Some("U+005E U+007E"));
    }

    #[test]
    fn printer_points_are_bounded() {
        let s = scan("\u{10}\u{18}\u{1B}\u{1C}\u{1D}", false, false, None);
        assert_eq!(s.printer_points.len(), 5);
        let many: String = (0..2000).map(|_| '\u{1B}').collect();
        assert_eq!(scan(&many, false, false, None).printer_points.len(), 1);
    }

    #[test]
    fn latin_boundaries() {
        assert!(Charset::Latin.allows('\u{A1}'));
        assert!(!Charset::Latin.allows('\u{A0}'));
        assert!(Charset::Latin.allows('\u{24F}'));
        assert!(!Charset::Latin.allows('\u{250}'));
        assert!(Charset::Latin.allows('\u{20AC}'));
        assert!(!Charset::Latin.allows('\u{2028}'));
        assert!(Charset::Latin.allows('\u{2027}'));
    }

    #[test]
    fn hidden_char_covers_the_classes() {
        for c in [
            '\0',
            '\t',
            '\n',
            '\r',
            '\u{1B}',
            '\u{7F}',
            '\u{85}',
            '\u{9F}',
            '\u{AD}',
            '\u{61C}',
            '\u{180E}',
            '\u{200B}',
            '\u{200C}',
            '\u{200D}',
            '\u{200E}',
            '\u{200F}',
            '\u{2028}',
            '\u{2029}',
            '\u{202A}',
            '\u{202E}',
            '\u{2060}',
            '\u{2066}',
            '\u{2069}',
            '\u{206F}',
            '\u{FEFF}',
            '\u{FFF9}',
            '\u{FFFB}',
            '\u{1D173}',
            '\u{1D17A}',
            '\u{E0000}',
            '\u{E0041}',
            '\u{E007F}',
            '\u{600}',
        ] {
            assert!(is_hidden_char(c), "{:04X}", c as u32);
        }
        for c in [
            'a',
            ' ',
            '^',
            '~',
            '\u{A0}',
            '\u{e9}',
            '\u{301}',
            '\u{4e2d}',
            '\u{FE0F}',
            '\u{E0100}',
            '\u{1F600}',
            '\u{2027}',
            '\u{2030}',
            '\u{FFFC}',
        ] {
            assert!(!is_hidden_char(c), "{:04X}", c as u32);
        }
    }

    /// File values (the C1-124 scan of a single-line cell) and typed values
    /// (the shared predicate) classify one corpus identically: a character is
    /// hidden exactly when the scan rejects it or flags it as zero-width. The
    /// two documented gaps are the tab, which a file cell may carry, and the
    /// unassigned U+2065 inside the editor's U+2060 to U+206F range; the strict
    /// predicate calls both hidden (it is stricter there, never looser).
    #[test]
    fn file_values_and_typed_values_classify_identically() {
        let corpus = (0u32..=0x2FFF)
            .chain(0xFE00..=0xFFFF)
            .chain(0x1D170..=0x1D17F)
            .chain(0xE0000..=0xE01EF)
            .filter_map(char::from_u32);
        let mut checked = 0;
        for c in corpus {
            let text = c.to_string();
            let s = scan(&text, false, false, None);
            let file = s.rejection().is_some() || s.zero_width > 0;
            let typed = is_hidden_char(c);
            if c == '\t' || c == '\u{2065}' {
                assert!(typed && !file);
            } else {
                assert_eq!(file, typed, "U+{:04X}", c as u32);
            }
            checked += 1;
        }
        assert!(checked > 10_000);
    }
}
