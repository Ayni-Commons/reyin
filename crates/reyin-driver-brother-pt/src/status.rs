//! `ESC i S` 32-byte status reply and probe parsers.

use reyin_model::driver::{Identity, StatusParse};
use reyin_model::status::{LoadedMedia, PrinterState, PrinterStatus, StateReason};
use reyin_model::units::{Dpi, Um};
use reyin_model::{Error, ErrorCode};

use crate::media::{MEDIA_TYPE_LAMINATED, MEDIA_TYPE_NON_LAMINATED};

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
    let _ = length_mm;
    let width = (width_mm > 0).then(|| Um::from_mm(i32::from(width_mm)));
    match media_type {
        MEDIA_TYPE_LAMINATED | MEDIA_TYPE_NON_LAMINATED => Some(LoadedMedia {
            width,
            length: None,
            kind: Some(reyin_model::media::MediaKind::Continuous),
            tracking: Some(reyin_model::options::MediaTracking::Continuous),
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
        dpi: Some(Dpi::square(180)),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use reyin_model::driver::StatusParse;
    use reyin_model::media::MediaKind;
    use reyin_model::status::PrinterState;
    use reyin_model::units::Um;

    fn reply() -> [u8; REPLY_LEN] {
        let mut reply = [0u8; REPLY_LEN];
        reply[..3].copy_from_slice(&HEADER);
        reply[10] = 12;
        reply[11] = MEDIA_TYPE_LAMINATED;
        reply
    }

    fn complete(reply: &[u8]) -> PrinterStatus {
        match parse_status(reply).expect("status") {
            StatusParse::Complete(status) => status,
            StatusParse::NeedMore => panic!("expected a complete status"),
        }
    }

    #[test]
    fn short_replies_need_more_bytes() {
        assert_eq!(
            parse_status(&[]).unwrap(),
            StatusParse::NeedMore,
            "empty reply"
        );
        assert_eq!(
            parse_status(&reply()[..REPLY_LEN - 1]).unwrap(),
            StatusParse::NeedMore,
            "one byte short"
        );
    }

    #[test]
    fn a_wrong_header_is_a_transport_error() {
        let mut wrong = reply();
        wrong[0] = 0x81;
        let error = parse_status(&wrong).unwrap_err();
        assert_eq!(error.code, ErrorCode::ETransportPipe);
        assert!(error.message.contains("not a Brother status reply"));
    }

    #[test]
    fn extra_bytes_after_the_reply_are_ignored() {
        let mut long = reply().to_vec();
        long.extend_from_slice(&[0xAA; 8]);
        let status = complete(&long);
        assert_eq!(status.state, PrinterState::Idle);
        assert_eq!(
            status.raw.as_deref().map(|raw| raw.len()),
            Some(REPLY_LEN),
            "raw keeps only the 32-byte reply"
        );
    }

    #[test]
    fn an_idle_reply_has_no_reasons_and_keeps_the_width() {
        let status = complete(&reply());
        assert_eq!(status.state, PrinterState::Idle);
        assert!(status.reasons.is_empty());
        assert!(!status.page_completed);
        let media = status.media.expect("media");
        assert_eq!(media.width, Some(Um::from_mm(12)));
        assert_eq!(media.kind, Some(MediaKind::Continuous));
        assert_eq!(
            media.tracking,
            Some(reyin_model::options::MediaTracking::Continuous)
        );
    }

    #[test]
    fn a_completed_page_is_a_page_reply_but_stays_idle() {
        let mut reply = reply();
        reply[18] = STATUS_PRINTING_COMPLETED;
        let status = complete(&reply);
        assert!(status.page_completed);
        assert_eq!(status.state, PrinterState::Idle);
        assert!(status.reasons.is_empty());
    }

    #[test]
    fn phase_one_without_a_page_reply_is_processing() {
        let mut reply = reply();
        reply[19] = 0x01;
        let status = complete(&reply);
        assert_eq!(status.state, PrinterState::Processing);
        assert!(!status.page_completed);
    }

    #[test]
    fn an_error_status_type_stops_the_printer() {
        let mut reply = reply();
        reply[18] = STATUS_ERROR;
        let status = complete(&reply);
        assert_eq!(status.state, PrinterState::Stopped);
    }

    #[test]
    fn every_error_information_bit_maps_to_its_reason() {
        // (byte 8 bit, expected fatal) and (byte 9 bit, expected fatal).
        let error1_reasons = [
            (ERR1_NO_MEDIA, Some(StateReason::MediaEmpty), true),
            (ERR1_END_OF_MEDIA, Some(StateReason::MediaEmpty), true),
            (ERR1_CUTTER_JAM, Some(StateReason::CutterError), true),
            (
                ERR1_PRINTER_IN_USE,
                Some(StateReason::Other("printer-in-use".into())),
                false,
            ),
            (
                ERR1_FAN_OR_OTHER,
                Some(StateReason::Other("fan-error".into())),
                false,
            ),
        ];
        for (bit, reason, fatal) in error1_reasons {
            let mut reply = reply();
            reply[8] = bit;
            let status = complete(&reply);
            assert!(
                status.reasons.contains(reason.as_ref().unwrap()),
                "byte 8 bit {bit:#04x} maps to {reason:?}"
            );
            assert_eq!(
                status.state == PrinterState::Stopped,
                fatal,
                "byte 8 bit {bit:#04x} fatal={fatal}"
            );
        }

        let error2_reasons = [
            (
                ERR2_WRONG_MEDIA,
                StateReason::Other("media-mismatch".into()),
                true,
            ),
            (ERR2_COVER_OPEN, StateReason::CoverOpen, true),
            (ERR2_FEED_ERROR, StateReason::MediaJam, true),
        ];
        for (bit, reason, fatal) in error2_reasons {
            let mut reply = reply();
            reply[9] = bit;
            let status = complete(&reply);
            assert!(
                status.reasons.contains(&reason),
                "byte 9 bit {bit:#04x} maps to {reason:?}"
            );
            assert_eq!(
                status.state == PrinterState::Stopped,
                fatal,
                "byte 9 bit {bit:#04x} fatal={fatal}"
            );
        }
    }

    #[test]
    fn out_of_media_is_both_empty_and_needed() {
        let mut reply = reply();
        reply[8] = ERR1_NO_MEDIA;
        let status = complete(&reply);
        assert!(status.reasons.contains(&StateReason::MediaEmpty));
        assert!(status.reasons.contains(&StateReason::MediaNeeded));
        assert_eq!(status.state, PrinterState::Stopped);
    }

    #[test]
    fn unknown_media_type_reports_the_width_only() {
        let mut reply = reply();
        reply[11] = 0x7F;
        let media = complete(&reply).media.expect("media");
        assert_eq!(media.width, Some(Um::from_mm(12)));
        assert_eq!(media.kind, None);
        assert_eq!(media.tracking, None);
        assert_eq!(media.vendor_code, None);
    }

    #[test]
    fn a_zero_width_reports_no_width() {
        let mut reply = reply();
        reply[10] = 0;
        let media = complete(&reply).media.expect("media");
        assert_eq!(media.width, None);
        assert_eq!(media.kind, Some(MediaKind::Continuous));
    }

    #[test]
    fn non_laminated_tape_is_continuous_media_too() {
        let mut reply = reply();
        reply[11] = MEDIA_TYPE_NON_LAMINATED;
        let media = complete(&reply).media.expect("media");
        assert_eq!(media.kind, Some(MediaKind::Continuous));
    }

    #[test]
    fn probe_replies_identify_the_head_or_stay_unknown() {
        let mut reply = reply();
        reply[3] = 0x30;
        reply[4] = 0x70;
        let identity = parse_probe(&reply).expect("identity");
        assert_eq!(identity.model, None, "MODEL_CODES is intentionally empty");
        assert_eq!(identity.firmware, None);
        assert_eq!(identity.serial, None);
        assert_eq!(identity.dpi, Some(Dpi::square(180)));

        assert!(parse_probe(&reply[..REPLY_LEN - 1]).is_none(), "short");
        let mut wrong = reply;
        wrong[2] = 0x00;
        assert!(parse_probe(&wrong).is_none(), "wrong header");
    }

    #[test]
    fn model_name_lookup_is_empty_until_the_table_is_verified() {
        assert_eq!(model_name(0x30, 0x70), None);
    }
}
