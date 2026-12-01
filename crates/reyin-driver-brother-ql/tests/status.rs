//! Status and probe parser tests through the public `Driver` API, using the
//! fixtures from the crate spec: idle, printing, completed, no media, cover
//! open, wrong media — plus malformed replies.

#![allow(clippy::unwrap_used)]

use reyin_driver_brother_ql::BrotherQlDriver;
use reyin_model::driver::{Driver, StatusParse};
use reyin_model::media::MediaKind;
use reyin_model::options::MediaTracking;
use reyin_model::status::{PrinterState, StateReason};
use reyin_model::units::{Dpi, Um};

/// A 32-byte reply with every byte the parser reads adjustable.
fn reply(
    error1: u8,
    error2: u8,
    media_width_mm: u8,
    media_type: u8,
    media_length_mm: u8,
    status_type: u8,
    phase: u8,
) -> [u8; 32] {
    let mut reply = [0u8; 32];
    reply[..3].copy_from_slice(&[0x80, 0x20, 0x42]);
    reply[3] = 0x30;
    reply[4] = 0x31;
    reply[8] = error1;
    reply[9] = error2;
    reply[10] = media_width_mm;
    reply[11] = media_type;
    reply[17] = media_length_mm;
    reply[18] = status_type;
    reply[19] = phase;
    reply
}

fn parse(reply: &[u8; 32]) -> reyin_model::status::PrinterStatus {
    match BrotherQlDriver.parse_status(reply).unwrap() {
        StatusParse::Complete(status) => status,
        StatusParse::NeedMore => panic!("expected a complete status"),
    }
}

#[test]
fn idle_reply() {
    let status = parse(&reply(0, 0, 62, 0x0A, 0, 0x00, 0x00));
    assert_eq!(status.state, PrinterState::Idle);
    assert!(status.reasons.is_empty());
    assert!(!status.page_completed);
    let media = status.media.expect("media reported");
    assert_eq!(media.width, Some(Um::from_mm(62)));
    assert_eq!(media.kind, Some(MediaKind::Continuous));
    assert_eq!(media.tracking, Some(MediaTracking::Continuous));
    assert_eq!(media.length, None);
    // The raw reply is kept for diagnostics.
    assert_eq!(
        status.raw.as_deref(),
        Some(&reply(0, 0, 62, 0x0A, 0, 0, 0)[..])
    );
}

#[test]
fn printing_reply() {
    let status = parse(&reply(0, 0, 62, 0x0A, 0, 0x06, 0x01));
    assert_eq!(status.state, PrinterState::Processing);
    assert!(!status.page_completed);

    // A "printing completed" reply confirms the page and returns to idle.
    let status = parse(&reply(0, 0, 62, 0x0A, 0, 0x01, 0x01));
    assert!(status.page_completed);
    assert_eq!(status.state, PrinterState::Idle);
}

#[test]
fn no_media_reply() {
    let status = parse(&reply(0x01, 0, 0, 0x00, 0, 0x02, 0x00));
    assert_eq!(status.state, PrinterState::Stopped);
    assert!(status.reasons.contains(&StateReason::MediaEmpty));
    assert!(status.reasons.contains(&StateReason::MediaNeeded));
}

#[test]
fn cover_open_reply() {
    let status = parse(&reply(0, 0x10, 62, 0x0A, 0, 0x02, 0x00));
    assert_eq!(status.state, PrinterState::Stopped);
    assert!(status.reasons.contains(&StateReason::CoverOpen));
}

#[test]
fn wrong_media_reply() {
    let status = parse(&reply(0, 0x01, 29, 0x0B, 90, 0x00, 0x00));
    assert_eq!(status.state, PrinterState::Stopped);
    assert!(
        status
            .reasons
            .contains(&StateReason::Other("media-mismatch".into()))
    );
    // The loaded media is still reported.
    let media = status.media.expect("media reported");
    assert_eq!(media.width, Some(Um::from_mm(29)));
    assert_eq!(media.kind, Some(MediaKind::DieCut));
    assert_eq!(media.length, Some(Um::from_mm(90)));
}

#[test]
fn error_bits_combine_into_reasons() {
    let status = parse(&reply(0x86, 0x50, 62, 0x0A, 0, 0x00, 0x00));
    assert_eq!(status.state, PrinterState::Stopped);
    assert!(status.reasons.contains(&StateReason::MediaEmpty));
    assert!(status.reasons.contains(&StateReason::CutterError));
    assert!(status.reasons.contains(&StateReason::CoverOpen));
    assert!(status.reasons.contains(&StateReason::MediaJam));
    assert!(
        status
            .reasons
            .contains(&StateReason::Other("fan-error".into()))
    );
}

#[test]
fn short_replies_need_more_and_garbage_errors() {
    for len in [0, 1, 2, 3, 16, 31] {
        let reply = reply(0, 0, 62, 0x0A, 0, 0, 0);
        assert_eq!(
            BrotherQlDriver.parse_status(&reply[..len]).unwrap(),
            StatusParse::NeedMore,
            "{len} bytes"
        );
        assert!(BrotherQlDriver.parse_probe(&reply[..len]).is_none());
    }
    // Right length, wrong header.
    let mut garbage = reply(0, 0, 62, 0x0A, 0, 0, 0);
    garbage[0] = 0x55;
    assert!(BrotherQlDriver.parse_status(&garbage).is_err());
    assert!(BrotherQlDriver.parse_probe(&garbage).is_none());
}

#[test]
fn probe_identifies_the_head_resolution() {
    let reply = reply(0, 0, 62, 0x0A, 0, 0, 0);
    let identity = BrotherQlDriver.parse_probe(&reply).expect("identity");
    // Model codes are resolved by the profile set (reyin-profiles); the
    // driver reports the head resolution only.
    assert_eq!(identity.model, None);
    assert_eq!(identity.dpi, Some(Dpi::square(300)));
    assert_eq!(identity.firmware, None);
    assert_eq!(identity.serial, None);
}
