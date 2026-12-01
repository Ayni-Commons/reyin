//! The raw-payload allow-list for ESC/POS (spec DRV-10).
//!
//! A raw payload (a whole raw job, or the body of a `RawPassthrough` element) is
//! tokenized the way a printer reads it: plain text (`0x20..=0xFF`, LF, CR, HT) and
//! commands introduced by `ESC` or `GS`, each with a fixed or declared argument length
//! from the opcode table below. A command that is not in the table refuses the whole
//! payload. The tokenizer owns the framing: raster graphics (`GS v 0`) and QR or PDF417
//! data (`GS ( k`) declare their data length and are consumed exactly, so data the host
//! sees as data cannot be read by the printer as commands.
//!
//! One list serves every variant of the driver (the maintainers found no variant that
//! needs its own): `raw_filter(profile)` returns this filter for every profile, so the
//! Phomemo vendor commands (`1F 11`, `1F F0`, `ESC N`) are refused for raw payloads as
//! well; the driver writes its own Phomemo setup and feeds.
//!
//! A byte of `0x80` or more in text may be the lead byte of a multi-byte character (the
//! Kanji or Chinese mode some firmware starts in) that swallows the next byte, so one
//! that is followed by a control byte (a command introducer included) or ends the payload
//! is refused. Inside a page (`Element`) the driver's own page setup and cuts are not the
//! author's: `ESC @`, `GS V` and `GS FF` are whole-job only, and resets, cuts and feeds
//! are capped.
//!
//! Fails closed: no firmware coverage is claimed. Nothing here echoes payload bytes.
//!
//! Not on the list, by omission: the cash-drawer and peripheral pulses (`ESC p`, `DLE
//! DC4`), RAM definitions (`ESC & %`, `GS *`), non-volatile memory and settings writes
//! (`FS g`, `FS q`, `FS &`, `GS ( E`, `GS ( C`, `GS ( A`, `GS ( L`, `GS ( M`), macros
//! (`GS ^ : +`), status and ID requests whose reply would desynchronize the status
//! reader (`GS r`, `GS a`, `ESC u`, `ESC v`, `DLE EOT`, `GS I`, `GS ( k` function 82),
//! the page-mode and bit-image commands (`ESC L`, `ESC *`), and every other control
//! byte.

use reyin_model::driver::{RawRefusal, RawRefusalKind, RawScope};

/// Longest raw payload for a `RawPassthrough` element.
pub(crate) const MAX_ELEMENT_BYTES: usize = 64 * 1024;
/// Longest raw job.
pub(crate) const MAX_JOB_BYTES: usize = 4 * 1024 * 1024;
/// Longest command argument block (`GS ( k`), raster data excepted.
pub(crate) const MAX_COMMAND_BYTES: usize = 16 * 1024;
/// Most data bytes one `GS v 0` may declare.
pub(crate) const MAX_GRAPHIC_BYTES: usize = 1024 * 1024;
/// Most cuts (`GS V`) in one raw job.
pub(crate) const MAX_PRINTS: usize = 256;
/// Most feed commands (`ESC d`, `ESC J`, `GS FF`) and resets (`ESC @`) in one payload.
const MAX_FEEDS: usize = 256;
/// Most total feed, in lines or dots, one payload may ask for.
const MAX_FEED_TOTAL: usize = 4096;
/// Widest `GS v 0` raster, in bytes per row (8192 dots, the driver's page limit).
const MAX_RASTER_WIDTH_BYTES: usize = 1024;
/// Most `GS v 0` rows.
const MAX_RASTER_ROWS: usize = 8192;
/// Most tab stops `ESC D` may set.
const MAX_TAB_STOPS: usize = 32;

fn refuse(kind: RawRefusalKind, offset: usize) -> RawRefusal {
    RawRefusal::new(kind, offset)
}

/// Bytes after `ESC <f>` for the functions with a fixed argument length.
fn esc_args(function: u8) -> Option<usize> {
    Some(match function {
        // ESC @ initialize, ESC 2 default line spacing.
        b'@' | b'2' => 0,
        // ESC ! mode, E emphasis, G double-strike, - underline, a justification, d feed
        // lines, J feed dots, 3 line spacing, M font, R character set, t code table,
        // { upside down, V rotation, SP character spacing.
        b'!' | b'E' | b'G' | b'-' | b'a' | b'd' | b'J' | b'3' | b'M' | b'R' | b't' | b'{'
        | b'V' | b' ' => 1,
        // ESC $ absolute position, ESC \ relative position.
        b'$' | b'\\' => 2,
        _ => return None,
    })
}

/// Bytes after `GS <f>` for the functions with a fixed argument length.
fn gs_args(function: u8) -> Option<usize> {
    Some(match function {
        // GS ! size, B reverse, H HRI position, f HRI font, h barcode height, w width.
        b'!' | b'B' | b'H' | b'f' | b'h' | b'w' => 1,
        // GS L left margin, GS W print area width.
        b'L' | b'W' => 2,
        // GS FF: feed to the next label start.
        0x0C => 0,
        _ => return None,
    })
}

/// Check one raw payload against the ESC/POS allow-list.
///
/// `Job` and `Element` share one grammar; the scope only picks the size limit. The same
/// bytes get the same verdict whatever the encoder's state.
pub(crate) fn check_raw(scope: RawScope, data: &[u8]) -> Result<(), RawRefusal> {
    let limit = match scope {
        RawScope::Job => MAX_JOB_BYTES,
        RawScope::Element => MAX_ELEMENT_BYTES,
    };
    if data.len() > limit {
        return Err(refuse(RawRefusalKind::TooLarge, limit));
    }
    let mut pos = 0usize;
    let mut cuts = 0usize;
    let mut tally = Tally::default();
    while pos < data.len() {
        let start = pos;
        match data[start] {
            0x1B => pos = check_esc(data, start, scope, &mut tally)?,
            0x1D => pos = check_gs(data, start, scope, &mut cuts, &mut tally)?,
            // DLE, FS and US introduce commands (pulse, NV memory, vendor setup): refused.
            0x10 | 0x1C | 0x1F => return Err(refuse(RawRefusalKind::NotOnAllowList, start)),
            // Text, line feed, carriage return, horizontal tab.
            b'\n' | b'\r' | b'\t' | 0x20..=0xFF => {
                lead_byte_ok(data, start)?;
                pos += 1;
            }
            _ => return Err(refuse(RawRefusalKind::ControlByte, start)),
        }
        if cuts > MAX_PRINTS
            || tally.feeds > MAX_FEEDS
            || tally.resets > MAX_FEEDS
            || tally.feed_total > MAX_FEED_TOTAL
        {
            return Err(refuse(RawRefusalKind::TooManyPrints, start));
        }
    }
    if scope == RawScope::Job && data.is_empty() {
        return Err(refuse(RawRefusalKind::Truncated, 0));
    }
    Ok(())
}

/// Running counts of the commands a payload may repeat only so often.
#[derive(Default)]
struct Tally {
    feeds: usize,
    resets: usize,
    feed_total: usize,
}

/// A byte of `0x80` or more must not be the last byte of a text run: the next byte (a
/// control byte, or none) could be swallowed as the second byte of a multi-byte character.
fn lead_byte_ok(data: &[u8], at: usize) -> Result<(), RawRefusal> {
    if data[at] >= 0x80 && data.get(at + 1).is_none_or(|&next| next < 0x20) {
        return Err(refuse(RawRefusalKind::ControlByte, at));
    }
    Ok(())
}

/// The byte at `at`, or a truncation refusal at the end of the payload.
fn byte(data: &[u8], at: usize) -> Result<u8, RawRefusal> {
    data.get(at)
        .copied()
        .ok_or_else(|| refuse(RawRefusalKind::Truncated, data.len()))
}

/// Fail with `Truncated` unless `count` bytes exist from `from`.
fn need(data: &[u8], from: usize, count: usize) -> Result<(), RawRefusal> {
    if data.len() < from || data.len() - from < count {
        Err(refuse(RawRefusalKind::Truncated, data.len()))
    } else {
        Ok(())
    }
}

/// `ESC <function> <arguments>`; returns the index after the command.
fn check_esc(
    data: &[u8],
    start: usize,
    scope: RawScope,
    tally: &mut Tally,
) -> Result<usize, RawRefusal> {
    let function = byte(data, start + 1)?;
    if function == b'@' && scope == RawScope::Element {
        // Mid-page, a reset would undo the driver's page setup.
        return Err(refuse(RawRefusalKind::NotOnAllowList, start));
    }
    if function == b'D' {
        // ESC D n1 .. nk NUL: tab stops, strictly ascending, at most 32.
        let mut i = start + 2;
        let mut previous = 0u8;
        let mut count = 0usize;
        loop {
            let value = byte(data, i)?;
            i += 1;
            if value == 0 {
                return Ok(i);
            }
            count += 1;
            if count > MAX_TAB_STOPS || value <= previous {
                return Err(refuse(RawRefusalKind::BadParameter, i - 1));
            }
            previous = value;
        }
    }
    let Some(args) = esc_args(function) else {
        return Err(refuse(RawRefusalKind::NotOnAllowList, start));
    };
    need(data, start + 2, args)?;
    match function {
        b'@' => tally.resets += 1,
        b'd' | b'J' => {
            tally.feeds += 1;
            tally.feed_total += usize::from(data[start + 2]);
        }
        _ => {}
    }
    Ok(start + 2 + args)
}

/// `GS <function> <arguments>`; returns the index after the command.
fn check_gs(
    data: &[u8],
    start: usize,
    scope: RawScope,
    cuts: &mut usize,
    tally: &mut Tally,
) -> Result<usize, RawRefusal> {
    let function = byte(data, start + 1)?;
    // Inside a page a cut or a feed to the next label is the driver's, not the author's.
    if scope == RawScope::Element && matches!(function, b'V' | 0x0C) {
        return Err(refuse(RawRefusalKind::NotOnAllowList, start));
    }
    match function {
        b'V' => {
            // GS V m (0, 1, 48, 49) or GS V m n (65, 66): the cut.
            let m = byte(data, start + 2)?;
            let args = match m {
                0 | 1 | 48 | 49 => 0,
                65 | 66 => 1,
                _ => return Err(refuse(RawRefusalKind::BadParameter, start + 2)),
            };
            need(data, start + 3, args)?;
            *cuts += 1;
            Ok(start + 3 + args)
        }
        b'k' => check_barcode(data, start),
        b'(' => check_function(data, start),
        b'v' => check_raster(data, start),
        _ => {
            let Some(args) = gs_args(function) else {
                return Err(refuse(RawRefusalKind::NotOnAllowList, start));
            };
            need(data, start + 2, args)?;
            if function == 0x0C {
                tally.feeds += 1;
            }
            Ok(start + 2 + args)
        }
    }
}

/// `GS k m d1..dk NUL` (m 0 to 6) or `GS k m n d1..dn` (m 65 to 78). The barcode data is
/// printable ASCII only (a byte the barcode cannot take could make some firmware drop the
/// command and read the rest as text).
fn check_barcode(data: &[u8], start: usize) -> Result<usize, RawRefusal> {
    let m = byte(data, start + 2)?;
    let printable = |b: u8| (0x20..=0x7E).contains(&b);
    match m {
        0..=6 => {
            let mut i = start + 3;
            loop {
                let value = byte(data, i)?;
                if value == 0 {
                    if i == start + 3 || i - (start + 3) > 255 {
                        return Err(refuse(RawRefusalKind::BadLength, start));
                    }
                    return Ok(i + 1);
                }
                if !printable(value) {
                    return Err(refuse(RawRefusalKind::BadParameter, i));
                }
                i += 1;
            }
        }
        65..=78 => {
            let n = usize::from(byte(data, start + 3)?);
            if n == 0 {
                return Err(refuse(RawRefusalKind::BadLength, start));
            }
            need(data, start + 4, n)?;
            if let Some(k) = data[start + 4..start + 4 + n]
                .iter()
                .position(|&b| !printable(b))
            {
                return Err(refuse(RawRefusalKind::BadParameter, start + 4 + k));
            }
            Ok(start + 4 + n)
        }
        _ => Err(refuse(RawRefusalKind::BadParameter, start + 2)),
    }
}

/// `GS ( k pL pH cn fn ...`: the symbol functions (QR code `cn` 49, PDF417 `cn` 48). The
/// declared length `p = pL + 256 pH` covers everything after `pH` and is consumed
/// exactly; the data bytes of function 80 must not be control bytes.
fn check_function(data: &[u8], start: usize) -> Result<usize, RawRefusal> {
    if byte(data, start + 2)? != b'k' {
        return Err(refuse(RawRefusalKind::NotOnAllowList, start));
    }
    let p = usize::from(byte(data, start + 3)?) + 256 * usize::from(byte(data, start + 4)?);
    if p < 2 {
        return Err(refuse(RawRefusalKind::BadParameter, start + 3));
    }
    if p > MAX_COMMAND_BYTES {
        return Err(refuse(RawRefusalKind::TooLarge, start));
    }
    need(data, start + 5, p).map_err(|_| refuse(RawRefusalKind::BadLength, start + 3))?;
    let (cn, function) = (data[start + 5], data[start + 6]);
    let fixed = match (cn, function) {
        (49, 65) => Some(4),
        (49, 67 | 69 | 81) => Some(3),
        (48, 65..=68 | 70 | 81) => Some(3),
        (48, 69) => Some(4),
        (49 | 48, 80) => None,
        _ => return Err(refuse(RawRefusalKind::NotOnAllowList, start)),
    };
    match fixed {
        Some(expected) if p != expected => {
            return Err(refuse(RawRefusalKind::BadLength, start + 3));
        }
        None => {
            if p < 4 {
                return Err(refuse(RawRefusalKind::BadLength, start + 3));
            }
            // cn, fn, m, then the symbol data.
            let body = &data[start + 8..start + 5 + p];
            if let Some(k) = body.iter().position(|&b| b < 0x20) {
                return Err(refuse(RawRefusalKind::ControlByte, start + 8 + k));
            }
            // The next byte is a command introducer or the end of the payload.
            if body.last().is_some_and(|&b| b >= 0x80) {
                return Err(refuse(RawRefusalKind::ControlByte, start + 4 + p));
            }
        }
        Some(_) => {}
    }
    Ok(start + 5 + p)
}

/// `GS v 0 m xL xH yL yH d1..dk` with `k = (xL + 256 xH) * (yL + 256 yH)`: raster image.
/// The data is opaque and consumed exactly.
fn check_raster(data: &[u8], start: usize) -> Result<usize, RawRefusal> {
    if byte(data, start + 2)? != b'0' {
        return Err(refuse(RawRefusalKind::NotOnAllowList, start));
    }
    let m = byte(data, start + 3)?;
    if !matches!(m, 0..=3 | 48..=51) {
        return Err(refuse(RawRefusalKind::BadParameter, start + 3));
    }
    need(data, start + 4, 4)?;
    let x = usize::from(data[start + 4]) + 256 * usize::from(data[start + 5]);
    let y = usize::from(data[start + 6]) + 256 * usize::from(data[start + 7]);
    if x == 0 || y == 0 {
        return Err(refuse(RawRefusalKind::BadParameter, start + 4));
    }
    let size = x * y;
    if size > MAX_GRAPHIC_BYTES {
        return Err(refuse(RawRefusalKind::TooLarge, start));
    }
    need(data, start + 8, size).map_err(|_| refuse(RawRefusalKind::BadLength, start + 8))?;
    // Within what the driver emits: a page is at most 8192 dots wide and long.
    if x > MAX_RASTER_WIDTH_BYTES || y > MAX_RASTER_ROWS {
        return Err(refuse(RawRefusalKind::BadParameter, start + 4));
    }
    Ok(start + 8 + size)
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
        let body = b"\x1b@\x1b!\x08Hello\r\n\x1ba\x01centre\n\x1bd\x02\x1d!\x11big\x1d\x56\x00";
        assert!(job(body).is_ok());
        // Inside a page the reset and the cut are the driver's.
        assert!(element(b"\x1b!\x08Hello\r\n\x1ba\x01centre\n\x1bd\x02\x1d!\x11big").is_ok());
    }

    #[test]
    fn raster_and_qr_lengths_are_consumed_exactly() {
        assert!(
            element(b"\x1dv0\x00\x01\x00\x02\x00\x1b\x1d").is_ok(),
            "data that looks like commands"
        );
        assert_eq!(
            kind(element(b"\x1dv0\x00\x01\x00\x02\x00\x00")),
            RawRefusalKind::BadLength
        );
        assert_eq!(
            kind(element(b"\x1dv0\x00\x00\x00\x01\x00")),
            RawRefusalKind::BadParameter
        );
        assert_eq!(
            kind(element(b"\x1dv0\x00\xff\xff\xff\xff")),
            RawRefusalKind::TooLarge
        );
        // QR: store "A" then print.
        assert!(element(b"\x1d(k\x04\x00\x31\x50\x30A\x1d(k\x03\x00\x31\x51\x30").is_ok());
        assert_eq!(
            kind(element(b"\x1d(k\x05\x00\x31\x50\x30A")),
            RawRefusalKind::BadLength
        );
        assert_eq!(
            kind(element(b"\x1d(k\x04\x00\x31\x50\x30\x1b")),
            RawRefusalKind::ControlByte
        );
        assert_eq!(
            kind(element(b"\x1d(k\x03\x00\x31\x52\x30")),
            RawRefusalKind::NotOnAllowList
        );
    }

    #[test]
    fn a_lead_byte_may_not_precede_a_control_byte_or_end_the_payload() {
        // M2: a double-byte mode could take `FE 1D` as one character and hide the command.
        assert_eq!(
            kind(job(b"\xfe\x1dv0\x00\x05\x00\x01\x00\x10\x14\x01\x00\x05")),
            RawRefusalKind::ControlByte
        );
        assert_eq!(kind(element(b"abc\xad")), RawRefusalKind::ControlByte);
        assert_eq!(
            kind(element(b"\xe4\xb8\xad\n")),
            RawRefusalKind::ControlByte
        );
        assert_eq!(kind(element(b"x\xad\x1b@")), RawRefusalKind::ControlByte);
        assert!(element(b"caf\xc3\xa9!").is_ok());
        assert!(element(b"\xff\x7f").is_ok());
        // QR data ending in a high byte: the next byte is an introducer.
        assert_eq!(
            kind(element(
                b"\x1d(k\x04\x00\x31\x50\x30\xad\x1d(k\x03\x00\x31\x51\x30"
            )),
            RawRefusalKind::ControlByte
        );
    }

    #[test]
    fn element_scope_refuses_reset_cut_and_label_feed() {
        // L5: inside a page these are the driver's.
        for bad in [&b"\x1b@"[..], b"\x1dV\x00", b"\x1dV\x41\x00", b"\x1d\x0c"] {
            assert_eq!(
                kind(element(bad)),
                RawRefusalKind::NotOnAllowList,
                "{bad:?}"
            );
            assert!(job(bad).is_ok(), "{bad:?}");
        }
    }

    #[test]
    fn feeds_resets_and_raster_size_are_capped() {
        // L5: 20,000 feeds of 255 lines in one element was accepted.
        assert_eq!(
            kind(element(&b"\x1bd\xff".repeat(20_000))),
            RawRefusalKind::TooManyPrints
        );
        assert!(element(&b"\x1bd\x0a".repeat(256)).is_ok());
        assert_eq!(
            kind(element(&b"\x1bd\x0a".repeat(257))),
            RawRefusalKind::TooManyPrints
        );
        assert!(element(&b"\x1bd\xff".repeat(16)).is_ok());
        assert_eq!(
            kind(element(&b"\x1bd\xff".repeat(17))),
            RawRefusalKind::TooManyPrints
        );
        assert!(job(&b"\x1b@".repeat(256)).is_ok());
        assert_eq!(
            kind(job(&b"\x1b@".repeat(257))),
            RawRefusalKind::TooManyPrints
        );
        let mut wide = b"\x1dv0\x00\x01\x04\x01\x00".to_vec();
        wide.extend(std::iter::repeat_n(0u8, 1025));
        assert_eq!(kind(element(&wide)), RawRefusalKind::BadParameter);
        let mut ok = b"\x1dv0\x00\x00\x04\x01\x00".to_vec();
        ok.extend(std::iter::repeat_n(0u8, 1024));
        assert!(element(&ok).is_ok());
    }

    #[test]
    fn truncated_commands_are_refused() {
        for bad in [
            &b"\x1b"[..],
            b"\x1d",
            b"\x1b!",
            b"\x1d(k",
            b"\x1d(k\x03",
            b"\x1dV",
            b"\x1dkA",
            b"\x1bD\x05",
        ] {
            assert_eq!(kind(job(bad)), RawRefusalKind::Truncated, "{bad:?}");
        }
    }
}
