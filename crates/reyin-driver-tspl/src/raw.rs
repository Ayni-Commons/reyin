//! The raw-payload allow-list for TSPL / TSPL2 (spec DRV-10).
//!
//! A raw payload (a whole raw job, or the body of a `RawPassthrough` element) is
//! tokenized the way a printer reads it: one command per line, ended by CR LF exactly as
//! the driver writes it (a bare LF or a bare CR is refused), the name case folded,
//! parameters separated by commas, strings in double quotes with no escape (a backslash
//! inside a string is refused). Every command is looked up in an
//! allow-list of print-content commands (text, barcodes, QR and 2D codes, boxes, lines,
//! bitmaps); a command that is not listed refuses the whole payload. The tokenizer owns
//! the framing: `BITMAP` (upper case only, as the driver writes it) declares its data length (`width bytes * rows`) and the data
//! must be exactly that long, so data the host sees as data cannot be read by the
//! printer as commands.
//!
//! Page setup (`SIZE GAP BLINE OFFSET DIRECTION REFERENCE SHIFT CLS FEED FORMFEED HOME
//! PRINT`) is whole-job only: inside a page the driver writes it itself.
//!
//! Fails closed: no firmware coverage is claimed. Nothing here echoes payload bytes.
//!
//! Not on the list, by omission: `DOWNLOAD FILES KILL MOVE RUN EOP`, `PUTBMP PUTPCX`,
//! `SET`, `SPEED DENSITY SELFTEST INITIALPRINTER`, `OUT`, `NET`, `WLAN`, `CUT BACKFEED
//! LIMITFEED` (a cut is a physical action), and `PRINT` with a count other than one.

use reyin_model::driver::{RawRefusal, RawRefusalKind, RawScope};

/// Longest raw payload for a `RawPassthrough` element.
pub(crate) const MAX_ELEMENT_BYTES: usize = 64 * 1024;
/// Longest raw job.
pub(crate) const MAX_JOB_BYTES: usize = 4 * 1024 * 1024;
/// Longest single command line.
pub(crate) const MAX_COMMAND_BYTES: usize = 16 * 1024;
/// Most data bytes one `BITMAP` may declare.
pub(crate) const MAX_GRAPHIC_BYTES: usize = 1024 * 1024;
/// Most `PRINT` triggers in one raw job.
pub(crate) const MAX_PRINTS: usize = 256;
/// Most parameters in one command.
const MAX_PARAMS: usize = 16;
/// Longest unquoted parameter, in bytes.
const MAX_TOKEN_BYTES: usize = 24;
/// Longest command name, in bytes.
const MAX_NAME_BYTES: usize = 12;
/// Most dots one raw `FEED` may advance (whole jobs only).
const MAX_FEED: u32 = 1000;
/// `CODEPAGE` values: single-byte pages only. A double-byte page (936, 949, 950, 932) could
/// make a lead byte swallow the next command introducer, so those are not listed.
const CODEPAGES: &[&[u8]] = &[
    b"UTF-8", b"437", b"850", b"852", b"857", b"860", b"863", b"865", b"737", b"1250", b"1252",
    b"1253", b"1254", b"1257",
];
/// Widest `BITMAP`, in bytes per row (8192 dots, the driver's page limit).
const MAX_BITMAP_WIDTH_BYTES: usize = 1024;
/// Most `BITMAP` rows.
const MAX_BITMAP_ROWS: usize = 8192;
/// Most digits in a `BITMAP` number.
const MAX_DIGITS: usize = 5;

fn refuse(kind: RawRefusalKind, offset: usize) -> RawRefusal {
    RawRefusal::new(kind, offset)
}

#[derive(Copy, Clone)]
enum Slot {
    /// An unquoted number (digits, `. + -`).
    Num,
    /// A quoted string.
    Str,
    /// An unquoted token (letters, digits, `. + - space`) or a quoted string.
    Any,
    /// The unquoted number one.
    One,
    /// A built-in font name: a quoted `"0"` to `"8"`. Stored font files are refused.
    Font,
    /// A `CODEPAGE` name: UTF-8 or a single-byte page from [`CODEPAGES`].
    CodePage,
    /// A `FEED` length in dots, at most [`MAX_FEED`].
    Feed,
}

#[derive(Copy, Clone)]
struct Param {
    start: usize,
    end: usize,
    quoted: bool,
}

#[derive(Copy, Clone)]
struct Entry {
    slots: &'static [Slot],
    min: usize,
    /// Page setup the driver itself writes: a raw job may carry it, an element may not.
    job_only: bool,
    print: bool,
}

const N: Slot = Slot::Num;
const S: Slot = Slot::Str;
const A: Slot = Slot::Any;

const fn entry(slots: &'static [Slot], min: usize) -> Entry {
    Entry {
        slots,
        min,
        job_only: false,
        print: false,
    }
}

const fn setup(slots: &'static [Slot], min: usize) -> Entry {
    Entry {
        slots,
        min,
        job_only: true,
        print: false,
    }
}

const TEXT: &[Slot] = &[N, N, Slot::Font, N, N, N, A, S];
const BLOCK: &[Slot] = &[N, N, N, N, Slot::Font, N, N, N, A, A, S];
const BARCODE: &[Slot] = &[N, N, S, N, N, N, N, N, A, S];
const QRCODE: &[Slot] = &[N, N, A, N, A, N, A, A, A, A, S];
const CODE_2D: &[Slot] = &[N, N, A, A, A, A, A, A, A, A, A, A, A, A];
const FOUR: &[Slot] = &[N, N, N, N];
const BOX: &[Slot] = &[N, N, N, N, N, N];
const FIVE: &[Slot] = &[N, N, N, N, N];
const CIRCLE: &[Slot] = &[N, N, N, N];
const WORD: &[Slot] = &[A];
const CODEPAGE: &[Slot] = &[Slot::CodePage];
const TWO: &[Slot] = &[A, A];
const ONE_OR_TWO: &[Slot] = &[A, A];
const FEED: &[Slot] = &[Slot::Feed];
const PRINT_SLOTS: &[Slot] = &[Slot::One, Slot::One];

/// The allow-list. `name` is upper-cased; anything not matched is refused.
fn lookup(name: &[u8]) -> Option<Entry> {
    Some(match name {
        b"TEXT" => entry(TEXT, 3),
        b"BLOCK" => entry(BLOCK, 5),
        b"BARCODE" => entry(BARCODE, 3),
        b"QRCODE" => entry(QRCODE, 3),
        b"DMATRIX" | b"PDF417" | b"AZTEC" => entry(CODE_2D, 3),
        b"BAR" | b"REVERSE" | b"ERASE" => entry(FOUR, 4),
        b"ELLIPSE" => entry(FIVE, 5),
        b"BOX" => entry(BOX, 5),
        b"CIRCLE" => entry(CIRCLE, 4),
        b"CODEPAGE" => entry(CODEPAGE, 1),
        // Page setup: only in a whole raw job (the driver writes these itself).
        b"SIZE" | b"GAP" | b"BLINE" | b"REFERENCE" => setup(TWO, 2),
        b"OFFSET" => setup(WORD, 1),
        b"DIRECTION" | b"SHIFT" => setup(ONE_OR_TWO, 1),
        b"CLS" | b"FORMFEED" | b"HOME" => setup(&[], 0),
        b"FEED" => setup(FEED, 1),
        b"PRINT" => Entry {
            slots: PRINT_SLOTS,
            min: 1,
            job_only: true,
            print: true,
        },
        _ => return None,
    })
}

/// Check one raw payload against the TSPL allow-list.
///
/// `Job` is a whole program (it may carry its own page setup and `PRINT`); `Element` is
/// a fragment for an open page and may only draw. The same bytes get the same verdict
/// whatever the encoder's state.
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
    while pos < data.len() {
        let start = pos;
        // Exact upper case only: a firmware that does not know `bitmap` would skip the
        // line and read the "opaque" data as commands (the name lookup refuses it).
        if data[start..].starts_with(b"BITMAP ") {
            pos = check_bitmap(data, start)?;
            commands += 1;
            continue;
        }
        let end = line_end(data, start)?;
        let line = &data[start..end];
        // A byte of 0x80 or more that ends a line could be the lead byte of a multi-byte
        // character that swallows the terminator: refused.
        if line.last().is_some_and(|&b| b >= 0x80) {
            return Err(refuse(RawRefusalKind::ControlByte, end - 1));
        }
        let name_len = line.iter().position(|&b| b == b' ').unwrap_or(line.len());
        if name_len == 0 || name_len > MAX_NAME_BYTES {
            return Err(refuse(RawRefusalKind::NotOnAllowList, start));
        }
        let mut name = [0u8; MAX_NAME_BYTES];
        for (slot, b) in name.iter_mut().zip(&line[..name_len]) {
            if b.is_ascii_alphanumeric() {
                *slot = b.to_ascii_uppercase();
            } else {
                let kind = if *b < 0x20 || *b == 0x7F {
                    RawRefusalKind::ControlByte
                } else {
                    RawRefusalKind::NotOnAllowList
                };
                return Err(refuse(kind, start));
            }
        }
        let entry = lookup(&name[..name_len])
            .ok_or_else(|| refuse(RawRefusalKind::NotOnAllowList, start))?;
        if entry.job_only && scope == RawScope::Element {
            return Err(refuse(RawRefusalKind::NotOnAllowList, start));
        }
        check_params(&entry, line, name_len, start)?;
        if entry.print {
            prints += 1;
            if prints > MAX_PRINTS {
                return Err(refuse(RawRefusalKind::TooManyPrints, start));
            }
        }
        commands += 1;
        pos = skip_terminator(data, end);
    }
    if scope == RawScope::Job && commands == 0 {
        return Err(refuse(RawRefusalKind::Truncated, 0));
    }
    Ok(())
}

/// The index of the line's CR, checking the terminator: exactly CR LF, as the driver
/// writes it. A bare LF (a firmware that ends lines at CR LF only would join the next
/// lines), a bare CR, or a line without a terminator is refused. The line is `start..end`.
fn line_end(data: &[u8], start: usize) -> Result<usize, RawRefusal> {
    let Some(rel) = data[start..].iter().position(|&b| b == b'\n') else {
        return Err(refuse(RawRefusalKind::Truncated, data.len()));
    };
    let lf = start + rel;
    if lf == start || data[lf - 1] != b'\r' {
        return Err(refuse(RawRefusalKind::ControlByte, lf));
    }
    if lf - 1 - start > MAX_COMMAND_BYTES {
        return Err(refuse(RawRefusalKind::TooLarge, start));
    }
    Ok(lf - 1)
}

/// The index after the CR LF that [`line_end`] found at `end`.
fn skip_terminator(_data: &[u8], end: usize) -> usize {
    end + 2
}

fn check_params(
    entry: &Entry,
    line: &[u8],
    name_len: usize,
    base: usize,
) -> Result<(), RawRefusal> {
    let mut at = name_len;
    while line.get(at) == Some(&b' ') {
        at += 1;
    }
    let mut found = [Param {
        start: 0,
        end: 0,
        quoted: false,
    }; MAX_PARAMS];
    let n = split_params(line, at, base, &mut found)?;
    if n < entry.min || n > entry.slots.len() {
        return Err(refuse(RawRefusalKind::BadParameter, base + at));
    }
    for (slot, p) in entry.slots.iter().zip(&found[..n]) {
        let text = &line[p.start..p.end];
        let ok = match slot {
            Slot::Num => {
                !p.quoted
                    && text.iter().any(u8::is_ascii_digit)
                    && text
                        .iter()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'-'))
            }
            Slot::Str => p.quoted,
            Slot::Any => true,
            Slot::One => !p.quoted && text == b"1",
            Slot::Font => p.quoted && matches!(text, [b'0'..=b'8']),
            Slot::CodePage => !p.quoted && CODEPAGES.contains(&text),
            Slot::Feed => {
                !p.quoted
                    && !text.is_empty()
                    && text.len() <= 4
                    && text.iter().all(u8::is_ascii_digit)
                    && text.iter().fold(0u32, |v, &d| v * 10 + u32::from(d - b'0')) <= MAX_FEED
            }
        };
        if !ok {
            return Err(refuse(RawRefusalKind::BadParameter, base + p.start));
        }
    }
    Ok(())
}

/// Comma separated parameters: quoted strings (a `"` ends them, no backslash, no control
/// byte but tab) or tokens of letters, digits, `. + -` and single
/// spaces inside. Returns how many were found.
fn split_params(
    line: &[u8],
    at: usize,
    base: usize,
    out: &mut [Param; MAX_PARAMS],
) -> Result<usize, RawRefusal> {
    let mut n = 0usize;
    let mut i = at;
    if i >= line.len() {
        return Ok(0);
    }
    loop {
        if n == MAX_PARAMS {
            return Err(refuse(RawRefusalKind::BadParameter, base + i));
        }
        if line.get(i) == Some(&b'"') {
            let start = i + 1;
            let mut j = start;
            loop {
                match line.get(j) {
                    None => return Err(refuse(RawRefusalKind::Truncated, base + line.len())),
                    Some(b'"') => break,
                    // No escapes: the manual's quote escape is not `\"`, so a firmware
                    // could end the string here and read the rest as parameters.
                    Some(b'\\') => return Err(refuse(RawRefusalKind::BadParameter, base + j)),
                    Some(&b) if (b < 0x20 && b != b'\t') || b == 0x7F => {
                        return Err(refuse(RawRefusalKind::ControlByte, base + j));
                    }
                    Some(_) => j += 1,
                }
            }
            out[n] = Param {
                start,
                end: j,
                quoted: true,
            };
            i = j + 1;
        } else {
            let start = i;
            while let Some(&b) = line.get(i) {
                if b == b',' {
                    break;
                }
                if b < 0x20 || b == 0x7F {
                    return Err(refuse(RawRefusalKind::ControlByte, base + i));
                }
                if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b' ')) {
                    return Err(refuse(RawRefusalKind::BadParameter, base + i));
                }
                i += 1;
            }
            let text = &line[start..i];
            if text.iter().all(|&b| b == b' ') || i - start > MAX_TOKEN_BYTES {
                return Err(refuse(RawRefusalKind::BadParameter, base + start));
            }
            out[n] = Param {
                start,
                end: i,
                quoted: false,
            };
        }
        n += 1;
        match line.get(i) {
            None => return Ok(n),
            Some(b',') => {
                i += 1;
                if i >= line.len() {
                    return Err(refuse(RawRefusalKind::BadParameter, base + i));
                }
            }
            Some(_) => return Err(refuse(RawRefusalKind::BadParameter, base + i)),
        }
    }
}

/// `BITMAP x,y,width,height,mode,<data>`: five decimal numbers (mode 0, 1 or 2), then
/// exactly `width * height` data bytes (`width` bytes per row), then the line
/// terminator. The data is opaque: bytes that look like commands stay data. Returns the
/// index after the terminator.
fn check_bitmap(data: &[u8], start: usize) -> Result<usize, RawRefusal> {
    let mut i = start + 7;
    let mut values = [0usize; 5];
    for value in &mut values {
        let from = i;
        while data.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == from || i - from > MAX_DIGITS {
            return Err(refuse(RawRefusalKind::BadParameter, from));
        }
        *value = data[from..i]
            .iter()
            .fold(0usize, |v, &d| v * 10 + usize::from(d - b'0'));
        if data.get(i) != Some(&b',') {
            let kind = if i >= data.len() {
                RawRefusalKind::Truncated
            } else {
                RawRefusalKind::BadParameter
            };
            return Err(refuse(kind, i));
        }
        i += 1;
    }
    let (width_bytes, rows, mode) = (values[2], values[3], values[4]);
    if width_bytes == 0 || rows == 0 || mode > 2 {
        return Err(refuse(RawRefusalKind::BadParameter, start));
    }
    let size = width_bytes * rows;
    if size > MAX_GRAPHIC_BYTES {
        return Err(refuse(RawRefusalKind::TooLarge, start));
    }
    let end = i + size;
    if end > data.len() {
        return Err(refuse(RawRefusalKind::BadLength, i));
    }
    // Within what the driver emits: a page is at most 8192 dots wide and long. A firmware
    // that rejects an over-wide header and skips only the line would read the data as
    // commands.
    if width_bytes > MAX_BITMAP_WIDTH_BYTES || rows > MAX_BITMAP_ROWS {
        return Err(refuse(RawRefusalKind::BadParameter, start));
    }
    match (data.get(end), data.get(end + 1)) {
        (Some(b'\r'), Some(b'\n')) => Ok(end + 2),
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
        let body = b"TEXT 10,10,\"3\",0,1,1,\"hello\"\r\nBARCODE 10,60,\"128\",40,1,0,2,2,\"123456\"\r\nBOX 0,0,100,50,2\r\n";
        assert!(element(body).is_ok());
        let mut doc = b"SIZE 100 mm,150 mm\r\nGAP 2 mm,0 mm\r\nCLS\r\n".to_vec();
        doc.extend_from_slice(body);
        doc.extend_from_slice(b"PRINT 1,1\r\n");
        assert!(job(&doc).is_ok());
    }

    #[test]
    fn bitmap_lengths_are_consumed_exactly() {
        assert!(
            element(b"BITMAP 0,0,1,2,0,\n\n\r\n").is_ok(),
            "data may hold line feeds"
        );
        assert!(element(b"BITMAP 0,0,1,1,0,\x7f\r\n").is_ok());
        assert_eq!(
            kind(element(b"BITMAP 0,0,2,1,0,abc\r\n")),
            RawRefusalKind::BadLength
        );
        assert_eq!(
            kind(element(b"BITMAP 0,0,2,1,0,a\n")),
            RawRefusalKind::Truncated
        );
        assert_eq!(
            kind(element(b"BITMAP 0,0,1,1,0,ab\r\n")),
            RawRefusalKind::BadLength
        );
        assert_eq!(
            kind(element(b"BITMAP 0,0,1,1,0,a")),
            RawRefusalKind::Truncated
        );
        assert_eq!(
            kind(element(b"BITMAP 0,0,1,1,3,a\r\n")),
            RawRefusalKind::BadParameter
        );
        assert_eq!(
            kind(element(b"BITMAP 0,0,2000,2000,0,a\r\n")),
            RawRefusalKind::TooLarge
        );
        assert!(
            element(b"BITMAP 0,0,3,1,0,KIL\r\n").is_ok(),
            "data that looks like a command is data"
        );
    }

    #[test]
    fn length_framed_command_is_exact_upper_case_and_crlf_only() {
        // M1: a firmware that does not know `bitmap`, or that ends lines at CR LF only,
        // would read the declared data as commands.
        assert_eq!(
            kind(element(
                b"bitmap 0,0,30,1,0,<\r\nKILL \"*\"\r\nSET COUNTER @1 1\r\n>\r\n"
            )),
            RawRefusalKind::NotOnAllowList
        );
        assert_eq!(
            kind(element(b"Bitmap 0,0,1,1,0,a\r\n")),
            RawRefusalKind::NotOnAllowList
        );
        assert_eq!(
            kind(element(b"CLS\nBITMAP 0,0,1,1,0,a\r\n")),
            RawRefusalKind::ControlByte
        );
        assert_eq!(kind(element(b"BAR 1,1,1,1\n")), RawRefusalKind::ControlByte);
        assert_eq!(
            kind(element(b"BITMAP 0,0,1,1,0,a\n")),
            RawRefusalKind::BadLength
        );
        assert_eq!(kind(element(b"\n")), RawRefusalKind::ControlByte);
        assert!(element(b"BAR 1,1,1,1\r\n").is_ok());
    }

    #[test]
    fn print_count_must_be_one() {
        assert!(job(b"PRINT 1\r\n").is_ok());
        assert!(job(b"print 1,1\r\n").is_ok());
        for bad in [
            &b"PRINT 2\r\n"[..],
            b"PRINT 1,2\r\n",
            b"PRINT 0\r\n",
            b"PRINT\r\n",
            b"PRINT 1,1,1\r\n",
        ] {
            assert_eq!(kind(job(bad)), RawRefusalKind::BadParameter, "{bad:?}");
        }
        assert_eq!(
            kind(element(b"PRINT 1\r\n")),
            RawRefusalKind::NotOnAllowList
        );
    }

    #[test]
    fn strings_have_no_escape_and_terminators_are_crlf() {
        assert!(element(b"TEXT 1,1,\"1\",0,1,1,\"hi\"\r\n").is_ok());
        // L4: the manual's quote escape is not backslash-quote.
        assert_eq!(
            kind(element(b"TEXT 10,10,\"3\",0,1,1,\"a\\\",\\\"b\"\r\n")),
            RawRefusalKind::BadParameter
        );
        assert_eq!(
            kind(element(b"TEXT 1,1,\"1\",0,1,1,\"a\\b\"\r\n")),
            RawRefusalKind::BadParameter
        );
        assert_eq!(
            kind(element(b"TEXT 1,1,\"1\",0,1,1,\"a\r\n")),
            RawRefusalKind::Truncated
        );
        assert_eq!(
            kind(element(b"BAR 1,1,1,1\rBAR 1,1,1,1\r\n")),
            RawRefusalKind::ControlByte
        );
        assert_eq!(kind(element(b"BAR 1,1,1,1")), RawRefusalKind::Truncated);
    }

    #[test]
    fn fonts_are_built_in_names_only() {
        // L4: a stored font file is not a print-content font.
        for ok in [&b"\"0\""[..], b"\"8\""] {
            let mut line = b"TEXT 10,10,".to_vec();
            line.extend_from_slice(ok);
            line.extend_from_slice(b",0,1,1,\"x\"\r\n");
            assert!(element(&line).is_ok(), "{line:?}");
        }
        for bad in [&b"\"ARIAL.TTF\""[..], b"\"9\"", b"\"10\"", b"3", b"\"\""] {
            let mut line = b"TEXT 10,10,".to_vec();
            line.extend_from_slice(bad);
            line.extend_from_slice(b",0,1,1,\"x\"\r\n");
            assert!(element(&line).is_err(), "{line:?}");
        }
        assert!(element(b"BLOCK 1,1,10,10,\"ROMAN.TTF\",0,1,1,\"x\"\r\n").is_err());
        assert!(element(b"BLOCK 1,1,10,10,\"3\",0,1,1,\"x\"\r\n").is_ok());
    }

    #[test]
    fn code_pages_are_single_byte() {
        // M2: a double-byte page could make a lead byte swallow the next introducer.
        for ok in ["UTF-8", "437", "1252"] {
            assert!(
                element(format!("CODEPAGE {ok}\r\n").as_bytes()).is_ok(),
                "{ok}"
            );
        }
        for bad in ["936", "950", "949", "932", "BIG5", "utf-8x"] {
            assert!(
                element(format!("CODEPAGE {bad}\r\n").as_bytes()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_lead_byte_may_not_end_a_line() {
        // M2: the byte before the terminator could be a multi-byte lead byte.
        assert_eq!(
            kind(element(b"TEXT 1,1,\"1\",0,1,1,\"x\"\r\nBAR 1,1,1,\xff\r\n")),
            RawRefusalKind::ControlByte
        );
        assert!(element(b"TEXT 1,1,\"1\",0,1,1,\"caf\xc3\xa9\"\r\n").is_ok());
    }

    #[test]
    fn feed_is_bounded_and_for_whole_jobs() {
        assert!(job(b"FEED 1000\r\n").is_ok());
        assert_eq!(kind(job(b"FEED 1001\r\n")), RawRefusalKind::BadParameter);
        assert_eq!(kind(job(b"FEED 99999\r\n")), RawRefusalKind::BadParameter);
        assert_eq!(kind(element(b"FEED 5\r\n")), RawRefusalKind::NotOnAllowList);
    }

    #[test]
    fn settings_and_physical_actions_are_not_on_the_list() {
        for line in ["DENSITY 8", "SPEED 4", "LIMITFEED 10", "CUT", "BACKFEED 10"] {
            assert_eq!(
                kind(job(format!("{line}\r\n").as_bytes())),
                RawRefusalKind::NotOnAllowList,
                "{line}"
            );
        }
    }

    #[test]
    fn bitmap_is_bounded_to_what_the_driver_emits() {
        let mut wide = b"BITMAP 0,0,1025,1,0,".to_vec();
        wide.extend(std::iter::repeat_n(0u8, 1025));
        wide.extend_from_slice(b"\r\n");
        assert_eq!(kind(element(&wide)), RawRefusalKind::BadParameter);
        let mut tall = b"BITMAP 0,0,1,8193,0,".to_vec();
        tall.extend(std::iter::repeat_n(0u8, 8193));
        tall.extend_from_slice(b"\r\n");
        assert_eq!(kind(element(&tall)), RawRefusalKind::BadParameter);
        let mut ok = b"BITMAP 0,0,1024,1,0,".to_vec();
        ok.extend(std::iter::repeat_n(0u8, 1024));
        ok.extend_from_slice(b"\r\n");
        assert!(element(&ok).is_ok());
    }
}
