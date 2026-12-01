//! Round-trip tests: drive a job through `DymoDriver` and feed the bytes to the
//! `reyin-sim` lw4 emulator through the transport, which must print back the
//! exact fixture raster. Also: the `ESC A` status round trip, including the
//! paper-out byte the emulator sends after a `PaperOutAfterLabels` fault.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use reyin_driver_dymo::DymoDriver;
use reyin_model::capabilities::Features;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::{Driver, StatusParse};
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::transport::{DeviceAddress, TransportKind, TransportProvider};
use reyin_model::units::{Dots, Dpi, Um};
use reyin_sim::{Emulator, Fault, SimDevice, SimProvider};

const FIXTURES: [&str; 6] = [
    "checkerboard_384x128",
    "text_384x96",
    "lines_1px_384x200",
    "full_black_384x64",
    "empty_384x64",
    "odd_203x37",
];

const RESOLUTIONS: [Dpi; 2] = [Dpi { x: 300, y: 300 }, Dpi { x: 300, y: 600 }];

/// A test profile shaped like a LabelWriter 450 (672-dot head, 300 dpi).
fn profile() -> DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "dymo".into();
    profile.driver_options = serde_json::json!({"generation": "lw4"});
    profile.media.resolutions = vec![Dpi::square(300), Dpi { x: 300, y: 600 }];
    profile.media.max_width_dots = 672;
    profile.features |= Features::CONTINUOUS;
    profile
}

fn options(profile: &DeviceProfile, tracking: MediaTracking) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(28),
            // Continuous tracking is only valid on continuous (lengthless) media.
            length: (tracking != MediaTracking::Continuous).then(|| Um::from_mm(89)),
        }),
        media_tracking: Some(tracking),
        ..Default::default()
    }
    .resolve(&DymoDriver.capabilities(profile))
    .expect("options resolve")
}

fn page(options: &ResolvedOptions, width: u32, length: u32, index: u32) -> PageSetup {
    PageSetup {
        index,
        width: Dots(width),
        length: Dots(length),
        dpi: options.resolution,
        options: options.clone(),
        last: true,
    }
}

/// Encode one page holding `bands`.
fn encode_page(
    profile: &DeviceProfile,
    page: &PageSetup,
    bands: &[RasterBand<'_>],
    copies: u32,
) -> Vec<u8> {
    let setup = JobSetup {
        job: JobId::new(),
        options: page.options.clone(),
        copies,
        pages: Some(1),
        title: "round-trip".into(),
    };
    let mut encoder = DymoDriver.new_job(profile, &setup).unwrap();
    let mut out = Vec::new();
    encoder.begin_job(&mut out).unwrap();
    encoder.begin_page(page, &mut out).unwrap();
    for band in bands {
        encoder.band(band, &mut out).unwrap();
    }
    encoder.end_page(page, &mut out).unwrap();
    encoder.end_job(&mut out).unwrap();
    out
}

fn device() -> (SimProvider, SimDevice) {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::DymoLw4, "dymo-lw450", "SN1").with_dpi(300);
    provider.add(dev.clone());
    (provider, dev)
}

async fn open(
    provider: &SimProvider,
    dev: &SimDevice,
) -> Box<dyn reyin_model::transport::Transport> {
    provider
        .open(
            &DeviceAddress {
                kind: TransportKind::Sim,
                address: dev.address(),
            },
            &Default::default(),
        )
        .await
        .expect("open")
}

/// Feed `bytes` to a fresh lw4 device in 7-byte chunks and return the printed page.
async fn print(bytes: &[u8]) -> reyin_sim::SimPage {
    let (provider, dev) = device();
    let link = open(&provider, &dev).await;
    for chunk in bytes.chunks(7) {
        link.write_all(chunk).await.expect("write");
    }
    let pages = dev.printed();
    assert_eq!(pages.len(), 1, "expected exactly one printed page");
    pages.into_iter().next().unwrap()
}

#[tokio::test]
async fn fixtures_round_trip_through_the_emulator() {
    for name in FIXTURES {
        let raster = reyin_fixtures::raster(name);
        for dpi in RESOLUTIONS {
            for tracking in [MediaTracking::Gap, MediaTracking::Continuous] {
                let profile = profile();
                let opts = options(&profile, tracking);
                let mut page = page(&opts, raster.width, raster.height, 0);
                page.dpi = dpi;
                let band = RasterBand {
                    y: 0,
                    rows: raster.height,
                    width: raster.width,
                    stride: raster.stride,
                    data: &raster.data,
                };
                let bytes = encode_page(&profile, &page, &[band], 3);
                let printed = print(&bytes).await;
                // The lw4 raster is byte-granular: the emulator's page width is
                // the row stride in bytes times 8.
                assert_eq!(
                    (printed.width, printed.length),
                    (raster.width.div_ceil(8) * 8, raster.height),
                    "{name}/{dpi:?}/{tracking:?}"
                );
                assert_eq!(
                    &*printed.raster, &raster.data,
                    "raster mismatch for {name}/{dpi:?}/{tracking:?}"
                );
                assert_eq!(printed.dpi, 300);
            }
        }
    }
}

#[tokio::test]
async fn multi_band_pages_are_placed_at_their_y() {
    let raster = reyin_fixtures::raster("text_384x96");
    let half = raster.height / 2;
    let profile = profile();
    let opts = options(&profile, MediaTracking::Gap);
    let page = page(&opts, raster.width, raster.height, 0);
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
    let bytes = encode_page(&profile, &page, &bands, 1);
    let printed = print(&bytes).await;
    assert_eq!(&*printed.raster, &raster.data);
}

#[tokio::test]
async fn gapped_bands_print_blank_rows_at_their_y() {
    // Rows the bands skip are emitted as blank raster rows, so the printed
    // page has white space between the bands (regression: y used to be
    // ignored and bands printed back-to-back).
    let profile = profile();
    let opts = options(&profile, MediaTracking::Gap);
    let width = 384; // 48 bytes, a whole number of bytes per row
    let page = page(&opts, width, 6, 0);
    let top = [0xFFu8; 48 * 2]; // rows 0..2 black
    let bottom = [0xFFu8; 48 * 2]; // rows 4..6 black
    let bands = [
        RasterBand {
            y: 0,
            rows: 2,
            width,
            stride: 48,
            data: &top,
        },
        RasterBand {
            y: 4,
            rows: 2,
            width,
            stride: 48,
            data: &bottom,
        },
    ];
    let bytes = encode_page(&profile, &page, &bands, 1);
    let printed = print(&bytes).await;
    let mut expected = vec![0xFFu8; 48 * 2];
    expected.extend_from_slice(&[0x00u8; 48 * 2]);
    expected.extend_from_slice(&[0xFFu8; 48 * 2]);
    assert_eq!(&*printed.raster, &expected);
    assert_eq!(printed.length, 6);
}

#[tokio::test]
async fn copies_are_host_side_page_repetition() {
    let raster = reyin_fixtures::raster("empty_384x64");
    let profile = profile();
    let opts = options(&profile, MediaTracking::Gap);
    let page = page(&opts, raster.width, raster.height, 0);
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let bytes = encode_page(&profile, &page, &[band], 3);
    // The lw4 command set has no copies command: the host repeats the page.
    let (provider, dev) = device();
    let link = open(&provider, &dev).await;
    for _ in 0..3 {
        link.write_all(&bytes).await.expect("write");
    }
    let pages = dev.printed();
    assert_eq!(pages.len(), 3);
    for printed in &pages {
        assert_eq!(&*printed.raster, &raster.data);
    }
}

// `open` hands back a `Box<dyn Transport>` and there is no blanket
// `Transport for Box<T>` impl, so the helper borrows the box itself.
#[allow(clippy::borrowed_box)]
async fn read_reply(link: &Box<dyn reyin_model::transport::Transport>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 64];
    loop {
        let n = link
            .read(&mut buf, Duration::from_millis(100))
            .await
            .expect("read");
        if n == 0 {
            return out;
        }
        out.extend_from_slice(&buf[..n]);
    }
}

#[tokio::test]
async fn status_round_trip_idle_and_paper_out() {
    let (provider, dev) = device();
    let link = open(&provider, &dev).await;
    let query = DymoDriver.status_query().unwrap();
    link.write_all(query.request).await.expect("write");
    let reply = read_reply(&link).await;
    assert_eq!(reply, [0x00]);
    match DymoDriver.parse_status(&reply).unwrap() {
        StatusParse::Complete(status) => {
            assert_eq!(status.state, reyin_model::status::PrinterState::Idle);
        }
        other => panic!("expected a complete status, got {other:?}"),
    }

    // Paper runs out after one label; the next ESC A reply has bit 5 set.
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::DymoLw4, "dymo-lw450", "SN2")
        .with_dpi(300)
        .with_faults(vec![Fault::PaperOutAfterLabels(1)]);
    provider.add(dev.clone());
    let link = open(&provider, &dev).await;
    let raster = reyin_fixtures::raster("empty_384x64");
    let profile = profile();
    let opts = options(&profile, MediaTracking::Gap);
    let page = page(&opts, raster.width, raster.height, 0);
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    link.write_all(&encode_page(&profile, &page, &[band], 1))
        .await
        .expect("write");
    assert_eq!(dev.printed().len(), 1);
    let query = DymoDriver.status_query().unwrap();
    link.write_all(query.request).await.expect("write");
    let reply = read_reply(&link).await;
    assert_eq!(reply, [0x20]);
    match DymoDriver.parse_status(&reply).unwrap() {
        StatusParse::Complete(status) => {
            assert_eq!(status.state, reyin_model::status::PrinterState::Stopped);
            assert!(
                status
                    .reasons
                    .contains(&reyin_model::status::StateReason::MediaEmpty)
            );
        }
        other => panic!("expected a complete status, got {other:?}"),
    }
}

// ---- Hostile-value gate (spec DRV-6, DRV-7, DRV-8; no firmware coverage) ----

#[path = "../../../tests/corpus/gate.rs"]
mod gate;

#[path = "../../../tests/corpus/framing.rs"]
mod framing;

/// Every corpus value, in Reject and Allow modes plus the bounded property test, changes
/// only the raster block of a Dymo job and never the job title bytes; the emulator prints
/// one page of the right size and exactly the input raster. Then `automation_safe` is
/// asserted. The strict reader accounts for every byte of the job (exact framing, separate
/// from the pixel check), including the `SYN`/`ETB` row form of each row, and its decoded
/// pixels equal the input raster.
#[tokio::test]
async fn hostile_corpus() {
    let (width, rows, stride) = (320u32, 16u32, 40usize);
    let profile = profile();
    let opts = options(&profile, MediaTracking::Gap);
    let encode = |title: &str, data: &[u8]| {
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: Some(1),
            title: title.into(),
        };
        let mut enc = DymoDriver.new_job(&profile, &setup).unwrap();
        let page = page(&opts, width, rows, 0);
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
        name: "dymo",
        stride,
        rows,
        // Per-line framing on top of the data; blank lines may use a shorter form.
        budget: stride * rows as usize * 2 + rows as usize * 4 + 256,
        encode: &encode,
    };
    rig.run_both();
    let checked = framing::check_rasters(
        "dymo",
        &framing::dymo,
        &encode,
        &|raster| raster.to_vec(),
        // `ESC D 40` and 16 row records (`SYN` or `ETB`), from the fixture and not from the job.
        &[framing::Block {
            stride: 40,
            rows: 16,
        }],
        &gate::row_rasters(stride, rows),
    );
    assert!(checked >= 100, "dymo: only {checked} rasters");
    for e in gate::entries_for(gate::Mode::Allow) {
        let data = gate::raster_with(&e.value, stride, rows);
        let page = print(&encode(&e.value, &data)).await;
        assert_eq!(page.length as u32, rows, "{}", e.id);
        assert_eq!(page.raster.as_slice(), data.as_slice(), "{}", e.id);
    }
    const { assert!(reyin_driver_dymo::AUTOMATION_SAFE) };
    assert!(DymoDriver.automation_safe());
}
