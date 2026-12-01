//! Strict cell references (`A1`, `B2:C9`), F1-131 and F1-037.
//!
//! Checked arithmetic only: a reference such as `AAAAAAAAAAAA1`, a lower-case
//! letter, a reversed range or an out-of-bounds row is rejected, never wrapped.
//! A cell address is `[A-Z]{1,3}[0-9]{1,7}`.

/// Last Excel row and column (1-based): `XFD1048576`.
pub(super) const MAX_ROW: u32 = 1_048_576;
pub(super) const MAX_COL: u32 = 16_384;

/// A zero-based `(row, column)`.
pub(super) type Pos = (u32, u32);

/// A zero-based inclusive range: `(first, last)`.
pub(super) type Span = (Pos, Pos);

/// Parse a decimal row of 1 to 7 digits into a zero-based row.
pub(super) fn parse_row(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 7 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = s.parse().ok()?;
    (1..=MAX_ROW).contains(&n).then(|| n - 1)
}

/// Parse `A1`-style text (1 to 3 letters, then a row) into a zero-based position.
pub(super) fn parse_cell(s: &str) -> Option<Pos> {
    let letters = s.bytes().take_while(u8::is_ascii_alphabetic).count();
    if letters == 0 || letters > 3 {
        return None;
    }
    let (col_text, row_text) = s.split_at_checked(letters)?;
    let mut col: u32 = 0;
    for b in col_text.bytes() {
        if !b.is_ascii_uppercase() {
            return None;
        }
        col = col * 26 + u32::from(b - b'A') + 1;
    }
    if col > MAX_COL {
        return None;
    }
    let row = parse_row(row_text)?;
    Some((row, col - 1))
}

/// Parse `A1` or `A1:B2` into a zero-based span whose first corner is not
/// after its last corner.
pub(super) fn parse_range(s: &str) -> Option<Span> {
    match s.split_once(':') {
        None => parse_cell(s).map(|p| (p, p)),
        Some((a, b)) => {
            let first = parse_cell(a)?;
            let last = parse_cell(b)?;
            (first.0 <= last.0 && first.1 <= last.1).then_some((first, last))
        }
    }
}

/// The spreadsheet letters of a zero-based column (`0` is `A`).
pub(super) fn col_name(col: u32) -> String {
    let mut n = col + 1;
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        // `n % 26` is below 26, so this stays inside `A` to `Z`.
        out.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `B3` for a zero-based position.
pub(super) fn cell_name(pos: Pos) -> String {
    format!("{}{}", col_name(pos.1), pos.0 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells() {
        assert_eq!(parse_cell("A1"), Some((0, 0)));
        assert_eq!(parse_cell("B3"), Some((2, 1)));
        assert_eq!(parse_cell("XFD1048576"), Some((1_048_575, 16_383)));
        for bad in [
            "",
            "A",
            "1",
            "A0",
            "XFE1",
            "AAAA1",
            "A1048577",
            "A12345678",
            "A1B",
            "É1",
            "A-1",
            "AAAAAAAAAAAA1",
            "b3",
            "aA1",
            "A99999999999",
        ] {
            assert_eq!(parse_cell(bad), None, "{bad}");
        }
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range("A1"), Some(((0, 0), (0, 0))));
        assert_eq!(parse_range("B2:C9"), Some(((1, 1), (8, 2))));
        for bad in ["B5:A1", "A1:", ":A1", "A1:B2:C3", "1:3", "A:C", "C1:B9"] {
            assert_eq!(parse_range(bad), None, "{bad}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(col_name(0), "A");
        assert_eq!(col_name(25), "Z");
        assert_eq!(col_name(26), "AA");
        assert_eq!(col_name(16_383), "XFD");
        assert_eq!(cell_name((2, 1)), "B3");
    }
}
