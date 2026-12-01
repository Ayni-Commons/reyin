//! Status and probe parser tests for the CPCL SGD replies, driven through the
//! public `Driver` trait. These complement the unit tests in `src/status.rs`
//! with the documented reply shapes from docs/standards/cpcl.md and hostile
//! inputs (the same shapes the cargo-fuzz targets hammer).

#![allow(clippy::unwrap_used)]

use reyin_driver_cpcl::CpclDriver;
use reyin_model::driver::{Driver, StatusParse};
use reyin_model::status::{PrinterState, StateReason};

fn status_of(reply: &[u8]) -> reyin_model::status::PrinterStatus {
    match CpclDriver.parse_status(reply).unwrap() {
        StatusParse::Complete(s) => s,
        other => panic!("expected complete status for {reply:02X?}, got {other:?}"),
    }
}

#[test]
fn device_status_replies_from_the_standard() {
    // Quoted value + CR LF, exactly what Delimited { open: b"\"", close: b"\"" }
    // framing delivers.
    let s = status_of(b"\"ready\"\r\n");
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.is_empty());

    // Unsupported keys answer an empty quoted string: not a fault.
    let s = status_of(b"\"\"\r\n");
    assert_eq!(s.state, PrinterState::Idle);
}

#[test]
fn model_appropriate_key_values_map_to_reasons() {
    // `media.status` values.
    let s = status_of(b"\"ok\"\r\n");
    assert_eq!(s.state, PrinterState::Idle);
    let s = status_of(b"\"out\"\r\n");
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::MediaEmpty));
    assert!(s.reasons.contains(&StateReason::MediaNeeded));

    // `head.latch` values.
    let s = status_of(b"\"open\"\r\n");
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::CoverOpen));

    // Case-insensitive, whitespace-tolerant.
    let s = status_of(b"\"OUT\"\r\n");
    assert!(s.reasons.contains(&StateReason::MediaEmpty));
    let s = status_of(b"\" ok \"\r\n");
    assert_eq!(s.state, PrinterState::Idle);
}

#[test]
fn unknown_fault_values_fail_safe() {
    // A value we do not understand is a stopped printer, never a healthy one.
    let s = status_of(b"\"head-too-hot\"\r\n");
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(
        s.reasons
            .contains(&StateReason::Other("cpcl-status-head-too-hot".into()))
    );
}

#[test]
fn truncated_and_foreign_replies() {
    // Empty input: nothing received yet.
    assert_eq!(
        CpclDriver.parse_status(b"").ok(),
        Some(StatusParse::NeedMore)
    );
    // No quotes at all: this is not an SGD reply.
    assert!(CpclDriver.parse_status(b"ready\r\n").is_err());
    assert!(CpclDriver.parse_status(b"\x00\x01\x02").is_err());
}

#[test]
fn raw_reply_is_kept_for_diagnostics() {
    let reply = b"\"out\"\r\n";
    let s = status_of(reply);
    assert_eq!(s.raw.as_deref(), Some(reply.as_slice()));
}

#[test]
fn probe_identifies_cpcl_languages_only() {
    for (reply, expected) in [
        (&b"\"CPCL\"\r\n"[..], true),
        (b"\"cpcl\"\r\n", true),
        (b"\"line_print\"\r\n", true),
        (b"\"ZPL,CPCL\"\r\n", true),
        (b"\"ZPL\"\r\n", false),
        (b"\"\"\r\n", false),
        (b"", false),
        (b"CPCL\r\n", false),
        (b"\"line print\"\r\n", false), // underscore, not space
    ] {
        let id = CpclDriver.parse_probe(reply);
        assert_eq!(id.is_some(), expected, "{reply:02X?}");
        if expected {
            assert_eq!(id.unwrap().model, None);
        }
    }
}

#[test]
fn oversize_replies_are_bounded_by_framing_not_the_parser() {
    // The parser itself never allocates from the reply; length capping lives
    // in ReplyFraming::complete_len. An unterminated quote inside the cap
    // surfaces as an error, not an allocation.
    let mut huge = vec![b'x'; reyin_model::driver::MAX_REPLY_BYTES + 1];
    huge.insert(0, b'"');
    assert!(CpclDriver.parse_status(&huge).is_err());
    let mut quoted = vec![b'y'; 1000];
    quoted.insert(0, b'"');
    quoted.push(b'"');
    let s = status_of(&quoted);
    assert_eq!(s.state, PrinterState::Stopped); // unknown value -> fail safe
}
