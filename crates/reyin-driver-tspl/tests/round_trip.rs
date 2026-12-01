//! Round-trip tests: drive jobs through `TsplDriver`, send the bytes to the
//! `reyin-sim` TSPL device over a real (simulated) transport, and require the
//! emulator to print back the exact fixture raster. The simulator models a
//! zero-is-black printer (it inverts every `BITMAP` payload byte), so with
//! `one-is-black` polarity the expected raster is the bytewise inverse.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use reyin_driver_tspl::TsplDriver;
use reyin_model::capabilities::Features;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::Driver;
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::transport::{DeviceAddress, Transport, TransportKind, TransportProvider};
use reyin_model::units::{Dots, Um};
use reyin_sim::{Emulator, Fault, SimDevice, SimEvent, SimProvider};

const FIXTURES: [&str; 6] = [
    "checkerboard_384x128",
    "text_384x96",
    "lines_1px_384x200",
    "full_black_384x64",
    "empty_384x64",
    "odd_203x37",
];

fn profile_with(driver_options: serde_json::Value) -> DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "tspl".into();
    profile.driver_options = driver_options;
    profile.features |= Features::CONTINUOUS;
    profile
}

fn options(profile: &DeviceProfile, tracking: MediaTracking) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(100),
            // Continuous tracking is only valid on continuous (lengthless) media.
            length: (tracking != MediaTracking::Continuous).then(|| Um::from_mm(150)),
        }),
        media_tracking: Some(tracking),
        ..Default::default()
    }
    .resolve(&TsplDriver.capabilities(profile))
    .expect("options resolve")
}

/// A fresh simulator device speaking TSPL.
fn device(serial: &str) -> SimDevice {
    SimDevice::new(Emulator::Tspl, "tsc-te210", serial)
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

fn encode_page(
    profile: &DeviceProfile,
    opts: &ResolvedOptions,
    width: u32,
    length: u32,
    bands: &[RasterBand<'_>],
    copies: u32,
) -> Vec<u8> {
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies,
        pages: Some(1),
        title: "round-trip".into(),
    };
    let mut encoder = TsplDriver.new_job(profile, &setup).unwrap();
    let page = PageSetup {
        index: 0,
        width: Dots(width),
        length: Dots(length),
        dpi: opts.resolution,
        options: opts.clone(),
        last: true,
    };
    let mut out = Vec::new();
    encoder.begin_job(&mut out).unwrap();
    encoder.begin_page(&page, &mut out).unwrap();
    for band in bands {
        encoder.band(band, &mut out).unwrap();
    }
    encoder.end_page(&page, &mut out).unwrap();
    encoder.end_job(&mut out).unwrap();
    out
}

/// The raster the simulator prints for `data` sent with the given polarity.
/// The simulator models a zero-is-black printer (it inverts every `BITMAP`
/// payload byte) and only touches bits within `width`, so a one-is-black
/// driver produces the bit-inverse image *within the drawable bits*; padding
/// bits of odd-width rows stay 0.
fn expected(polarity: &str, raster: &reyin_fixtures::Raster) -> Vec<u8> {
    let last_mask = if raster.width.is_multiple_of(8) {
        u8::MAX
    } else {
        u8::MAX << (8 - raster.width % 8)
    };
    raster
        .data
        .chunks(raster.stride)
        .flat_map(|row| {
            row.iter().enumerate().map(move |(j, &b)| {
                let mask = if j == raster.stride - 1 {
                    last_mask
                } else {
                    u8::MAX
                };
                if polarity == "one-is-black" {
                    !b & mask
                } else {
                    b & mask
                }
            })
        })
        .collect()
}

#[tokio::test]
async fn fixtures_round_trip_through_the_emulator() {
    for name in FIXTURES {
        let raster = reyin_fixtures::raster(name);
        for polarity in ["zero-is-black", "one-is-black"] {
            for tracking in [
                MediaTracking::Gap,
                MediaTracking::Mark,
                MediaTracking::Continuous,
            ] {
                let profile = profile_with(serde_json::json!({"bitmap_polarity": polarity}));
                let opts = options(&profile, tracking);
                let band = RasterBand {
                    y: 0,
                    rows: raster.height,
                    width: raster.width,
                    stride: raster.stride,
                    data: &raster.data,
                };
                let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[band], 3);
                let provider = SimProvider::new();
                let dev = device(&format!("RT-{name}-{polarity}-{tracking:?}"));
                provider.add(dev.clone());
                let link = open_link(&provider, &dev).await;
                link.write_all(&bytes).await.unwrap();
                let pages = dev.printed();
                assert_eq!(pages.len(), 1, "{name}/{polarity}/{tracking:?}");
                let page = &pages[0];
                assert_eq!(
                    (page.width, page.length),
                    (raster.width, raster.height),
                    "{name}/{polarity}/{tracking:?}"
                );
                assert_eq!(
                    page.raster.as_slice(),
                    expected(polarity, &raster),
                    "raster mismatch for {name}/{polarity}/{tracking:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn multi_band_pages_are_placed_at_their_y() {
    let raster = reyin_fixtures::raster("text_384x96");
    let half = raster.height / 2;
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    let split = half as usize * raster.stride;
    let bands = [
        RasterBand {
            y: 0,
            rows: half,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data[..split],
        },
        RasterBand {
            y: half,
            rows: raster.height - half,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data[split..],
        },
    ];
    let bytes = encode_page(&profile, &opts, raster.width, raster.height, &bands, 1);
    let provider = SimProvider::new();
    let dev = device("MULTIBAND");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    // Feed in small chunks to exercise the emulator's incremental parsing.
    for chunk in bytes.chunks(7) {
        link.write_all(chunk).await.unwrap();
    }
    let pages = dev.printed();
    assert_eq!(pages.len(), 1);
    assert_eq!(*pages[0].raster, raster.data);
}

#[tokio::test]
async fn native_copies_are_reported_by_the_emulator() {
    let raster = reyin_fixtures::raster("empty_384x64");
    for (driver_options, copies, want) in [
        (serde_json::json!({"use_native_copies": true}), 5u32, 5u32),
        (serde_json::json!({"use_native_copies": false}), 5, 1),
    ] {
        let profile = profile_with(driver_options.clone());
        let opts = options(&profile, MediaTracking::Gap);
        let band = RasterBand {
            y: 0,
            rows: raster.height,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data,
        };
        let bytes = encode_page(
            &profile,
            &opts,
            raster.width,
            raster.height,
            &[band],
            copies,
        );
        let provider = SimProvider::new();
        let dev = device(&format!("COPIES-{copies}-{want}"));
        provider.add(dev.clone());
        let link = open_link(&provider, &dev).await;
        link.write_all(&bytes).await.unwrap();
        let pages = dev.printed();
        // The emulator keeps one SimPage per physical label.
        assert_eq!(pages.len() as u32, want, "{driver_options}");
    }
}

#[tokio::test]
async fn settings_commands_feed_cleanly_through_the_emulator() {
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    let mut settings = Vec::new();
    TsplDriver
        .settings_commands(&profile, &opts, &mut settings)
        .unwrap();
    let provider = SimProvider::new();
    let dev = device("SETTINGS");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&settings).await.unwrap();
    assert!(
        !dev.timeline()
            .iter()
            .any(|e| matches!(e, SimEvent::Rejected(_))),
        "settings were rejected: {:?}",
        dev.timeline()
    );
    // Settings alone print nothing.
    assert!(dev.printed().is_empty());
}

#[tokio::test]
async fn allowed_raw_jobs_reach_the_printer_unchanged() {
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    // A complete hand-written TSPL program as a raw job.
    let raw = b"SIZE 25.4 mm,25.4 mm\r\nCLS\r\nBITMAP 0,0,1,1,0,\x7F\r\nPRINT 1\r\n";
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies: 1,
        pages: None,
        title: "raw".into(),
    };
    let mut encoder = TsplDriver.new_job(&profile, &setup).unwrap();
    let mut out = Vec::new();
    encoder.begin_job(&mut out).unwrap();
    encoder.raw(raw, &mut out).unwrap();
    encoder.end_job(&mut out).unwrap();
    assert!(out.ends_with(raw));

    let provider = SimProvider::new();
    let dev = device("RAWJOB");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&out).await.unwrap();
    let pages = dev.printed();
    assert_eq!(pages.len(), 1, "raw job did not print");
    // The raw program prints a 1-byte row at 0x7F with the sim's zero-is-black model.
    assert_eq!((pages[0].width, pages[0].length), (203, 203));
    let raster = pages[0].raster.as_slice();
    assert_eq!(raster[0], 0x80);
    assert!(raster[1..26].iter().all(|&b| b == 0));
    assert_eq!(raster[26], 0);
}

#[tokio::test]
async fn status_query_round_trips_through_the_transport() {
    let driver = TsplDriver;
    let query = driver.status_query().unwrap();
    let provider = SimProvider::new();
    let dev = device("STATUS");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;

    // Healthy printer: 0x00 = idle.
    link.write_all(query.request).await.unwrap();
    let mut buf = [0u8; 1];
    let n = link
        .read(&mut buf, Duration::from_millis(500))
        .await
        .unwrap();
    assert_eq!(n, 1);
    let status = match driver.parse_status(&buf[..n]).unwrap() {
        reyin_model::driver::StatusParse::Complete(s) => s,
        other => panic!("expected complete status, got {other:?}"),
    };
    assert_eq!(status.state, reyin_model::status::PrinterState::Idle);
    assert!(status.reasons.is_empty());

    // Print one label, then run out of paper: bit 0x04.
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    let raster = reyin_fixtures::raster("empty_384x64");
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[band], 1);
    let dev2 = SimDevice::new(Emulator::Tspl, "tsc-te210", "PAPEROUT")
        .with_faults(vec![Fault::PaperOutAfterLabels(1)]);
    provider.add(dev2.clone());
    let link2 = open_link(&provider, &dev2).await;
    link2.write_all(&bytes).await.unwrap();
    assert_eq!(dev2.printed().len(), 1);
    link2.write_all(query.request).await.unwrap();
    let n = link2
        .read(&mut buf, Duration::from_millis(500))
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(buf[0], 0x04);
    let status = match driver.parse_status(&buf[..n]).unwrap() {
        reyin_model::driver::StatusParse::Complete(s) => s,
        other => panic!("expected complete status, got {other:?}"),
    };
    assert_eq!(status.state, reyin_model::status::PrinterState::Stopped);
    assert!(
        status
            .reasons
            .contains(&reyin_model::status::StateReason::MediaEmpty)
    );
    assert!(
        status
            .reasons
            .contains(&reyin_model::status::StateReason::MediaNeeded)
    );
}

#[tokio::test]
async fn cover_open_maps_to_cover_open_reason() {
    let driver = TsplDriver;
    let query = driver.status_query().unwrap();
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::Tspl, "tsc-te210", "COVER").with_faults(vec![
        Fault::CoverOpenAt {
            after_bytes: 0,
            duration: Duration::from_secs(60),
        },
    ]);
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(query.request).await.unwrap();
    let mut buf = [0u8; 1];
    let n = link
        .read(&mut buf, Duration::from_millis(500))
        .await
        .unwrap();
    // The simulator sets head-open and cover-open bits together: 0x41.
    assert_eq!(buf[0], 0x41);
    let status = match driver.parse_status(&buf[..n]).unwrap() {
        reyin_model::driver::StatusParse::Complete(s) => s,
        other => panic!("expected complete status, got {other:?}"),
    };
    assert_eq!(status.state, reyin_model::status::PrinterState::Stopped);
    assert!(
        status
            .reasons
            .contains(&reyin_model::status::StateReason::CoverOpen)
    );
}

#[tokio::test]
async fn probe_round_trips_through_the_transport() {
    let driver = TsplDriver;
    let probe = driver.probe().unwrap();
    let provider = SimProvider::new();
    let dev = device("PROBE");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(probe.request).await.unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16];
    loop {
        let n = link
            .read(&mut chunk, Duration::from_millis(500))
            .await
            .unwrap();
        buf.extend_from_slice(&chunk[..n]);
        if buf.contains(&b'\r') || n == 0 {
            break;
        }
    }
    let id = driver.parse_probe(&buf).expect("identification");
    assert_eq!(id.model.as_deref(), Some("TE210"));
    assert_eq!(id.dpi, None);
}

// ---- Hostile-value gate (spec DRV-6, DRV-8; no firmware coverage) ----

#[path = "../../../tests/corpus/gate.rs"]
mod gate;

#[path = "../../../tests/corpus/framing.rs"]
mod framing;

/// Every corpus value, in Reject and Allow modes plus the bounded property test, leaves
/// the bytes around the graphic block untouched and the job title out of the output; the
/// emulator prints one page per value, rejects nothing and changes no setting. Then
/// `automation_safe` is asserted. The strict reader accounts for every byte of the job (exact
/// framing, separate from the pixel check), and its decoded pixels and the emulator's page
/// both equal the input raster. The default polarity is zero-is-black: the wire bytes are
/// the inverted raster.
#[tokio::test]
async fn hostile_corpus() {
    let (width, rows, stride) = (384u32, 16u32, 48usize);
    let profile = profile_with(serde_json::json!({}));
    let driver = TsplDriver;
    let opts = options(&profile, MediaTracking::Gap);
    let encode = |title: &str, data: &[u8]| {
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: Some(1),
            title: title.into(),
        };
        let mut enc = driver.new_job(&profile, &setup).unwrap();
        let page = PageSetup {
            index: 0,
            width: Dots(width),
            length: Dots(rows),
            dpi: opts.resolution,
            options: opts.clone(),
            last: true,
        };
        let band = RasterBand {
            y: 0,
            rows,
            width,
            stride,
            data,
        };
        let mut out = Vec::new();
        enc.begin_job(&mut out).unwrap();
        enc.begin_page(&page, &mut out).unwrap();
        enc.band(&band, &mut out).unwrap();
        enc.end_page(&page, &mut out).unwrap();
        enc.end_job(&mut out).unwrap();
        out
    };
    let rig = gate::Rig {
        name: "tspl",
        stride,
        rows,
        budget: stride * rows as usize * 2 + 256,
        encode: &encode,
    };
    rig.run_both();
    let checked = framing::check_rasters(
        "tspl",
        &framing::tspl,
        &encode,
        &|raster| raster.iter().map(|b| !b).collect(),
        // One `BITMAP` record of 48 bytes by 16 rows, from the fixture and not from the job.
        &[framing::Block {
            stride: 48,
            rows: 16,
        }],
        &gate::row_rasters(stride, rows),
    );
    assert!(checked >= 100, "tspl: only {checked} rasters");
    for (i, e) in gate::entries_for(gate::Mode::Allow).iter().enumerate() {
        let data = gate::raster_with(&e.value, stride, rows);
        let bytes = encode(&e.value, &data);
        let provider = SimProvider::new();
        let dev = device(&format!("HC-{i}"));
        provider.add(dev.clone());
        let link = open_link(&provider, &dev).await;
        link.write_all(&bytes).await.unwrap();
        let pages = dev.printed();
        assert_eq!(pages.len(), 1, "{}: {pages:?}", e.id);
        assert_eq!((pages[0].width, pages[0].length), (width, rows), "{}", e.id);
        assert_eq!(pages[0].raster.as_slice(), data.as_slice(), "{}", e.id);
        assert!(
            !dev.timeline()
                .iter()
                .any(|ev| matches!(ev, SimEvent::Rejected(_))),
            "{}: {:?}",
            e.id,
            dev.timeline()
        );
        assert_eq!(dev.darkness(), None, "{}: a setting changed", e.id);
    }
    const { assert!(reyin_driver_tspl::AUTOMATION_SAFE) };
    assert!(driver.automation_safe());
}
