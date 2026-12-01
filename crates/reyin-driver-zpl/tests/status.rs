//! Status-reply table tests through the public `Driver` API, including clone
//! replies without `STX … ETX` framing.

#![allow(clippy::unwrap_used)]

use reyin_driver_zpl::ZplDriver;
use reyin_model::driver::{Driver, StatusParse};
use reyin_model::status::{PrinterState, StateReason};
use reyin_model::units::Dpi;

/// String 1 flags in field order: paper out, paused, …, over-temperature.
#[allow(clippy::too_many_arguments)]
fn reply(
    paper_out: bool,
    paused: bool,
    formats: u32,
    buffer_full: bool,
    partial: bool,
    over_temp: bool,
    head_up: bool,
    ribbon_out: bool,
    labels_remaining: u32,
) -> Vec<u8> {
    let f = |b: bool| u8::from(b);
    format!(
        "\x02030,{},{},{:04},{:03},{},0,{},000,0,0,{}\x03\r\n\x02001,0,{},{},0,2,4,0,{:08},1,000\x03\r\n\x021234,0\x03\r\n",
        f(paper_out), f(paused), 600, formats, f(buffer_full), f(partial), f(over_temp),
        f(head_up), f(ribbon_out), labels_remaining,
    )
    .into_bytes()
}

fn parse(reply: &[u8]) -> reyin_model::status::PrinterStatus {
    match ZplDriver.parse_status(reply).unwrap() {
        StatusParse::Complete(s) => s,
        StatusParse::NeedMore => panic!("expected a complete status"),
    }
}

#[test]
fn idle_printer() {
    let s = parse(&reply(
        false, false, 0, false, false, false, false, false, 0,
    ));
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.is_empty());
    assert_eq!(s.batch_remaining, Some(0));
}

#[test]
fn paper_out_stops_with_media_reasons() {
    let s = parse(&reply(true, false, 0, false, false, false, false, false, 0));
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::MediaEmpty));
    assert!(s.reasons.contains(&StateReason::MediaNeeded));
}

#[test]
fn pause_does_not_stop() {
    let s = parse(&reply(false, true, 0, false, false, false, false, false, 0));
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.contains(&StateReason::Paused));
}

#[test]
fn head_up_and_ribbon_out_stop() {
    let s = parse(&reply(false, false, 0, false, false, false, true, false, 0));
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::CoverOpen));
    let s = parse(&reply(false, false, 0, false, false, false, false, true, 0));
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::MarkerSupplyEmpty));
}

#[test]
fn over_temperature_stops() {
    let s = parse(&reply(false, false, 0, false, false, true, false, false, 0));
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::HeadTooHot));
}

#[test]
fn busy_flags_mean_processing() {
    for (formats, buffer_full, partial) in [(1, false, false), (0, true, false), (0, false, true)] {
        let s = parse(&reply(
            false,
            false,
            formats,
            buffer_full,
            partial,
            false,
            false,
            false,
            0,
        ));
        assert_eq!(
            s.state,
            PrinterState::Processing,
            "formats={formats} buffer_full={buffer_full} partial={partial}"
        );
    }
}

#[test]
fn batch_remaining_counts_down() {
    let s = parse(&reply(
        false, false, 0, false, false, false, false, false, 7,
    ));
    assert_eq!(s.batch_remaining, Some(7));
}

#[test]
fn clone_replies_without_framing_are_accepted() {
    // Some clones omit STX/ETX and terminate with LF only.
    let raw = b"030,0,1,0600,000,0,0,0,000,0,0,0\n001,0,1,0,0,2,4,0,00000005,1,000\n1234,0\n";
    let s = parse(raw);
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::Paused));
    assert!(s.reasons.contains(&StateReason::CoverOpen));
    assert_eq!(s.batch_remaining, Some(5));
}

#[test]
fn partial_replies_need_more_bytes() {
    assert_eq!(ZplDriver.parse_status(b"").unwrap(), StatusParse::NeedMore);
    let full = reply(false, false, 0, false, false, false, false, false, 0);
    let newlines: Vec<usize> = full
        .iter()
        .enumerate()
        .filter_map(|(i, &b)| (b == b'\n').then_some(i))
        .collect();
    assert_eq!(newlines.len(), 3, "the reply has three lines");
    // Every prefix, including every cut throughout line three, is incomplete.
    for cut in 1..full.len() {
        assert_eq!(
            ZplDriver.parse_status(&full[..cut]).unwrap(),
            StatusParse::NeedMore,
            "cut at {cut}"
        );
    }
}

#[test]
fn third_line_requires_two_fields() {
    let full = reply(false, false, 0, false, false, false, false, false, 0);
    let third_line = full
        .iter()
        .enumerate()
        .filter_map(|(i, &b)| (b == b'\n').then_some(i + 1))
        .nth(1)
        .unwrap();
    let mut malformed = full[..third_line].to_vec();
    malformed.extend_from_slice(b"\x021234\x03\r\n");
    assert!(ZplDriver.parse_status(&malformed).is_err());
}

#[test]
fn malformed_replies_are_errors_not_panics() {
    // Three lines, but too few fields.
    assert!(
        ZplDriver
            .parse_status(b"\x021,2\x03\n\x021,2\x03\n\x021\x03\n")
            .is_err()
    );
    // Garbage with no lines at all asks for more bytes instead of failing.
    assert_eq!(
        ZplDriver.parse_status(b"\x00\xff\x00").unwrap(),
        StatusParse::NeedMore
    );
}

#[test]
fn probe_parses_model_firmware_and_resolution() {
    let id = ZplDriver
        .parse_probe(b"\x02GK420d,1.1.0,8,64MB,\x03\r\n")
        .unwrap();
    assert_eq!(id.model.as_deref(), Some("GK420d"));
    assert_eq!(id.firmware.as_deref(), Some("1.1.0"));
    assert_eq!(id.dpi, Some(Dpi::square(203)));
    assert_eq!(ZplDriver.parse_probe(b"garbage"), None);
}
