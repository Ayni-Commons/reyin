//! `ESC ! ?` status-byte and `~!T` model-name reply parsers.

use reyin_model::Error;
use reyin_model::driver::Identity;
use reyin_model::driver::StatusParse;
use reyin_model::status::{PrinterState, PrinterStatus, StateReason};

/// Status byte bits. `0x00` is ready/idle.
mod bit {
    pub(crate) const HEAD_OPEN: u8 = 0x01;
    pub(crate) const PAPER_JAM: u8 = 0x02;
    pub(crate) const PAPER_OUT: u8 = 0x04;
    pub(crate) const RIBBON_OUT: u8 = 0x08;
    pub(crate) const PAUSE: u8 = 0x10;
    pub(crate) const PRINTING: u8 = 0x20;
    pub(crate) const COVER_OPEN: u8 = 0x40;
    pub(crate) const OTHER_ERROR: u8 = 0x80;
}

/// Parse an `ESC ! ?` reply: exactly one status byte (the framing is
/// [`reyin_model::driver::ReplyFraming::Fixed`]). Extra bytes are tolerated
/// (some clones append CR LF); the first byte is the status.
pub(crate) fn parse_status(reply: &[u8]) -> Result<StatusParse, Error> {
    let Some(&byte) = reply.first() else {
        return Ok(StatusParse::NeedMore);
    };
    let mut status = PrinterStatus::idle();
    let mut stopped = false;
    if byte & bit::HEAD_OPEN != 0 {
        status.reasons.insert(StateReason::CoverOpen);
        stopped = true;
    }
    if byte & bit::PAPER_JAM != 0 {
        status.reasons.insert(StateReason::MediaJam);
        stopped = true;
    }
    if byte & bit::PAPER_OUT != 0 {
        status.reasons.insert(StateReason::MediaEmpty);
        status.reasons.insert(StateReason::MediaNeeded);
        stopped = true;
    }
    if byte & bit::RIBBON_OUT != 0 {
        // Reported but not blocking: a direct-thermal clone has no ribbon and
        // some set this bit permanently. `MarkerSupplyEmpty` would make the
        // engine hold every job, so the reason is a driver-specific one.
        status
            .reasons
            .insert(StateReason::Other("tspl-ribbon".into()));
    }
    if byte & bit::PAUSE != 0 {
        // A paused printer holds the label unprinted: it is stopped, not idle, so the
        // job asks the user instead of being marked done.
        status.reasons.insert(StateReason::Paused);
        stopped = true;
    }
    // Bits 0x40 and 0x80 are not in the documented status byte, and clones use
    // them differently; they are reported but never block a print.
    if byte & bit::COVER_OPEN != 0 {
        // Not `CoverOpen`: the engine holds jobs on that reason.
        status
            .reasons
            .insert(StateReason::Other("tspl-0x40".into()));
    }
    if byte & bit::OTHER_ERROR != 0 {
        status
            .reasons
            .insert(StateReason::Other("tspl-error".into()));
    }
    status.state = if stopped {
        PrinterState::Stopped
    } else if byte & bit::PRINTING != 0 {
        PrinterState::Processing
    } else {
        PrinterState::Idle
    };
    status.raw = Some(bytes::Bytes::copy_from_slice(reply));
    Ok(StatusParse::Complete(status))
}

/// Parse a `~!T` reply: the model name, terminated by CR. The terminator is
/// required: a CR-less reply is a truncated read (or a different device), not
/// an identification. Returns `None` for truncated, empty or non-printable
/// input so a random byte stream is not mistaken for a model name.
pub(crate) fn parse_probe(reply: &[u8]) -> Option<Identity> {
    let end = reply.iter().position(|&b| b == b'\r')?;
    let text = String::from_utf8_lossy(&reply[..end]);
    let model = text.trim();
    if model.is_empty() || !model.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        return None;
    }
    Some(Identity {
        model: Some(model.to_string()),
        firmware: None,
        serial: None,
        dpi: None,
    })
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
        let s = complete(0x00);
        assert_eq!(s.state, PrinterState::Idle);
        assert!(s.reasons.is_empty());
        assert_eq!(s.batch_remaining, None);
        assert!(s.raw.is_some());
    }

    #[test]
    fn printing_byte_is_processing() {
        let s = complete(0x20);
        assert_eq!(s.state, PrinterState::Processing);
        assert!(s.reasons.is_empty());
    }

    #[test]
    fn every_error_bit_reports_its_reason() {
        let s = complete(0x01);
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::CoverOpen));

        let s = complete(0x02);
        assert!(s.reasons.contains(&StateReason::MediaJam));

        let s = complete(0x04);
        assert!(s.reasons.contains(&StateReason::MediaEmpty));
        assert!(s.reasons.contains(&StateReason::MediaNeeded));

        let s = complete(0x08);
        assert!(
            s.reasons
                .contains(&StateReason::Other("tspl-ribbon".into()))
        );

        let s = complete(0x40);
        assert!(s.reasons.contains(&StateReason::Other("tspl-0x40".into())));

        let s = complete(0x80);
        assert!(s.reasons.contains(&StateReason::Other("tspl-error".into())));
    }

    #[test]
    fn undocumented_and_ribbon_bits_report_a_reason_but_never_block() {
        // A direct-thermal clone can leave the ribbon bit set for good, and
        // clones disagree about 0x40 and 0x80; none of them may refuse a print.
        for byte in [0x08u8, 0x40, 0x80, 0xC8] {
            let s = complete(byte);
            assert_eq!(s.state, PrinterState::Idle, "{byte:#04x}");
            assert!(!s.reasons.is_empty(), "{byte:#04x} still reports a reason");
            // The engine holds a job on MarkerSupplyEmpty and CoverOpen, so
            // these bits must use neither.
            assert!(!s.reasons.contains(&StateReason::MarkerSupplyEmpty));
            assert!(!s.reasons.contains(&StateReason::CoverOpen));
        }
        // A documented fault next to them still stops.
        assert_eq!(complete(0x08 | 0x04).state, PrinterState::Stopped);
    }

    #[test]
    fn pause_stops_the_printer_so_a_job_is_not_marked_done() {
        let s = complete(0x10);
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::Paused));
    }

    #[test]
    fn combined_bits_union_their_reasons_and_stop() {
        // Head open + paused + printing, as the simulator reports a cover fault.
        let s = complete(0x01 | 0x10 | 0x20);
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::CoverOpen));
        assert!(s.reasons.contains(&StateReason::Paused));

        // Out of paper while printing: stopped wins over processing.
        let s = complete(0x04 | 0x20);
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::MediaEmpty));
    }

    #[test]
    fn empty_reply_needs_more_and_extra_bytes_are_tolerated() {
        assert_eq!(parse_status(b"").ok(), Some(StatusParse::NeedMore));
        let s = complete(0x00);
        assert_eq!(s.state, PrinterState::Idle);
        match parse_status(b"\x00\r\n") {
            Ok(StatusParse::Complete(s)) => assert_eq!(s.state, PrinterState::Idle),
            other => panic!("expected a complete status, got {other:?}"),
        }
    }

    #[test]
    fn probe_parses_the_simulators_reply() {
        let id = parse_probe(b"TE210\r").unwrap();
        assert_eq!(id.model.as_deref(), Some("TE210"));
        assert_eq!(id.firmware, None);
        assert_eq!(id.serial, None);
        assert_eq!(id.dpi, None);
    }

    #[test]
    fn probe_rejects_garbage() {
        assert_eq!(parse_probe(b""), None);
        assert_eq!(parse_probe(b"\r"), None);
        assert_eq!(parse_probe(b"\r\n"), None);
        assert_eq!(parse_probe(b"TE\x07\xFF\r"), None);
        assert_eq!(parse_probe("TE2\u{0300}10\r".as_bytes()), None);
    }

    #[test]
    fn probe_requires_the_cr_terminator() {
        // Bytes after the terminator are ignored.
        let id = parse_probe(b"TSC TE210\rtrailing").unwrap();
        assert_eq!(id.model.as_deref(), Some("TSC TE210"));
        // A CR-less reply is truncated (timeout mid-reply) or another device.
        assert_eq!(parse_probe(b"TE210"), None);
        assert_eq!(parse_probe(b"TSC TE210"), None);
        assert_eq!(parse_probe(b"TE210\n"), None);
    }
}
