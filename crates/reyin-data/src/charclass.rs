//! Character classes of the audit (F1-085, F1-086), shared by the readers and
//! the profile. Classification only: nothing is ever removed or escaped.

/// Control characters other than TAB, LF, CR (and NUL, which is its own error).
pub(crate) const fn is_control(c: char) -> bool {
    matches!(c,
        '\u{1}'..='\u{8}' | '\u{B}' | '\u{C}' | '\u{E}'..='\u{1F}' | '\u{7F}'..='\u{9F}')
}

/// Bidirectional controls and the Unicode line and paragraph separators.
pub(crate) const fn is_bidi(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
}

/// Zero-width characters and U+FEFF.
pub(crate) const fn is_zero_width(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200D}' | '\u{FEFF}')
}

/// ESC, GS, FS, DLE and CAN, which matter to printer languages (F1-086).
pub(crate) const fn is_printer(c: char) -> bool {
    matches!(c, '\u{10}' | '\u{18}' | '\u{1B}' | '\u{1C}' | '\u{1D}')
}
