//! Packet framing, command codes and reply parsers for the Niimbot protocol
//! (docs/standards/niimbot.md and the community-documented protocol it references).
//!
//! All parsers here are defensive: replies come from a printer (or a faulty
//! link) and every length is checked before it is used.

use reyin_model::driver::{Identity, ReplyFraming};
use reyin_model::status::{LoadedMedia, PrinterState, PrinterStatus, StateReason};
use reyin_model::units::Um;
use reyin_model::{Error, ErrorCode};

/// First two bytes of every packet.
pub const HEAD: [u8; 2] = [0x55, 0x55];
/// Last two bytes of every packet.
pub const TAIL: [u8; 2] = [0xAA, 0xAA];

/// `GET_INFO`: payload is one info key; the reply code is `0x40 + key`.
pub const GET_INFO: u8 = 0x40;
/// `GET_RFID`: read the loaded label's RFID tag.
pub const GET_RFID: u8 = 0x1A;
/// `HEARTBEAT`: lid / paper / battery state.
pub const HEARTBEAT: u8 = 0xDC;
/// `SET_LABEL_TYPE`.
pub const SET_LABEL_TYPE: u8 = 0x23;
/// `SET_LABEL_DENSITY`.
pub const SET_LABEL_DENSITY: u8 = 0x21;
/// `START_PRINT`.
pub const START_PRINT: u8 = 0x01;
/// `END_PRINT`.
pub const END_PRINT: u8 = 0xF3;
/// `START_PAGE_PRINT`.
pub const START_PAGE_PRINT: u8 = 0x03;
/// `END_PAGE_PRINT`.
pub const END_PAGE_PRINT: u8 = 0xE3;
/// `SET_DIMENSION`.
pub const SET_DIMENSION: u8 = 0x13;
/// `SET_QUANTITY`.
pub const SET_QUANTITY: u8 = 0x15;
/// `GET_PRINT_STATUS`: printed-page counter and progress.
pub const GET_PRINT_STATUS: u8 = 0xA3;
/// `IMAGE_DATA`: one (or more) bitmap row(s).
pub const IMAGE_DATA: u8 = 0x85;
/// `IMAGE_EMPTY_ROWS`: a run of blank rows.
pub const IMAGE_EMPTY_ROWS: u8 = 0x84;
/// `IMAGE_REPEAT_ROW`: repeat the previous row.
pub const IMAGE_REPEAT_ROW: u8 = 0x83;

/// Info keys for [`GET_INFO`].
pub mod info_key {
    /// Software version (2 bytes; reply `0x49`).
    pub const SOFTWARE_VERSION: u8 = 0x09;
    /// Serial number (reply `0x4B`).
    pub const SERIAL_NUMBER: u8 = 0x0B;
    /// Hardware version (2 bytes; reply `0x4C`).
    pub const HARDWARE_VERSION: u8 = 0x0C;
    /// Printer model id (reply `0x48`).
    pub const PRINTER_MODEL_ID: u8 = 0x08;
}

/// How `reyin-core` knows a Niimbot reply is complete: a 1-byte length at
/// offset 3 counting the payload, plus 7 framing bytes (head, command,
/// length, checksum, tail).
pub const fn reply_framing() -> ReplyFraming {
    ReplyFraming::LengthPrefixed {
        offset: 3,
        width: 1,
        big_endian: true,
        extra: 7,
    }
}

/// A parsed packet: command byte plus payload.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    /// Command code.
    pub command: u8,
    /// Payload bytes.
    pub payload: &'a [u8],
}

/// Total on-the-wire length of a packet holding `payload_len` payload bytes.
pub const fn frame_len(payload_len: usize) -> usize {
    payload_len + 7
}

/// Largest payload the 1-byte length field can represent.
pub const MAX_PAYLOAD: usize = u8::MAX as usize;

/// Build a packet: head, command, 1-byte length, payload, XOR checksum, tail.
///
/// Errors with [`ErrorCode::EInvalidDocument`] if the payload exceeds
/// [`MAX_PAYLOAD`] bytes: the length field cannot represent it, and a
/// truncated length byte must never reach the wire.
pub fn frame(command: u8, payload: &[u8]) -> Result<Vec<u8>, Error> {
    if payload.len() > MAX_PAYLOAD {
        return Err(Error::new(
            ErrorCode::EInvalidDocument,
            format!(
                "Niimbot payload of {} bytes exceeds the {MAX_PAYLOAD}-byte frame limit",
                payload.len()
            ),
        ));
    }
    let length = payload.len() as u8;
    let checksum = command ^ length ^ payload.iter().fold(0, |sum, byte| sum ^ byte);
    let mut frame = Vec::with_capacity(frame_len(payload.len()));
    frame.extend_from_slice(&HEAD);
    frame.push(command);
    frame.push(length);
    frame.extend_from_slice(payload);
    frame.push(checksum);
    frame.extend_from_slice(&TAIL);
    Ok(frame)
}

/// Whether `reply`'s command code is an acceptable reply to a request with
/// code `request`. Firmware replies with generation-specific response codes;
/// the Reyin simulator echoes the request code. Both are accepted.
pub fn is_accepted_reply(request: u8, reply: u8) -> bool {
    let documented: u8 = match request {
        START_PRINT => 0x02,
        START_PAGE_PRINT => 0x04,
        SET_DIMENSION => 0x14,
        SET_QUANTITY => 0x16,
        SET_LABEL_DENSITY => 0x31,
        SET_LABEL_TYPE => 0x33,
        END_PAGE_PRINT => 0xE4,
        END_PRINT => 0xF4,
        GET_PRINT_STATUS => 0xB3,
        GET_RFID => 0x1B,
        HEARTBEAT => {
            return matches!(reply, HEARTBEAT | 0xDD | 0xD9 | 0xDE | 0xDF);
        }
        _ => request,
    };
    reply == request || reply == documented
}

/// Parse one complete packet. `buf` must contain exactly one packet;
/// anything else is an error (never a panic).
pub fn parse_frame(buf: &[u8]) -> Result<Frame<'_>, Error> {
    let bad = |what: &str| {
        Error::new(
            ErrorCode::ETransportPipe,
            format!("invalid Niimbot packet: {what}"),
        )
    };
    if buf.len() < 7 {
        return Err(bad("shorter than the 7-byte header"));
    }
    if buf[0..2] != HEAD {
        return Err(bad("bad head bytes"));
    }
    let command = buf[2];
    let length = usize::from(buf[3]);
    if buf.len() != frame_len(length) {
        return Err(bad("length field does not match the buffer"));
    }
    let payload = &buf[4..4 + length];
    let checksum = buf[4 + length];
    let expected = command ^ buf[3] ^ payload.iter().fold(0, |sum, byte| sum ^ byte);
    if checksum != expected {
        return Err(bad("checksum mismatch"));
    }
    if buf[5 + length] != TAIL[0] || buf[6 + length] != TAIL[1] {
        return Err(bad("bad tail bytes"));
    }
    Ok(Frame { command, payload })
}

/// Validate a step reply and return its payload. `None` (a read timeout) is
/// propagated as an empty payload so callers can degrade gracefully.
pub fn validate_reply(request: u8, reply: Option<&[u8]>) -> Result<Vec<u8>, Error> {
    let Some(reply) = reply else {
        return Ok(Vec::new());
    };
    let frame = parse_frame(reply)?;
    if !is_accepted_reply(request, frame.command) {
        return Err(Error::new(
            ErrorCode::ETransportPipe,
            format!(
                "unexpected Niimbot reply {:#04X} to request {:#04X}",
                frame.command, request
            ),
        ));
    }
    Ok(frame.payload.to_vec())
}

/// Decoded fields of a `HEARTBEAT` reply. Every field is optional: payload
/// layouts differ per printer generation and the simulator replies with an
/// empty payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Heartbeat {
    /// Lid open.
    pub lid_open: Option<bool>,
    /// Out of paper / paper not inserted.
    pub paper_out: Option<bool>,
    /// Charge level byte as reported (units vary by model).
    pub charge: Option<u8>,
    /// Label RFID read ok.
    pub rfid_ok: Option<bool>,
}

impl Heartbeat {
    /// Convert to a [`PrinterStatus`] snapshot.
    pub fn to_status(&self, raw: &[u8]) -> PrinterStatus {
        let mut status = PrinterStatus::idle();
        let mut stopped = false;
        if self.lid_open == Some(true) {
            status.reasons.insert(StateReason::CoverOpen);
            stopped = true;
        }
        if self.paper_out == Some(true) {
            status.reasons.insert(StateReason::MediaEmpty);
            status.reasons.insert(StateReason::MediaNeeded);
            stopped = true;
        }
        if self.rfid_ok == Some(false) {
            status.reasons.insert(StateReason::MediaNotAuthorized);
            stopped = true;
        }
        if stopped {
            status.state = PrinterState::Stopped;
        }
        status.raw = Some(bytes::Bytes::copy_from_slice(raw));
        status
    }
}

/// Parse a `HEARTBEAT` reply payload for response commands `0xDD`
/// (Advanced1), `0xD9` (Advanced2) and the `0xDC` echo used by the simulator.
///
/// Layouts per the community protocol documentation
/// (<https://printers.niim.blue/interfacing/proto/>), including the
/// 20-byte Advanced1 variant documented there; field positions are
/// generation-dependent and unverified on lab hardware (see
/// `docs/standards/niimbot.md`).
pub fn parse_heartbeat(command: u8, payload: &[u8]) -> Heartbeat {
    let mut heartbeat = Heartbeat::default();
    match command {
        // Advanced1: the last one to four bytes carry the state; which ones
        // depends on the payload length (D110 = 10, B1 = 13 or 19).
        0xDD => match payload.len() {
            10 => {
                heartbeat.lid_open = Some(payload[8] != 0);
                heartbeat.charge = Some(payload[9]);
            }
            13 | 19 => {
                let end = payload.len();
                heartbeat.lid_open = Some(payload[end - 4] != 0);
                heartbeat.charge = Some(payload[end - 3]);
                heartbeat.paper_out = Some(payload[end - 2] != 0);
                heartbeat.rfid_ok = Some(payload[end - 1] == 1);
            }
            20 => {
                let end = payload.len();
                heartbeat.paper_out = Some(payload[end - 2] != 0);
                heartbeat.rfid_ok = Some(payload[end - 1] == 1);
            }
            _ => {}
        },
        // Advanced2 (protocol version ≥ 3): fixed leading layout.
        0xD9 if payload.len() >= 9 => {
            heartbeat.charge = Some(payload[0]);
            heartbeat.lid_open = Some(payload[1] != 0);
            heartbeat.paper_out = Some(payload[2] != 0);
            heartbeat.rfid_ok = Some(payload[3] == 0);
        }
        // The simulator (and plain echoes) answer with an empty payload: no
        // fields can be derived, all stay `None`.
        _ => {}
    }
    heartbeat
}

/// Decoded fields of a `GET_PRINT_STATUS` reply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrintStatus {
    /// Total pages the printer has completed.
    pub pages_completed: u16,
    /// Error code, present on 10-byte payloads.
    pub error: Option<u8>,
}

/// Parse a `GET_PRINT_STATUS` reply payload (response `0xB3`, or the `0xA3`
/// echo used by the simulator): page counter first, optional 1-byte error
/// code last (the documented layout reserves the final byte of the 10-byte
/// payload for it).
pub fn parse_print_status(payload: &[u8]) -> PrintStatus {
    let mut status = PrintStatus::default();
    if payload.len() >= 2 {
        status.pages_completed = u16::from_be_bytes([payload[0], payload[1]]);
    }
    if payload.len() >= 10 {
        status.error = Some(payload[9]);
    }
    status
}

/// Map a Niimbot printer error code to a [`StateReason`].
pub fn error_reason(code: u8) -> StateReason {
    match code {
        0x01 => StateReason::CoverOpen,
        0x02 | 0x08 => StateReason::MediaEmpty,
        0x07 => StateReason::HeadTooHot,
        0x0D => StateReason::MarkerSupplyEmpty,
        0x10 => StateReason::MediaNotAuthorized,
        other => StateReason::Other(format!("niimbot-error-{other:#04X}")),
    }
}

/// A `GET_RFID` reply: what the loaded label's tag says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RfidInfo {
    /// Tag barcode (the label's product code).
    pub barcode: Option<String>,
    /// Tag serial number.
    pub serial: Option<String>,
    /// Total capacity in labels.
    pub total: Option<u16>,
    /// Labels already used.
    pub used: Option<u16>,
}

/// Parse a `GET_RFID` reply payload (response `0x1B`). A 1-byte payload means
/// no tag is present. Layout: 8-byte UUID, length-prefixed barcode,
/// length-prefixed serial, total (u16), used (u16), consumable type. Parsing
/// stops at the first truncated field: the cursor only advances past a
/// length-prefixed string when the whole string is present, so a truncated
/// tag yields `None` fields instead of misaligned ones.
pub fn parse_rfid_info(payload: &[u8]) -> Option<RfidInfo> {
    if payload.len() <= 1 {
        return None;
    }
    let mut info = RfidInfo::default();
    let mut at = 8usize; // tag UUID
    let text = |at: &mut usize| -> Option<String> {
        let len = usize::from(*payload.get(*at)?);
        let start = *at + 1;
        let bytes = payload.get(start..start + len)?;
        *at = start + len;
        Some(String::from_utf8_lossy(bytes).into_owned())
    };
    info.barcode = text(&mut at);
    if info.barcode.is_none() {
        return Some(info);
    }
    info.serial = text(&mut at);
    if info.serial.is_none() {
        return Some(info);
    }
    let number = |at: usize| {
        payload
            .get(at..at + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
    };
    info.total = number(at);
    info.used = number(at + 2);
    Some(info)
}

/// The media description from a `GET_RFID` reply, for
/// [`PrinterStatus::media`]. Only the vendor code is known from the tag.
pub fn media_from_rfid(info: &RfidInfo) -> Option<LoadedMedia> {
    info.barcode.as_ref().map(|barcode| LoadedMedia {
        vendor_code: Some(barcode.clone()),
        ..Default::default()
    })
}

/// Media dimensions from a `GetPaperInfo` reply (response `0x69`, protocol
/// version ≥ 4): physical width and length in micrometres.
pub fn parse_paper_info(payload: &[u8]) -> Option<LoadedMedia> {
    // Skip gap/total pixel heights and the paper type byte.
    let width_mm10 = payload
        .get(11..13)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))?;
    let length_mm10 = payload
        .get(7..9)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))?;
    Some(LoadedMedia {
        width: Some(Um(i32::from(width_mm10) * 100)),
        length: Some(Um(i32::from(length_mm10) * 100)),
        ..Default::default()
    })
}

/// Parse a `GET_INFO` reply (response `0x41..=0x4F`) into identity fields.
/// The software-version and serial-number keys are decoded; other keys —
/// including the hardware version, which has no [`Identity`] field — carry
/// no identity and return `None`.
pub fn parse_info_reply(frame: &Frame<'_>) -> Option<Identity> {
    let key = frame.command.wrapping_sub(0x40);
    let mut identity = Identity::default();
    match (key, frame.payload) {
        (info_key::SOFTWARE_VERSION, [major, minor]) => {
            identity.firmware = Some(format!("{major}.{minor}"));
        }
        (info_key::SERIAL_NUMBER, payload) if !payload.is_empty() => {
            identity.serial = Some(if payload.len() >= 8 {
                String::from_utf8_lossy(payload).into_owned()
            } else {
                payload
                    .iter()
                    .take(4)
                    .map(|byte| format!("{byte:02X}"))
                    .collect()
            });
        }
        _ => return None,
    }
    Some(identity)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip_and_checksum() {
        let packet = frame(0xDC, &[0x01]).unwrap();
        assert_eq!(packet, vec![0x55, 0x55, 0xDC, 0x01, 0x01, 0xDC, 0xAA, 0xAA]);
        let parsed = parse_frame(&packet).expect("valid packet");
        assert_eq!(parsed.command, 0xDC);
        assert_eq!(parsed.payload, &[0x01]);
    }

    #[test]
    fn frame_rejects_oversized_payloads() {
        // The 1-byte length field tops out at 255 payload bytes; anything
        // larger must be a typed reject, never a wrapped length byte.
        assert!(frame(0x85, &[0u8; 256]).is_err());
        assert!(frame(0x85, &[0u8; MAX_PAYLOAD]).is_ok());
    }

    #[test]
    fn parse_frame_rejects_garbage() {
        for bad in [
            &[][..],
            &[0x55][..],
            &[0x55, 0x55, 0xDC, 0x01, 0x01, 0xDC, 0xAA][..], // short
            &[0x55, 0x56, 0xDC, 0x01, 0x01, 0xDC, 0xAA, 0xAA][..], // head
            &[0x55, 0x55, 0xDC, 0x01, 0x01, 0xDD, 0xAA, 0xAA][..], // checksum
            &[0x55, 0x55, 0xDC, 0x01, 0x01, 0xDC, 0xAA, 0xAB][..], // tail
            &[0x55, 0x55, 0xDC, 0x02, 0x01, 0xDC, 0xAA, 0xAA][..], // length
        ] {
            assert!(parse_frame(bad).is_err(), "{bad:02X?}");
        }
        // Trailing bytes are not a second packet.
        let mut double = frame(0xDC, &[0x01]).unwrap();
        double.extend_from_slice(&frame(0xDC, &[0x01]).unwrap());
        assert!(parse_frame(&double).is_err());
    }

    #[test]
    fn reply_codes_accept_echo_and_documented() {
        assert!(is_accepted_reply(START_PAGE_PRINT, 0x03));
        assert!(is_accepted_reply(START_PAGE_PRINT, 0x04));
        assert!(!is_accepted_reply(START_PAGE_PRINT, 0x05));
        assert!(is_accepted_reply(GET_PRINT_STATUS, 0xA3));
        assert!(is_accepted_reply(GET_PRINT_STATUS, 0xB3));
        assert!(is_accepted_reply(IMAGE_DATA, 0x85));
    }

    #[test]
    fn validate_reply_passes_timeouts_through() {
        assert!(validate_reply(0xDC, None).unwrap().is_empty());
        let reply = frame(0xDD, &[0; 10]).unwrap();
        assert_eq!(
            validate_reply(HEARTBEAT, Some(&reply)).unwrap(),
            vec![0; 10]
        );
        let wrong = frame(0x02, &[]).unwrap();
        assert!(validate_reply(HEARTBEAT, Some(&wrong)).is_err());
    }

    #[test]
    fn heartbeat_d110_layout() {
        // 10-byte Advanced1 payload: [8 skipped] lid charge.
        let payload = [0u8; 8].into_iter().chain([1, 80]).collect::<Vec<_>>();
        let heartbeat = parse_heartbeat(0xDD, &payload);
        assert_eq!(
            heartbeat,
            Heartbeat {
                lid_open: Some(true),
                paper_out: None,
                charge: Some(80),
                rfid_ok: None,
            }
        );
        let status = heartbeat.to_status(&payload);
        assert!(status.reasons.contains(&StateReason::CoverOpen));
        assert_eq!(status.state, PrinterState::Stopped);
    }

    #[test]
    fn heartbeat_b1_layout_detects_paper_out() {
        // 13-byte Advanced1 payload: [9 skipped] lid charge paper rfid.
        let mut payload = vec![0u8; 9];
        payload.extend_from_slice(&[0, 90, 1, 1]); // lid closed, paper out
        let heartbeat = parse_heartbeat(0xDD, &payload);
        assert_eq!(
            heartbeat,
            Heartbeat {
                lid_open: Some(false),
                paper_out: Some(true),
                charge: Some(90),
                rfid_ok: Some(true),
            }
        );
        let status = heartbeat.to_status(&payload);
        assert!(status.reasons.contains(&StateReason::MediaEmpty));
        assert!(status.reasons.contains(&StateReason::MediaNeeded));
        assert_eq!(status.state, PrinterState::Stopped);
    }

    #[test]
    fn heartbeat_advanced2_and_echo() {
        let mut payload = vec![0u8; 9];
        payload[0] = 4; // charge level
        payload[1] = 0; // lid closed
        payload[2] = 1; // no paper
        payload[3] = 0; // RFID ok
        let heartbeat = parse_heartbeat(0xD9, &payload);
        assert_eq!(heartbeat.paper_out, Some(true));
        assert_eq!(heartbeat.rfid_ok, Some(true));
        // 20-byte Advanced1 payload (community-documented): the last two
        // bytes are paper-inserted and RFID state.
        let mut payload = vec![0u8; 18];
        payload.extend_from_slice(&[1, 1]); // paper out, RFID ok
        let heartbeat = parse_heartbeat(0xDD, &payload);
        assert_eq!(heartbeat.paper_out, Some(true));
        assert_eq!(heartbeat.rfid_ok, Some(true));
        assert_eq!(heartbeat.lid_open, None);
        // Empty echo (the simulator): nothing is known.
        assert_eq!(parse_heartbeat(0xDC, &[]), Heartbeat::default());
        // Unknown layouts stay empty.
        assert_eq!(parse_heartbeat(0xDD, &[0; 5]), Heartbeat::default());
        assert_eq!(parse_heartbeat(0xDD, &[0; 17]), Heartbeat::default());
    }

    #[test]
    fn print_status_counter_and_error() {
        let status = parse_print_status(&[0, 7]);
        assert_eq!(status.pages_completed, 7);
        assert_eq!(status.error, None);
        let mut payload = vec![0u8; 10];
        payload[1] = 3;
        payload[9] = 0x02; // LackPaper
        let status = parse_print_status(&payload);
        assert_eq!(status.pages_completed, 3);
        assert_eq!(status.error, Some(2));
        assert_eq!(parse_print_status(&[]).pages_completed, 0);
    }

    #[test]
    fn rfid_info_parses_tag_fields() {
        // UUID (8), barcode len 4 "B1-1", serial len 3 "SN7", total 50, used 7.
        let payload = [
            1, 2, 3, 4, 5, 6, 7, 8, // UUID
            4, b'B', b'1', b'-', b'1', // barcode
            3, b'S', b'N', b'7', // serial
            0, 50, // total
            0, 7, // used
            1, // consumable type
        ];
        let info = parse_rfid_info(&payload).expect("tag present");
        assert_eq!(info.barcode.as_deref(), Some("B1-1"));
        assert_eq!(info.serial.as_deref(), Some("SN7"));
        assert_eq!(info.total, Some(50));
        assert_eq!(info.used, Some(7));
        let media = media_from_rfid(&info).expect("media");
        assert_eq!(media.vendor_code.as_deref(), Some("B1-1"));
        // A truncated tag stops at the first missing field: the barcode is
        // kept, the truncated serial and the counts that follow it are None
        // (the cursor must not advance past a string that is not fully
        // present, or the counts would be read misaligned).
        let truncated = [
            1, 2, 3, 4, 5, 6, 7, 8, // UUID
            4, b'B', b'1', b'-', b'1', // barcode
            3, b'S', b'N', // serial claims 3 bytes, only 2 are present
        ];
        let info = parse_rfid_info(&truncated).expect("partial tag");
        assert_eq!(info.barcode.as_deref(), Some("B1-1"));
        assert_eq!(info.serial, None);
        assert_eq!(info.total, None);
        assert_eq!(info.used, None);
        // No tag.
        assert!(parse_rfid_info(&[0]).is_none());
        assert!(parse_rfid_info(&[]).is_none());
    }

    #[test]
    fn paper_info_gives_dimensions() {
        let mut payload = vec![0u8; 20];
        payload[7..9].copy_from_slice(&[0x01, 0x2C]); // length 300 → 30.0 mm
        payload[11..13].copy_from_slice(&[0, 150]); // width 150 → 15.0 mm
        let media = parse_paper_info(&payload).expect("media");
        assert_eq!(media.width, Some(Um(15_000)));
        assert_eq!(media.length, Some(Um(30_000)));
        assert!(parse_paper_info(&[0; 4]).is_none());
    }

    #[test]
    fn info_reply_identity_fields() {
        let frame = Frame {
            command: 0x49,
            payload: &[5, 22],
        };
        let identity = parse_info_reply(&frame).expect("identity");
        assert_eq!(identity.firmware.as_deref(), Some("5.22"));
        let frame = Frame {
            command: 0x4B,
            payload: b"NIIMBOT1",
        };
        let identity = parse_info_reply(&frame).expect("identity");
        assert_eq!(identity.serial.as_deref(), Some("NIIMBOT1"));
        let frame = Frame {
            command: 0x4B,
            payload: &[0xDE, 0xAD, 0xBE, 0xEF],
        };
        let identity = parse_info_reply(&frame).expect("identity");
        assert_eq!(identity.serial.as_deref(), Some("DEADBEEF"));
        // Keys with no Identity mapping.
        let frame = Frame {
            command: 0x48,
            payload: &[0, 1],
        };
        assert!(parse_info_reply(&frame).is_none());
        // The hardware version has no Identity field and must not be
        // reported as firmware.
        let frame = Frame {
            command: 0x4C,
            payload: &[1, 0],
        };
        assert!(parse_info_reply(&frame).is_none());
    }
}
