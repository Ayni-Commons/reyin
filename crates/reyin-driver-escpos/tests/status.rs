//! Status, paper-sensor, offline-cause and probe tests through the public
//! `Driver` API, including transport round-trips against `reyin-sim`.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use reyin_driver_escpos::{EscPosDriver, parse_offline_causes, parse_paper_sensor};
use reyin_model::driver::{Driver, Identity, StatusParse};
use reyin_model::status::{PrinterState, StateReason};
use reyin_model::transport::{DeviceAddress, Transport, TransportKind, TransportProvider};
use reyin_sim::{Emulator, Fault, SimDevice, SimProvider};

fn parse(reply: &[u8]) -> reyin_model::status::PrinterStatus {
    match EscPosDriver.parse_status(reply).unwrap() {
        StatusParse::Complete(s) => s,
        StatusParse::NeedMore => panic!("expected a complete status"),
    }
}

#[test]
fn idle_byte_is_idle() {
    // The byte the reference emulator replies to DLE EOT 1: 0x12.
    let s = parse(&[0x12]);
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.is_empty());
    assert_eq!(s.batch_remaining, None);
    assert!(!s.page_completed);
    assert_eq!(s.raw.as_deref(), Some(&[0x12][..]));
}

#[test]
fn offline_bit_stops_with_offline_reason() {
    let s = parse(&[0x1A]); // 0x12 | bit 3
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::Offline));
    assert_eq!(s.reasons.len(), 1);
}

#[test]
fn empty_reply_needs_more_and_extra_bytes_are_tolerated() {
    assert_eq!(
        EscPosDriver.parse_status(b"").ok(),
        Some(StatusParse::NeedMore)
    );
    let s = parse(&[0x12, 0x00]);
    assert_eq!(s.state, PrinterState::Idle);
}

#[test]
fn framing_bits_are_validated() {
    use reyin_model::error::ErrorCode;
    // Bit 1 and bit 4 are fixed to 1, bit 7 to 0; anything else is not an
    // ESC/POS status byte and must not read as "idle".
    for bad in [0x00u8, 0x10, 0x02, 0x92, 0xFF, 0x11] {
        let error = EscPosDriver.parse_status(&[bad]).unwrap_err();
        assert_eq!(error.code, ErrorCode::ETransportPipe, "{bad:#04X}");
    }
}

#[test]
fn offline_causes_cover_and_paper_end() {
    let s = parse_offline_causes(0x12).unwrap();
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.is_empty());

    // DLE EOT 2: bit 2 = cover open.
    let s = parse_offline_causes(0x16).unwrap();
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::CoverOpen));

    // DLE EOT 2: bit 5 = stopped by paper end.
    let s = parse_offline_causes(0x32).unwrap();
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::MediaEmpty));

    // Both together.
    let s = parse_offline_causes(0x36).unwrap();
    assert_eq!(s.state, PrinterState::Stopped);
    assert_eq!(s.reasons.len(), 2);

    assert_eq!(parse_offline_causes(0x00), None);
    assert_eq!(parse_offline_causes(0x80), None);
}

#[test]
fn paper_sensor_end_and_near_end() {
    let s = parse_paper_sensor(0x12).unwrap();
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.is_empty());

    // DLE EOT 4: bits 5–6 = paper end (the simulator's paper-out reply).
    let s = parse_paper_sensor(0x72).unwrap();
    assert_eq!(s.state, PrinterState::Stopped);
    assert_eq!(s.reasons.len(), 1);
    assert!(s.reasons.contains(&StateReason::MediaEmpty));

    // DLE EOT 4: bits 2–3 = paper near end, a warning only.
    let s = parse_paper_sensor(0x1E).unwrap();
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.contains(&StateReason::MediaLow));

    assert_eq!(parse_paper_sensor(0x01), None);
    assert_eq!(parse_paper_sensor(0xF2), None);
}

#[test]
fn probe_parses_model_names_and_the_fallback_reply() {
    let id = EscPosDriver.parse_probe(b"TM-T88VI\0").unwrap();
    assert_eq!(id.model.as_deref(), Some("TM-T88VI"));
    assert_eq!(
        id,
        Identity {
            model: Some("TM-T88VI".into()),
            ..Default::default()
        }
    );

    // The DLE EOT 1 fallback reply shape: any framed status byte means
    // "ESC/POS likely, model unknown".
    let id = EscPosDriver.parse_probe(&[0x12]).unwrap();
    assert_eq!(id, Identity::default());
}

#[test]
fn probe_rejects_garbage() {
    assert_eq!(EscPosDriver.parse_probe(b""), None);
    assert_eq!(EscPosDriver.parse_probe(b"\0"), None);
    assert_eq!(EscPosDriver.parse_probe(b" \0"), None);
    assert_eq!(EscPosDriver.parse_probe(b"MO\x01\0"), None);
    assert_eq!(EscPosDriver.parse_probe(b"no terminator"), None);
    assert_eq!(EscPosDriver.parse_probe(&[0x00, 0x12]), None);
    assert_eq!(EscPosDriver.parse_probe(&[0x92]), None);
    assert_eq!(EscPosDriver.parse_probe(&[0x12, 0x12]), None);
}

async fn open_link(provider: &SimProvider, dev: &SimDevice) -> Box<dyn Transport> {
    let addr = DeviceAddress {
        kind: TransportKind::Sim,
        address: dev.address(),
    };
    provider
        .open(&addr, &Default::default())
        .await
        .expect("open sim link")
}

async fn ask(link: &dyn Transport, query: &[u8]) -> Vec<u8> {
    link.write_all(query).await.unwrap();
    let mut buf = vec![0u8; 64];
    let n = link
        .read(&mut buf, Duration::from_millis(500))
        .await
        .unwrap();
    buf.truncate(n);
    buf
}

#[tokio::test]
async fn status_query_round_trips_through_the_transport() {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::EscPos, "phomemo-m110", "STATUS");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;

    // Healthy printer: DLE EOT 1 replies 0x12 (idle).
    let query = EscPosDriver.status_query().unwrap();
    let reply = ask(&*link, query.request).await;
    assert_eq!(reply, [0x12]);
    let s = parse(&reply);
    assert_eq!(s.state, PrinterState::Idle);
    assert!(s.reasons.is_empty());

    // Cover open is visible on DLE EOT 2 (bit 2); paper end on DLE EOT 4
    // (bits 5–6). These second-level queries are what
    // `driver_options.two_status_queries` profiles will send once the driver
    // contract grows a multi-query status API; the parsers are already final.
    let reply = ask(&*link, b"\x10\x04\x02").await;
    assert_eq!(reply, [0x12]);
    let dev_cover = SimDevice::new(Emulator::EscPos, "phomemo-m110", "COVER").with_faults(vec![
        Fault::CoverOpenAt {
            after_bytes: 0,
            duration: Duration::from_secs(60),
        },
    ]);
    provider.add(dev_cover.clone());
    let link_cover = open_link(&provider, &dev_cover).await;
    let reply = ask(&*link_cover, b"\x10\x04\x02").await;
    assert_eq!(reply, [0x16]);
    let s = parse_offline_causes(reply[0]).unwrap();
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::CoverOpen));

    // Paper out after one label: DLE EOT 4 replies 0x72. Print a tiny label
    // first — the fault fires when the label physically prints.
    let dev_paper = SimDevice::new(Emulator::EscPos, "phomemo-m110", "PAPER")
        .with_faults(vec![Fault::PaperOutAfterLabels(1)]);
    provider.add(dev_paper.clone());
    let link_paper = open_link(&provider, &dev_paper).await;
    let tiny_label = [
        0x1B, 0x40, // ESC @
        0x1D, 0x76, 0x30, 0, 1, 0, 1, 0, 0xFF, // one black row, 8 dots
        0x1D, 0x0C, // GS FF
    ];
    link_paper.write_all(&tiny_label).await.unwrap();
    assert_eq!(dev_paper.printed().len(), 1);
    let reply = ask(&*link_paper, b"\x10\x04\x04").await;
    assert_eq!(reply, [0x72]);
    let s = parse_paper_sensor(reply[0]).unwrap();
    assert_eq!(s.state, PrinterState::Stopped);
    assert!(s.reasons.contains(&StateReason::MediaEmpty));
}

#[tokio::test]
async fn probe_round_trips_through_the_transport() {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::EscPos, "phomemo-m110", "PROBE");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;

    let probe = EscPosDriver.probe().unwrap();
    let reply = ask(&*link, probe.request).await;
    let id = EscPosDriver.parse_probe(&reply).unwrap();
    assert_eq!(id.model.as_deref(), Some("REYIN ESC/POS SIM"));
}
