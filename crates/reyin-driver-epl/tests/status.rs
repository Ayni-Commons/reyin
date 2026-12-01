//! Status and probe tests for `EplDriver`.
//!
//! EPL2 has no universal status query (`status_query()` is `None` and
//! `parse_status` is an error), so the only untrusted reply parser is the
//! `UQ` configuration-inquiry probe. The fixtures below are synthetic:
//! they are shaped from the guide's description of the `UQ` reply (the
//! configuration printout, line by line in ASCII, blank-line terminated,
//! varying per printer) because no captured trace from a real device is in
//! the repository yet. A hardware capture may extend the fixtures.

#![allow(clippy::unwrap_used)]

use reyin_driver_epl::EplDriver;
use reyin_model::driver::{Driver, ReplyFraming};
use reyin_model::units::Dpi;

#[test]
fn there_is_no_universal_status_query() {
    assert!(EplDriver.status_query().is_none());
    // Calling parse_status without a status query is a programming error.
    assert!(EplDriver.parse_status(b"anything").is_err());
}

#[test]
fn probe_is_uq_terminated_by_a_blank_line() {
    let probe = EplDriver.probe().unwrap();
    // LF-terminated: EPL2 line parsers execute on LF, so a bare `UQ` would
    // never execute on a real printer.
    assert_eq!(probe.request, b"UQ\n");
    // A blank line ends the printout; "\n\n" matches both LF and CRLF output.
    assert_eq!(probe.reply, ReplyFraming::Terminator(b"\n\n"));
    assert_eq!(probe.timeout_ms, 1000);
}

#[test]
fn probe_identifies_known_models() {
    // LP 2844 configuration printout shape (LF lines, blank line at the end).
    let id = EplDriver
        .parse_probe(b"DARKNESS +10\nPRINT SPEED 102 MM/S\nPRINTER MODEL: ZEBRA LP2844\n\n")
        .expect("identification");
    assert_eq!(id.model.as_deref(), Some("LP2844"));
    assert_eq!(id.dpi, Some(Dpi::square(203)));
    assert_eq!(id.firmware, None);
    assert_eq!(id.serial, None);

    // Spaced model name, CRLF printout.
    let id = EplDriver
        .parse_probe(b"DARKNESS  +10\r\nTLP 2844\r\n\r\n")
        .expect("identification");
    assert_eq!(id.model.as_deref(), Some("TLP2844"));

    // G-Series keeps its variant suffix.
    let id = EplDriver
        .parse_probe(b"PRINTER MODEL: GK420D\r\n\r\n")
        .expect("identification");
    assert_eq!(id.model.as_deref(), Some("GK420D"));

    // 3842 and GX430 are 300 dpi.
    let id = EplDriver
        .parse_probe(b"LP3842\n\n")
        .expect("identification");
    assert_eq!(id.dpi, Some(Dpi::square(300)));
    let id = EplDriver.parse_probe(b"GX430\n\n").expect("identification");
    assert_eq!(id.dpi, Some(Dpi::square(300)));
}

#[test]
fn probe_rejects_non_printouts() {
    assert_eq!(EplDriver.parse_probe(b""), None);
    assert_eq!(EplDriver.parse_probe(b"\n\n"), None);
    // Configuration lines without a model token.
    assert_eq!(
        EplDriver.parse_probe(b"DARKNESS +10\nSPEED 102 MM/S\n\n"),
        None
    );
    // A bare model number and a token merely containing one do not identify.
    assert_eq!(EplDriver.parse_probe(b"2844\n\n"), None);
    assert_eq!(EplDriver.parse_probe(b"MAX2844SPEED\n\n"), None);
    // Truncated and binary garbage never identify and never panic.
    assert_eq!(EplDriver.parse_probe(b"LP28"), None);
    assert_eq!(EplDriver.parse_probe(&[0xFF, 0xFE, 0x00, 0x0A, 0x0A]), None);
    assert_eq!(EplDriver.parse_probe(&[0xF0; 4096]), None);
}

#[test]
fn probe_handles_large_printouts_quickly() {
    // A pathological but bounded printout: many lines, model on the last one.
    let mut reply = Vec::new();
    for i in 0..10_000 {
        reply.extend_from_slice(format!("OPTION {i:05} VALUE\r\n").as_bytes());
    }
    reply.extend_from_slice(b"LP2844\n\n");
    let id = EplDriver.parse_probe(&reply).expect("identification");
    assert_eq!(id.model.as_deref(), Some("LP2844"));
}
