//! The raw-payload allow-list for EPL2 (spec DRV-10).
//!
//! A raw payload (a whole raw job, or the body of a `RawPassthrough` element) is
//! tokenized the way a printer reads it: one command per line, ended by LF or CR LF (a
//! bare CR is refused), the command named by its first one or two bytes (EPL2 is case
//! sensitive: `b` is not `B`). Every command is looked up in an allow-list of
//! print-content commands (text, barcodes, 2D codes, boxes, lines, graphics); a command
//! that is not listed refuses the whole payload. The tokenizer owns the framing: `GW`
//! declares its data length (`width bytes * rows`) and the data must be exactly that
//! long, so data the host sees as data cannot be read by the printer as commands.
//!
//! Fails closed: no firmware coverage is claimed. Nothing here echoes payload bytes.
//!
//! Not on the list, by omission: form store, retrieve and delete (`FK FS FR FE FI`),
//! graphics store and delete (`GG GM GK GI`), the code-page command `I`, resets (`^@`,
//! `^default`, `^ee`), `JF JB`, `U*`, `oR`, `Y`, `V`, `W`, `C`, the speed and darkness
//! settings `S` and `D` (the driver writes both from the print options), and every `Z`
//! command but `ZT` and `ZB`. `O` takes only the options line the driver writes (`O`, then
//! an optional `D`, then an optional `C<1..255>`, `Cb` or `P`): any other letter would
//! switch the printer language or change a stored setting. `P` must print exactly one label (`P1` or `P1,1`).

use reyin_model::driver::{RawRefusal, RawRefusalKind, RawScope};

/// Longest raw payload for a `RawPassthrough` element.
pub(crate) const MAX_ELEMENT_BYTES: usize = 64 * 1024;
/// Longest raw job.
pub(crate) const MAX_JOB_BYTES: usize = 4 * 1024 * 1024;
/// Longest single command line.
pub(crate) const MAX_COMMAND_BYTES: usize = 16 * 1024;
/// Most data bytes one `GW` may declare.
pub(crate) const MAX_GRAPHIC_BYTES: usize = 1024 * 1024;
/// Widest `GW` graphic, in bytes per row (8192 dots, the driver's page limit).
const MAX_GRAPHIC_WIDTH_BYTES: usize = 1024;
/// Most `GW` rows (the driver's page length limit in dots).
const MAX_GRAPHIC_ROWS: usize = 8192;
/// Most `P` print triggers in one raw job.
pub(crate) const MAX_PRINTS: usize = 256;
/// Most parameters in one command.
const MAX_PARAMS: usize = 16;
/// Longest unquoted parameter, in bytes.
const MAX_TOKEN_BYTES: usize = 16;
/// Most digits in a numeric parameter.
const MAX_DIGITS: usize = 5;

fn refuse(kind: RawRefusalKind, offset: usize) -> RawRefusal {
    RawRefusal::new(kind, offset)
}

#[derive(Copy, Clone)]
enum Slot {
    /// Decimal digits only (no sign), at most [`MAX_DIGITS`].
    Digits,
    /// An unquoted token (letters, digits, `+ - .`).
    Token,
    /// A quoted string.
    Str,
    /// A token or a quoted string.
    Any,
    /// An unquoted token equal to one of these.
    OneOf(&'static [&'static [u8]]),
}

#[derive(Copy, Clone)]
struct Param {
    start: usize,
    end: usize,
    quoted: bool,
}

const NR: Slot = Slot::OneOf(&[b"N", b"R"]);
const BN: Slot = Slot::OneOf(&[b"B", b"N"]);

/// What follows the command name on its line.
#[derive(Copy, Clone)]
enum Form {
    /// Nothing: `N`, `ZT`, `ZB`.
    Bare,
    /// One decimal number glued to the name: `q812`, `S2`, `D8`.
    Number,
    /// Letters and digits glued to the name: `O` options (`OD`, `OC3`, `ODP`).
    Options,
    /// `P`: a print count that must be exactly one.
    Print,
    /// Comma separated parameters matching the slots (`min` to `slots.len()`).
    Params { slots: &'static [Slot], min: usize },
}

#[derive(Copy, Clone)]
struct Entry {
    form: Form,
    /// Page setup the driver itself writes: a raw job may carry it, an element may not.
    job_only: bool,
}

const fn params(slots: &'static [Slot], min: usize) -> Entry {
    Entry {
        form: Form::Params { slots, min },
        job_only: false,
    }
}

const fn job(form: Form) -> Entry {
    Entry {
        form,
        job_only: true,
    }
}

const D: Slot = Slot::Digits;
const A_SLOTS: &[Slot] = &[D, D, D, D, D, D, NR, Slot::Str];
const B_SLOTS: &[Slot] = &[D, D, D, Slot::Token, D, D, D, BN, Slot::Str];
const TWO_D_SLOTS: &[Slot] = &[
    D,
    D,
    Slot::Token,
    Slot::Any,
    Slot::Any,
    Slot::Any,
    Slot::Any,
    Slot::Any,
    Slot::Any,
    Slot::Any,
    Slot::Any,
    Slot::Any,
    Slot::Any,
    Slot::Any,
];
const BOX_SLOTS: &[Slot] = &[D, D, D, D, D];
const LINE_SLOTS: &[Slot] = &[D, D, D, D];
const DIAGONAL_SLOTS: &[Slot] = &[D, D, D, D, D];
const FORM_LENGTH_SLOTS: &[Slot] = &[D, Slot::Token, Slot::Token];
const REFERENCE_SLOTS: &[Slot] = &[D, D];

/// Split a line into its command entry and the index where its parameters start.
/// The allow-list. Anything not matched is refused.
fn lookup(line: &[u8]) -> Option<(Entry, usize)> {
    let second = line.get(1).copied();
    Some(match (line[0], second) {
        (b'A', _) => (params(A_SLOTS, 8), 1),
        (b'B', _) => (params(B_SLOTS, 9), 1),
        (b'b', _) => (params(TWO_D_SLOTS, 3), 1),
        (b'X', _) => (params(BOX_SLOTS, 5), 1),
        (b'L', Some(b'O' | b'E' | b'W')) => (params(LINE_SLOTS, 4), 2),
        (b'L', Some(b'S')) => (params(DIAGONAL_SLOTS, 4), 2),
        // Page setup: only in a whole raw job (the driver writes these itself).
        (b'N', _) => (job(Form::Bare), 1),
        (b'q', _) => (job(Form::Number), 1),
        (b'Q', _) => (
            job(Form::Params {
                slots: FORM_LENGTH_SLOTS,
                min: 2,
            }),
            1,
        ),
        (b'R', _) => (
            job(Form::Params {
                slots: REFERENCE_SLOTS,
                min: 1,
            }),
            1,
        ),
        (b'Z', Some(b'T' | b'B')) => (job(Form::Bare), 2),
        (b'O', _) => (job(Form::Options), 1),
        (b'P', _) => (job(Form::Print), 1),
        _ => return None,
    })
}

/// Check one raw payload against the EPL2 allow-list.
///
/// `Job` is a whole program (it may carry its own page setup and `P`); `Element` is a
/// fragment for an open page and may only draw. The same bytes get the same verdict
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
        if data[start..].starts_with(b"GW") {
            pos = check_graphic(data, start)?;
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
        if line.is_empty() {
            return Err(refuse(RawRefusalKind::NotOnAllowList, start));
        }
        let (entry, at) = lookup(line).ok_or_else(|| {
            let kind = if line[0] < 0x20 || line[0] == 0x7F {
                RawRefusalKind::ControlByte
            } else {
                RawRefusalKind::NotOnAllowList
            };
            refuse(kind, start)
        })?;
        if entry.job_only && scope == RawScope::Element {
            return Err(refuse(RawRefusalKind::NotOnAllowList, start));
        }
        check_line(entry.form, line, at, start)?;
        if matches!(entry.form, Form::Print) {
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

fn check_line(form: Form, line: &[u8], at: usize, base: usize) -> Result<(), RawRefusal> {
    let rest = &line[at..];
    match form {
        Form::Bare => {
            if !rest.is_empty() {
                return Err(refuse(RawRefusalKind::BadParameter, base + at));
            }
        }
        Form::Number => {
            if rest.is_empty() || rest.len() > MAX_DIGITS || !rest.iter().all(u8::is_ascii_digit) {
                return Err(refuse(RawRefusalKind::BadParameter, base + at));
            }
        }
        Form::Options => {
            if !is_options_line(rest) {
                return Err(refuse(RawRefusalKind::BadParameter, base + at));
            }
        }
        Form::Print => {
            let mut found = [Param {
                start: 0,
                end: 0,
                quoted: false,
            }; MAX_PARAMS];
            let n = split_params(line, at, base, &mut found)?;
            if n == 0 || n > 2 {
                return Err(refuse(RawRefusalKind::BadParameter, base + at));
            }
            for p in &found[..n] {
                if p.quoted || &line[p.start..p.end] != b"1" {
                    return Err(refuse(RawRefusalKind::BadParameter, base + p.start));
                }
            }
        }
        Form::Params { slots, min } => {
            let mut found = [Param {
                start: 0,
                end: 0,
                quoted: false,
            }; MAX_PARAMS];
            let n = split_params(line, at, base, &mut found)?;
            if n < min || n > slots.len() {
                return Err(refuse(RawRefusalKind::BadParameter, base + at));
            }
            for (slot, p) in slots.iter().zip(&found[..n]) {
                check_slot(*slot, line, p, base)?;
            }
        }
    }
    Ok(())
}

/// The `O` line grammar the driver writes (`options_line`): an optional `D`, then at most
/// one of `C<1..255>`, `Cb` and `P`. The bare `O` clears the options.
fn is_options_line(rest: &[u8]) -> bool {
    let rest = rest.strip_prefix(b"D").unwrap_or(rest);
    match rest {
        b"" | b"Cb" | b"P" => true,
        [b'C', digits @ ..] => {
            (1..=3).contains(&digits.len())
                && digits.iter().all(u8::is_ascii_digit)
                && digits[0] != b'0'
                && digits
                    .iter()
                    .fold(0u32, |v, &d| v * 10 + u32::from(d - b'0'))
                    <= 255
        }
        _ => false,
    }
}

fn check_slot(slot: Slot, line: &[u8], p: &Param, base: usize) -> Result<(), RawRefusal> {
    let text = &line[p.start..p.end];
    let ok = match slot {
        Slot::Digits => {
            !p.quoted && text.len() <= MAX_DIGITS && text.iter().all(u8::is_ascii_digit)
        }
        Slot::Token => !p.quoted,
        Slot::Str => p.quoted,
        Slot::Any => true,
        Slot::OneOf(set) => !p.quoted && set.contains(&text),
    };
    if ok {
        Ok(())
    } else {
        Err(refuse(RawRefusalKind::BadParameter, base + p.start))
    }
}

/// Comma separated parameters: quoted strings (`"` ends them, a backslash escapes only
/// `"` and `\`, no control byte but tab) or tokens of letters, digits and `+ - .`.
/// Returns how many were found; `line[at..]` is empty for none.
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
                    Some(b'\\') => match line.get(j + 1) {
                        Some(b'"' | b'\\') => j += 2,
                        _ => return Err(refuse(RawRefusalKind::BadParameter, base + j)),
                    },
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
                if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
                    return Err(refuse(RawRefusalKind::BadParameter, base + i));
                }
                i += 1;
            }
            if i == start || i - start > MAX_TOKEN_BYTES {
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

/// `GW p1,p2,p3,p4,<data>`: four decimal numbers, then exactly `p3 * p4` data bytes
/// (`p3` bytes per row, `p4` rows), then the line terminator. The data is opaque: bytes
/// that look like commands stay data. Returns the index after the terminator.
fn check_graphic(data: &[u8], start: usize) -> Result<usize, RawRefusal> {
    let mut i = start + 2;
    let mut values = [0usize; 4];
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
    let (width_bytes, rows) = (values[2], values[3]);
    if width_bytes == 0 || rows == 0 {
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
    // Within what the driver emits: a page is at most 8192 dots wide and long.
    if width_bytes > MAX_GRAPHIC_WIDTH_BYTES || rows > MAX_GRAPHIC_ROWS {
        return Err(refuse(RawRefusalKind::BadParameter, start));
    }
    match (data.get(end), data.get(end + 1)) {
        (Some(b'\n'), _) => Ok(end + 1),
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
        let body = b"A10,10,0,3,1,1,N,\"hello\"\nX0,0,2,100,50\r\nLO0,60,100,2\n";
        assert!(element(body).is_ok());
        let mut doc = b"N\nq203\nQ812,16\nZT\n".to_vec();
        doc.extend_from_slice(body);
        doc.extend_from_slice(b"P1\n");
        assert!(job(&doc).is_ok());
    }

    #[test]
    fn offsets_point_at_the_first_violation() {
        let error = element(b"A1,1,0,1,1,1,N,\"x\"\nFK\"F\"\n").unwrap_err();
        assert_eq!(error.kind, RawRefusalKind::NotOnAllowList);
        assert_eq!(error.offset, 19);
    }

    #[test]
    fn graphic_lengths_are_consumed_exactly() {
        assert!(
            element(b"GW0,0,1,2,\n\n\n").is_ok(),
            "data may hold line feeds"
        );
        assert!(element(b"GW0,0,1,1,\x01\n").is_ok());
        assert_eq!(kind(element(b"GW0,0,2,1,abc\n")), RawRefusalKind::BadLength);
        assert_eq!(kind(element(b"GW0,0,2,1,a\n")), RawRefusalKind::Truncated);
        assert_eq!(kind(element(b"GW0,0,1,1,ab\n")), RawRefusalKind::BadLength);
        assert_eq!(kind(element(b"GW0,0,1,1,a")), RawRefusalKind::Truncated);
        assert_eq!(
            kind(element(b"GW0,0,2000,2000,a\n")),
            RawRefusalKind::TooLarge
        );
        // Data that looks like a refused command is data.
        assert!(element(b"GW0,0,3,1,FK\"\n").is_ok());
    }

    #[test]
    fn bare_cr_and_missing_terminators_are_refused() {
        assert_eq!(
            kind(element(b"X0,0,1,1,1\rLO0,0,1,1\n")),
            RawRefusalKind::ControlByte
        );
        assert_eq!(kind(element(b"X0,0,1,1,1")), RawRefusalKind::Truncated);
        assert_eq!(
            kind(element(b"\nX0,0,1,1,1\n")),
            RawRefusalKind::NotOnAllowList
        );
    }

    #[test]
    fn print_count_must_be_one() {
        assert!(job(b"P1\n").is_ok());
        assert!(job(b"P1,1\r\n").is_ok());
        for bad in [
            &b"P2\n"[..],
            b"P1,2\n",
            b"P0\n",
            b"P\n",
            b"P1,1,1\n",
            b"P01\n",
        ] {
            assert_eq!(kind(job(bad)), RawRefusalKind::BadParameter, "{bad:?}");
        }
        assert_eq!(kind(element(b"P1\n")), RawRefusalKind::NotOnAllowList);
    }

    #[test]
    fn the_o_line_takes_only_what_the_driver_writes() {
        // M3: `OEPL1` switches the printer to EPL1 mode.
        for ok in [
            "O", "OD", "OC1", "OC255", "OCb", "OP", "ODC12", "ODCb", "ODP",
        ] {
            assert!(job(format!("{ok}\n").as_bytes()).is_ok(), "{ok}");
        }
        for bad in [
            "OEPL1", "OC0", "OC256", "OCx", "ODD", "OPC1", "OCbP", "OPD", "O1", "OC-1",
        ] {
            assert_eq!(
                kind(job(format!("{bad}\n").as_bytes())),
                RawRefusalKind::BadParameter,
                "{bad}"
            );
        }
        assert_eq!(kind(element(b"O\n")), RawRefusalKind::NotOnAllowList);
    }

    #[test]
    fn speed_darkness_code_page_and_status_are_not_raw() {
        // M3: the driver writes S and D from the print options; I and uS are settings.
        for bad in ["S2", "D8", "I8,1,001", "uS", "S", "D"] {
            assert_eq!(
                kind(job(format!("{bad}\n").as_bytes())),
                RawRefusalKind::NotOnAllowList,
                "{bad}"
            );
        }
        assert!(
            element(b"LS0,0,2,50,50\n").is_ok(),
            "the diagonal line is content"
        );
    }

    #[test]
    fn a_lead_byte_may_not_end_a_line_and_graphics_are_bounded() {
        assert_eq!(
            kind(element(b"LO0,0,1,1\xff\n")),
            RawRefusalKind::ControlByte
        );
        let mut wide = b"GW0,0,1025,1,".to_vec();
        wide.extend(std::iter::repeat_n(b'a', 1025));
        wide.push(b'\n');
        assert_eq!(kind(element(&wide)), RawRefusalKind::BadParameter);
        let mut ok = b"GW0,0,1024,1,".to_vec();
        ok.extend(std::iter::repeat_n(b'a', 1024));
        ok.push(b'\n');
        assert!(element(&ok).is_ok());
    }
}
