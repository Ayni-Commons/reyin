//! `DLE EOT` real-time status byte and `GS I` printer-id reply parsers.
//!
//! Every ESC/POS real-time status byte carries fixed framing bits — bit 1 and
//! bit 4 are always 1, bit 7 is always 0 (Epson ESC/POS Command Reference,
//! "Transmission of status"): the parsers validate the pattern so a non-ESC/POS
//! reply is rejected instead of misread.

use reyin_model::Error;
use reyin_model::driver::{Identity, StatusParse};
use reyin_model::status::{PrinterState, PrinterStatus, StateReason};

/// Bit 1: fixed to 1 in every status byte.
const FIXED_1: u8 = 0x02;
/// Bit 4: fixed to 1 in every status byte.
const FIXED_4: u8 = 0x10;
/// Bit 7: fixed to 0 in every status byte.
const FIXED_7: u8 = 0x80;

/// Whether `byte` carries the ESC/POS status framing pattern.
pub(crate) fn looks_like_status_byte(byte: u8) -> bool {
    byte & FIXED_1 != 0 && byte & FIXED_4 != 0 && byte & FIXED_7 == 0
}

fn invalid_status_byte(byte: u8) -> Error {
    Error::new(
        reyin_model::error::ErrorCode::ETransportPipe,
        format!("byte {byte:#04X} is not an ESC/POS real-time status reply"),
    )
}

/// Parse the reply to `DLE EOT 1` (printer status), the query
/// [`crate::EscPosDriver::status_query`] sends: one byte, bit 3 = offline.
///
/// An empty reply is [`StatusParse::NeedMore`]; a byte that fails the fixed
/// framing-bit pattern is an error (a random byte stream or another device
/// must not read as "idle"). Extra bytes are tolerated; the first byte is the
/// status.
pub(crate) fn parse_status(reply: &[u8]) -> Result<StatusParse, Error> {
    let Some(&byte) = reply.first() else {
        return Ok(StatusParse::NeedMore);
    };
    if !looks_like_status_byte(byte) {
        return Err(invalid_status_byte(byte));
    }
    let mut status = PrinterStatus::idle();
    if byte & 0x08 != 0 {
        status.reasons.insert(StateReason::Offline);
        status.state = PrinterState::Stopped;
    }
    status.raw = Some(bytes::Bytes::copy_from_slice(reply));
    Ok(StatusParse::Complete(status))
}

/// Parse a `DLE EOT 2` reply byte (offline causes): bit 2 = cover open,
/// bit 5 = stopped by paper end (docs/standards/escpos.md).
///
/// This is the second-level query for callers that send `DLE EOT 2`
/// themselves; the single-query [`reyin_model::driver::Driver`] contract does
/// not let the driver request it (see the crate spec, "Status"). Returns
/// `None` when the byte fails the fixed framing-bit pattern.
pub fn parse_offline_causes(byte: u8) -> Option<PrinterStatus> {
    if !looks_like_status_byte(byte) {
        return None;
    }
    let mut status = PrinterStatus::idle();
    if byte & 0x04 != 0 {
        status.reasons.insert(StateReason::CoverOpen);
    }
    if byte & 0x20 != 0 {
        status.reasons.insert(StateReason::MediaEmpty);
    }
    if !status.reasons.is_empty() {
        status.state = PrinterState::Stopped;
    }
    Some(status)
}

/// Parse a `DLE EOT 4` reply byte (paper roll sensor): bits 5–6 = paper end,
/// bits 2–3 = paper near end (docs/standards/escpos.md).
///
/// This is the paper-sensor query for `driver_options.two_status_queries`
/// profiles; sending it as a second query needs a multi-query extension of
/// the [`reyin_model::driver::Driver`] contract (see the crate spec, "Status").
/// Returns `None` when the byte fails the fixed framing-bit pattern.
pub fn parse_paper_sensor(byte: u8) -> Option<PrinterStatus> {
    if !looks_like_status_byte(byte) {
        return None;
    }
    let mut status = PrinterStatus::idle();
    if byte & 0x60 != 0 {
        status.reasons.insert(StateReason::MediaEmpty);
    }
    if byte & 0x0C != 0 {
        status.reasons.insert(StateReason::MediaLow);
    }
    if status.reasons.contains(&StateReason::MediaEmpty) {
        status.state = PrinterState::Stopped;
    }
    Some(status)
}

/// Parse a `GS I 67` reply: the model name, NUL-terminated. Returns
/// `Some(Identity)` for a printable model, and for a single byte with the
/// status framing pattern — the reply shape of the `DLE EOT 1` fallback
/// probe, meaning "ESC/POS likely, model unknown" (the fallback query itself
/// is sent by the discovery layer when `GS I` goes unanswered; see the crate
/// spec, "Probe"). Anything else is `None`.
pub(crate) fn parse_probe(reply: &[u8]) -> Option<Identity> {
    if let Some(end) = reply.iter().position(|&b| b == 0) {
        let text = String::from_utf8_lossy(&reply[..end]);
        let model = text.trim();
        if model.is_empty() || !model.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
            return None;
        }
        return Some(Identity {
            model: Some(model.to_string()),
            ..Default::default()
        });
    }
    if reply.len() == 1 && looks_like_status_byte(reply[0]) {
        return Some(Identity::default());
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::error::ErrorCode;

    use super::*;

    fn complete(reply: &[u8]) -> PrinterStatus {
        match parse_status(reply) {
            Ok(StatusParse::Complete(s)) => s,
            other => panic!("expected a complete status, got {other:?}"),
        }
    }

    #[test]
    fn idle_byte_is_idle() {
        // The pattern the reference emulator replies: 0x12.
        let s = complete(&[0x12]);
        assert_eq!(s.state, PrinterState::Idle);
        assert!(s.reasons.is_empty());
        assert!(!s.page_completed);
        assert_eq!(s.raw.as_deref(), Some(&[0x12][..]));
    }

    #[test]
    fn offline_bit_stops() {
        let s = complete(&[0x1A]); // 0x12 | 0x08
        assert_eq!(s.state, PrinterState::Stopped);
        assert_eq!(s.reasons, [StateReason::Offline].into_iter().collect());
    }

    #[test]
    fn empty_reply_needs_more_and_extra_bytes_are_tolerated() {
        assert_eq!(parse_status(b"").ok(), Some(StatusParse::NeedMore));
        match parse_status(&[0x1A, 0x00, 0x00]) {
            Ok(StatusParse::Complete(s)) => assert_eq!(s.state, PrinterState::Stopped),
            other => panic!("expected a complete status, got {other:?}"),
        }
    }

    #[test]
    fn framing_bits_are_validated() {
        for bad in [0x00u8, 0x10, 0x02, 0x92, 0xFF, b'A'] {
            let error = parse_status(&[bad]).unwrap_err();
            assert_eq!(error.code, ErrorCode::ETransportPipe, "{bad:#04X}");
        }
    }

    #[test]
    fn offline_causes_map_cover_and_paper_end() {
        let s = parse_offline_causes(0x12).unwrap();
        assert_eq!(s.state, PrinterState::Idle);
        assert!(s.reasons.is_empty());

        let s = parse_offline_causes(0x16).unwrap(); // cover open
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::CoverOpen));

        let s = parse_offline_causes(0x32).unwrap(); // stopped by paper end
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::MediaEmpty));

        assert_eq!(parse_offline_causes(0x00), None);
        assert_eq!(parse_offline_causes(0x92), None);
    }

    #[test]
    fn paper_sensor_maps_end_and_near_end() {
        let s = parse_paper_sensor(0x12).unwrap();
        assert_eq!(s.state, PrinterState::Idle);
        assert!(s.reasons.is_empty());

        // The simulator's paper-out reply: 0x12 | 0x60.
        let s = parse_paper_sensor(0x72).unwrap();
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::MediaEmpty));
        assert!(!s.reasons.contains(&StateReason::MediaLow));

        // Near end (bits 2–3) is a warning, not a stop.
        let s = parse_paper_sensor(0x16).unwrap();
        assert_eq!(s.state, PrinterState::Idle);
        assert!(s.reasons.contains(&StateReason::MediaLow));

        assert_eq!(parse_paper_sensor(0x00), None);
        assert_eq!(parse_paper_sensor(0xFF), None);
    }

    #[test]
    fn probe_parses_model_names() {
        let id = parse_probe(b"TM-T88VI\0").unwrap();
        assert_eq!(id.model.as_deref(), Some("TM-T88VI"));
        assert_eq!(id.firmware, None);
        assert_eq!(id.serial, None);
        assert_eq!(id.dpi, None);
        // Bytes after the terminator are ignored.
        let id = parse_probe(b"Phomemo M110\0trailing").unwrap();
        assert_eq!(id.model.as_deref(), Some("Phomemo M110"));
    }

    #[test]
    fn probe_accepts_the_dle_eot_fallback_reply() {
        let id = parse_probe(&[0x12]).unwrap();
        assert_eq!(id, Identity::default());
    }

    #[test]
    fn probe_rejects_garbage() {
        assert_eq!(parse_probe(b""), None);
        assert_eq!(parse_probe(b"\0"), None);
        assert_eq!(parse_probe(b"  \0"), None);
        assert_eq!(parse_probe(b"TE\x07\xFF\0"), None);
        assert_eq!(parse_probe(b"model without terminator"), None);
        assert_eq!(parse_probe(&[0x00, 0x12]), None);
        assert_eq!(parse_probe(&[0x92]), None);
        assert_eq!(parse_probe(b"AB"), None);
    }
}
