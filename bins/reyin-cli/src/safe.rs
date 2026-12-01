//! Making untrusted text safe to print.
//!
//! Cell values, column headers, file names and the error text that quotes them come from a
//! data file somebody else may have written. Printed raw, an escape sequence in them could
//! move the cursor, rewrite earlier output, change the window title or hide text. Every such
//! string goes through [`clean`] before it reaches a terminal, in human output, error lines
//! and JSON alike.

use serde_json::Value;

/// The most characters of one untrusted string that are printed.
pub(crate) const MAX_PRINTED_CHARS: usize = 120;

/// Characters that are not C0, DEL or C1 controls but still change how text is shown or
/// ordered: zero-width and joiner characters, bidirectional controls and line separators.
fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Make `text` safe to print on one line: controls (C0, DEL, C1, so also the escape that
/// starts every terminal sequence), invisible format characters and line breaks are written
/// as `\u{..}` instead of being sent, and the result is cut to `max_chars` characters.
///
/// The escape character is kept visible, not dropped: what remains of a sequence is then
/// harmless text, and a reader can see that the value was hostile.
pub(crate) fn clean(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max_chars * 2));
    for (count, c) in text.chars().enumerate() {
        if count >= max_chars {
            out.push_str("...");
            break;
        }
        if c.is_control() || is_invisible_format(c) {
            out.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// [`clean`] with the default length bound.
pub(crate) fn text(text: &str) -> String {
    clean(text, MAX_PRINTED_CHARS)
}

/// Clean every string of a JSON document in place, object keys included.
pub(crate) fn clean_value(value: &mut Value) {
    match value {
        Value::String(s) => *s = clean(s, 4 * MAX_PRINTED_CHARS),
        Value::Array(items) => items.iter_mut().for_each(clean_value),
        Value::Object(map) => {
            let old = std::mem::take(map);
            for (k, mut v) in old {
                clean_value(&mut v);
                map.insert(clean(&k, MAX_PRINTED_CHARS), v);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn escape_sequences_and_controls_are_written_out_not_sent() {
        let hostile = "a\x1b[31mred\x1b]0;title\x07\u{9b}2J\r\n\0z";
        let out = clean(hostile, 200);
        for c in out.chars() {
            assert!(!c.is_control(), "control character survived: {out:?}");
        }
        assert!(out.contains("\\u{1b}[31mred"));
        assert!(out.contains("\\u{9b}"));
        assert!(out.contains("\\u{7}"));
        assert!(out.starts_with('a') && out.ends_with('z'));
    }

    #[test]
    fn bidi_and_zero_width_characters_are_written_out() {
        let out = clean("ab\u{202E}cd\u{200B}\u{2028}e\u{FEFF}", 50);
        assert_eq!(out, "ab\\u{202e}cd\\u{200b}\\u{2028}e\\u{feff}");
    }

    #[test]
    fn long_values_are_cut() {
        let out = clean(&"x".repeat(1000), 10);
        assert_eq!(out, "xxxxxxxxxx...");
        assert_eq!(text("short"), "short");
    }

    #[test]
    fn json_strings_and_keys_are_cleaned() {
        let mut v = serde_json::json!({"k\x1b[2J": ["v\x1b[2J", {"n": "\u{9b}"}], "ok": 1});
        clean_value(&mut v);
        let s = v.to_string();
        assert!(!s.contains('\u{1b}') && !s.contains('\u{9b}'), "{s}");
        assert!(s.contains("\\\\u{1b}[2J"));
    }
}
