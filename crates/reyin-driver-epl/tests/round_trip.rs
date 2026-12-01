//! Round-trip tests: drive jobs through `EplDriver`, send the bytes to the
//! `reyin-sim` EPL device over a real (simulated) transport, and require the
//! emulator to print back the exact fixture raster. The simulator models a
//! zero-is-black printer (it inverts every `GW` payload byte), so with
//! `one-is-black` polarity the expected raster is the bytewise inverse.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use reyin_driver_epl::EplDriver;
use reyin_model::capabilities::Features;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::Driver;
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::transport::{DeviceAddress, Transport, TransportKind, TransportProvider};
use reyin_model::units::{Dots, Dpi, Um};
use reyin_sim::{Emulator, SimDevice, SimEvent, SimProvider};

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
    profile.driver = "epl".into();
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
    .resolve(&EplDriver.capabilities(profile))
    .expect("options resolve")
}

/// A fresh simulator device speaking EPL2.
fn device(serial: &str) -> SimDevice {
    SimDevice::new(Emulator::Epl, "zebra-lp2844-203", serial)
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
    let mut encoder = EplDriver.new_job(profile, &setup).unwrap();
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
/// The simulator models a zero-is-black printer (it inverts every `GW`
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
                assert_eq!(pages.len(), 3, "{name}/{polarity}/{tracking:?}");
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
async fn gap_mark_and_continuous_forms_all_print() {
    let raster = reyin_fixtures::raster("empty_384x64");
    for (tracking, form) in [
        (MediaTracking::Gap, "Q64,16"),
        (MediaTracking::Mark, "Q64,B24+0"),
        (MediaTracking::Continuous, "Q64,0"),
    ] {
        let profile = profile_with(serde_json::json!({}));
        let opts = options(&profile, tracking);
        let band = RasterBand {
            y: 0,
            rows: raster.height,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data,
        };
        let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[band], 1);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains(form), "{tracking:?}: {text}");
        let provider = SimProvider::new();
        let dev = device(&format!("FORM-{tracking:?}"));
        provider.add(dev.clone());
        let link = open_link(&provider, &dev).await;
        link.write_all(&bytes).await.unwrap();
        assert_eq!(dev.printed().len(), 1, "{tracking:?}");
    }
}

#[tokio::test]
async fn image_offsets_shift_the_printed_raster() {
    // A 48-dot-wide black band on a 96-dot page, shifted 5 mm right and
    // 1 mm down at 203 dpi (40 / 8 dots). Bands beyond the page reject
    // (unit-tested), so the round-trip covers a band that fits.
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    let mut shifted_opts = opts.clone();
    shifted_opts.media_left_offset = Um::from_mm(5);
    shifted_opts.media_top_offset = Um::from_mm(1);
    let data = [0xFFu8; 6 * 64];
    let band = RasterBand {
        y: 0,
        rows: 64,
        width: 48,
        stride: 6,
        data: &data,
    };
    let bytes = encode_page(&profile, &shifted_opts, 96, 96, &[band], 1);
    let provider = SimProvider::new();
    let dev = device("OFFSET");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&bytes).await.unwrap();
    let pages = dev.printed();
    assert_eq!(pages.len(), 1);
    assert_eq!((pages[0].width, pages[0].length), (96, 96));
    let stride = 96 / 8;
    let raster = &pages[0].raster;
    assert_eq!(raster.len(), stride * 96);
    // 40 dots = 5 whole bytes at x=0; the 64-row band lands at GW y=8, so
    // rows 8..72 are black and rows below it stay blank.
    for y in 0..96usize {
        for byte in 0..stride {
            let want = u8::from((8..72).contains(&y) && (5..11).contains(&byte)) * 0xFF;
            assert_eq!(raster[y * stride + byte], want, "row {y} byte {byte}");
        }
    }
}

#[tokio::test]
async fn line_mode_jobs_feed_cleanly_through_the_emulator() {
    let raster = reyin_fixtures::raster("empty_384x64");
    let profile = profile_with(serde_json::json!({"line_mode": true}));
    let opts = options(&profile, MediaTracking::Gap);
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[band], 1);
    assert!(bytes.starts_with(b"\x1bEPL2\nN\n"), "{bytes:02X?}");
    let provider = SimProvider::new();
    let dev = device("LINEMODE");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&bytes).await.unwrap();
    assert_eq!(dev.printed().len(), 1);
}

#[tokio::test]
async fn settings_commands_feed_cleanly_through_the_emulator() {
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    let mut settings = Vec::new();
    EplDriver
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
    // A complete hand-written EPL2 program as a raw job. The simulator draws
    // GW payload inverted (zero-is-black model): 0x7F inverts to 0x80 = one
    // black dot at x=0.
    let raw = b"q203\nQ812,16\nGW0,0,26,1,\x7F\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\nP1\n";
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies: 1,
        pages: None,
        title: "raw".into(),
    };
    let mut encoder = EplDriver.new_job(&profile, &setup).unwrap();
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
    assert_eq!((pages[0].width, pages[0].length), (203, 812));
    assert_eq!(pages[0].raster[0], 0x80);
    assert!(pages[0].raster[1..].iter().all(|&b| b == 0));
}

#[tokio::test]
async fn copies_above_65535_repeat_p_without_resending_raster() {
    let raster = [0u8; 1];
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    let band = RasterBand {
        y: 0,
        rows: 1,
        width: 8,
        stride: 1,
        data: &raster,
    };
    let bytes = encode_page(&profile, &opts, 8, 1, &[band], 70_000);
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(text.matches("GW0,0,1,1,").count(), 1, "{text}");
    assert!(text.ends_with("P65535\nP4465\n"), "{text}");

    let provider = SimProvider::new();
    let dev = device("MANYCOPIES");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&bytes).await.unwrap();
    // `printed()` keeps the most recent pages only; dropped ones are counted.
    assert_eq!(dev.printed().len(), reyin_sim::MAX_KEPT_PAGES);
    assert_eq!(
        dev.printed().len() as u64 + dev.pages_dropped(),
        70_000,
        "every P set must print without resending the raster"
    );
}

#[tokio::test]
async fn probe_round_trips_through_the_transport() {
    let probe = EplDriver.probe().unwrap();
    // The request carries the LF terminator: EPL2 line parsers execute on LF.
    assert_eq!(probe.request, b"UQ\n");
    let provider = SimProvider::new();
    let dev = device("PROBE");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(probe.request).await.unwrap();
    // Read until the printout's blank-line terminator arrives.
    let mut buf = Vec::new();
    let mut chunk = [0u8; 64];
    loop {
        let n = link
            .read(&mut chunk, Duration::from_millis(500))
            .await
            .unwrap();
        buf.extend_from_slice(&chunk[..n]);
        if n == 0 || buf.windows(2).any(|w| w == b"\n\n") {
            break;
        }
    }
    let id = EplDriver.parse_probe(&buf).expect("identification");
    assert_eq!(id.model.as_deref(), Some("LP2844"));
    assert_eq!(id.dpi, Some(Dpi::square(203)));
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
    let driver = EplDriver;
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
        name: "epl",
        stride,
        rows,
        budget: stride * rows as usize * 2 + 256,
        encode: &encode,
    };
    rig.run_both();
    let checked = framing::check_rasters(
        "epl",
        &framing::epl,
        &encode,
        &|raster| raster.iter().map(|b| !b).collect(),
        // One `GW` record of 48 bytes by 16 rows, from the fixture and not from the job.
        &[framing::Block {
            stride: 48,
            rows: 16,
        }],
        &gate::row_rasters(stride, rows),
    );
    assert!(checked >= 100, "epl: only {checked} rasters");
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
    const { assert!(reyin_driver_epl::AUTOMATION_SAFE) };
    assert!(driver.automation_safe());
}
