//! `ESC i S` 32-byte status reply and probe parsers.

use reyin_model::driver::{Identity, StatusParse};
use reyin_model::status::{LoadedMedia, PrinterState, PrinterStatus, StateReason};
use reyin_model::units::{Dpi, Um};
use reyin_model::{Error, ErrorCode};

use crate::media::{MEDIA_TYPE_CONTINUOUS, MEDIA_TYPE_DIE_CUT};

/// Length of a Brother status reply.
const REPLY_LEN: usize = 32;
/// Header bytes every reply starts with: print head mark, size, Brother code.
const HEADER: [u8; 3] = [0x80, 0x20, 0x42];

/// Status type (byte 18): a page finished printing.
const STATUS_PRINTING_COMPLETED: u8 = 0x01;
/// Status type (byte 18): an error occurred.
const STATUS_ERROR: u8 = 0x02;

// Error information bits (bytes 8 and 9). Positions per the crate spec,
// marked **Verify** against the raster reference per model family.
const ERR1_NO_MEDIA: u8 = 0x01;
const ERR1_END_OF_MEDIA: u8 = 0x02;
const ERR1_CUTTER_JAM: u8 = 0x04;
const ERR1_PRINTER_IN_USE: u8 = 0x10;
const ERR1_FAN_OR_OTHER: u8 = 0x80;
const ERR2_WRONG_MEDIA: u8 = 0x01;
const ERR2_COVER_OPEN: u8 = 0x10;
const ERR2_FEED_ERROR: u8 = 0x40;

/// Model names by (series code, model code) status bytes 3–4.
///
/// The full table lives in the profile set (`reyin-profiles`); the driver
/// carries only the entries its parsing depends on. **Verify** entries
/// against the Brother raster reference before adding them.
const MODEL_CODES: &[(u8, u8, &str)] = &[];

/// Look up a model name for (series, model) status codes.
pub(crate) fn model_name(series: u8, model: u8) -> Option<&'static str> {
    MODEL_CODES
        .iter()
        .find(|&&(s, m, _)| s == series && m == model)
        .map(|&(_, _, name)| name)
}

/// Parse a 32-byte `ESC i S` reply (see `docs/standards/brother-raster.md`).
///
/// Short replies are `NeedMore`; replies with a wrong header are an error.
/// The printer also sends unsolicited replies while printing: byte 18
/// `0x01` ("printing completed") marks a finished page.
pub(crate) fn parse_status(reply: &[u8]) -> Result<StatusParse, Error> {
    if reply.len() < REPLY_LEN {
        return Ok(StatusParse::NeedMore);
    }
    let reply = &reply[..REPLY_LEN];
    if reply[..3] != HEADER {
        return Err(Error::new(
            ErrorCode::ETransportPipe,
            format!(
                "not a Brother status reply (starts {:02x} {:02x} {:02x})",
                reply[0], reply[1], reply[2]
            ),
        ));
    }
    let error1 = reply[8];
    let error2 = reply[9];
    let media_width_mm = reply[10];
    let media_type = reply[11];
    let media_length_mm = reply[17];
    let status_type = reply[18];
    let phase = reply[19];

    let mut status = PrinterStatus::idle();
    status.page_completed = status_type == STATUS_PRINTING_COMPLETED;
    status.media = loaded_media(media_width_mm, media_type, media_length_mm);

    let mut fatal = false;
    if error1 & ERR1_NO_MEDIA != 0 {
        status.reasons.insert(StateReason::MediaEmpty);
        status.reasons.insert(StateReason::MediaNeeded);
        fatal = true;
    }
    if error1 & ERR1_END_OF_MEDIA != 0 {
        status.reasons.insert(StateReason::MediaEmpty);
        fatal = true;
    }
    if error1 & ERR1_CUTTER_JAM != 0 {
        status.reasons.insert(StateReason::CutterError);
        fatal = true;
    }
    if error1 & ERR1_PRINTER_IN_USE != 0 {
        status
            .reasons
            .insert(StateReason::Other("printer-in-use".into()));
    }
    if error1 & ERR1_FAN_OR_OTHER != 0 {
        status
            .reasons
            .insert(StateReason::Other("fan-error".into()));
    }
    if error2 & ERR2_WRONG_MEDIA != 0 {
        status
            .reasons
            .insert(StateReason::Other("media-mismatch".into()));
        fatal = true;
    }
    if error2 & ERR2_COVER_OPEN != 0 {
        status.reasons.insert(StateReason::CoverOpen);
        fatal = true;
    }
    if error2 & ERR2_FEED_ERROR != 0 {
        status.reasons.insert(StateReason::MediaJam);
        fatal = true;
    }

    status.state = if fatal || status_type == STATUS_ERROR {
        PrinterState::Stopped
    } else if phase == 0x01 && status_type != STATUS_PRINTING_COMPLETED {
        PrinterState::Processing
    } else {
        PrinterState::Idle
    };
    status.raw = Some(bytes::Bytes::copy_from_slice(reply));
    Ok(StatusParse::Complete(status))
}

/// Media the printer reports as loaded, if the reply carries it.
fn loaded_media(width_mm: u8, media_type: u8, length_mm: u8) -> Option<LoadedMedia> {
    let width = (width_mm > 0).then(|| Um::from_mm(i32::from(width_mm)));
    match media_type {
        MEDIA_TYPE_CONTINUOUS => Some(LoadedMedia {
            width,
            length: None,
            kind: Some(reyin_model::media::MediaKind::Continuous),
            tracking: Some(reyin_model::options::MediaTracking::Continuous),
            vendor_code: None,
        }),
        MEDIA_TYPE_DIE_CUT => Some(LoadedMedia {
            width,
            length: (length_mm > 0).then(|| Um::from_mm(i32::from(length_mm))),
            kind: Some(reyin_model::media::MediaKind::DieCut),
            tracking: Some(reyin_model::options::MediaTracking::Gap),
            vendor_code: None,
        }),
        // Unknown media type code: report the width only.
        _ => Some(LoadedMedia {
            width,
            length: None,
            kind: None,
            tracking: None,
            vendor_code: None,
        }),
    }
}

/// Parse a probe reply: same 32-byte reply as status, read-only.
///
/// Returns `None` for short or non-Brother replies.
pub(crate) fn parse_probe(reply: &[u8]) -> Option<Identity> {
    if reply.len() < REPLY_LEN || reply[..3] != HEADER {
        return None;
    }
    let model = model_name(reply[3], reply[4]).map(str::to_string);
    Some(Identity {
        model,
        firmware: None,
        serial: None,
        // Every QL model is a 300 dpi head; wide/high-res variants are
        // described by the device profile.
        dpi: Some(Dpi::square(300)),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use reyin_model::media::MediaKind;
    use reyin_model::options::MediaTracking;

    /// A status fixture with every adjustable byte exposed.
    struct Fixture {
        reply: [u8; 32],
    }

    impl Fixture {
        fn idle() -> Self {
            let mut reply = [0u8; 32];
            reply[..3].copy_from_slice(&HEADER);
            reply[3] = 0x30;
            reply[4] = 0x30;
            reply[10] = 62;
            reply[11] = MEDIA_TYPE_CONTINUOUS;
            Self { reply }
        }

        fn parse(&self) -> PrinterStatus {
            match parse_status(&self.reply).unwrap() {
                StatusParse::Complete(status) => status,
                StatusParse::NeedMore => panic!("expected a complete status"),
            }
        }
    }

    #[test]
    fn idle_continuous_media() {
        let status = Fixture::idle().parse();
        assert_eq!(status.state, PrinterState::Idle);
        assert!(status.reasons.is_empty());
        assert!(!status.page_completed);
        let media = status.media.expect("media reported");
        assert_eq!(media.width, Some(Um::from_mm(62)));
        assert_eq!(media.length, None);
        assert_eq!(media.kind, Some(MediaKind::Continuous));
        assert_eq!(media.tracking, Some(MediaTracking::Continuous));
        assert_eq!(status.raw.as_deref(), Some(&Fixture::idle().reply[..]));
    }

    #[test]
    fn die_cut_media_reports_length() {
        let mut fixture = Fixture::idle();
        fixture.reply[10] = 29;
        fixture.reply[11] = MEDIA_TYPE_DIE_CUT;
        fixture.reply[17] = 90;
        let status = fixture.parse();
        let media = status.media.expect("media reported");
        assert_eq!(media.width, Some(Um::from_mm(29)));
        assert_eq!(media.length, Some(Um::from_mm(90)));
        assert_eq!(media.kind, Some(MediaKind::DieCut));
        assert_eq!(media.tracking, Some(MediaTracking::Gap));
    }

    #[test]
    fn printing_phase_is_processing() {
        let mut fixture = Fixture::idle();
        fixture.reply[18] = 0x06; // phase change
        fixture.reply[19] = 0x01; // printing
        let status = fixture.parse();
        assert_eq!(status.state, PrinterState::Processing);
        assert!(!status.page_completed);
    }

    #[test]
    fn printing_completed_sets_page_completed() {
        let mut fixture = Fixture::idle();
        fixture.reply[18] = STATUS_PRINTING_COMPLETED;
        let status = fixture.parse();
        assert!(status.page_completed);
        assert_eq!(status.state, PrinterState::Idle);
    }

    #[test]
    fn no_media_bits() {
        let mut fixture = Fixture::idle();
        fixture.reply[8] = ERR1_NO_MEDIA;
        let status = fixture.parse();
        assert_eq!(status.state, PrinterState::Stopped);
        assert!(status.reasons.contains(&StateReason::MediaEmpty));
        assert!(status.reasons.contains(&StateReason::MediaNeeded));
    }

    #[test]
    fn end_of_media_bit() {
        let mut fixture = Fixture::idle();
        fixture.reply[8] = ERR1_END_OF_MEDIA;
        let status = fixture.parse();
        assert_eq!(status.state, PrinterState::Stopped);
        assert!(status.reasons.contains(&StateReason::MediaEmpty));
        assert_eq!(status.reasons.len(), 1);
    }

    #[test]
    fn cover_open_bit() {
        let mut fixture = Fixture::idle();
        fixture.reply[9] = ERR2_COVER_OPEN;
        let status = fixture.parse();
        assert_eq!(status.state, PrinterState::Stopped);
        assert!(status.reasons.contains(&StateReason::CoverOpen));
    }

    #[test]
    fn wrong_media_bit() {
        let mut fixture = Fixture::idle();
        fixture.reply[9] = ERR2_WRONG_MEDIA;
        let status = fixture.parse();
        assert_eq!(status.state, PrinterState::Stopped);
        assert!(
            status
                .reasons
                .contains(&StateReason::Other("media-mismatch".into()))
        );
    }

    #[test]
    fn combined_error_bits_accumulate_reasons() {
        let mut fixture = Fixture::idle();
        fixture.reply[8] = ERR1_CUTTER_JAM | ERR1_FAN_OR_OTHER | ERR1_PRINTER_IN_USE;
        fixture.reply[9] = ERR2_FEED_ERROR;
        let status = fixture.parse();
        assert_eq!(status.state, PrinterState::Stopped);
        assert!(status.reasons.contains(&StateReason::CutterError));
        assert!(status.reasons.contains(&StateReason::MediaJam));
        assert!(
            status
                .reasons
                .contains(&StateReason::Other("fan-error".into()))
        );
        assert!(
            status
                .reasons
                .contains(&StateReason::Other("printer-in-use".into()))
        );
    }

    #[test]
    fn error_status_type_stops_even_without_known_bits() {
        let mut fixture = Fixture::idle();
        fixture.reply[18] = STATUS_ERROR;
        fixture.reply[8] = 0x08; // an unmapped bit
        let status = fixture.parse();
        assert_eq!(status.state, PrinterState::Stopped);
    }

    #[test]
    fn short_and_foreign_replies() {
        assert_eq!(parse_status(&[]).ok(), Some(StatusParse::NeedMore));
        assert_eq!(
            parse_status(&[0x80, 0x20]).ok(),
            Some(StatusParse::NeedMore)
        );
        // 32 bytes of garbage: an error, not a status.
        assert!(parse_status(&[0u8; 32]).is_err());
        // Extra bytes beyond 32 are ignored (framing gives exactly 32).
        let mut long = Fixture::idle().reply.to_vec();
        long.extend_from_slice(&[1, 2, 3]);
        assert!(matches!(
            parse_status(&long).ok(),
            Some(StatusParse::Complete(_))
        ));
    }

    #[test]
    fn probe_parses_the_same_reply() {
        let fixture = Fixture::idle();
        let identity = parse_probe(&fixture.reply).expect("identity");
        assert_eq!(identity.dpi, Some(Dpi::square(300)));
        assert!(parse_probe(&fixture.reply[..31]).is_none());
        assert!(parse_probe(&[0x55; 32]).is_none());
    }
}
