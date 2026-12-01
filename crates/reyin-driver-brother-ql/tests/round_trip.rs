//! Round-trip tests: drive a job through `BrotherQlDriver` and feed the bytes
//! to the `reyin-sim` Brother QL emulator, which must reconstruct the exact
//! head-line raster the driver placed (mirrored and aligned per media).

#![allow(clippy::unwrap_used)]

use reyin_driver_brother_ql::{BrotherQlDriver, HEAD_DOTS_720, HEAD_DOTS_1296, media_info};
use reyin_model::capabilities::{Features, IntRange};
use reyin_model::device::DeviceProfile;
use reyin_model::driver::{Driver, JobEncoder};
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::units::{Dots, Dpi, Um};
use reyin_sim::brother::{BrotherAction, BrotherEmulator, BrotherPage};

const FIXTURES: [&str; 6] = [
    "checkerboard_384x128",
    "text_384x96",
    "lines_1px_384x200",
    "full_black_384x64",
    "empty_384x64",
    "odd_203x37",
];

/// A 300 dpi QL profile with 62 mm continuous tape loaded.
fn profile(driver_options: serde_json::Value) -> DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "brother-ql".into();
    profile.driver_options = driver_options;
    profile.media.resolutions = vec![Dpi::square(300)];
    profile.media.max_width_dots = 720;
    profile.features |= Features::CONTINUOUS | Features::CUTTER;
    profile
}

fn options(
    driver: &BrotherQlDriver,
    profile: &DeviceProfile,
    media: MediaSize,
    tracking: MediaTracking,
) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(media),
        media_tracking: Some(tracking),
        ..Default::default()
    }
    .resolve(&driver.capabilities(profile))
    .expect("options resolve")
}

fn encoder(profile: &DeviceProfile, options: &ResolvedOptions, copies: u32) -> Box<dyn JobEncoder> {
    let setup = JobSetup {
        job: JobId::new(),
        options: options.clone(),
        copies,
        pages: Some(1),
        title: "round-trip".into(),
    };
    BrotherQlDriver.new_job(profile, &setup).unwrap()
}

fn page(options: &ResolvedOptions, index: u32, width: u32, length: u32, last: bool) -> PageSetup {
    PageSetup {
        index,
        width: Dots(width),
        length: Dots(length),
        dpi: options.resolution,
        options: options.clone(),
        last,
    }
}

/// Encode one job page and return the bytes.
fn encode_page(
    profile: &DeviceProfile,
    options: &ResolvedOptions,
    page: &PageSetup,
    bands: &[RasterBand<'_>],
    copies: u32,
) -> Vec<u8> {
    let mut enc = encoder(profile, options, copies);
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    enc.begin_page(page, &mut out).unwrap();
    for band in bands {
        enc.band(band, &mut out).unwrap();
    }
    enc.end_page(page, &mut out).unwrap();
    enc.end_job(&mut out).unwrap();
    out
}

/// The expected emulator page: each source row mirrored into the head line
/// per the standard ("the head's dot 0 is at the far edge relative to the
/// label's reading left"), repeated `repeat` times, gaps zero-filled.
///
/// This is an independent implementation of the placement rule: bit `p` of
/// the head line is black iff label dot `margin + width - 1 - p` is black.
#[allow(clippy::too_many_arguments)]
fn expected_page(
    rows: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    head_bytes: usize,
    margin: u32,
    repeat: u32,
    gap: Option<(u32, u32)>,
) -> BrotherPage {
    let mut raster = Vec::new();
    let mut line = vec![0u8; head_bytes];
    let (gap_after, gap_rows) = gap.unwrap_or((u32::MAX, 0));
    for y in 0..height {
        line.fill(0);
        if !rows[y as usize * stride..(y as usize + 1) * stride]
            .iter()
            .all(|&b| b == 0)
        {
            for x in 0..width {
                let bit = rows[y as usize * stride + x as usize / 8] & (0x80 >> (x % 8));
                if bit != 0 {
                    let p = margin + width - 1 - x;
                    line[(p / 8) as usize] |= 0x80 >> (p % 8);
                }
            }
        }
        for _ in 0..repeat {
            raster.extend_from_slice(&line);
        }
        if y == gap_after {
            for _ in 0..gap_rows * repeat {
                raster.extend(std::iter::repeat_n(0u8, head_bytes));
            }
        }
    }
    BrotherPage {
        width_dots: (head_bytes * 8) as u32,
        rows: (height + gap_rows) * repeat,
        raster,
    }
}

fn collect_pages(actions: Vec<BrotherAction>) -> Vec<BrotherPage> {
    actions
        .into_iter()
        .map(|action| match action {
            BrotherAction::Page(page) => page,
            other => panic!("expected a page, got {other:?}"),
        })
        .collect()
}

/// Feed a job to the emulator, one awkward chunk size at a time.
fn print(data: &[u8], head_bytes: usize, chunk: usize) -> Vec<BrotherPage> {
    let mut emulator = BrotherEmulator::new();
    emulator.with_head_bytes(head_bytes);
    let mut actions = Vec::new();
    for part in data.chunks(chunk) {
        actions.extend(emulator.feed(part));
    }
    collect_pages(actions)
}

#[test]
fn fixtures_round_trip_through_the_emulator() {
    let media = MediaSize {
        width: Um::from_mm(62),
        length: None,
    };
    for name in FIXTURES {
        let raster = reyin_fixtures::raster(name);
        for compression in [true, false] {
            for chunk in [1, 7, 4096] {
                let profile = profile(serde_json::json!({"supports_compression": compression}));
                let opts = options(&BrotherQlDriver, &profile, media, MediaTracking::Continuous);
                let band = RasterBand {
                    y: 0,
                    rows: raster.height,
                    width: raster.width,
                    stride: raster.stride,
                    data: &raster.data,
                };
                let page = page(&opts, 0, raster.width, raster.height, true);
                let out = encode_page(&profile, &opts, &page, &[band], 1);
                let pages = print(&out, 90, chunk);
                assert_eq!(pages.len(), 1, "{name}/{compression}/{chunk}");
                let expected = expected_page(
                    &raster.data,
                    raster.width,
                    raster.height,
                    raster.stride,
                    90,
                    12,
                    1,
                    None,
                );
                assert_eq!(pages[0], expected, "{name}/{compression}/{chunk}");
            }
        }
    }
}

#[test]
fn copies_print_one_page_each() {
    let raster = reyin_fixtures::raster("text_384x96");
    let profile = profile(serde_json::json!({}));
    let opts = options(
        &BrotherQlDriver,
        &profile,
        MediaSize {
            width: Um::from_mm(62),
            length: None,
        },
        MediaTracking::Continuous,
    );
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let page = page(&opts, 0, raster.width, raster.height, true);
    let out = encode_page(&profile, &opts, &page, &[band], 3);
    let pages = print(&out, 90, 1024);
    assert_eq!(pages.len(), 3);
    let expected = expected_page(
        &raster.data,
        raster.width,
        raster.height,
        raster.stride,
        90,
        12,
        1,
        None,
    );
    for printed in &pages {
        assert_eq!(*printed, expected);
    }
}

#[test]
fn multi_page_jobs_use_ff_between_pages() {
    let raster = reyin_fixtures::raster("empty_384x64");
    let profile = profile(serde_json::json!({}));
    let opts = options(
        &BrotherQlDriver,
        &profile,
        MediaSize {
            width: Um::from_mm(62),
            length: None,
        },
        MediaTracking::Continuous,
    );
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let mut enc = encoder(&profile, &opts, 1);
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    for index in 0..2 {
        let page = page(&opts, index, raster.width, raster.height, index == 1);
        enc.begin_page(&page, &mut out).unwrap();
        enc.band(&band, &mut out).unwrap();
        enc.end_page(&page, &mut out).unwrap();
    }
    enc.end_job(&mut out).unwrap();
    assert!(out.ends_with(&[0x1A]));
    let pages = print(&out, 90, 1024);
    assert_eq!(pages.len(), 2);
    assert!(pages[0].raster.iter().all(|&b| b == 0));
    assert!(pages[1].raster.iter().all(|&b| b == 0));
}

#[test]
fn band_gaps_are_filled_with_blank_lines() {
    let raster = reyin_fixtures::raster("full_black_384x64");
    let profile = profile(serde_json::json!({}));
    let opts = options(
        &BrotherQlDriver,
        &profile,
        MediaSize {
            width: Um::from_mm(62),
            length: None,
        },
        MediaTracking::Continuous,
    );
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
            y: half + 10,
            rows: raster.height - half,
            width: raster.width,
            stride: raster.stride,
            data: &raster.data[split..],
        },
    ];
    let page = page(&opts, 0, raster.width, raster.height + 10, true);
    let out = encode_page(&profile, &opts, &page, &bands, 1);
    let pages = print(&out, 90, 1024);
    assert_eq!(pages.len(), 1);
    // Independent expectation: rows 0..half, a 10-row gap, then the rest.
    let expected = expected_page(
        &raster.data,
        raster.width,
        raster.height,
        raster.stride,
        90,
        12,
        1,
        Some((half - 1, 10)),
    );
    assert_eq!(pages[0], expected);
    // The gap is all-white.
    let head = 90;
    let gap = &pages[0].raster[half as usize * head..(half as usize + 10) * head];
    assert!(gap.iter().all(|&b| b == 0));
}

#[test]
fn die_cut_media_and_small_tapes_round_trip() {
    for (width_mm, length_mm, margin, head_bytes, head_dots) in [
        (29, Some(90), 207, 90, HEAD_DOTS_720),
        (62, Some(100), 12, 90, HEAD_DOTS_720),
        (
            102,
            Some(150),
            (HEAD_DOTS_1296 - 1169) / 2,
            162,
            HEAD_DOTS_1296,
        ),
    ] {
        let mut profile = profile(serde_json::json!({"head_bytes": head_bytes}));
        profile.media.max_width_dots = head_dots;
        let media = MediaSize {
            width: Um::from_mm(width_mm),
            length: length_mm.map(Um::from_mm),
        };
        let opts = options(&BrotherQlDriver, &profile, media, MediaTracking::Gap);
        let printable = media_info(width_mm as u16, head_dots)
            .unwrap()
            .printable_dots;
        let (width, height) = (printable.min(384), 64);
        let data = vec![0xA5u8; (width as usize).div_ceil(8) * height as usize];
        let stride = (width as usize).div_ceil(8);
        let band = RasterBand {
            y: 0,
            rows: height,
            width,
            stride,
            data: &data,
        };
        let page = page(&opts, 0, width, height, true);
        let out = encode_page(&profile, &opts, &page, &[band], 1);
        let pages = print(&out, head_bytes, 1024);
        assert_eq!(pages.len(), 1, "{width_mm} mm");
        let expected = expected_page(&data, width, height, stride, head_bytes, margin, 1, None);
        assert_eq!(pages[0], expected, "{width_mm} mm");
    }
}

#[test]
fn six_hundred_dpi_sends_each_row_twice() {
    let mut profile = profile(serde_json::json!({"supports_600dpi": true}));
    profile.media.resolutions.push(Dpi { x: 300, y: 600 });
    let media = MediaSize {
        width: Um::from_mm(62),
        length: None,
    };
    let opts = PrintOptions {
        media_size: Some(media),
        media_tracking: Some(MediaTracking::Continuous),
        resolution: Some(Dpi { x: 300, y: 600 }),
        ..Default::default()
    }
    .resolve(&BrotherQlDriver.capabilities(&profile))
    .expect("options resolve");
    let raster = reyin_fixtures::raster("checkerboard_384x128");
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let page = page(&opts, 0, raster.width, raster.height, true);
    let out = encode_page(&profile, &opts, &page, &[band], 1);
    // The ESC i K expanded byte must carry the high-resolution bit.
    let k_pos = out.windows(3).position(|w| w == b"\x1BiK").unwrap();
    assert_eq!(out[k_pos + 3], 0x40);
    // ESC i z raster count is doubled.
    let z_pos = out.windows(3).position(|w| w == b"\x1Biz").unwrap();
    let count = u32::from_le_bytes(out[z_pos + 7..z_pos + 11].try_into().unwrap());
    assert_eq!(count, raster.height * 2);
    let pages = print(&out, 90, 1024);
    assert_eq!(pages.len(), 1);
    let expected = expected_page(
        &raster.data,
        raster.width,
        raster.height,
        raster.stride,
        90,
        12,
        2,
        None,
    );
    assert_eq!(pages[0], expected);
}

#[test]
fn cutter_modes_emit_cut_commands() {
    let mut profile = profile(serde_json::json!({}));
    profile.ranges.darkness = reyin_model::device::DarknessRange {
        min: 0,
        max: 100,
        default: 50,
        native_min: 0,
        native_max: 0,
    };
    let mut opts = options(
        &BrotherQlDriver,
        &profile,
        MediaSize {
            width: Um::from_mm(62),
            length: None,
        },
        MediaTracking::Continuous,
    );
    opts.label_mode = reyin_model::options::LabelMode::Cutter;
    opts.cut_every = Some(2);
    let band = RasterBand {
        y: 0,
        rows: 1,
        width: 8,
        stride: 1,
        data: &[0xFF],
    };
    let page = page(&opts, 0, 8, 1, true);
    let out = encode_page(&profile, &opts, &page, &[band], 1);
    assert!(out.windows(4).any(|w| w == b"\x1BiM\x40"), "{out:02x?}");
    assert!(out.windows(4).any(|w| w == b"\x1BiA\x02"), "{out:02x?}");
    assert!(
        out.windows(4).any(|w| w == b"\x1BiK\x08"),
        "cut-at-end bit missing: {out:02x?}"
    );
}

#[test]
fn unsupported_and_hostile_input_is_rejected() {
    let profile = profile(serde_json::json!({}));
    let opts = options(
        &BrotherQlDriver,
        &profile,
        MediaSize {
            width: Um::from_mm(62),
            length: None,
        },
        MediaTracking::Continuous,
    );
    let band = RasterBand {
        y: 0,
        rows: 1,
        width: 8,
        stride: 1,
        data: &[0xFF],
    };

    // A band wider than the printable area.
    let mut enc = encoder(&profile, &opts, 1);
    let first = page(&opts, 0, 8, 1, true);
    let mut out = Vec::new();
    enc.begin_page(&first, &mut out).unwrap();
    let wide_data = [0xFFu8; 88];
    let error = enc
        .band(
            &RasterBand {
                y: 0,
                rows: 1,
                width: 697,
                stride: 88,
                data: &wide_data,
            },
            &mut out,
        )
        .unwrap_err();
    assert_eq!(error.code, reyin_model::ErrorCode::EUnsupportedOption);

    // Overlapping bands.
    let mut enc = encoder(&profile, &opts, 1);
    let mut out = Vec::new();
    enc.begin_page(&first, &mut out).unwrap();
    enc.band(&band, &mut out).unwrap();
    let error = enc
        .band(&RasterBand { y: 0, ..band }, &mut out)
        .unwrap_err();
    assert_eq!(error.code, reyin_model::ErrorCode::EInvalidDocument);

    // A band outside a page.
    let mut enc = encoder(&profile, &opts, 1);
    let error = enc.band(&band, &mut Vec::new()).unwrap_err();
    assert_eq!(error.code, reyin_model::ErrorCode::EInvalidDocument);

    // A page taller than the raster line cap.
    let mut enc = encoder(&profile, &opts, 1);
    let huge = page(&opts, 0, 8, 40_000, true);
    let error = enc.begin_page(&huge, &mut Vec::new()).unwrap_err();
    assert_eq!(error.code, reyin_model::ErrorCode::EDocumentTooLarge);

    // A page wider than the media's printable area.
    let mut enc = encoder(&profile, &opts, 1);
    let wide = page(&opts, 0, 697, 1, true);
    let error = enc.begin_page(&wide, &mut Vec::new()).unwrap_err();
    assert_eq!(error.code, reyin_model::ErrorCode::EUnsupportedOption);

    // 600 dpi without the option.
    let mut hi = opts.clone();
    hi.resolution = Dpi { x: 300, y: 600 };
    let mut enc = encoder(&profile, &opts, 1);
    let hi_page = page(&hi, 0, 8, 1, true);
    let error = enc.begin_page(&hi_page, &mut Vec::new()).unwrap_err();
    assert_eq!(error.code, reyin_model::ErrorCode::EUnsupportedOption);

    // Raw passthrough is unsupported in raster mode.
    let mut enc = encoder(&profile, &opts, 1);
    let error = enc.raw(b"\x1Biz", &mut Vec::new()).unwrap_err();
    assert_eq!(error.code, reyin_model::ErrorCode::EUnsupportedOption);
}

#[test]
fn page_state_errors_do_not_corrupt_the_next_page() {
    let profile = profile(serde_json::json!({}));
    let opts = options(
        &BrotherQlDriver,
        &profile,
        MediaSize {
            width: Um::from_mm(62),
            length: None,
        },
        MediaTracking::Continuous,
    );
    let band = RasterBand {
        y: 0,
        rows: 1,
        width: 8,
        stride: 1,
        data: &[0xFF],
    };
    let mut enc = encoder(&profile, &opts, 1);
    let first = page(&opts, 0, 8, 1, false);
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    enc.begin_page(&first, &mut out).unwrap();
    enc.band(&band, &mut out).unwrap();
    enc.end_page(&first, &mut out).unwrap();
    // A second end_page without a matching begin_page is an error but
    // leaves the encoder usable for the next page.
    assert!(enc.end_page(&first, &mut out).is_err());
    let last = page(&opts, 1, 8, 1, true);
    enc.begin_page(&last, &mut out).unwrap();
    enc.band(&band, &mut out).unwrap();
    enc.end_page(&last, &mut out).unwrap();
    enc.end_job(&mut out).unwrap();
    let pages = print(&out, 90, 1024);
    assert_eq!(pages.len(), 2);
}

#[test]
fn speed_and_darkness_ranges_are_passed_through() {
    let mut profile = profile(serde_json::json!({}));
    profile.ranges.speed_ips_x10 = IntRange {
        min: 20,
        max: 60,
        default: 40,
    };
    let caps = BrotherQlDriver.capabilities(&profile);
    assert_eq!(
        caps.speed_ips_x10,
        IntRange {
            min: 20,
            max: 60,
            default: 40
        }
    );
}

// ---- Hostile-value gate (spec DRV-6, DRV-7, DRV-8; no firmware coverage) ----

#[path = "../../../tests/corpus/gate.rs"]
mod gate;

#[path = "../../../tests/corpus/framing.rs"]
mod framing;

/// Every corpus value, in Reject and Allow modes plus the bounded property test, changes
/// only the raster block of a Brother QL job and never the job title bytes; the emulator
/// prints exactly the hostile raster as one page. Then `automation_safe` is asserted. The
/// strict reader accounts for every byte of the job (every operand of the page commands, the
/// `g` length byte against the payload it walked, PackBits including literal runs), separate
/// from the pixel check, checks the page's line width and line count against the fixture
/// geometry (90-byte head lines, 16 of them) written in this test and not read from the job, and
/// its decoded head lines equal the placement `expected_page` computes, which does not use the
/// driver's placement helper, for rasters with content at every row index.
#[test]
fn hostile_corpus() {
    let media = MediaSize {
        width: Um::from_mm(62),
        length: None,
    };
    let (width, rows, stride) = (384u32, 16u32, 48usize);
    for compression in [true, false] {
        let profile = profile(serde_json::json!({"supports_compression": compression}));
        let opts = options(&BrotherQlDriver, &profile, media, MediaTracking::Continuous);
        let encode = |title: &str, data: &[u8]| {
            let setup = JobSetup {
                job: JobId::new(),
                options: opts.clone(),
                copies: 1,
                pages: Some(1),
                title: title.into(),
            };
            let mut enc = BrotherQlDriver.new_job(&profile, &setup).unwrap();
            let page = page(&opts, 0, width, rows, true);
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
            name: "brother-ql",
            stride,
            rows,
            // Per-row raster framing (3 bytes) on top of the data.
            budget: stride * rows as usize * 2 + rows as usize * 4 + 256,
            encode: &encode,
        };
        rig.run_both();
        let checked = framing::check_rasters(
            "brother-ql",
            &|job| framing::brother(job, framing::RowForm::Ql, Some(90)),
            &encode,
            &|raster| expected_page(raster, width, rows, stride, 90, 12, 1, None).raster,
            // One page of 16 head lines of 90 bytes (`head_bytes` 90 in the reader above).
            &[framing::Block {
                stride: 90,
                rows: 16,
            }],
            &gate::row_rasters(stride, rows),
        );
        assert!(
            checked >= 100,
            "brother-ql (compression {compression}): only {checked} rasters"
        );
        for e in gate::entries_for(gate::Mode::Allow) {
            let data = gate::raster_with(&e.value, stride, rows);
            let pages = print(&encode(&e.value, &data), 90, 7);
            assert_eq!(pages.len(), 1, "{}", e.id);
            let expected = expected_page(&data, width, rows, stride, 90, 12, 1, None);
            assert_eq!(pages[0], expected, "{} ({compression})", e.id);
        }
    }
    const { assert!(reyin_driver_brother_ql::AUTOMATION_SAFE) };
    assert!(BrotherQlDriver.automation_safe());
}

// ---- PackBits rows: every `M 02` row is valid PackBits (no plain fallback) ----

/// Independent PackBits decoder for the tests below. Strict: a run that crosses
/// the end of the payload is an error.
fn unpack(payload: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < payload.len() {
        let header = payload[at] as i8;
        at += 1;
        match header {
            0..=127 => {
                let end = at + header as usize + 1;
                let run = payload.get(at..end).ok_or("literal run past the end")?;
                out.extend_from_slice(run);
                at = end;
            }
            -127..=-1 => {
                let byte = *payload.get(at).ok_or("repeat run past the end")?;
                out.extend(std::iter::repeat_n(byte, (1 - i16::from(header)) as usize));
                at += 1;
            }
            -128 => {}
        }
    }
    Ok(out)
}

/// The `g` payloads of a job, in order, found by walking the command stream.
/// Panics on a byte it does not know, so the framing is checked as well.
fn g_payloads(data: &[u8]) -> Vec<(usize, Vec<u8>)> {
    let mut rows = Vec::new();
    let mut at = 0;
    while at < data.len() {
        match data[at..] {
            [0, ..] | [0x5A, ..] | [0x0C | 0x1A, ..] => at += 1,
            [0x1B, 0x40, ..] | [0x4D, _, ..] => at += 2,
            [0x1B, 0x69, 0x7A, ..] => at += 13,
            [0x1B, 0x69, 0x64, ..] => at += 5,
            [0x1B, 0x69, 0x4D | 0x41 | 0x4B | 0x61, ..] => at += 4,
            [0x67, 0x00, len, ..] => {
                let end = at + 3 + len as usize;
                rows.push((at, data[at + 3..end].to_vec()));
                at = end;
            }
            ref other => panic!("unexpected byte {:#04x} at {at}", other[0]),
        }
    }
    rows
}

/// Assert that every `g` row of a compressed job is PackBits that decodes to
/// exactly one head line. The length byte is not checked independently; it is
/// only trusted while walking the declared framing in `g_payloads`.
fn assert_rows_are_packbits(data: &[u8], head_bytes: usize, what: &str) -> usize {
    let rows = g_payloads(data);
    assert!(!rows.is_empty(), "{what}: no rows");
    for (at, payload) in &rows {
        let decoded = unpack(payload).unwrap_or_else(|e| panic!("{what} @{at}: {e}"));
        assert_eq!(decoded.len(), head_bytes, "{what} @{at}");
    }
    rows.len()
}

/// A full-width row built from a corpus value: the value's bytes tiled across the
/// row, each byte forced to differ from the one before so the row has no runs.
fn tiled_row(value: &str, stride: usize) -> Vec<u8> {
    let src = value.as_bytes();
    let mut row = Vec::with_capacity(stride);
    for i in 0..stride {
        let mut byte = if src.is_empty() {
            0xAA
        } else {
            src[i % src.len()]
        };
        if row.last() == Some(&byte) {
            byte = !byte;
        }
        row.push(byte);
    }
    row
}

/// Encode a job whose rows are all `row`, with compression on.
fn encode_rows(media_mm: i32, head_bytes: usize, width: u32, row: &[u8], rows: u32) -> Vec<u8> {
    let mut profile =
        profile(serde_json::json!({"head_bytes": head_bytes, "supports_compression": true}));
    profile.media.max_width_dots = (head_bytes * 8) as u32;
    let media = MediaSize {
        width: Um::from_mm(media_mm),
        length: None,
    };
    let opts = options(&BrotherQlDriver, &profile, media, MediaTracking::Continuous);
    let stride = row.len();
    let data: Vec<u8> = (0..rows).flat_map(|_| row.iter().copied()).collect();
    let band = RasterBand {
        y: 0,
        rows,
        width,
        stride,
        data: &data,
    };
    let page = page(&opts, 0, width, rows, true);
    encode_page(&profile, &opts, &page, &[band], 1)
}

/// The widest 720-dot media (62 mm, 696 printable dots): a row whose head line has
/// no runs does not compress. It must leave as one literal run of 91 bytes
/// (header 89), never as 90 plain bytes, and the emulator must print one page.
#[test]
fn incompressible_row_on_the_widest_media_is_one_literal_run() {
    let row: Vec<u8> = (0..87)
        .map(|i| if i % 2 == 0 { 0xAA } else { 0x55 })
        .collect();
    let out = encode_rows(62, 90, 696, &row, 4);
    let rows = g_payloads(&out);
    assert_eq!(rows.len(), 4);
    for (_, payload) in &rows {
        assert_eq!(payload.len(), 91);
        assert_eq!(payload[0], 89);
    }
    assert_rows_are_packbits(&out, 90, "62 mm alternating");
    assert_eq!(print(&out, 90, 7).len(), 1);
    // The raster the emulator reconstructs is the placed row, byte for byte.
    let expected = expected_page(
        &[row.clone(), row.clone(), row.clone(), row].concat(),
        696,
        4,
        87,
        90,
        12,
        1,
        None,
    );
    assert_eq!(print(&out, 90, 4096)[0], expected);
}

/// Every corpus value, as a full-width row without runs, on every media width
/// and both head widths: each `M 02` row decodes to exactly `head_bytes` and the
/// emulator prints exactly one page that equals the placed raster. Media padding
/// can make some of these rows compress, so the literal count below is an
/// aggregate only; literal coverage comes from the dedicated 62 mm test and the
/// helper unit tests.
#[test]
fn every_compressed_row_is_packbits_for_every_corpus_value_and_width() {
    let mut literal_rows = 0usize;
    for (media_mm, head_bytes) in [(12, 90), (29, 90), (62, 90), (62, 162), (102, 162)] {
        let head_dots = (head_bytes * 8) as u32;
        let info = media_info(media_mm as u16, head_dots).unwrap();
        let width = info.printable_dots;
        let stride = (width as usize).div_ceil(8);
        for e in gate::entries_for(gate::Mode::Allow) {
            let row = tiled_row(&e.value, stride);
            let out = encode_rows(media_mm, head_bytes, width, &row, 3);
            let what = format!("{} {media_mm} mm head {head_bytes}", e.id);
            assert_rows_are_packbits(&out, head_bytes, &what);
            literal_rows += g_payloads(&out)
                .iter()
                .filter(|(_, p)| p.len() >= head_bytes)
                .count();
            let data = [row.clone(), row.clone(), row].concat();
            let pages = print(&out, head_bytes, 7);
            assert_eq!(pages.len(), 1, "{what}");
            let expected = expected_page(
                &data,
                width,
                3,
                stride,
                head_bytes,
                info.left_margin_dots,
                1,
                None,
            );
            assert_eq!(pages[0], expected, "{what}");
        }
    }
    // Aggregate only: not every width is claimed to use the literal path.
    assert!(literal_rows > 0, "no corpus row exercised the literal path");
}

/// A mutant that sends the incompressible row plain again (the old behaviour) is
/// caught by both checks: the PackBits walk and the emulator comparison.
#[test]
fn plain_row_mutant_is_caught() {
    let row: Vec<u8> = (0..87)
        .map(|i| if i % 2 == 0 { 0xAA } else { 0x55 })
        .collect();
    let good = encode_rows(62, 90, 696, &row, 2);
    let (at, payload) = g_payloads(&good).remove(0);
    // Mutate: replace the first row by the head line itself, length 90.
    let mut line = vec![0u8; 90];
    let info = media_info(62, HEAD_DOTS_720).unwrap();
    reyin_driver_brother_ql::place_row(&mut line, &row, 696, &info);
    let mut mutant = good[..at].to_vec();
    mutant.extend_from_slice(&[0x67, 0x00, 90]);
    mutant.extend_from_slice(&line);
    mutant.extend_from_slice(&good[at + 3 + payload.len()..]);
    let walked = std::panic::catch_unwind(|| assert_rows_are_packbits(&mutant, 90, "mutant"));
    assert!(walked.is_err(), "the PackBits check missed the plain row");
    let data = [row.clone(), row].concat();
    let expected = expected_page(&data, 696, 2, 87, 90, 12, 1, None);
    // The emulator either refuses the row (the helper panics on an error action) or
    // prints a different page.
    let printed = std::panic::catch_unwind(|| print(&mutant, 90, 4096));
    assert!(
        printed.map_or(true, |pages| pages.first() != Some(&expected)),
        "the emulator printed the plain row as the expected page"
    );
}
