//! The raw-payload allow-list for the DYMO LabelWriter 4xx language (spec DRV-10).
//!
//! The 4xx stream is a short list of `ESC` setup commands followed by raster lines,
//! so the allow-list is exactly the driver's own vocabulary: reset, dot tab, line
//! width, label length, print mode, density, roll select and form feed, plus raster
//! lines. A raster line has no command inside it: after `ESC D n`, a `SYN` line is
//! exactly `n` data bytes and an `ETB` line is run-length codes that add up to
//! exactly `n` bytes. The tokenizer consumes those bytes as opaque data, so data the
//! host treats as data can never be read by the printer as a command.
//!
//! Not on the list: `ESC A` (status request: the reply would linger in the
//! transport), every other `ESC` function (the later models' set is not specified
//! here, so it is not guessed), a bare `SYN` or `ETB`, and any other byte. Inside a
//! page the stream is already raster, so an element body may not carry anything.
//!
//! Fails closed; no firmware coverage is claimed. Nothing here echoes payload bytes.

use reyin_model::driver::{RawRefusal, RawRefusalKind, RawScope};

use reyin_model::driver::RawFilter;

use crate::{MAX_BYTES_PER_ROW, MAX_LABEL_LENGTH_DOTS};

/// Widest `ESC D` line for a head of `max_width_dots` dots, as a filter. A [`RawFilter`] is
/// a plain function, so the width is a const generic chosen from a few tiers: the smallest
/// tier that holds the profile's head (672 dots is 84 bytes, the LW 4XL's 1248 is 156). A
/// profile that lists no width gets the narrowest tier (fail closed). A row wider than
/// the model's head could be clamped by its firmware, which would then read the extra
/// bytes as commands (L6).
pub(crate) fn filter_for_width(max_width_dots: u32) -> RawFilter {
    let bytes = max_width_dots.min(MAX_BYTES_PER_ROW * 8).div_ceil(8);
    if bytes <= 84 {
        check_raw_width::<84>
    } else {
        check_raw_width::<{ MAX_BYTES_PER_ROW as usize }>
    }
}

/// Longest raw job.
pub(crate) const MAX_JOB_BYTES: usize = 4 * 1024 * 1024;
/// Most form feeds (`ESC E`) in one raw job.
pub(crate) const MAX_PRINTS: usize = 256;

const ESC: u8 = 0x1B;
const SYN: u8 = 0x16;
const ETB: u8 = 0x17;

fn refuse(kind: RawRefusalKind, offset: usize) -> RawRefusal {
    RawRefusal::new(kind, offset)
}

/// Check one raw payload against the DYMO allow-list.
///
/// `Job` is a whole stream; `Element` is a fragment for an open page and only an empty
/// body is accepted there.
#[cfg(test)]
pub(crate) fn check_raw(scope: RawScope, data: &[u8]) -> Result<(), RawRefusal> {
    check_raw_width::<{ MAX_BYTES_PER_ROW as usize }>(scope, data)
}

/// [`check_raw`] for a head of at most `MAX_WIDTH` bytes per row.
pub(crate) fn check_raw_width<const MAX_WIDTH: usize>(
    scope: RawScope,
    data: &[u8],
) -> Result<(), RawRefusal> {
    if scope == RawScope::Element {
        return if data.is_empty() {
            Ok(())
        } else {
            Err(refuse(RawRefusalKind::NotOnAllowList, 0))
        };
    }
    if data.len() > MAX_JOB_BYTES {
        return Err(refuse(RawRefusalKind::TooLarge, MAX_JOB_BYTES));
    }
    if data.is_empty() {
        return Err(refuse(RawRefusalKind::Truncated, 0));
    }
    let mut pos = 0usize;
    let mut row_len: Option<usize> = None;
    let mut prints = 0usize;
    while pos < data.len() {
        let start = pos;
        match data[start] {
            ESC => {
                let Some(&function) = data.get(start + 1) else {
                    return Err(refuse(RawRefusalKind::Truncated, start));
                };
                // Number of argument bytes after the function byte.
                let args: usize = match function {
                    b'@' | b'h' | b'i' | b'c' | b'd' | b'e' | b'g' | b'E' => 0,
                    b'B' | b'D' | b'q' => 1,
                    b'L' => 2,
                    _ => return Err(refuse(RawRefusalKind::NotOnAllowList, start)),
                };
                let Some(arguments) = data.get(start + 2..start + 2 + args) else {
                    return Err(refuse(RawRefusalKind::Truncated, start));
                };
                match function {
                    b'D' => {
                        let width = usize::from(arguments[0]);
                        if width == 0 || width > MAX_WIDTH {
                            return Err(refuse(RawRefusalKind::BadParameter, start + 2));
                        }
                        row_len = Some(width);
                    }
                    b'L' => {
                        let length = u32::from(arguments[0]) << 8 | u32::from(arguments[1]);
                        if length == 0 || length > MAX_LABEL_LENGTH_DOTS {
                            return Err(refuse(RawRefusalKind::BadParameter, start + 2));
                        }
                    }
                    b'q' if !matches!(arguments[0], b'0'..=b'2') => {
                        return Err(refuse(RawRefusalKind::BadParameter, start + 2));
                    }
                    b'E' => {
                        prints += 1;
                        if prints > MAX_PRINTS {
                            return Err(refuse(RawRefusalKind::TooManyPrints, start));
                        }
                    }
                    _ => {}
                }
                pos = start + 2 + args;
            }
            SYN => {
                let Some(width) = row_len else {
                    return Err(refuse(RawRefusalKind::BadParameter, start));
                };
                if data.len() - (start + 1) < width {
                    return Err(refuse(RawRefusalKind::BadLength, start));
                }
                pos = start + 1 + width;
            }
            ETB => {
                let Some(width) = row_len else {
                    return Err(refuse(RawRefusalKind::BadParameter, start));
                };
                // Each run code is a colour bit plus a length of 1..=128 bytes.
                let mut total = 0usize;
                pos = start + 1;
                while total < width {
                    let Some(&code) = data.get(pos) else {
                        return Err(refuse(RawRefusalKind::BadLength, start));
                    };
                    total += usize::from(code & 0x7F) + 1;
                    pos += 1;
                }
                if total != width {
                    return Err(refuse(RawRefusalKind::BadLength, start));
                }
            }
            byte if byte < 0x20 || byte == 0x7F => {
                return Err(refuse(RawRefusalKind::ControlByte, start));
            }
            _ => return Err(refuse(RawRefusalKind::NotOnAllowList, start)),
        }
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

    #[test]
    fn the_drivers_own_vocabulary_is_accepted() {
        let mut stream = vec![
            ESC, b'@', ESC, b'D', 2, ESC, b'L', 0, 8, ESC, b'h', ESC, b'e',
        ];
        stream.extend_from_slice(&[SYN, 0xAA, 0x55, ETB, 0x80 | 1, ESC, b'E']);
        assert!(job(&stream).is_ok());
    }

    #[test]
    fn rows_without_a_width_and_short_rows_are_refused() {
        assert_eq!(
            job(&[SYN, 1, 2]).unwrap_err().kind,
            RawRefusalKind::BadParameter
        );
        assert_eq!(
            job(&[ESC, b'D', 3, SYN, 1, 2]).unwrap_err().kind,
            RawRefusalKind::BadLength
        );
        assert_eq!(
            job(&[ESC, b'D', 2, ETB, 5]).unwrap_err().kind,
            RawRefusalKind::BadLength
        );
    }

    #[test]
    fn the_row_width_follows_the_profiles_head() {
        // L6: a 672-dot head (84 bytes) must not be given the 4XL's 156-byte rows.
        let narrow = filter_for_width(672);
        let wide = filter_for_width(1248);
        let row = |width: u8| {
            let mut stream = vec![ESC, b'D', width, SYN];
            stream.extend(std::iter::repeat_n(0u8, usize::from(width)));
            stream
        };
        assert!(narrow(RawScope::Job, &row(84)).is_ok());
        assert_eq!(
            narrow(RawScope::Job, &row(85)).unwrap_err().kind,
            RawRefusalKind::BadParameter
        );
        assert_eq!(
            narrow(RawScope::Job, &row(156)).unwrap_err().kind,
            RawRefusalKind::BadParameter
        );
        assert!(wide(RawScope::Job, &row(156)).is_ok());
        assert!(wide(RawScope::Job, &row(85)).is_ok());
        // No width in the profile: the narrowest tier (fail closed).
        assert!(filter_for_width(0)(RawScope::Job, &row(85)).is_err());
        // A head wider than the protocol allows gets the widest tier, no more.
        assert!(filter_for_width(40_000)(RawScope::Job, &row(156)).is_ok());
    }
}
