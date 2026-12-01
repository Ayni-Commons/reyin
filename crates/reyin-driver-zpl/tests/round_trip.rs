//! Round-trip tests: drive a job through `ZplDriver` and feed the bytes to the
//! `reyin-sim` ZPL emulator, which must print back the exact fixture raster.

#![allow(clippy::unwrap_used)]

use reyin_driver_zpl::{Compression, ZplDriver};
use reyin_model::ErrorCode;
use reyin_model::capabilities::{Features, IntRange};
use reyin_model::device::DeviceProfile;
use reyin_model::driver::{Driver, JobEncoder};
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::units::{Dots, Um};
use reyin_sim::zpl::{ZplAction, ZplEmulator};

const FIXTURES: [&str; 6] = [
    "checkerboard_384x128",
    "text_384x96",
    "lines_1px_384x200",
    "full_black_384x64",
    "empty_384x64",
    "odd_203x37",
];

fn profile_with(compression: &str) -> DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "zpl".into();
    profile.driver_options = serde_json::json!({"compression": compression});
    profile.features |= Features::CONTINUOUS;
    profile
}

fn options(
    driver: &ZplDriver,
    profile: &DeviceProfile,
    tracking: MediaTracking,
) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(100),
            // Continuous tracking is only valid on continuous (lengthless) media.
            length: (tracking != MediaTracking::Continuous).then(|| Um::from_mm(150)),
        }),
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
    ZplDriver.new_job(profile, &setup).unwrap()
}

fn page(options: &ResolvedOptions, width: u32, length: u32) -> PageSetup {
    PageSetup {
        index: 0,
        width: Dots(width),
        length: Dots(length),
        dpi: options.resolution,
        options: options.clone(),
        last: true,
    }
}

fn encode_page(
    profile: &DeviceProfile,
    options: &ResolvedOptions,
    width: u32,
    length: u32,
    bands: &[RasterBand<'_>],
    copies: u32,
) -> Vec<u8> {
    let mut enc = encoder(profile, options, copies);
    let page = page(options, width, length);
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    enc.begin_page(&page, &mut out).unwrap();
    for band in bands {
        enc.band(band, &mut out).unwrap();
    }
    enc.end_page(&page, &mut out).unwrap();
    enc.end_job(&mut out).unwrap();
    out
}

/// Encode one page holding `bands` and return the emulator's actions.
fn print_page(
    profile: &DeviceProfile,
    options: &ResolvedOptions,
    width: u32,
    length: u32,
    bands: &[RasterBand<'_>],
    copies: u32,
) -> Vec<ZplAction> {
    let out = encode_page(profile, options, width, length, bands, copies);
    ZplEmulator::new().feed(&out)
}

fn one_format(actions: &[ZplAction]) -> &reyin_sim::zpl::ZplFormat {
    assert_eq!(actions.len(), 1, "expected exactly one format: {actions:?}");
    match &actions[0] {
        ZplAction::Format(f) => f,
        other => panic!("expected a format, got {other:?}"),
    }
}

#[test]
fn fixtures_round_trip_through_the_emulator() {
    for name in FIXTURES {
        let raster = reyin_fixtures::raster(name);
        for compression in ["z64", "hex"] {
            for tracking in [
                MediaTracking::Gap,
                MediaTracking::Mark,
                MediaTracking::Continuous,
            ] {
                let profile = profile_with(compression);
                let driver = ZplDriver;
                let opts = options(&driver, &profile, tracking);
                let band = RasterBand {
                    y: 0,
                    rows: raster.height,
                    width: raster.width,
                    stride: raster.stride,
                    data: &raster.data,
                };
                let actions = print_page(&profile, &opts, raster.width, raster.height, &[band], 3);
                let format = one_format(&actions);
                assert_eq!(
                    (format.width, format.length),
                    (raster.width, raster.height),
                    "{name}/{compression}/{tracking:?}"
                );
                assert_eq!(
                    format.raster, raster.data,
                    "raster mismatch for {name}/{compression}/{tracking:?}"
                );
                assert_eq!(format.copies, 3, "{name}/{compression}/{tracking:?}");
            }
        }
    }
}

#[test]
fn multi_band_pages_are_placed_at_their_y() {
    let raster = reyin_fixtures::raster("text_384x96");
    let half = raster.height / 2;
    let profile = profile_with("hex");
    let driver = ZplDriver;
    let opts = options(&driver, &profile, MediaTracking::Gap);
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
    let actions = print_page(&profile, &opts, raster.width, raster.height, &bands, 1);
    let format = one_format(&actions);
    assert_eq!(format.raster, raster.data);
}

#[test]
fn native_copies_can_be_disabled() {
    let raster = reyin_fixtures::raster("empty_384x64");
    let mut profile = profile_with("z64");
    profile.driver_options = serde_json::json!({"use_native_copies": false});
    let driver = ZplDriver;
    let opts = options(&driver, &profile, MediaTracking::Gap);
    let band = RasterBand {
        y: 0,
        rows: raster.height,
        width: raster.width,
        stride: raster.stride,
        data: &raster.data,
    };
    let actions = print_page(&profile, &opts, raster.width, raster.height, &[band], 5);
    let format = one_format(&actions);
    // ^PQ1: the host repeats the page itself instead.
    assert_eq!(format.copies, 1);
}

#[test]
fn raw_passthrough_lands_inside_the_page() {
    let raster = reyin_fixtures::raster("empty_384x64");
    let profile = profile_with("hex");
    let opts = options(&ZplDriver, &profile, MediaTracking::Gap);
    let page = page(&opts, raster.width, raster.height);
    let mut enc = encoder(&profile, &opts, 1);
    let mut out = Vec::new();
    enc.begin_page(&page, &mut out).unwrap();
    enc.raw(b"^FO10,10^FDhello^FS", &mut out).unwrap();
    // A forbidden command is rejected before any bytes reach the printer.
    let mut rejected = Vec::new();
    assert!(enc.raw(b"~SD15", &mut rejected).is_err());
    assert!(rejected.is_empty());
    enc.end_page(&page, &mut out).unwrap();
    // The emulator records unknown-but-valid commands and must not error.
    let actions = ZplEmulator::new().feed(&out);
    let format = one_format(&actions);
    assert!(format.raster.iter().all(|&b| b == 0));
}

#[test]
fn full_raw_jobs_outside_a_page_on_the_allow_list_pass_unchanged() {
    let profile = profile_with("hex");
    let opts = options(&ZplDriver, &profile, MediaTracking::Gap);
    let mut enc = encoder(&profile, &opts, 1);
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    let raw = b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,F0^FS^XZ";
    enc.raw(raw, &mut out).unwrap();
    assert_eq!(out, raw);
    // The emulator prints the plain format back.
    let actions = ZplEmulator::new().feed(&out);
    assert_eq!(one_format(&actions).raster, vec![0xF0]);
}

#[test]
fn full_raw_jobs_with_commands_off_the_allow_list_are_refused_whole() {
    let profile = profile_with("hex");
    let opts = options(&ZplDriver, &profile, MediaTracking::Gap);
    let mut enc = encoder(&profile, &opts, 1);
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    // What this test used to assert passing: tilde commands and a prefix change.
    let error = enc
        .raw(b"~SD15^CC!^xa^FO10,10^FDhello^FS^XZ^", &mut out)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::EUnsupportedOption);
    assert!(out.is_empty());
}

#[test]
fn split_raw_command_prefixes_are_rejected_inside_a_page() {
    let profile = profile_with("hex");
    let opts = options(&ZplDriver, &profile, MediaTracking::Gap);
    let page = page(&opts, 8, 1);
    let mut enc = encoder(&profile, &opts, 1);
    let mut out = Vec::new();
    enc.begin_page(&page, &mut out).unwrap();
    let page_header_len = out.len();
    for fragment in [&b"^"[..], &b"^X"[..], &b"^x"[..], &b"^C"[..]] {
        let mut chunk = Vec::new();
        let error = enc.raw(fragment, &mut chunk).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
        assert!(chunk.is_empty());
    }
    assert_eq!(out.len(), page_header_len);
}

#[test]
fn padded_bands_are_repacked_for_every_compression() {
    let data = [
        0xA5, 0xFF, 0xDE, 0xAD, // Row 0: padding bits and bytes must be dropped.
        0x5A, 0x7F, 0xBE, 0xEF, // Row 1: only the high bit of byte 1 is in width.
    ];
    let band = RasterBand {
        y: 0,
        rows: 2,
        width: 9,
        stride: 4,
        data: &data,
    };
    for compression in ["z64", "hex"] {
        let profile = profile_with(compression);
        let opts = options(&ZplDriver, &profile, MediaTracking::Gap);
        let out = encode_page(&profile, &opts, 9, 2, &[band], 1);
        let text = String::from_utf8(out).unwrap();
        let kind = Compression::from_option(compression).unwrap().field_kind();
        assert!(
            text.contains(&format!("^GF{kind},4,4,2,")),
            "packed ^GF header missing for {compression}: {text}"
        );
        let actions = ZplEmulator::new().feed(text.as_bytes());
        let format = one_format(&actions);
        assert_eq!(format.raster, [0xA5, 0x80, 0x5A, 0x00], "{compression}");
    }
}

#[test]
fn zero_width_bands_are_validated_then_ignored_for_every_compression() {
    let band = RasterBand {
        y: 0,
        rows: 1,
        width: 0,
        stride: 0,
        data: &[],
    };
    for compression in ["z64", "hex"] {
        let profile = profile_with(compression);
        let opts = options(&ZplDriver, &profile, MediaTracking::Gap);
        let out = encode_page(&profile, &opts, 8, 1, &[band], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains("^GF"), "{compression}: {text}");
        let actions = ZplEmulator::new().feed(text.as_bytes());
        assert_eq!(one_format(&actions).raster, [0]);
    }

    let profile = profile_with("hex");
    let opts = options(&ZplDriver, &profile, MediaTracking::Gap);
    let mut enc = encoder(&profile, &opts, 1);
    let error = enc
        .band(&RasterBand { rows: 0, ..band }, &mut Vec::new())
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::EInvalidDocument);
}

#[test]
fn darkness_is_relative_to_the_job_baseline() {
    let mut profile = profile_with("hex");
    profile.ranges.darkness.default = 20;
    let mut stored = options(&ZplDriver, &profile, MediaTracking::Gap);
    stored.darkness_pct = 50;
    let mut page = page(&stored, 8, 1);
    page.options.darkness_pct = 60;
    let mut enc = encoder(&profile, &stored, 1);
    let mut out = Vec::new();
    enc.begin_page(&page, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("^MD3"), "{text}");
}

#[test]
fn speed_clamps_to_the_largest_representable_whole_ips() {
    let mut profile = profile_with("hex");
    profile.ranges.speed_ips_x10 = IntRange {
        min: 20,
        max: 25,
        default: 20,
    };
    let mut opts = options(&ZplDriver, &profile, MediaTracking::Gap);
    opts.speed_ips_x10 = 25;
    let page = page(&opts, 8, 1);
    let mut enc = encoder(&profile, &opts, 1);
    let mut out = Vec::new();
    enc.begin_page(&page, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("^PR2"), "{text}");
}

#[test]
fn native_copies_reject_100000() {
    let profile = profile_with("hex");
    let opts = options(&ZplDriver, &profile, MediaTracking::Gap);
    let mut enc = encoder(&profile, &opts, 100_000);
    let error = enc.begin_job(&mut Vec::new()).unwrap_err();
    assert_eq!(error.code, ErrorCode::EInvalidDocument);
}

#[test]
fn page_dimensions_are_limited_to_32000_dots() {
    let profile = profile_with("hex");
    let opts = options(&ZplDriver, &profile, MediaTracking::Gap);
    let mut enc = encoder(&profile, &opts, 1);
    for (width, length) in [(32_001, 1), (1, 32_001)] {
        let error = enc
            .begin_page(&page(&opts, width, length), &mut Vec::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }
    enc.begin_page(&page(&opts, 32_000, 32_000), &mut Vec::new())
        .unwrap();
}

#[test]
fn every_compression_constant_is_accepted_by_the_emulator() {
    // Z64 is a data prefix inside an A field, not a field kind.
    assert_eq!(Compression::Z64.field_kind(), "A");
    assert_eq!(Compression::Hex.field_kind(), "A");
}

// ---- Hostile-value gate (spec DRV-6, DRV-8; no firmware coverage) ----

#[path = "../../../tests/corpus/gate.rs"]
mod gate;

#[path = "../../../tests/corpus/framing.rs"]
mod framing;

/// Decode a `:Z64:` body for the strict reader: the CRC-16 (CCITT, init 0xFFFF) of the base64
/// text must match the four hex digits, then base64 and zlib decode to the packed raster.
fn z64_body(body: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    let rest = body.strip_prefix(":Z64:").ok_or("no :Z64: prefix")?;
    let (b64, crc_text) = rest.rsplit_once(':').ok_or("no CRC field")?;
    if crc_text.len() != 4
        || !crc_text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
    {
        return Err(format!(
            "CRC field {crc_text:?} is not four uppercase hex digits"
        ));
    }
    let want = u16::from_str_radix(crc_text, 16).map_err(|e| e.to_string())?;
    let got = crc::Crc::<u16>::new(&crc::CRC_16_IBM_3740).checksum(b64.as_bytes());
    if want != got {
        return Err(format!("CRC {want:04X} is not {got:04X}"));
    }
    let compressed = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    std::io::Read::read_to_end(
        &mut flate2::read::ZlibDecoder::new(compressed.as_slice()),
        &mut out,
    )
    .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Every corpus value, in Reject and Allow modes plus the bounded property test, leaves the
/// bytes around the `^GF` block untouched; the emulator prints exactly the raster and
/// sees no other action. Then `automation_safe` is asserted. The strict reader accounts for
/// every byte of the job (exact framing, separate from the pixel check) and decodes the graphic
/// field back to the input raster, for rasters with content at every row index. The graphic
/// field's row width and row count are compared with the fixture geometry written below (48
/// bytes by 16 rows, so `^GFA,768,768,48,`), not with the blank job; the `:Z64:` body is also
/// checked for its CRC-16 and decoded here, and the hex body digit by digit.
#[test]
fn hostile_corpus() {
    let (width, rows) = (384u32, 16u32);
    let stride = 48usize;
    for compression in ["z64", "hex"] {
        let profile = profile_with(compression);
        let driver = ZplDriver;
        let opts = options(&driver, &profile, MediaTracking::Gap);
        let encode = |title: &str, data: &[u8]| {
            let setup = JobSetup {
                job: JobId::new(),
                options: opts.clone(),
                copies: 1,
                pages: Some(1),
                title: title.into(),
            };
            let mut enc = driver.new_job(&profile, &setup).unwrap();
            let page = page(&opts, width, rows);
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
            name: "zpl",
            stride,
            rows,
            budget: stride * rows as usize * 2 + 256,
            encode: &encode,
        };
        rig.run_both();
        // Exact framing and decoded pixels, with the Z64 or hex field read back.
        let checked = framing::check_rasters(
            "zpl",
            &|job| framing::zpl(job, Some(&z64_body)),
            &encode,
            &|raster| raster.to_vec(),
            &[framing::Block {
                stride: 48,
                rows: 16,
            }],
            &gate::row_rasters(stride, rows),
        );
        assert!(
            checked >= 100,
            "zpl ({compression}): only {checked} rasters"
        );
        // Emulator: each hostile raster prints as exactly one format with that raster.
        for e in gate::entries_for(gate::Mode::Allow) {
            let data = gate::raster_with(&e.value, stride, rows);
            let actions = ZplEmulator::new().feed(&encode(&e.value, &data));
            let format = one_format(&actions);
            assert_eq!(format.raster, data, "{} ({compression})", e.id);
            assert_eq!(format.copies, 1, "{} ({compression})", e.id);
        }
    }
    // The constant is only true because the test above passed.
    const { assert!(reyin_driver_zpl::AUTOMATION_SAFE) };
    assert!(ZplDriver.automation_safe());
}

/// Negative control: the gate must fail for an encoder that writes the title or a value
/// outside the graphic block.
#[test]
fn gate_detects_a_leaking_encoder() {
    let leak_title = |title: &str, data: &[u8]| {
        let mut out = b"^XA".to_vec();
        out.extend_from_slice(data);
        out.extend_from_slice(b"^FD");
        out.extend_from_slice(title.as_bytes());
        out.extend_from_slice(b"^FS^XZ");
        out
    };
    let rig = gate::Rig {
        name: "leaky",
        stride: 48,
        rows: 16,
        budget: 2000,
        encode: &leak_title,
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rig.run_both()));
    assert!(result.is_err(), "the gate passed a leaking encoder");
}
