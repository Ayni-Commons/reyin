//! The raw-payload allow-list for CPCL (spec DRV-10).
//!
//! A raw payload (a whole raw job, or the body of a `RawPassthrough` element) is
//! tokenized the way a printer reads it: one command per line, ended by LF or CR LF (a
//! bare CR is refused), words separated by spaces, the command name case folded. Every
//! command is looked up in an allow-list of print-content commands (text, barcodes, QR
//! codes, boxes, lines, graphics); a command that is not listed refuses the whole
//! payload. The tokenizer owns the framing: `CG` declares its data length (width bytes
//! times rows) and the data must be exactly that long (`EG` carries twice as many hex
//! digits), so data the host sees as data cannot be read by the printer as commands.
//! Blocks (`CONCAT`, `MULTILINE`, a QR code) must close inside the payload, and inside a
//! QR block only lines of the form letters, a comma, data are data.
//!
//! A whole job is one or more sessions: the header `! <offset> <h-dpi> <v-dpi> <height>
//! 1` (the quantity must be 1), content, then `PRINT`. An element is content only.
//!
//! Fails closed: no firmware coverage is claimed. Nothing here echoes payload bytes.
//!
//! Not on the list, by omission: `! UTILITIES` and `! U1 ...` (device configuration,
//! network), `! DF` (file download), `PCX` and stored or compressed graphics (`GG EG`
//! aside, `VG`), the tone, speed, contrast, feed and sensing settings (`TONE SPEED
//! CONTRAST PREFEED POSTFEED ON-FEED GAP-SENSE BAR-SENSE JOURNAL`), and header
//! quantities other than one.

use reyin_model::driver::{RawRefusal, RawRefusalKind, RawScope};

/// Longest raw payload for a `RawPassthrough` element.
pub(crate) const MAX_ELEMENT_BYTES: usize = 64 * 1024;
/// Longest raw job.
pub(crate) const MAX_JOB_BYTES: usize = 4 * 1024 * 1024;
/// Longest single command line.
pub(crate) const MAX_COMMAND_BYTES: usize = 16 * 1024;
/// Most data bytes one `CG` or `EG` may declare.
pub(crate) const MAX_GRAPHIC_BYTES: usize = 1024 * 1024;
/// Widest `CG` or `EG` graphic, in bytes per row (8192 dots, the driver's page limit).
const MAX_GRAPHIC_WIDTH_BYTES: usize = 1024;
/// Most `CG` or `EG` rows.
const MAX_GRAPHIC_ROWS: usize = 8192;
/// Most `PRINT` triggers in one raw job.
pub(crate) const MAX_PRINTS: usize = 256;
/// Most words on one command line before free text.
const MAX_WORDS: usize = 16;
/// Longest numeric word, in bytes.
const MAX_NUMBER_BYTES: usize = 8;
/// Longest name or option word, in bytes.
const MAX_WORD_BYTES: usize = 16;

/// The 1D symbology names a `BARCODE` may use (CPCL manual); `QR` is the one block form.
/// Anything else is refused: `MAXICODE`, `PDF-417` and `AZTEC` open multi-line blocks
/// that end at a keyword, so data the filter reads as an opaque `CG` graphic could be read
/// by the printer as commands.
const BARCODE_TYPES: &[&[u8]] = &[
    b"UPCA",
    b"UPCA2",
    b"UPCA5",
    b"UPCE",
    b"UPCE2",
    b"UPCE5",
    b"EAN13",
    b"EAN132",
    b"EAN135",
    b"EAN8",
    b"EAN82",
    b"EAN85",
    b"39",
    b"39C",
    b"F39",
    b"F39C",
    b"93",
    b"CODABAR",
    b"CODABAR16",
    b"I2OF5",
    b"I2OF5C",
    b"I2OF58",
    b"128",
    b"UCCEAN128",
    b"MSI",
    b"MSI10",
    b"MSI1010",
    b"MSI1110",
    b"POSTNET",
    b"FIM",
];
/// `COUNTRY` values: single-byte character sets only (a multi-byte set could make a lead
/// byte swallow the next command introducer).
const COUNTRIES: &[&[u8]] = &[
    b"USA", b"GERMANY", b"FRANCE", b"SPAIN", b"ITALY", b"UK", b"NORWAY", b"DENMARK", b"SWEDEN",
    b"LATIN9",
];
/// `ENCODING` values: ASCII and UTF-8 only.
const ENCODINGS: &[&[u8]] = &[b"ASCII", b"UTF-8"];

fn refuse(kind: RawRefusalKind, offset: usize) -> RawRefusal {
    RawRefusal::new(kind, offset)
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Cmd {
    /// `TEXT font size x y <text>` and its rotated and vertical forms.
    Text,
    /// `BARCODE type w r h x y DATA`, or `BARCODE QR ...` which opens a QR block.
    Barcode,
    /// `BARCODE-TEXT <font> <size> <offset>` or `BARCODE-TEXT OFF`.
    BarcodeText,
    /// Five numbers: `BOX LINE IL`.
    Five,
    /// `LEFT`, `CENTER`, `RIGHT` with an optional number.
    Align,
    /// `SETMAG w h`.
    Two,
    /// One number: `SETBOLD SETSP MULTILINE`.
    One,
    /// `CONCAT x y` opens a block.
    Concat,
    /// `MULTILINE height` opens a block.
    Multiline,
    EndConcat,
    EndMultiline,
    EndQr,
    /// `COUNTRY <name>`: a single-byte set from [`COUNTRIES`].
    Country,
    /// `ENCODING <name>`: [`ENCODINGS`].
    Encoding,
    /// `PAGE-WIDTH n` (page setup: whole jobs only).
    PageWidth,
    /// `IN-INCHES IN-CENTIMETERS IN-MILLIMETERS IN-DOTS` (whole jobs only).
    Units,
    Form,
    Print,
}

/// The allow-list. `name` is upper-cased; anything not matched is refused.
fn lookup(name: &[u8]) -> Option<Cmd> {
    Some(match name {
        b"TEXT" | b"T" | b"T90" | b"T180" | b"T270" | b"VTEXT" | b"VT" => Cmd::Text,
        b"BARCODE" | b"B" | b"VBARCODE" | b"VB" => Cmd::Barcode,
        b"BARCODE-TEXT" => Cmd::BarcodeText,
        b"BOX" | b"LINE" | b"L" | b"IL" | b"INVERSE-LINE" => Cmd::Five,
        b"LEFT" | b"CENTER" | b"RIGHT" => Cmd::Align,
        b"SETMAG" => Cmd::Two,
        b"SETBOLD" | b"SETSP" => Cmd::One,
        b"CONCAT" => Cmd::Concat,
        b"MULTILINE" => Cmd::Multiline,
        b"ENDCONCAT" => Cmd::EndConcat,
        b"ENDMULTILINE" => Cmd::EndMultiline,
        b"ENDQR" => Cmd::EndQr,
        b"COUNTRY" => Cmd::Country,
        b"ENCODING" => Cmd::Encoding,
        b"PAGE-WIDTH" => Cmd::PageWidth,
        b"IN-INCHES" | b"IN-CENTIMETERS" | b"IN-MILLIMETERS" | b"IN-DOTS" => Cmd::Units,
        b"FORM" => Cmd::Form,
        b"PRINT" => Cmd::Print,
        _ => return None,
    })
}

#[derive(PartialEq, Eq, Copy, Clone)]
enum Block {
    None,
    Concat,
    Multiline,
    Qr,
}

struct Words {
    list: [(usize, usize); MAX_WORDS],
    len: usize,
}

/// Check one raw payload against the CPCL allow-list.
///
/// `Job` is a whole program (sessions `! ... PRINT`); `Element` is a fragment for an
/// open page and may only draw. The same bytes get the same verdict whatever the
/// encoder's state.
pub(crate) fn check_raw(scope: RawScope, data: &[u8]) -> Result<(), RawRefusal> {
    let limit = match scope {
        RawScope::Job => MAX_JOB_BYTES,
        RawScope::Element => MAX_ELEMENT_BYTES,
    };
    if data.len() > limit {
        return Err(refuse(RawRefusalKind::TooLarge, limit));
    }
    let mut pos = 0usize;
    let mut commands = 0usize;
    let mut prints = 0usize;
    let mut session = false;
    let mut block = Block::None;
    while pos < data.len() {
        let start = pos;
        if let Some(next) = check_graphic(data, start, block)? {
            if scope == RawScope::Job && !session {
                return Err(refuse(RawRefusalKind::UnbalancedFormat, start));
            }
            commands += 1;
            pos = next;
            continue;
        }
        let end = line_end(data, start)?;
        let line = &data[start..end];
        for (i, &b) in line.iter().enumerate() {
            if b < 0x20 || b == 0x7F {
                return Err(refuse(RawRefusalKind::ControlByte, start + i));
            }
        }
        // A byte of 0x80 or more that ends a line could be the lead byte of a multi-byte
        // character that swallows the terminator: refused.
        if line.last().is_some_and(|&b| b >= 0x80) {
            return Err(refuse(RawRefusalKind::ControlByte, end - 1));
        }
        if block == Block::Qr {
            check_qr_line(line, start, &mut block)?;
            commands += 1;
            pos = skip_terminator(data, end);
            continue;
        }
        let mut words = split_words(line);
        if words.len == 0 {
            return Err(refuse(RawRefusalKind::NotOnAllowList, start));
        }
        let (ns, ne) = words.list[0];
        let name = &line[ns..ne];
        if name == b"!" {
            // The session header: job scope only, one per session, quantity one.
            if scope == RawScope::Element {
                return Err(refuse(RawRefusalKind::NotOnAllowList, start));
            }
            check_header(line, &words, start)?;
            if session || block != Block::None {
                return Err(refuse(RawRefusalKind::UnbalancedFormat, start));
            }
            session = true;
        } else {
            let mut upper = [0u8; MAX_WORD_BYTES];
            if name.len() > MAX_WORD_BYTES {
                return Err(refuse(RawRefusalKind::NotOnAllowList, start + ns));
            }
            for (slot, b) in upper.iter_mut().zip(name) {
                *slot = b.to_ascii_uppercase();
            }
            let cmd = lookup(&upper[..name.len()])
                .ok_or_else(|| refuse(RawRefusalKind::NotOnAllowList, start + ns))?;
            if matches!(cmd, Cmd::PageWidth | Cmd::Units | Cmd::Form | Cmd::Print)
                && scope == RawScope::Element
            {
                return Err(refuse(RawRefusalKind::NotOnAllowList, start + ns));
            }
            if scope == RawScope::Job && !session {
                return Err(refuse(RawRefusalKind::UnbalancedFormat, start));
            }
            check_command(cmd, line, &mut words, start, &mut block)?;
            if cmd == Cmd::Print {
                if block != Block::None {
                    return Err(refuse(RawRefusalKind::UnbalancedFormat, start));
                }
                session = false;
                prints += 1;
                if prints > MAX_PRINTS {
                    return Err(refuse(RawRefusalKind::TooManyPrints, start));
                }
            }
            if cmd == Cmd::Form && block != Block::None {
                return Err(refuse(RawRefusalKind::UnbalancedFormat, start));
            }
        }
        commands += 1;
        pos = skip_terminator(data, end);
    }
    if block != Block::None || (scope == RawScope::Job && session) {
        return Err(refuse(RawRefusalKind::UnbalancedFormat, data.len()));
    }
    if scope == RawScope::Job && commands == 0 {
        return Err(refuse(RawRefusalKind::Truncated, 0));
    }
    Ok(())
}

/// The index of the line's end (its CR or LF), checking the terminator: LF or CR LF; a
/// bare CR, or a line without a terminator, is refused. The line is `start..end`.
fn line_end(data: &[u8], start: usize) -> Result<usize, RawRefusal> {
    let Some(rel) = data[start..].iter().position(|&b| b == b'\n') else {
        return Err(refuse(RawRefusalKind::Truncated, data.len()));
    };
    let lf = start + rel;
    if lf - start > MAX_COMMAND_BYTES {
        return Err(refuse(RawRefusalKind::TooLarge, start));
    }
    if lf > start && data[lf - 1] == b'\r' {
        Ok(lf - 1)
    } else {
        Ok(lf)
    }
}

/// The index after the terminator that [`line_end`] found at `end`.
fn skip_terminator(data: &[u8], end: usize) -> usize {
    if data[end] == b'\r' { end + 2 } else { end + 1 }
}

/// Split a line into space separated words (at most [`MAX_WORDS`]). Words after the
/// last one a command takes are free text, read by the command from the end of its last word.
fn split_words(line: &[u8]) -> Words {
    let mut words = Words {
        list: [(0, 0); MAX_WORDS],
        len: 0,
    };
    let mut i = 0usize;
    loop {
        while line.get(i) == Some(&b' ') {
            i += 1;
        }
        if i >= line.len() {
            break;
        }
        let s = i;
        while i < line.len() && line[i] != b' ' {
            i += 1;
        }
        if words.len == MAX_WORDS {
            // Free text (or too many words): the command decides; stop splitting.
            break;
        }
        words.list[words.len] = (s, i);
        words.len += 1;
    }
    words
}

fn is_number(word: &[u8]) -> bool {
    !word.is_empty()
        && word.len() <= MAX_NUMBER_BYTES
        && word.iter().any(u8::is_ascii_digit)
        && word
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-'))
}

fn is_word(word: &[u8]) -> bool {
    !word.is_empty()
        && word.len() <= MAX_WORD_BYTES
        && word
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
}

/// `! <offset> <h-dpi> <v-dpi> <height> 1`: exactly six words, numbers, quantity one.
/// A letter as the second word is a utility or file command (`! UTILITIES`, `! U1`,
/// `! DF`): not on the list.
fn check_header(line: &[u8], words: &Words, base: usize) -> Result<(), RawRefusal> {
    if words.len >= 2 {
        let (s, e) = words.list[1];
        if line[s..e].iter().any(u8::is_ascii_alphabetic) {
            return Err(refuse(RawRefusalKind::NotOnAllowList, base + s));
        }
    }
    if words.len != 6 {
        return Err(refuse(RawRefusalKind::BadParameter, base));
    }
    for k in 1..6 {
        let (s, e) = words.list[k];
        let word = &line[s..e];
        if !word.iter().all(u8::is_ascii_digit) || !is_number(word) {
            return Err(refuse(RawRefusalKind::BadParameter, base + s));
        }
    }
    let (s, e) = words.list[5];
    if &line[s..e] != b"1" {
        return Err(refuse(RawRefusalKind::BadParameter, base + s));
    }
    Ok(())
}

/// Take `count` numeric words after the name (words `1..=count`), checking them.
fn numbers(
    line: &[u8],
    words: &Words,
    from: usize,
    count: usize,
    base: usize,
) -> Result<(), RawRefusal> {
    if words.len < from + count {
        return Err(refuse(RawRefusalKind::BadParameter, base + line.len()));
    }
    for k in from..from + count {
        let (s, e) = words.list[k];
        if !is_number(&line[s..e]) {
            return Err(refuse(RawRefusalKind::BadParameter, base + s));
        }
    }
    Ok(())
}

/// Free text after word `after` (an index into the words): at least one non-space byte.
fn free_text(line: &[u8], words: &Words, after: usize, base: usize) -> Result<(), RawRefusal> {
    let from = if after < words.len {
        words.list[after].1
    } else {
        line.len()
    };
    if line[from.min(line.len())..].iter().all(|&b| b == b' ') {
        return Err(refuse(RawRefusalKind::BadParameter, base + line.len()));
    }
    Ok(())
}

fn check_command(
    cmd: Cmd,
    line: &[u8],
    words: &mut Words,
    base: usize,
    block: &mut Block,
) -> Result<(), RawRefusal> {
    let bad = |at: usize| refuse(RawRefusalKind::BadParameter, base + at);
    // No more than the words the command takes (free text excepted).
    let exact = |words: &Words, n: usize| -> Result<(), RawRefusal> {
        if words.len == n {
            Ok(())
        } else {
            Err(bad(line.len()))
        }
    };
    // What a block permits: a CONCAT or MULTILINE block holds text lines only.
    let in_text_block = matches!(*block, Block::Concat | Block::Multiline);
    if in_text_block && !matches!(cmd, Cmd::Text | Cmd::EndConcat | Cmd::EndMultiline) {
        return Err(refuse(RawRefusalKind::NotOnAllowList, base));
    }
    match cmd {
        Cmd::Text => {
            numbers(line, words, 1, 4, base)?;
            free_text(line, words, 4, base)?;
        }
        Cmd::Barcode => {
            if words.len < 2 {
                return Err(bad(line.len()));
            }
            let (s, e) = words.list[1];
            if !is_word(&line[s..e]) {
                return Err(bad(s));
            }
            if line[s..e].eq_ignore_ascii_case(b"QR") {
                // `BARCODE QR x y M 2 U 6`: options only, then a data block.
                if words.len > 8 {
                    return Err(bad(line.len()));
                }
                for k in 2..words.len {
                    let (a, b) = words.list[k];
                    if !is_word(&line[a..b]) {
                        return Err(bad(a));
                    }
                }
                *block = Block::Qr;
            } else {
                if !BARCODE_TYPES
                    .iter()
                    .any(|name| line[s..e].eq_ignore_ascii_case(name))
                {
                    return Err(refuse(RawRefusalKind::NotOnAllowList, base + s));
                }
                numbers(line, words, 2, 5, base)?;
                free_text(line, words, 6, base)?;
            }
        }
        Cmd::BarcodeText => {
            if words.len < 2 || words.len > 4 {
                return Err(bad(line.len()));
            }
            for k in 1..words.len {
                let (a, b) = words.list[k];
                if !is_word(&line[a..b]) {
                    return Err(bad(a));
                }
            }
        }
        Cmd::Five => {
            exact(words, 6)?;
            numbers(line, words, 1, 5, base)?;
        }
        Cmd::Align => {
            if words.len > 2 {
                return Err(bad(line.len()));
            }
            if words.len == 2 {
                numbers(line, words, 1, 1, base)?;
            }
        }
        Cmd::Two => {
            exact(words, 3)?;
            numbers(line, words, 1, 2, base)?;
        }
        Cmd::One | Cmd::PageWidth => {
            exact(words, 2)?;
            numbers(line, words, 1, 1, base)?;
        }
        Cmd::Concat => {
            if *block != Block::None {
                return Err(refuse(RawRefusalKind::UnbalancedFormat, base));
            }
            exact(words, 3)?;
            numbers(line, words, 1, 2, base)?;
            *block = Block::Concat;
        }
        Cmd::Multiline => {
            if *block != Block::None {
                return Err(refuse(RawRefusalKind::UnbalancedFormat, base));
            }
            exact(words, 2)?;
            numbers(line, words, 1, 1, base)?;
            *block = Block::Multiline;
        }
        Cmd::EndConcat | Cmd::EndMultiline | Cmd::EndQr => {
            exact(words, 1)?;
            let wanted = match cmd {
                Cmd::EndConcat => Block::Concat,
                Cmd::EndMultiline => Block::Multiline,
                _ => Block::Qr,
            };
            if *block != wanted {
                return Err(refuse(RawRefusalKind::UnbalancedFormat, base));
            }
            *block = Block::None;
        }
        Cmd::Country | Cmd::Encoding => {
            exact(words, 2)?;
            let (a, b) = words.list[1];
            let allowed = if cmd == Cmd::Country {
                COUNTRIES
            } else {
                ENCODINGS
            };
            if !is_word(&line[a..b]) {
                return Err(bad(a));
            }
            if !allowed
                .iter()
                .any(|name| line[a..b].eq_ignore_ascii_case(name))
            {
                return Err(refuse(RawRefusalKind::NotOnAllowList, base + a));
            }
        }
        Cmd::Units | Cmd::Form | Cmd::Print => exact(words, 1)?,
    }
    Ok(())
}

/// A line inside a QR block: `ENDQR`, or data of the form one to three letters, a comma, printable text.
/// The comma in the first four bytes keeps data from ever looking like a command.
fn check_qr_line(line: &[u8], base: usize, block: &mut Block) -> Result<(), RawRefusal> {
    if line.eq_ignore_ascii_case(b"ENDQR") {
        *block = Block::None;
        return Ok(());
    }
    let letters = line.iter().take_while(|b| b.is_ascii_alphabetic()).count();
    if !(1..=3).contains(&letters) || line.get(letters) != Some(&b',') {
        return Err(refuse(RawRefusalKind::BadParameter, base));
    }
    Ok(())
}

/// `CG w h x y <w*h bytes>` or `EG w h x y <2*w*h hex digits>`, then the terminator.
/// Returns `None` when the command at `start` is not a graphic, else the index after
/// the terminator. Words are separated by single spaces here: the data follows the
/// fourth number after exactly one space, so there is no room for the two readings to
/// part ways.
fn check_graphic(data: &[u8], start: usize, block: Block) -> Result<Option<usize>, RawRefusal> {
    let head = data.get(start..start + 3);
    let hex = match head {
        // Exact upper case only: a firmware that does not know `cg` would skip the line
        // and read the "opaque" data as commands. The lower-case spelling is not on the
        // list (the name lookup refuses it as an unknown command).
        Some(b"CG ") => false,
        Some(b"EG ") => true,
        _ => return Ok(None),
    };
    if block != Block::None {
        return Err(refuse(RawRefusalKind::NotOnAllowList, start));
    }
    let mut i = start + 3;
    let mut values = [0usize; 4];
    for value in &mut values {
        let from = i;
        while data.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == from || i - from > 5 {
            return Err(refuse(RawRefusalKind::BadParameter, from));
        }
        *value = data[from..i]
            .iter()
            .fold(0usize, |v, &d| v * 10 + usize::from(d - b'0'));
        if data.get(i) != Some(&b' ') {
            let kind = if i >= data.len() {
                RawRefusalKind::Truncated
            } else {
                RawRefusalKind::BadParameter
            };
            return Err(refuse(kind, i));
        }
        i += 1;
    }
    let (width_bytes, rows) = (values[0], values[1]);
    if width_bytes == 0 || rows == 0 {
        return Err(refuse(RawRefusalKind::BadParameter, start));
    }
    let size = width_bytes * rows;
    if size > MAX_GRAPHIC_BYTES {
        return Err(refuse(RawRefusalKind::TooLarge, start));
    }
    let len = if hex { size * 2 } else { size };
    let end = i + len;
    if end > data.len() {
        return Err(refuse(RawRefusalKind::BadLength, i));
    }
    // Within what the driver emits: a page is at most 8192 dots wide and long.
    if width_bytes > MAX_GRAPHIC_WIDTH_BYTES || rows > MAX_GRAPHIC_ROWS {
        return Err(refuse(RawRefusalKind::BadParameter, start));
    }
    if hex && let Some(k) = data[i..end].iter().position(|b| !b.is_ascii_hexdigit()) {
        return Err(refuse(RawRefusalKind::BadParameter, i + k));
    }
    match (data.get(end), data.get(end + 1)) {
        (Some(b'\n'), _) => Ok(Some(end + 1)),
        (Some(b'\r'), Some(b'\n')) => Ok(Some(end + 2)),
        (None, _) | (Some(b'\r'), None) => Err(refuse(RawRefusalKind::Truncated, data.len())),
        _ => Err(refuse(RawRefusalKind::BadLength, end)),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn job(data: &[u8]) -> Result<(), RawRefusal> {
        check_raw(RawScope::Job, data)
    }
    fn element(data: &[u8]) -> Result<(), RawRefusal> {
        check_raw(RawScope::Element, data)
    }
    fn kind(result: Result<(), RawRefusal>) -> RawRefusalKind {
        result.unwrap_err().kind
    }

    #[test]
    fn plain_print_content_is_accepted() {
        let body = b"TEXT 4 0 30 40 Hello World\r\nBOX 0 0 100 50 2\r\nBARCODE 128 1 1 50 150 10 123456\r\n";
        assert!(element(body).is_ok());
        let mut doc = b"! 0 203 203 210 1\r\nPAGE-WIDTH 400\r\n".to_vec();
        doc.extend_from_slice(body);
        doc.extend_from_slice(b"FORM\r\nPRINT\r\n");
        assert!(job(&doc).is_ok());
    }

    #[test]
    fn header_quantity_and_utilities() {
        assert!(job(b"! 0 200 200 100 1\nPRINT\n").is_ok());
        assert_eq!(
            kind(job(b"! 0 200 200 100 2\nPRINT\n")),
            RawRefusalKind::BadParameter
        );
        assert_eq!(
            kind(job(b"! UTILITIES\nPRINT\n")),
            RawRefusalKind::NotOnAllowList
        );
        assert_eq!(
            kind(job(b"! U1 setvar \"x\" \"y\"\n")),
            RawRefusalKind::NotOnAllowList
        );
        assert_eq!(
            kind(element(b"! 0 200 200 100 1\n")),
            RawRefusalKind::NotOnAllowList
        );
    }

    #[test]
    fn graphic_lengths_are_consumed_exactly() {
        assert!(
            element(b"CG 1 2 0 0 \n\n\n").is_ok(),
            "data may hold line feeds"
        );
        assert!(element(b"EG 1 1 0 0 F0\r\n").is_ok());
        assert_eq!(
            kind(element(b"CG 2 1 0 0 abc\n")),
            RawRefusalKind::BadLength
        );
        assert_eq!(kind(element(b"CG 2 1 0 0 a\n")), RawRefusalKind::Truncated);
        assert_eq!(kind(element(b"CG 1 1 0 0 ab\n")), RawRefusalKind::BadLength);
        assert_eq!(kind(element(b"CG 1 1 0 0 a")), RawRefusalKind::Truncated);
        assert_eq!(
            kind(element(b"EG 1 1 0 0 G0\n")),
            RawRefusalKind::BadParameter
        );
        assert!(
            element(b"CG 2 1 0 0 PRINT\n").is_err(),
            "wrong length stays refused"
        );
        assert!(
            element(b"CG 3 1 0 0 FK\"\n").is_ok(),
            "data that looks like a command is data"
        );
    }

    #[test]
    fn only_1d_barcode_types_and_qr_are_allowed() {
        // H1: MAXICODE, PDF-417 and AZTEC open blocks that end at a keyword.
        for ok in [
            "128", "39", "UPCA", "EAN13", "I2OF5", "codabar", "FIM", "POSTNET",
        ] {
            let line = format!("BARCODE {ok} 1 1 50 0 0 DATA\r\n");
            assert!(element(line.as_bytes()).is_ok(), "{ok}");
        }
        for bad in ["MAXICODE", "PDF-417", "AZTEC", "DATAMATRIX", "FOO", "1288"] {
            let line = format!("B {bad} 1 1 1 1 1 X\r\n");
            assert_eq!(
                kind(element(line.as_bytes())),
                RawRefusalKind::NotOnAllowList,
                "{bad}"
            );
            assert_eq!(
                kind(job(format!("! 0 200 200 1 1\r\n{line}PRINT\r\n").as_bytes())),
                RawRefusalKind::NotOnAllowList
            );
        }
        let attack = b"B MAXICODE 1 1 1 1 1 X\r\nCG 53 1 0 0 \r\nENDMAXICODE\r\n! U1 setvar \"device.languages\" \"zpl\"\r\n\r\n";
        assert_eq!(kind(element(attack)), RawRefusalKind::NotOnAllowList);
    }

    #[test]
    fn length_framed_commands_are_exact_upper_case() {
        // M1: a firmware that does not know `cg` would skip the line and read the data as commands.
        for bad in [
            &b"cg 5 1 0 0 PRINT\r\n"[..],
            b"Cg 5 1 0 0 PRINT\r\n",
            b"eg 1 1 0 0 F0\r\n",
            b"Eg 1 1 0 0 F0\r\n",
        ] {
            assert_eq!(
                kind(element(bad)),
                RawRefusalKind::NotOnAllowList,
                "{bad:?}"
            );
        }
        assert!(element(b"CG 1 1 0 0 a\r\n").is_ok());
        assert!(element(b"EG 1 1 0 0 F0\r\n").is_ok());
    }

    #[test]
    fn code_pages_are_single_byte_and_a_lead_byte_may_not_end_a_line() {
        // M2.
        for ok in [
            "COUNTRY USA",
            "COUNTRY germany",
            "ENCODING UTF-8",
            "ENCODING ascii",
        ] {
            assert!(element(format!("{ok}\r\n").as_bytes()).is_ok(), "{ok}");
        }
        for bad in [
            "COUNTRY CHINA",
            "COUNTRY JAPAN",
            "ENCODING GBK",
            "ENCODING BIG5",
        ] {
            assert_eq!(
                kind(element(format!("{bad}\r\n").as_bytes())),
                RawRefusalKind::NotOnAllowList,
                "{bad}"
            );
        }
        assert_eq!(
            kind(element(b"TEXT 4 0 0 0 a\xff\r\n")),
            RawRefusalKind::ControlByte
        );
        assert!(element(b"TEXT 4 0 0 0 caf\xc3\xa9!\r\n").is_ok());
    }

    #[test]
    fn blocks_must_close() {
        assert!(element(b"CONCAT 10 10\nTEXT 4 0 0 0 a\nENDCONCAT\n").is_ok());
        assert_eq!(
            kind(element(b"CONCAT 10 10\nTEXT 4 0 0 0 a\n")),
            RawRefusalKind::UnbalancedFormat
        );
        assert_eq!(
            kind(element(b"CONCAT 1 1\nBOX 0 0 1 1 1\nENDCONCAT\n")),
            RawRefusalKind::NotOnAllowList
        );
        assert!(element(b"BARCODE QR 10 10 M 2 U 6\nMA,https://x\nENDQR\n").is_ok());
        assert_eq!(
            kind(element(b"BARCODE QR 10 10 M 2 U 6\nPRINT\nENDQR\n")),
            RawRefusalKind::BadParameter
        );
    }

    #[test]
    fn graphics_are_bounded_to_what_the_driver_emits() {
        for head in ["CG", "EG"] {
            let unit = if head == "EG" { 2 } else { 1 };
            let mut wide = format!("{head} 1025 1 0 0 ").into_bytes();
            wide.extend(std::iter::repeat_n(b'0', 1025 * unit));
            wide.extend_from_slice(b"\r\n");
            assert_eq!(kind(element(&wide)), RawRefusalKind::BadParameter, "{head}");
            let mut tall = format!("{head} 1 8193 0 0 ").into_bytes();
            tall.extend(std::iter::repeat_n(b'0', 8193 * unit));
            tall.extend_from_slice(b"\r\n");
            assert_eq!(kind(element(&tall)), RawRefusalKind::BadParameter, "{head}");
            let mut ok = format!("{head} 1024 1 0 0 ").into_bytes();
            ok.extend(std::iter::repeat_n(b'0', 1024 * unit));
            ok.extend_from_slice(b"\r\n");
            assert!(element(&ok).is_ok(), "{head}");
        }
    }
}
