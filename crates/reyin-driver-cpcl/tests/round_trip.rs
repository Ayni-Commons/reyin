//! Round-trip tests: drive jobs through `CpclDriver`, send the bytes to the
//! `reyin-sim` CPCL device over a real (simulated) transport, and require the
//! emulator to print back the exact fixture raster. Fixtures run at 2-inch
//! (384 dots) and 3-inch (576 dots) widths, in gap (GAP-SENSE) and journal
//! (continuous) modes, with both `CG` (binary) and `EG` (hex) graphics.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use reyin_driver_cpcl::CpclDriver;
use reyin_model::capabilities::Features;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::{Driver, ReplyFraming};
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::status::{PrinterState, StateReason};
use reyin_model::testing::test_profile;
use reyin_model::transport::{DeviceAddress, Transport, TransportKind, TransportProvider};
use reyin_model::units::{Dots, Um};
use reyin_sim::{Emulator, Fault, SimDevice, SimEvent, SimProvider};

/// 2-inch (384) and 3-inch (576) heads at 203 dpi, plus an odd width.
const FIXTURES: [&str; 7] = [
    "checkerboard_384x128",
    "text_384x96",
    "lines_1px_384x200",
    "full_black_384x64",
    "empty_384x64",
    "odd_203x37",
    "escpos_576x200",
];

fn profile_with(driver_options: serde_json::Value) -> DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "cpcl".into();
    profile.driver_options = driver_options;
    profile.features |= Features::CONTINUOUS | Features::MARK_SENSOR;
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
    .resolve(&CpclDriver.capabilities(profile))
    .expect("options resolve")
}

/// A fresh simulator device speaking CPCL.
fn device(serial: &str) -> SimDevice {
    SimDevice::new(Emulator::Cpcl, "cpcl-sim", serial)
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
    let mut encoder = CpclDriver.new_job(profile, &setup).unwrap();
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

/// Read exactly one reply according to `framing` (bounded by
/// [`reyin_model::driver::MAX_REPLY_BYTES`] inside `complete_len`).
async fn read_framed(link: &dyn Transport, framing: &ReplyFraming) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 64];
    loop {
        if let Some(n) = framing.complete_len(&buf).expect("sane framing") {
            buf.truncate(n);
            return buf;
        }
        let read = link
            .read(&mut chunk, Duration::from_millis(500))
            .await
            .unwrap();
        assert!(read > 0, "timed out waiting for a reply, have {buf:02X?}");
        buf.extend_from_slice(&chunk[..read]);
    }
}

#[tokio::test]
async fn fixtures_round_trip_through_the_emulator() {
    for name in FIXTURES {
        let raster = reyin_fixtures::raster(name);
        for graphics in ["cg", "eg"] {
            for tracking in [
                MediaTracking::Gap,
                MediaTracking::Mark,
                MediaTracking::Continuous,
            ] {
                let profile = profile_with(serde_json::json!({"graphics": graphics}));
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
                let dev = device(&format!("RT-{name}-{graphics}-{tracking:?}"));
                provider.add(dev.clone());
                let link = open_link(&provider, &dev).await;
                link.write_all(&bytes).await.unwrap();
                let pages = dev.printed();
                // The emulator keeps one SimPage per physical label.
                assert_eq!(pages.len(), 3, "{name}/{graphics}/{tracking:?}");
                let page = &pages[0];
                assert_eq!(
                    (page.width, page.length),
                    (raster.width, raster.height),
                    "{name}/{graphics}/{tracking:?}"
                );
                assert_eq!(
                    page.raster.as_slice(),
                    raster.data.as_slice(),
                    "raster mismatch for {name}/{graphics}/{tracking:?}"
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
    // Feed in small chunks to exercise the emulator's incremental parsing,
    // including CG binary payloads split across writes.
    for chunk in bytes.chunks(7) {
        link.write_all(chunk).await.unwrap();
    }
    let pages = dev.printed();
    assert_eq!(pages.len(), 1);
    assert_eq!(*pages[0].raster, raster.data);
}

#[tokio::test]
async fn journal_sessions_omit_form_and_track_by_length() {
    // Continuous stock: the session must not contain FORM, and the printed
    // page length is whatever the session header declared.
    let raster = reyin_fixtures::raster("lines_1px_384x200");
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Continuous);
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[band], 1);
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("JOURNAL\r\n"), "{text}");
    assert!(!text.contains("FORM\r\n"), "{text}");

    let provider = SimProvider::new();
    let dev = device("JOURNAL");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&bytes).await.unwrap();
    let pages = dev.printed();
    assert_eq!(pages.len(), 1);
    assert_eq!((pages[0].width, pages[0].length), (384, 200));
    assert_eq!(*pages[0].raster, raster.data);
}

#[tokio::test]
async fn allowed_raw_jobs_reach_the_printer_unchanged() {
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    // A complete hand-written CPCL session as a raw job.
    let raw = b"! 0 203 203 4 1\r\nPAGE-WIDTH 16\r\nEG 1 4 0 0 F0F0F0F0\r\nPRINT\r\n";
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies: 1,
        pages: None,
        title: "raw".into(),
    };
    let mut encoder = CpclDriver.new_job(&profile, &setup).unwrap();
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
    assert_eq!((pages[0].width, pages[0].length), (16, 4));
    // 16-dot rows: the 8-bit graphic lands in the high byte of each row.
    let expected = [0xF0, 0x00].repeat(4);
    assert_eq!(pages[0].raster.as_slice(), expected.as_slice());
}

#[tokio::test]
async fn identify_commands_feed_cleanly_through_the_emulator() {
    let mut out = Vec::new();
    CpclDriver.identify_commands(&mut out).unwrap();
    let provider = SimProvider::new();
    let dev = device("IDENTIFY");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&out).await.unwrap();
    assert!(
        !dev.timeline()
            .iter()
            .any(|e| matches!(e, SimEvent::Rejected(_))),
        "identify was rejected: {:?}",
        dev.timeline()
    );
    // The session prints one (blank) label.
    assert_eq!(dev.printed().len(), 1);
}

#[tokio::test]
async fn status_query_round_trips_through_the_transport() {
    let driver = CpclDriver;
    let query = driver.status_query().unwrap();
    let provider = SimProvider::new();
    let dev = device("STATUS");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;

    // Healthy printer: the simulator does not implement `device.status` and
    // answers an empty quoted value, which the driver treats as "no fault".
    link.write_all(query.request).await.unwrap();
    let reply = read_framed(link.as_ref(), &query.reply).await;
    let status = match driver.parse_status(&reply).unwrap() {
        reyin_model::driver::StatusParse::Complete(s) => s,
        other => panic!("expected complete status, got {other:?}"),
    };
    assert_eq!(status.state, PrinterState::Idle);
    assert!(status.reasons.is_empty());

    // Print one label, then run out of paper. The model-appropriate SGD key
    // (`media.status`) reports it; the same parser maps "out" to MediaEmpty.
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
    let dev2 = SimDevice::new(Emulator::Cpcl, "cpcl-sim", "PAPEROUT")
        .with_faults(vec![Fault::PaperOutAfterLabels(1)]);
    provider.add(dev2.clone());
    let link2 = open_link(&provider, &dev2).await;
    link2.write_all(&bytes).await.unwrap();
    assert_eq!(dev2.printed().len(), 1);
    link2
        .write_all(b"! U1 getvar \"media.status\"\r\n")
        .await
        .unwrap();
    let reply = read_framed(link2.as_ref(), &query.reply).await;
    let status = match driver.parse_status(&reply).unwrap() {
        reyin_model::driver::StatusParse::Complete(s) => s,
        other => panic!("expected complete status, got {other:?}"),
    };
    assert_eq!(status.state, PrinterState::Stopped);
    assert!(status.reasons.contains(&StateReason::MediaEmpty));
    assert!(status.reasons.contains(&StateReason::MediaNeeded));
}

#[tokio::test]
async fn head_open_round_trips_through_the_sgd_media_and_latch_keys() {
    let driver = CpclDriver;
    let query = driver.status_query().unwrap();
    let provider = SimProvider::new();
    let dev = device("COVER").with_faults(vec![Fault::CoverOpenAt {
        after_bytes: 0,
        duration: Duration::from_secs(60),
    }]);
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    for (request, expected) in [
        (
            b"! U1 getvar \"head.latch\"\r\n".as_slice(),
            (PrinterState::Stopped, true),
        ),
        (
            b"! U1 getvar \"media.status\"\r\n",
            (PrinterState::Idle, false),
        ),
    ] {
        link.write_all(request).await.unwrap();
        let reply = read_framed(link.as_ref(), &query.reply).await;
        let status = match driver.parse_status(&reply).unwrap() {
            reyin_model::driver::StatusParse::Complete(s) => s,
            other => panic!("expected complete status, got {other:?}"),
        };
        assert_eq!(status.state, expected.0, "{request:?}");
        assert_eq!(
            status.reasons.contains(&StateReason::CoverOpen),
            expected.1,
            "{request:?} -> {status:?}"
        );
    }
}

#[tokio::test]
async fn probe_round_trips_through_the_transport() {
    let driver = CpclDriver;
    let probe = driver.probe().unwrap();
    let provider = SimProvider::new();
    let dev = device("PROBE");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(probe.request).await.unwrap();
    let reply = read_framed(link.as_ref(), &probe.reply).await;
    let id = driver.parse_probe(&reply).expect("identification");
    assert_eq!(id.model, None);
    assert_eq!(id.dpi, None);
    assert_eq!(reply, b"\"CPCL\"", "simulator languages reply changed");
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
/// both equal the input raster.
#[tokio::test]
async fn hostile_corpus() {
    let (width, rows, stride) = (384u32, 16u32, 48usize);
    let profile = profile_with(serde_json::json!({}));
    let driver = CpclDriver;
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
        name: "cpcl",
        stride,
        rows,
        budget: stride * rows as usize * 2 + 256,
        encode: &encode,
    };
    rig.run_both();
    let checked = framing::check_rasters(
        "cpcl",
        &framing::cpcl,
        &encode,
        &|raster| raster.to_vec(),
        // One `CG` record of 48 bytes by 16 rows, from the fixture and not from the job.
        &[framing::Block {
            stride: 48,
            rows: 16,
        }],
        &gate::row_rasters(stride, rows),
    );
    assert!(checked >= 100, "cpcl: only {checked} rasters");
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
    const { assert!(reyin_driver_cpcl::AUTOMATION_SAFE) };
    assert!(driver.automation_safe());
}
