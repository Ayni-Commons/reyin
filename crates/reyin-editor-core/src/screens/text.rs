//! [`DisplayText`]: the one type text from outside the editor travels in.
//!
//! Engine reports, file names, flow names, connection names, daemon messages and anything
//! else a person or a remote system typed are *hostile text*: they must reach
//! the screen as text and nothing else. A view-model field that holds such text has the type
//! [`DisplayText`], never `String`, so a reviewer can see at a glance which fields carry it
//! and a test can walk them all.
//!
//! What [`display_text`] does:
//!
//! * removes control characters (NUL, escape, the C1 range), bidirectional override and
//!   isolate marks (`U+202A` to `U+202E`, `U+2066` to `U+2069`), the direction marks
//!   (`U+200E`, `U+200F`, `U+061C`) and invisible characters (zero-width space and joiners,
//!   word joiner, byte-order mark, the format controls `U+2060` to `U+206F`, the Hangul fillers,
//!   variation selectors, tag characters), because they can reorder or hide what a person reads;
//! * turns a line break, tab or line separator into one space, so two words that were on
//!   two lines stay two words;
//! * cuts the result at a character boundary and ends it with an ellipsis when it is longer
//!   than `max_chars`.
//!
//! It never encodes entities: the UI toolkit escapes text when it renders it, so encoding here
//! would show `&amp;lt;` on screen. Markup stays literal text (`<b>` is shown as `<b>`).
//!
//! There is no public way to make a [`DisplayText`] from a `&str` except [`display_text`]
//! (and [`DisplayText::fixed_sentence`] for a string literal that is a sentence of this program).
//!
//! ```
//! use reyin_editor_core::screens::text::display_text;
//! let shown = display_text("<img src=x onerror=alert(1)>\u{202E}\n", 64);
//! assert_eq!(shown.as_str(), "<img src=x onerror=alert(1)> ");
//! ```

use std::fmt;

/// The ellipsis that marks a cut.
pub const ELLIPSIS: char = '\u{2026}';

/// Text that is safe to hand to the renderer as a text node: no control, direction or
/// invisible characters and a bounded length. It is *not* encoded: see the module notes.
#[derive(Clone, PartialEq, Eq, Hash, Default)]
pub struct DisplayText(String);

impl DisplayText {
    /// A sentence written in this program: it takes a string literal, never engine or user
    /// text (a `&'static str` made from such text, for example by leaking a `String`, would
    /// bypass [`display_text`]; nothing in this program does that, and review looks for it).
    #[must_use]
    pub fn fixed_sentence(sentence: &'static str) -> Self {
        Self(sentence.to_owned())
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the text is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The number of characters.
    #[must_use]
    pub fn chars(&self) -> usize {
        self.0.chars().count()
    }
}

impl fmt::Display for DisplayText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for DisplayText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl AsRef<str> for DisplayText {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// How a character is treated by [`display_text`].
enum Class {
    Keep,
    Drop,
    Space,
}

fn classify(c: char) -> Class {
    match c {
        '\n' | '\r' | '\t' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}' => {
            Class::Space
        }
        c if c.is_control() => Class::Drop,
        // Direction marks, overrides, embeddings and isolates.
        '\u{061C}'
        | '\u{200E}'
        | '\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2066}'..='\u{2069}' => Class::Drop,
        // Zero-width and other invisible format characters, including the deprecated
        // controls U+206A to U+206F, the Hangul fillers, the variation selectors and the
        // musical-symbol format characters, the shorthand and hieroglyph format controls. The visible `Cf`
        // characters (the Arabic number signs and similar marks that draw a glyph) are kept.
        '\u{00AD}'
        | '\u{034F}'
        | '\u{115F}'
        | '\u{1160}'
        | '\u{180E}'
        | '\u{200B}'..='\u{200D}'
        | '\u{2060}'..='\u{206F}'
        | '\u{3164}'
        | '\u{FE00}'..='\u{FE0F}'
        | '\u{FEFF}'
        | '\u{FFA0}'
        | '\u{1BCA0}'..='\u{1BCA3}'
        | '\u{1D173}'..='\u{1D17A}'
        | '\u{13430}'..='\u{1345F}' => Class::Drop,
        // Tag characters (hidden text), the variation selector supplement and the specials block.
        '\u{E0000}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}' | '\u{FFF9}'..='\u{FFFB}' => {
            Class::Drop
        }
        // The blank braille cell is a space that looks like nothing.
        '\u{2800}' => Class::Space,
        _ => Class::Keep,
    }
}

/// Make `text` displayable: strip what hides or reorders text and cut it to `max_chars`
/// characters (the ellipsis counts). See the module notes.
#[must_use]
pub fn display_text(text: &str, max_chars: usize) -> DisplayText {
    let mut cleaned = String::with_capacity(text.len().min(max_chars.saturating_mul(4)));
    let mut count = 0usize;
    let mut cut_at: Option<usize> = None;
    for c in text.chars() {
        let c = match classify(c) {
            Class::Keep => c,
            Class::Drop => continue,
            Class::Space => ' ',
        };
        // Remember where the text would end if it has to be cut to leave room for the ellipsis.
        if count + 1 == max_chars {
            cut_at = Some(cleaned.len());
        }
        if count == max_chars {
            let cut = cut_at.unwrap_or(0);
            cleaned.truncate(cut);
            if max_chars > 0 {
                cleaned.push(ELLIPSIS);
            }
            return DisplayText(cleaned);
        }
        cleaned.push(c);
        count += 1;
    }
    DisplayText(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_text_strips_controls_and_bidi() {
        let hostile =
            "a\u{0}b\u{1B}c\u{202E}d\u{2066}e\u{2069}f\u{200B}g\u{FEFF}h\u{200F}i\u{0085}j\u{7F}k";
        assert_eq!(display_text(hostile, 100).as_str(), "abcdefghi jk");
        // Line breaks and tabs become one space each, never glue two words together.
        assert_eq!(
            display_text("one\ntwo\r\nthree\tfour", 100).as_str(),
            "one two  three four"
        );
        // Invisible format characters that can hide or fake a name.
        for invisible in [
            "\u{206A}",
            "\u{206F}",
            "\u{115F}",
            "\u{1160}",
            "\u{3164}",
            "\u{FFA0}",
            "\u{FE0F}",
            "\u{E0100}",
            "\u{1D173}",
            "\u{2063}",
            "\u{1BCA0}",
            "\u{1BCA3}",
            "\u{13430}",
            "\u{1345F}",
        ] {
            assert_eq!(
                display_text(&format!("a{invisible}b"), 10).as_str(),
                "ab",
                "{invisible:?} is kept"
            );
        }
        assert_eq!(display_text("a\u{2800}b", 10).as_str(), "a b");
        // Nothing the function keeps is a control or direction character.
        for c in display_text(hostile, 100).as_str().chars() {
            assert!(!c.is_control());
        }
    }

    #[test]
    fn display_text_truncates_on_char_boundary() {
        // Multibyte characters at the cut: 3-byte, 4-byte and a combining sequence.
        let text = "ab\u{20AC}\u{1F600}cd\u{20AC}";
        for max in 0..=text.chars().count() + 2 {
            let shown = display_text(text, max);
            assert!(shown.chars() <= max, "max {max}: {shown:?}");
            assert!(shown.as_str().is_char_boundary(shown.as_str().len()));
        }
        assert_eq!(display_text(text, 4).as_str(), "ab\u{20AC}\u{2026}");
        assert_eq!(display_text(text, 7).as_str(), text);
        assert_eq!(
            display_text(text, 6).as_str(),
            "ab\u{20AC}\u{1F600}c\u{2026}"
        );
        assert_eq!(display_text(text, 0).as_str(), "");
        assert_eq!(display_text(text, 1).as_str(), "\u{2026}");
        // A very long run is bounded.
        let run = "x".repeat(4096);
        assert_eq!(display_text(&run, 80).chars(), 80);
    }

    #[test]
    fn display_text_keeps_markup_as_literal_text() {
        for markup in [
            "<b>bold</b>",
            "&amp; &lt;script&gt;",
            "\"><svg/onload=alert(1)>",
            "javascript:alert(1)",
            "{{7*7}} ${x} <!--",
        ] {
            assert_eq!(
                display_text(markup, 200).as_str(),
                markup,
                "kept as written"
            );
        }
    }

    #[test]
    fn a_fixed_sentence_is_kept_whole() {
        assert_eq!(
            DisplayText::fixed_sentence("Not available.").as_str(),
            "Not available."
        );
    }
}
