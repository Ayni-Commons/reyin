//! The raw-payload allow-list for ZPL (spec DRV-10).
//!
//! A raw payload (a whole raw job, or the body of a `RawPassthrough` element) is
//! tokenized the way a printer reads it: a command is `^` plus a name, its
//! parameters run to the next `^`. Every command is looked up in an allow-list of
//! print-content commands (text, barcodes, graphics, boxes); a command that is not
//! listed refuses the whole payload. The tokenizer owns the framing: a graphic
//! field declares its data length and the data must be exactly that long, so data
//! the host sees as data cannot be read by the printer as commands.
//!
//! Fails closed: no firmware coverage is claimed. Nothing here echoes payload bytes.
//!
//! Not on the list, by omission: `~` anywhere (every `~` command, also inside field
//! data), `^PQ` and the other copy, pause and speed commands, stored formats and
//! graphics (`^DF ^XF ^XG ^IL ^IM ^IS ^ID ^FN`), media and darkness (`^MD ^MN ^MT
//! ^MM ^PR`), clock and serial fields (`^FC ^SN ^SF`), `^XD`, configuration (`^JU ^JZ ...`), prefix changes (`^CC ^CT`), host, serial,
//! network and wireless commands. The page geometry (`^LH ^LL ^LS ^LT ^PW ^LR ^PM ^PO`) is
//! allowed only in a whole raw job, and the driver resets what it does not use on every
//! page, so a raw job cannot leave the printer shifted or reversed for later jobs.

use reyin_model::driver::{RawRefusal, RawRefusalKind, RawScope};

/// Longest raw payload for a `RawPassthrough` element.
pub(crate) const MAX_ELEMENT_BYTES: usize = 64 * 1024;
/// Longest raw job.
pub(crate) const MAX_JOB_BYTES: usize = 4 * 1024 * 1024;
/// Longest single command, graphic data excepted.
pub(crate) const MAX_COMMAND_BYTES: usize = 16 * 1024;
/// Most bytes one `^GFA` field may declare.
pub(crate) const MAX_GRAPHIC_BYTES: usize = 1024 * 1024;
/// Most print triggers (`^XZ`) in one raw job.
pub(crate) const MAX_PRINTS: usize = 256;
/// Longest single parameter, in bytes.
const MAX_PARAM_BYTES: usize = 8;
/// `^CI` values with single-byte or UTF-8 encodings. Multi-byte code pages are
/// refused: a trail byte may equal `^`, so the printer could swallow the next
/// command prefix while this tokenizer sees a command.
const CHARSETS: &[&[u8]] = &[
    b"0", b"1", b"2", b"3", b"4", b"5", b"6", b"7", b"8", b"9", b"10", b"11", b"12", b"27", b"28",
];

fn refuse(kind: RawRefusalKind, offset: usize) -> RawRefusal {
    RawRefusal::new(kind, offset)
}

#[derive(Copy, Clone)]
enum Kind {
    /// `^XA` and `^XZ`: the frame, no parameters.
    Frame,
    /// Free text to the next `^`: `^FD ^FV ^FX`.
    Text,
    /// `^FH`: one optional hex-indicator character.
    HexIndicator,
    /// `^A`: font letter then numbers.
    Font,
    /// `^CI`: one value from [`CHARSETS`].
    Charset,
    /// `^GF`: hex graphic field, length checked.
    Graphic,
    /// Fixed shape: at most `max` parameters, digits `. - +` (and letters when `alpha`).
    Params { max: usize, alpha: bool },
}

#[derive(Copy, Clone)]
struct Entry {
    kind: Kind,
    /// Page geometry the driver writes itself: a raw job may carry it, an element may not.
    job_only: bool,
}

const fn params(max: usize, alpha: bool) -> Entry {
    Entry {
        kind: Kind::Params { max, alpha },
        job_only: false,
    }
}

const fn geometry(max: usize, alpha: bool) -> Entry {
    Entry {
        kind: Kind::Params { max, alpha },
        job_only: true,
    }
}

const fn plain(kind: Kind) -> Entry {
    Entry {
        kind,
        job_only: false,
    }
}

/// The allow-list. `name` is upper-cased; anything not matched is refused.
fn lookup(name: [u8; 2]) -> Option<Entry> {
    Some(match &name {
        b"XA" | b"XZ" => plain(Kind::Frame),
        b"FD" | b"FV" | b"FX" => plain(Kind::Text),
        b"FH" => plain(Kind::HexIndicator),
        b"CI" => plain(Kind::Charset),
        b"GF" => plain(Kind::Graphic),
        // Field placement and attributes.
        b"FO" | b"FT" | b"FP" => params(3, true),
        b"FM" => params(4, false),
        b"FB" => params(5, true),
        // Text block: print content with the `^FB` shape.
        b"TB" => params(3, true),
        b"FW" => params(2, true),
        b"FR" | b"FS" => params(0, false),
        // Defaults for the fields that follow.
        b"CF" => params(3, true),
        b"BY" => params(3, false),
        // Boxes, lines, circles, ellipses, symbols.
        b"GB" | b"GD" => params(5, true),
        b"GC" | b"GS" => params(3, true),
        b"GE" => params(4, true),
        // Barcodes.
        b"B0" | b"B1" | b"B2" | b"B3" | b"B4" | b"B5" | b"B7" | b"B8" | b"B9" | b"BA" | b"BB"
        | b"BC" | b"BD" | b"BE" | b"BF" | b"BI" | b"BJ" | b"BK" | b"BL" | b"BM" | b"BO" | b"BP"
        | b"BQ" | b"BR" | b"BS" | b"BT" | b"BU" | b"BX" | b"BZ" => params(12, true),
        // Page geometry: only in a whole raw job.
        b"LH" => geometry(2, false),
        b"LL" | b"LS" | b"LT" | b"PW" => geometry(1, false),
        b"LR" | b"PO" | b"PM" => geometry(1, true),
        _ => return None,
    })
}

const fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

fn trim_end(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && is_space(bytes[end - 1]) {
        end -= 1;
    }
    &bytes[..end]
}

/// Check one raw payload against the ZPL allow-list.
///
/// `Job` is a whole document and must be `^XA`..`^XZ` formats; `Element` is a fragment
/// for an open format and may not carry `^XA`, `^XZ` or page geometry. The same bytes
/// get the same verdict whatever the encoder's state.
pub(crate) fn check_raw(scope: RawScope, data: &[u8]) -> Result<(), RawRefusal> {
    let limit = match scope {
        RawScope::Job => MAX_JOB_BYTES,
        RawScope::Element => MAX_ELEMENT_BYTES,
    };
    if data.len() > limit {
        return Err(refuse(RawRefusalKind::TooLarge, limit));
    }
    let mut open = false;
    let mut prints = 0usize;
    let mut commands = 0usize;
    let mut pos = 0usize;
    // Only whitespace before a command: everything after a command belongs to it.
    while pos < data.len() && is_space(data[pos]) {
        pos += 1;
    }
    while pos < data.len() {
        let start = pos;
        if data[start] != b'^' {
            let kind = if data[start] < 0x20 || data[start] == 0x7F {
                RawRefusalKind::ControlByte
            } else {
                RawRefusalKind::NotOnAllowList
            };
            return Err(refuse(kind, start));
        }
        let end = data[start + 1..]
            .iter()
            .position(|&b| b == b'^')
            .map_or(data.len(), |i| start + 1 + i);
        scan_span(&data[start..end], start)?;
        commands += 1;
        check_command(scope, &data[start..end], start, &mut open, &mut prints)?;
        pos = end;
    }
    if scope == RawScope::Job {
        if open {
            return Err(refuse(RawRefusalKind::UnbalancedFormat, data.len()));
        }
        if commands == 0 {
            return Err(refuse(RawRefusalKind::Truncated, 0));
        }
    }
    Ok(())
}

/// `~` is never allowed (a printer reads it as a command prefix, also in field
/// data); C0 controls other than tab, CR and LF, and DEL, are refused.
fn scan_span(span: &[u8], base: usize) -> Result<(), RawRefusal> {
    for (i, &b) in span.iter().enumerate() {
        if b == b'~' {
            return Err(refuse(RawRefusalKind::NotOnAllowList, base + i));
        }
        if (b < 0x20 && !matches!(b, b'\t' | b'\r' | b'\n')) || b == 0x7F {
            return Err(refuse(RawRefusalKind::ControlByte, base + i));
        }
    }
    Ok(())
}

/// Validate one command: `span` starts at its `^` and runs to the next `^` or the end.
fn check_command(
    scope: RawScope,
    span: &[u8],
    start: usize,
    open: &mut bool,
    prints: &mut usize,
) -> Result<(), RawRefusal> {
    let Some(&first) = span.get(1) else {
        return Err(refuse(RawRefusalKind::Truncated, start));
    };
    // `^A` takes the font letter as its first parameter, so its name is one byte.
    let (name, body) = if first.eq_ignore_ascii_case(&b'A') {
        (*b"A ", &span[2..])
    } else {
        let Some(&second) = span.get(2) else {
            return Err(refuse(RawRefusalKind::Truncated, start));
        };
        if !first.is_ascii_alphanumeric() || !second.is_ascii_alphanumeric() {
            return Err(refuse(RawRefusalKind::NotOnAllowList, start));
        }
        (
            [first.to_ascii_uppercase(), second.to_ascii_uppercase()],
            &span[3..],
        )
    };
    let entry = if name[0] == b'A' {
        plain(Kind::Font)
    } else {
        lookup(name).ok_or_else(|| refuse(RawRefusalKind::NotOnAllowList, start))?
    };
    if entry.job_only && scope == RawScope::Element {
        return Err(refuse(RawRefusalKind::NotOnAllowList, start));
    }
    if !matches!(entry.kind, Kind::Graphic) && span.len() > MAX_COMMAND_BYTES {
        return Err(refuse(RawRefusalKind::TooLarge, start));
    }
    // The frame, per scope.
    match (&name, scope) {
        (b"XA" | b"XZ", RawScope::Element) => {
            return Err(refuse(RawRefusalKind::FormatDelimiterInFragment, start));
        }
        (b"XA", RawScope::Job) => {
            if *open {
                return Err(refuse(RawRefusalKind::UnbalancedFormat, start));
            }
            *open = true;
        }
        (b"XZ", RawScope::Job) => {
            if !*open {
                return Err(refuse(RawRefusalKind::UnbalancedFormat, start));
            }
            *open = false;
            *prints += 1;
            if *prints > MAX_PRINTS {
                return Err(refuse(RawRefusalKind::TooManyPrints, start));
            }
        }
        (_, RawScope::Job) if !*open => {
            return Err(refuse(RawRefusalKind::UnbalancedFormat, start));
        }
        _ => {}
    }
    let body_at = start + (span.len() - body.len());
    match entry.kind {
        Kind::Frame => {
            if !trim_end(body).is_empty() {
                return Err(refuse(RawRefusalKind::BadParameter, body_at));
            }
        }
        Kind::Text => {}
        Kind::HexIndicator => {
            let body = trim_end(body);
            if body.len() > 1 || body.iter().any(|b| !b.is_ascii_graphic()) {
                return Err(refuse(RawRefusalKind::BadParameter, body_at));
            }
        }
        Kind::Charset => {
            if !CHARSETS.contains(&trim_end(body)) {
                return Err(refuse(RawRefusalKind::BadParameter, body_at));
            }
        }
        Kind::Font => {
            let body = trim_end(body);
            // The first byte is the font letter or digit; `@` would name a stored font.
            if body.first().is_none_or(|b| !b.is_ascii_alphanumeric()) {
                return Err(refuse(RawRefusalKind::BadParameter, body_at));
            }
            check_params(body, 3, true, body_at, start)?;
        }
        Kind::Params { max, alpha } => {
            check_params(trim_end(body), max, alpha, body_at, start)?;
        }
        Kind::Graphic => check_graphic(body, body_at, start)?,
    }
    Ok(())
}

/// At most `max` comma-separated parameters of at most [`MAX_PARAM_BYTES`] each, made of
/// digits, `.`, `-`, `+` (and letters when `alpha`). An empty parameter list is fine.
fn check_params(
    body: &[u8],
    max: usize,
    alpha: bool,
    body_at: usize,
    start: usize,
) -> Result<(), RawRefusal> {
    if body.is_empty() {
        return Ok(());
    }
    let mut offset = body_at;
    let mut count = 0usize;
    for token in body.split(|&b| b == b',') {
        count += 1;
        if count > max {
            return Err(refuse(RawRefusalKind::BadParameter, start));
        }
        if token.len() > MAX_PARAM_BYTES {
            return Err(refuse(RawRefusalKind::BadParameter, offset));
        }
        for (i, &b) in token.iter().enumerate() {
            let ok = b.is_ascii_digit()
                || matches!(b, b'.' | b'-' | b'+')
                || (alpha && b.is_ascii_alphabetic());
            if !ok {
                return Err(refuse(RawRefusalKind::BadParameter, offset + i));
            }
        }
        offset += token.len() + 1;
    }
    Ok(())
}

/// `^GFA,<bytes>,<total>,<per row>,<hex data>`: hex form only. The two byte counts
/// must agree, the total must be a whole number of rows, and the data must be exactly
/// `2 * total` hex digits (trailing whitespace aside). Compressed forms (`:Z64:`,
/// run-length letters) and the binary and compressed-binary kinds are refused.
fn check_graphic(body: &[u8], body_at: usize, start: usize) -> Result<(), RawRefusal> {
    let mut parts = body.splitn(5, |&b| b == b',');
    let (Some(kind), Some(declared), Some(total), Some(per_row), Some(data)) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(refuse(RawRefusalKind::BadParameter, start));
    };
    if kind.len() != 1 || !kind[0].eq_ignore_ascii_case(&b'A') {
        return Err(refuse(RawRefusalKind::NotOnAllowList, start));
    }
    let number = |text: &[u8]| -> Result<usize, RawRefusal> {
        if text.is_empty() || text.len() > 7 || !text.iter().all(u8::is_ascii_digit) {
            return Err(refuse(RawRefusalKind::BadParameter, start));
        }
        Ok(text
            .iter()
            .fold(0usize, |n, &d| n * 10 + usize::from(d - b'0')))
    };
    let declared = number(declared)?;
    let total = number(total)?;
    let per_row = number(per_row)?;
    if total == 0 || total > MAX_GRAPHIC_BYTES {
        return Err(refuse(RawRefusalKind::TooLarge, start));
    }
    if declared != total || per_row == 0 || per_row > total || !total.is_multiple_of(per_row) {
        return Err(refuse(RawRefusalKind::BadLength, start));
    }
    let data_at = body_at + (body.len() - data.len());
    let data = trim_end(data);
    if data.len() != total * 2 {
        return Err(refuse(RawRefusalKind::BadLength, data_at));
    }
    if let Some(i) = data.iter().position(|b| !b.is_ascii_hexdigit()) {
        return Err(refuse(RawRefusalKind::BadParameter, data_at + i));
    }
    Ok(())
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
    fn plain_print_content_is_accepted_in_both_scopes() {
        let body = b"^FO10,10^A0N,30,30^FDhello^FS\r\n^FO0,60^GB100,5,5^FS";
        assert!(element(body).is_ok());
        let mut doc = b"^XA\r\n".to_vec();
        doc.extend_from_slice(body);
        doc.extend_from_slice(b"\r\n^XZ\r\n");
        assert!(job(&doc).is_ok());
    }

    #[test]
    fn offsets_point_at_the_first_violation() {
        let error = element(b"^FO1,1^FDx^FS^PQ5").unwrap_err();
        assert_eq!(error.kind, RawRefusalKind::NotOnAllowList);
        assert_eq!(error.offset, 13);
    }

    #[test]
    fn graphic_lengths_are_consumed_exactly() {
        assert!(element(b"^FO0,0^GFA,2,2,1,F00F^FS").is_ok());
        assert_eq!(
            kind(element(b"^GFA,2,2,1,F0^FS")),
            RawRefusalKind::BadLength
        );
        assert_eq!(
            kind(element(b"^GFA,2,2,1,F00FAA^FS")),
            RawRefusalKind::BadLength
        );
        assert_eq!(
            kind(element(b"^GFA,2,3,1,F00F^FS")),
            RawRefusalKind::BadLength
        );
        assert_eq!(
            kind(element(b"^GFA,1,1,1,:Z64:^FS")),
            RawRefusalKind::BadLength
        );
        assert_eq!(
            kind(element(b"^GFB,1,1,1,F0^FS")),
            RawRefusalKind::NotOnAllowList
        );
        assert_eq!(
            kind(element(b"^GFA,1,1,1,^FS^XZ")),
            RawRefusalKind::BadLength
        );
    }

    #[test]
    fn text_block_is_content_and_geometry_is_whole_jobs_only() {
        assert!(element(b"^FO10,10^TBN,200,100^FDblock^FS").is_ok());
        for ok in ["^CI10", "^CI11", "^CI12"] {
            assert!(element(ok.as_bytes()).is_ok(), "{ok}");
        }
        for geometry in ["^LT120", "^LS-9999", "^LH10,10", "^LRY", "^PMY"] {
            assert!(element(geometry.as_bytes()).is_err(), "{geometry}");
            assert!(
                job(format!("^XA{geometry}^XZ").as_bytes()).is_ok(),
                "{geometry}"
            );
        }
        for denied in [
            "^PQ1",
            "^FC%,{,#",
            "^SN001,1,Y",
            "^SF%%%",
            "^MMT",
            "^PR2",
            "^XDE:X.ZPL",
        ] {
            assert!(element(denied.as_bytes()).is_err(), "{denied}");
            assert!(
                job(format!("^XA{denied}^XZ").as_bytes()).is_err(),
                "{denied}"
            );
        }
    }
}
