//! `ESC A` one-byte status parser (docs/standards/dymo-labelwriter.md).

use reyin_model::Error;
use reyin_model::driver::StatusParse;
use reyin_model::status::{PrinterState, PrinterStatus, StateReason};

/// Status byte bits. `0x00` is ready/idle, as the `reyin-sim` lw4 emulator
/// replies; bit 5 is set when paper is out.
mod bit {
    pub(crate) const BUSY: u8 = 0x01;
    pub(crate) const PAPER_OUT: u8 = 0x20;
    #[allow(dead_code)]
    pub(crate) const TOP_OF_FORM: u8 = 0x40;
    pub(crate) const ERROR: u8 = 0x80;
}

/// Parse an `ESC A` reply: exactly one status byte (the framing is
/// [`reyin_model::driver::ReplyFraming::Fixed`]). Extra bytes are tolerated;
/// the first byte is the status.
///
/// Bit numbering per the standard (hardware verification pending, see the
/// crate spec): bit 0 = busy, bit 5 = paper out, bit 6 = top-of-form
/// (informational, not mapped), bit 7 = error.
pub(crate) fn parse_status(reply: &[u8]) -> Result<StatusParse, Error> {
    let Some(&byte) = reply.first() else {
        return Ok(StatusParse::NeedMore);
    };
    let mut status = PrinterStatus::idle();
    let mut stopped = false;
    if byte & bit::PAPER_OUT != 0 {
        status.reasons.insert(StateReason::MediaEmpty);
        status.reasons.insert(StateReason::MediaNeeded);
        stopped = true;
    }
    if byte & bit::ERROR != 0 {
        status
            .reasons
            .insert(StateReason::Other("dymo-error".into()));
        stopped = true;
    }
    status.state = if stopped {
        PrinterState::Stopped
    } else if byte & bit::BUSY != 0 {
        PrinterState::Processing
    } else {
        PrinterState::Idle
    };
    status.raw = Some(bytes::Bytes::copy_from_slice(reply));
    Ok(StatusParse::Complete(status))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn complete(byte: u8) -> PrinterStatus {
        match parse_status(&[byte]) {
            Ok(StatusParse::Complete(s)) => s,
            other => panic!("expected a complete status, got {other:?}"),
        }
    }

    #[test]
    fn ready_byte_is_idle() {
        // The byte the reyin-sim lw4 emulator replies when ready.
        let s = complete(0x00);
        assert_eq!(s.state, PrinterState::Idle);
        assert!(s.reasons.is_empty());
        assert_eq!(s.batch_remaining, None);
        assert!(s.raw.is_some());
    }

    #[test]
    fn paper_out_stops_with_media_reasons() {
        // The byte the reyin-sim lw4 emulator replies when paper is out.
        let s = complete(0x20);
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::MediaEmpty));
        assert!(s.reasons.contains(&StateReason::MediaNeeded));
    }

    #[test]
    fn busy_byte_is_processing() {
        let s = complete(0x01);
        assert_eq!(s.state, PrinterState::Processing);
        assert!(s.reasons.is_empty());
    }

    #[test]
    fn error_bit_stops_with_a_reason() {
        let s = complete(0x80);
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::Other("dymo-error".into())));
    }

    #[test]
    fn stopped_wins_over_busy() {
        let s = complete(0x21);
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::MediaEmpty));
    }

    #[test]
    fn empty_reply_needs_more_and_extra_bytes_are_tolerated() {
        assert_eq!(parse_status(b"").ok(), Some(StatusParse::NeedMore));
        match parse_status(b"\x20\x00") {
            Ok(StatusParse::Complete(s)) => {
                assert_eq!(s.state, PrinterState::Stopped);
            }
            other => panic!("expected a complete status, got {other:?}"),
        }
    }
}
