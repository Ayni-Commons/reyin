//! Status-byte table tests through the public `Driver` API, including combined
//! bits and malformed replies.

#![allow(clippy::unwrap_used)]

use reyin_driver_tspl::TsplDriver;
use reyin_model::driver::{Driver, StatusParse};
use reyin_model::status::{PrinterState, StateReason};

fn parse(reply: &[u8]) -> reyin_model::status::PrinterStatus {
    match TsplDriver.parse_status(reply).unwrap() {
        StatusParse::Complete(s) => s,
        StatusParse::NeedMore => panic!("expected a complete status"),
    }
}

#[test]
fn ready_byte_is_idle() {
    let s = parse(&[0x00]);
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.is_empty());
    assert_eq!(s.batch_remaining, None);
    assert!(!s.page_completed);
    assert_eq!(s.raw.as_deref(), Some(&[0x00][..]));
}

#[test]
fn printing_byte_is_processing() {
    let s = parse(&[0x20]);
    assert_eq!(s.state, PrinterState::Processing);
    assert!(s.reasons.is_empty());
}

#[test]
fn every_bit_maps_to_its_reason() {
    let s = parse(&[0x01]);
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::CoverOpen));

    let s = parse(&[0x02]);
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::MediaJam));

    let s = parse(&[0x04]);
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::MediaEmpty));
    assert!(s.reasons.contains(&StateReason::MediaNeeded));

    // Ribbon, 0x40 and 0x80 are reported but never block a print.
    let s = parse(&[0x08]);
    assert_eq!(s.state, PrinterState::Idle);
    assert!(
        s.reasons
            .contains(&StateReason::Other("tspl-ribbon".into()))
    );

    let s = parse(&[0x40]);
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.contains(&StateReason::Other("tspl-0x40".into())));

    let s = parse(&[0x80]);
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.contains(&StateReason::Other("tspl-error".into())));
}

#[test]
fn pause_stops_the_printer_so_a_job_is_not_marked_done() {
    let s = parse(&[0x10]);
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::Paused));
}

#[test]
fn combined_bits_union_their_reasons() {
    // The simulator reports a cover fault as 0x41 (head + 0x40 bits): the head
    // bit stops the printer, the 0x40 bit only adds an informational reason.
    let s = parse(&[0x41]);
    assert_eq!(s.state, PrinterState::Stopped);
    assert_eq!(s.reasons.len(), 2);
    assert!(s.reasons.contains(&StateReason::CoverOpen));
    assert!(s.reasons.contains(&StateReason::Other("tspl-0x40".into())));

    // Paper out + paused + printing: stopped wins over processing.
    let s = parse(&[0x04 | 0x10 | 0x20]);
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::MediaEmpty));
    assert!(s.reasons.contains(&StateReason::MediaNeeded));
    assert!(s.reasons.contains(&StateReason::Paused));

    // Everything at once: eight distinct reasons.
    let s = parse(&[0xFF]);
    assert_eq!(s.state, PrinterState::Stopped);
    assert_eq!(s.reasons.len(), 8);
}

#[test]
fn empty_reply_needs_more() {
    assert_eq!(TsplDriver.parse_status(b"").unwrap(), StatusParse::NeedMore);
}

#[test]
fn extra_bytes_are_tolerated() {
    // Some clones append CR LF after the status byte.
    let s = parse(&[0x00, b'\r', b'\n']);
    assert_eq!(s.state, PrinterState::Idle);
}

#[test]
fn probe_parses_a_model_name() {
    let id = TsplDriver.parse_probe(b"TSC TE210\r").expect("identity");
    assert_eq!(id.model.as_deref(), Some("TSC TE210"));
    assert_eq!(id.firmware, None);
    assert_eq!(id.serial, None);
    assert_eq!(id.dpi, None);
    // Bytes after the CR terminator are ignored.
    let id = TsplDriver.parse_probe(b"TE210\rjunk").expect("identity");
    assert_eq!(id.model.as_deref(), Some("TE210"));
}

#[test]
fn probe_rejects_truncated_replies() {
    // The framing is CR-terminated; a CR-less buffer is not an identification.
    assert_eq!(TsplDriver.parse_probe(b"TE210"), None);
    assert_eq!(TsplDriver.parse_probe(b"TSC TE210\n"), None);
    assert_eq!(TsplDriver.parse_probe(b""), None);
}

#[test]
fn probe_rejects_garbage() {
    assert_eq!(TsplDriver.parse_probe(b""), None);
    assert_eq!(TsplDriver.parse_probe(b"\r"), None);
    assert_eq!(TsplDriver.parse_probe(b"\x07\xFE\xFF\r"), None);
}
