//! Status, probe and packet-parsing tests through the public `Driver` API,
//! including hostile replies: nothing may panic, and incomplete frames must
//! read as `NeedMore`.

#![allow(clippy::unwrap_used)]

use reyin_driver_niimbot::NiimbotDriver;
use reyin_driver_niimbot::packet::{
    self, HEAD, frame, parse_frame, parse_heartbeat, parse_info_reply, parse_paper_info,
    parse_print_status, parse_rfid_info,
};
use reyin_model::driver::{Driver, ReplyFraming, StatusParse};
use reyin_model::status::{PrinterState, StateReason};

/// A framed reply whose length field matches the buffer, as `reyin-core`
/// would hand it over after [`ReplyFraming::complete_len`].
fn framed(command: u8, payload: &[u8]) -> Vec<u8> {
    frame(command, payload).unwrap()
}

#[test]
fn status_query_framing_accepts_a_simulator_reply() {
    let query = NiimbotDriver.status_query().expect("status query");
    // The simulator answers HEARTBEAT with an empty-payload echo.
    let reply = framed(0xDC, &[]);
    assert_eq!(
        query.reply.complete_len(&reply).unwrap(),
        Some(reply.len()),
        "the reply framing must recognize a complete packet"
    );
    let StatusParse::Complete(status) = NiimbotDriver.parse_status(&reply).unwrap() else {
        panic!("expected a complete status");
    };
    assert_eq!(status.state, PrinterState::Idle);
    assert!(status.reasons.is_empty());
}

#[test]
fn heartbeat_detects_lid_open_and_paper_out() {
    // D110: 10-byte Advanced1 payload.
    let mut payload = vec![0u8; 8];
    payload.extend_from_slice(&[1, 60]); // lid open, charge 60
    let StatusParse::Complete(status) =
        NiimbotDriver.parse_status(&framed(0xDD, &payload)).unwrap()
    else {
        panic!("expected a complete status");
    };
    assert!(status.reasons.contains(&StateReason::CoverOpen));
    assert_eq!(status.state, PrinterState::Stopped);

    // B1: 13-byte Advanced1 payload.
    let mut payload = vec![0u8; 9];
    payload.extend_from_slice(&[0, 88, 1, 1]); // lid closed, paper out
    let StatusParse::Complete(status) =
        NiimbotDriver.parse_status(&framed(0xDD, &payload)).unwrap()
    else {
        panic!("expected a complete status");
    };
    assert!(status.reasons.contains(&StateReason::MediaEmpty));
    assert!(status.reasons.contains(&StateReason::MediaNeeded));

    // Advanced2 (protocol version >= 3).
    let mut payload = vec![0u8; 9];
    payload[1] = 1; // lid open
    payload[2] = 0; // paper inserted
    payload[3] = 0; // RFID ok
    let StatusParse::Complete(status) =
        NiimbotDriver.parse_status(&framed(0xD9, &payload)).unwrap()
    else {
        panic!("expected a complete status");
    };
    assert!(status.reasons.contains(&StateReason::CoverOpen));
    assert!(!status.reasons.contains(&StateReason::MediaEmpty));
}

#[test]
fn print_status_reports_pages_and_errors() {
    let StatusParse::Complete(status) =
        NiimbotDriver.parse_status(&framed(0xB3, &[0, 12])).unwrap()
    else {
        panic!("expected a complete status");
    };
    assert_eq!(status.labels_printed, Some(12));
    assert!(status.page_completed);

    // 10-byte payload with a LackPaper error code: exactly one reason, no
    // spurious `niimbot-error-0x00` entry.
    let mut payload = vec![0u8; 10];
    payload[1] = 12;
    payload[8] = 0;
    payload[9] = 0x02;
    let StatusParse::Complete(status) =
        NiimbotDriver.parse_status(&framed(0xB3, &payload)).unwrap()
    else {
        panic!("expected a complete status");
    };
    assert_eq!(status.state, PrinterState::Stopped);
    assert_eq!(
        status.reasons,
        std::collections::BTreeSet::from([StateReason::MediaEmpty])
    );
}

#[test]
fn printer_error_replies_map_to_reasons() {
    for (code, reason) in [
        (0x01u8, StateReason::CoverOpen),
        (0x02, StateReason::MediaEmpty),
        (0x07, StateReason::HeadTooHot),
        (0x0D, StateReason::MarkerSupplyEmpty),
    ] {
        let StatusParse::Complete(status) =
            NiimbotDriver.parse_status(&framed(0xDB, &[code])).unwrap()
        else {
            panic!("expected a complete status");
        };
        assert!(status.reasons.contains(&reason), "{code:#04X}");
        assert_eq!(status.state, PrinterState::Stopped);
    }
}

#[test]
fn probe_parses_identity_and_rejects_garbage() {
    let probe = NiimbotDriver.probe().expect("probe");
    assert_eq!(
        probe.reply,
        ReplyFraming::LengthPrefixed {
            offset: 3,
            width: 1,
            big_endian: true,
            extra: 7,
        }
    );
    let identity = NiimbotDriver
        .parse_probe(&framed(0x49, &[5, 22]))
        .expect("identity");
    assert_eq!(identity.firmware.as_deref(), Some("5.22"));
    assert!(NiimbotDriver.parse_probe(&framed(0x40, &[])).is_none());
    assert!(NiimbotDriver.parse_probe(&[]).is_none());
    assert!(NiimbotDriver.parse_probe(&[0x55, 0x55, 0x49]).is_none());
}

#[test]
fn truncated_replies_read_as_need_more() {
    let full = framed(0xDD, &[0u8; 10]);
    for cut in 1..full.len() {
        let StatusParse::NeedMore = NiimbotDriver.parse_status(&full[..cut]).unwrap() else {
            panic!("a {cut}-byte prefix must read as NeedMore");
        };
    }
}

#[test]
fn corrupt_replies_error_not_panic() {
    let mut reply = framed(0xDD, &[0u8; 13]);
    // Flip a payload byte: the checksum no longer matches.
    reply[5] ^= 0xFF;
    assert!(NiimbotDriver.parse_status(&reply).is_err());
    // Wrong tail.
    let mut reply = framed(0xDD, &[0u8; 13]);
    let last = reply.len() - 1;
    reply[last] = 0xAB;
    assert!(NiimbotDriver.parse_status(&reply).is_err());
    // An acceptable frame with an unknown command is an error.
    assert!(NiimbotDriver.parse_status(&framed(0x77, &[])).is_err());
    assert!(NiimbotDriver.parse_probe(&framed(0x77, &[])).is_none());
}

#[test]
fn packet_parsers_are_total_on_hostile_input() {
    // Every length and content must be handled without panicking; these
    // mirror the fuzz targets with fixed seeds.
    let hostile: [&[u8]; 9] = [
        &[],
        &[0x55],
        &[0x55, 0x55, 0xDC, 0xFF],
        &[0x55, 0x55, 0xDC, 0x0A, 0, 0, 0, 0],
        &[
            0x55, 0x55, 0xDD, 0x0D, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 99, 0xAA, 0xAA,
        ],
        &[0xFF; 32],
        &[0x55, 0x55, 0x1B, 0x06, 8, b'A', 3, b'S', 0, 9],
        &[0x55, 0x55, 0x69, 0x12],
        &[
            0x55, 0x55, 0x4B, 0x04, 0xDE, 0xAD, 0xBE, 0xEF, 0, 0xAA, 0xAA,
        ],
    ];
    for input in hostile {
        let _ = parse_frame(input);
    }
    for len in 0..40usize {
        let payload = vec![(len % 251) as u8; len];
        let _ = parse_heartbeat(0xDD, &payload);
        let _ = parse_heartbeat(0xD9, &payload);
        let _ = parse_heartbeat(0xDC, &payload);
        let _ = parse_print_status(&payload);
        let _ = parse_rfid_info(&payload);
        let _ = parse_paper_info(&payload);
        let frame = packet::Frame {
            command: 0x40 + (len as u8 % 0x10),
            payload: &payload,
        };
        let _ = parse_info_reply(&frame);
    }
}

#[test]
fn frame_builder_and_parser_round_trip() {
    for command in [0x01u8, 0x21, 0x85, 0xDC, 0xF3] {
        for payload in [&[][..], &[1][..], &[0, 1, 2, 255][..]] {
            let packet = frame(command, payload).unwrap();
            assert!(packet.starts_with(&HEAD));
            let parsed = parse_frame(&packet).unwrap();
            assert_eq!(parsed.command, command);
            assert_eq!(parsed.payload, payload);
        }
    }
}

#[test]
fn rfid_and_paper_info_expose_media() {
    let payload = [
        1, 2, 3, 4, 5, 6, 7, 8, // UUID
        4, b'B', b'1', b'-', b'1', // barcode
        3, b'S', b'N', b'7', // serial
        0, 50, 0, 7, 1,
    ];
    let info = parse_rfid_info(&payload).expect("tag");
    let media = packet::media_from_rfid(&info).expect("media");
    assert_eq!(media.vendor_code.as_deref(), Some("B1-1"));

    let mut payload = vec![0u8; 20];
    payload[7..9].copy_from_slice(&[0x01, 0x2C]);
    payload[11..13].copy_from_slice(&[0, 150]);
    let media = parse_paper_info(&payload).expect("media");
    assert_eq!(media.length, Some(reyin_model::units::Um(30_000)));
}
