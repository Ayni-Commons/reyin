//! Round-trip tests: drive jobs through `EscPosDriver`, send the bytes to the
//! `reyin-sim` ESC/POS device over a real (simulated) transport, and require
//! the emulator to print back the exact fixture raster.

#![allow(clippy::unwrap_used)]

use reyin_driver_escpos::EscPosDriver;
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
use reyin_sim::{Emulator, SimDevice, SimEvent, SimProvider};

// Byte-exact widths: `GS v 0` row widths are whole bytes, so odd-width
// rasters print padded (see `odd_width_pages_pad_to_whole_bytes`).
const FIXTURES: [&str; 6] = [
    "checkerboard_384x128",
    "text_384x96",
    "lines_1px_384x200",
    "full_black_384x64",
    "empty_384x64",
    "escpos_576x200",
];

fn profile_with(driver_options: serde_json::Value) -> DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "escpos".into();
    profile.driver_options = driver_options;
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
    .resolve(&EscPosDriver.capabilities(profile))
    .expect("options resolve")
}

/// A fresh simulator device speaking ESC/POS.
fn device(serial: &str) -> SimDevice {
    SimDevice::new(Emulator::EscPos, "phomemo-m110", serial)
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
    let mut encoder = EscPosDriver.new_job(profile, &setup).unwrap();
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

async fn print_and_check(serial: &str, bytes: &[u8], want: &reyin_fixtures::Raster, context: &str) {
    let provider = SimProvider::new();
    let dev = device(serial);
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(bytes).await.unwrap();
    let pages = dev.printed();
    assert_eq!(pages.len(), 1, "{context}: {pages:?}");
    let page = &pages[0];
    assert_eq!(
        (page.width, page.length),
        (want.width, want.height),
        "{context}"
    );
    assert_eq!(page.raster.as_slice(), want.data, "{context}");
    assert!(
        !dev.timeline()
            .iter()
            .any(|e| matches!(e, SimEvent::Rejected(_))),
        "{context}: {:?}",
        dev.timeline()
    );
}

#[tokio::test]
async fn fixtures_round_trip_through_the_emulator() {
    for name in FIXTURES {
        let raster = reyin_fixtures::raster(name);
        let band = RasterBand {
            y: 0,
            rows: raster.height,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data,
        };
        // Generic, GS v 0, every tracking mode the capabilities offer.
        for (driver_options, tracking, serial) in [
            (serde_json::json!({}), MediaTracking::Gap, "generic-gap"),
            (
                serde_json::json!({}),
                MediaTracking::Continuous,
                "generic-cont",
            ),
        ] {
            let mut profile = profile_with(driver_options);
            profile.features |= Features::CONTINUOUS;
            let opts = options(&profile, tracking);
            let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[band], 1);
            print_and_check(
                &format!("RT-{name}-{serial}"),
                &bytes,
                &raster,
                &format!("{name}/{serial}"),
            )
            .await;
        }
        // Phomemo variant: vendor setup + feed to gap.
        for tracking in [MediaTracking::Gap, MediaTracking::Continuous] {
            let mut profile = profile_with(serde_json::json!({"variant": "phomemo"}));
            profile.features |= Features::CONTINUOUS;
            let opts = options(&profile, tracking);
            let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[band], 1);
            print_and_check(
                &format!("RT-{name}-phomemo-{tracking:?}"),
                &bytes,
                &raster,
                &format!("{name}/phomemo/{tracking:?}"),
            )
            .await;
        }
        // Buffered GS ( L mode, both variants.
        for variant in ["generic", "phomemo"] {
            let profile = profile_with(serde_json::json!({
                "variant": variant,
                "raster_command": "gs-l",
            }));
            let opts = options(&profile, MediaTracking::Gap);
            let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[band], 1);
            print_and_check(
                &format!("RT-{name}-gsl-{variant}"),
                &bytes,
                &raster,
                &format!("{name}/gs-l/{variant}"),
            )
            .await;
        }
    }
}

#[tokio::test]
async fn multi_band_pages_and_split_bands_reconstruct_exactly() {
    let raster = reyin_fixtures::raster("text_384x96");
    let half = raster.height / 2;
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
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    let bytes = encode_page(&profile, &opts, raster.width, raster.height, &bands, 1);
    print_and_check("MULTIBAND", &bytes, &raster, "multiband").await;

    // The same page with a tiny band limit splits into many images; the
    // emulator must still reconstruct the exact raster.
    let profile = profile_with(serde_json::json!({"max_band_rows": 7}));
    let opts = options(&profile, MediaTracking::Gap);
    let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[bands[0]], 1);
    let provider = SimProvider::new();
    let dev = device("SPLIT7");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    // Feed in small chunks to exercise the emulator's incremental parsing.
    for chunk in bytes.chunks(13) {
        link.write_all(chunk).await.unwrap();
    }
    let pages = dev.printed();
    assert_eq!(pages.len(), 1);
    assert_eq!(
        (pages[0].width, pages[0].length),
        (raster.width, half),
        "split page length"
    );
    assert_eq!(pages[0].raster.as_slice(), &raster.data[..split]);
    assert!(!bytes.is_empty());
}

#[tokio::test]
async fn band_gaps_print_blank_rows() {
    // Byte-exact width: GS v 0 row widths are in whole bytes, so a 203-dot
    // fixture would print padded to 208 dots in any ESC/POS printer.
    let raster = reyin_fixtures::raster("text_384x96");
    let first_rows = 10u32;
    let split = first_rows as usize * raster.stride;
    let tail_rows = raster.height - first_rows;
    let gap_rows = 20u32;
    let bands = [
        RasterBand {
            y: 0,
            rows: first_rows,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data[..split],
        },
        RasterBand {
            y: gap_rows + first_rows,
            rows: tail_rows,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data[split..],
        },
    ];
    let total = gap_rows + raster.height;
    let mut profile = profile_with(serde_json::json!({}));
    profile.features |= Features::CONTINUOUS;
    let opts = options(&profile, MediaTracking::Continuous);
    let bytes = encode_page(&profile, &opts, raster.width, total, &bands, 1);
    let provider = SimProvider::new();
    let dev = device("GAPFILL");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&bytes).await.unwrap();
    let pages = dev.printed();
    assert_eq!(pages.len(), 1);
    assert_eq!((pages[0].width, pages[0].length), (raster.width, total));
    let page = pages[0].raster.as_slice();
    let stride = raster.stride;
    // Head and tail match the fixture; the gap rows are blank.
    assert_eq!(&page[..split], &raster.data[..split]);
    assert!(
        page[split..gap_rows as usize * stride]
            .iter()
            .all(|&b| b == 0)
    );
    assert_eq!(
        &page[(gap_rows + first_rows) as usize * stride..],
        &raster.data[split..]
    );
}

#[tokio::test]
async fn wide_page_gs_l_splits_chunks_within_the_16_bit_payload() {
    // 2056 dots = 257 bytes/row: 255 rows would need a 65541-byte `GS ( L`
    // payload, past the 16-bit length field. The encoder must split further
    // (254 + 1 rows) and the emulator must reconstruct the exact raster.
    let width = 2056u32;
    let rows = 255u32;
    let stride = width.div_ceil(8) as usize;
    assert_eq!(stride, 257);
    let mut data = vec![0u8; rows as usize * stride];
    for (i, byte) in data.iter_mut().enumerate() {
        *byte = ((i * 31 + i / stride) % 251) as u8;
    }
    let band = RasterBand {
        y: 0,
        rows,
        width,
        stride,
        data: &data,
    };
    let profile = profile_with(serde_json::json!({"raster_command": "gs-l"}));
    let opts = options(&profile, MediaTracking::Gap);
    let bytes = encode_page(&profile, &opts, width, rows, &[band], 1);
    // Byte-level: every store command's 16-bit payload field matches the
    // header and data that follow it.
    let mut pos = 0;
    let mut stores = 0;
    while let Some(rel) = bytes[pos..]
        .windows(3)
        .position(|w| w == [0x1D, 0x28, 0x4C])
    {
        let p = pos + rel;
        let payload = u16::from_le_bytes([bytes[p + 3], bytes[p + 4]]) as usize;
        if bytes[p + 5..p + 7] == [0x30, 0x70] {
            let x = u16::from_le_bytes([bytes[p + 7], bytes[p + 8]]) as usize;
            let y = u16::from_le_bytes([bytes[p + 9], bytes[p + 10]]) as usize;
            assert_eq!(payload, 6 + x * y, "payload field must match the data");
            assert!(x * y <= u16::MAX as usize - 6, "payload must fit u16");
            stores += 1;
            pos = p + 5 + payload;
        } else {
            // Function 50 (print): fixed 2-byte payload.
            pos = p + 7;
        }
    }
    assert_eq!(stores, 2, "254 + 1 row chunks: {bytes:02X?}");

    let provider = SimProvider::new();
    let dev = device("WIDEGSL");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&bytes).await.unwrap();
    let pages = dev.printed();
    assert_eq!(pages.len(), 1);
    assert_eq!((pages[0].width, pages[0].length), (width, rows));
    assert_eq!(pages[0].raster.as_slice(), data.as_slice());
    assert!(
        !dev.timeline()
            .iter()
            .any(|e| matches!(e, SimEvent::Rejected(_))),
        "wide gs-l page was rejected: {:?}",
        dev.timeline()
    );
}

#[tokio::test]
async fn odd_width_pages_pad_to_whole_bytes() {
    // `GS v 0` counts row width in bytes, so a 203-dot image prints 208 dots
    // wide on every ESC/POS printer; the 5 padding bits are white.
    let raster = reyin_fixtures::raster("odd_203x37");
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[band], 1);
    let provider = SimProvider::new();
    let dev = device("ODDPAD");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&bytes).await.unwrap();
    let pages = dev.printed();
    assert_eq!(pages.len(), 1);
    assert_eq!((pages[0].width, pages[0].length), (208, 37));
    // Row content matches the fixture byte for byte (the fixture's stride
    // already includes white padding bits).
    assert_eq!(pages[0].raster.as_slice(), raster.data.as_slice());
}

#[tokio::test]
async fn receipt_pages_feed_and_cut_through_the_emulator() {
    let raster = reyin_fixtures::raster("checkerboard_384x128");
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let mut profile = profile_with(serde_json::json!({
        "cut": "full",
        "feed_after_dots": 48
    }));
    profile.features |= Features::CUTTER | Features::CONTINUOUS;
    let opts = options(&profile, MediaTracking::Continuous);
    let bytes = encode_page(&profile, &opts, raster.width, raster.height, &[band], 1);
    assert!(
        bytes.windows(3).any(|w| w == [0x1B, 0x4A, 48]),
        "{bytes:02X?}"
    );
    assert!(bytes.ends_with(&[0x1D, 0x56, 0x00]), "{bytes:02X?}");
    print_and_check(
        "RECEIPT",
        &bytes,
        &raster,
        "receipt feed+cut must not disturb the raster",
    )
    .await;
}

#[tokio::test]
async fn settings_commands_feed_cleanly_through_the_emulator() {
    let profile = profile_with(serde_json::json!({"variant": "phomemo"}));
    let opts = options(&profile, MediaTracking::Gap);
    let mut settings = Vec::new();
    EscPosDriver
        .settings_commands(&profile, &opts, &mut settings)
        .unwrap();
    assert_eq!(settings, vec![0x1B, b'N', 0x04, 15]);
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
    // A complete hand-written ESC/POS program as a raw job.
    let raw = [
        0x1Bu8, 0x40, // ESC @
        0x1D, 0x76, 0x30, 0, 1, 0, 1, 0, 0x80, // one black row, 8 dots
        0x1B, 0x4A, 0, // no feed
        0x1D, 0x56, 0, // full cut
    ];
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies: 1,
        pages: None,
        title: "raw".into(),
    };
    let mut encoder = EscPosDriver.new_job(&profile, &setup).unwrap();
    let mut out = Vec::new();
    encoder.begin_job(&mut out).unwrap();
    encoder.raw(&raw, &mut out).unwrap();
    encoder.end_job(&mut out).unwrap();
    assert!(out.ends_with(&raw));

    let provider = SimProvider::new();
    let dev = device("RAWJOB");
    provider.add(dev.clone());
    let link = open_link(&provider, &dev).await;
    link.write_all(&out).await.unwrap();
    let pages = dev.printed();
    assert_eq!(pages.len(), 1, "raw job did not print");
    assert_eq!((pages[0].width, pages[0].length), (8, 1));
    assert_eq!(pages[0].raster.as_slice(), &[0x80]);
}

#[tokio::test]
async fn copies_are_host_side_and_byte_identical() {
    // ESC/POS raster has no native copy command: the encoder emits one page
    // and the engine repeats it, so copies must not change the bytes.
    let raster = reyin_fixtures::raster("empty_384x64");
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let profile = profile_with(serde_json::json!({}));
    let opts = options(&profile, MediaTracking::Gap);
    let one = encode_page(&profile, &opts, raster.width, raster.height, &[band], 1);
    let five = encode_page(&profile, &opts, raster.width, raster.height, &[band], 5);
    assert_eq!(one, five);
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
///
/// The whole gate runs for four generic-variant profiles: the default `GS v 0` raster command and
/// the buffered `GS ( L` store-and-print command (`gs-l`), each as one image and split by a small
/// `max_band_rows`. The expected blocks are written here from the fixture and the option (48
/// bytes by 16 rows, or 5 + 5 + 5 + 1 rows), so the row width, the row count of every image and
/// the number of images do not come from the job. The `GS ( L` length field is checked by the
/// reader against the data it walked. The Phomemo variant is not part of this check.
#[tokio::test]
async fn hostile_corpus() {
    let (width, rows, stride) = (384u32, 16u32, 48usize);
    let whole = vec![framing::Block {
        stride: 48,
        rows: 16,
    }];
    // 16 rows with `max_band_rows` 5: three full images and one of a single row.
    let split: Vec<framing::Block> = [5, 5, 5, 1]
        .into_iter()
        .map(|rows| framing::Block { stride: 48, rows })
        .collect();
    let profiles = [
        ("gs-v-0", serde_json::json!({}), whole.clone()),
        ("gs-l", serde_json::json!({"raster_command": "gs-l"}), whole),
        (
            "gs-v-0, 5 rows per image",
            serde_json::json!({"max_band_rows": 5}),
            split.clone(),
        ),
        (
            "gs-l, 5 rows per image",
            serde_json::json!({"raster_command": "gs-l", "max_band_rows": 5}),
            split,
        ),
    ];
    let driver = EscPosDriver;
    for (label, driver_options, blocks) in profiles {
        let profile = profile_with(driver_options);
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
            name: "escpos",
            stride,
            rows,
            // Each image carries at most 11 bytes of header and 7 of print command.
            budget: stride * rows as usize * 2 + 4 * 18 + 256,
            encode: &encode,
        };
        rig.run_both();
        let checked = framing::check_rasters(
            "escpos",
            &framing::escpos,
            &encode,
            &|raster| raster.to_vec(),
            &blocks,
            &gate::row_rasters(stride, rows),
        );
        assert!(checked >= 100, "escpos ({label}): only {checked} rasters");
        for (i, e) in gate::entries_for(gate::Mode::Allow).iter().enumerate() {
            let data = gate::raster_with(&e.value, stride, rows);
            let bytes = encode(&e.value, &data);
            let provider = SimProvider::new();
            let dev = device(&format!("HC-{i}"));
            provider.add(dev.clone());
            let link = open_link(&provider, &dev).await;
            link.write_all(&bytes).await.unwrap();
            let pages = dev.printed();
            assert_eq!(pages.len(), 1, "{} ({label}): {pages:?}", e.id);
            assert_eq!(
                (pages[0].width, pages[0].length),
                (width, rows),
                "{} ({label})",
                e.id
            );
            assert_eq!(
                pages[0].raster.as_slice(),
                data.as_slice(),
                "{} ({label})",
                e.id
            );
            assert!(
                !dev.timeline()
                    .iter()
                    .any(|ev| matches!(ev, SimEvent::Rejected(_))),
                "{} ({label}): {:?}",
                e.id,
                dev.timeline()
            );
            assert_eq!(
                dev.darkness(),
                None,
                "{} ({label}): a setting changed",
                e.id
            );
        }
    }
    const { assert!(reyin_driver_escpos::AUTOMATION_SAFE) };
    assert!(driver.automation_safe());
}
