//! Hostile-value gate for the Brother P-touch driver (spec DRV-6, DRV-7, DRV-8).
//!
//! The shared corpus and gate run the real encoder; the `reyin-sim` Brother emulator then
//! reconstructs the printed page. Emulator runs carry no firmware coverage: they show what
//! an emulator does with the bytes, never what a real printer does.

#![allow(clippy::unwrap_used)]

use reyin_driver_brother_pt::{BrotherPtDriver, HEAD_DOTS_128, media_info, place_row};
use reyin_model::device::DeviceProfile;
use reyin_model::driver::Driver;
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::units::{Dots, Dpi, Um};
use reyin_sim::brother::{BrotherAction, BrotherEmulator};

#[path = "../../../tests/corpus/gate.rs"]
mod gate;

#[path = "../../../tests/corpus/framing.rs"]
mod framing;

/// Rows per test page.
const ROWS: u32 = 16;

/// A tape on the 128-pin head: its width, printable dots and the row stride that carries
/// them. The margins of 12 mm tape leave blank bytes at both ends of every head line; 18 mm
/// and 24 mm tape leave at most one, so a value-shaped row can fail to compress there.
#[derive(Clone, Copy, Debug)]
struct Tape {
    mm: u16,
    width: u32,
    stride: usize,
}

const T12: Tape = Tape {
    mm: 12,
    width: 70,
    stride: 9,
};
const T18: Tape = Tape {
    mm: 18,
    width: 112,
    stride: 14,
};
const T24: Tape = Tape {
    mm: 24,
    width: 128,
    stride: 16,
};
const TAPES: [Tape; 3] = [T12, T18, T24];

fn profile(supports_compression: bool) -> DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "brother-pt".into();
    profile.features = reyin_model::capabilities::Features::CONTINUOUS;
    profile.media.resolutions = vec![Dpi::square(180)];
    profile.driver_options = serde_json::json!({
        "head_bytes": 16,
        "invalidate_bytes": 200,
        "supports_compression": supports_compression,
        "feed_margin_dots": 14
    });
    profile
}

fn options(profile: &DeviceProfile, tape: Tape) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(i32::from(tape.mm)),
            length: None,
        }),
        media_tracking: Some(MediaTracking::Continuous),
        ..Default::default()
    }
    .resolve(&BrotherPtDriver.capabilities(profile))
    .expect("options resolve")
}

/// Run a whole one-page, one-copy job through the real encoder.
fn encode(
    profile: &DeviceProfile,
    opts: &ResolvedOptions,
    tape: Tape,
    title: &str,
    data: &[u8],
) -> Vec<u8> {
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies: 1,
        pages: Some(1),
        title: title.into(),
    };
    let mut enc = BrotherPtDriver.new_job(profile, &setup).unwrap();
    let page = PageSetup {
        index: 0,
        width: Dots(tape.width),
        length: Dots(ROWS),
        dpi: opts.resolution,
        options: opts.clone(),
        last: true,
    };
    let band = RasterBand {
        y: 0,
        rows: ROWS,
        width: tape.width,
        stride: tape.stride,
        data,
    };
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    enc.begin_page(&page, &mut out).unwrap();
    enc.band(&band, &mut out).unwrap();
    enc.end_page(&page, &mut out).unwrap();
    enc.end_job(&mut out).unwrap();
    out
}

/// What the head must print for `data`: every row mirrored and centred, one head line each.
fn expected_raster(tape: Tape, data: &[u8]) -> Vec<u8> {
    let media = media_info(tape.mm, HEAD_DOTS_128).unwrap();
    let mut raster = Vec::new();
    for row in data.chunks(tape.stride) {
        let mut line = [0u8; 16];
        place_row(&mut line, row, tape.width, &media);
        raster.extend_from_slice(&line);
    }
    raster
}

fn print(bytes: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let mut emulator = BrotherEmulator::new();
    emulator.ptouch();
    let mut pages = Vec::new();
    for action in emulator.feed(bytes) {
        match action {
            BrotherAction::Page(p) => pages.push((p.width_dots, p.rows, p.raster)),
            other => panic!("unexpected emulator action {other:?}"),
        }
    }
    pages
}

/// Decode one PackBits row; `None` if it is malformed or does not fill a head line exactly.
fn unpack_exact(payload: &[u8]) -> Option<Vec<u8>> {
    let (mut out, mut at) = (Vec::new(), 0);
    while at < payload.len() {
        let header = payload[at] as i8;
        at += 1;
        match header {
            0..=127 => {
                let n = header as usize + 1;
                out.extend_from_slice(payload.get(at..at + n)?);
                at += n;
            }
            -127..=-1 => {
                let n = (1 - i16::from(header)) as usize;
                out.extend(std::iter::repeat_n(*payload.get(at)?, n));
                at += 1;
            }
            -128 => {}
        }
    }
    (out.len() == 16).then_some(out)
}

/// Every corpus value, in Reject and Allow modes plus the bounded property test, changes
/// only the raster block of a Brother P-touch job and never the job title bytes; the
/// emulator prints exactly the hostile raster as one page, with and without PackBits, on
/// 12, 18 and 24 mm tape. Then `automation_safe` is asserted. The strict reader (the exact
/// header, row and terminator walk below, ported into `framing.rs`) also accounts for every
/// byte, checks the page's line width and line count against the fixture geometry (16-byte head
/// lines, `ROWS` of them) written in this test and not read from the job, and decodes the head
/// lines for rasters with content at every row index. The expected head lines come from the
/// driver crate's own `place_row`, the helper the encoder uses, so that comparison shows the
/// bytes carry what the helper produces and says nothing about whether the mirroring and
/// centring are right; the Brother QL test builds its expected lines independently.
#[test]
fn hostile_corpus() {
    for tape in TAPES {
        for compression in [true, false] {
            let profile = profile(compression);
            let opts = options(&profile, tape);
            let encode = |title: &str, data: &[u8]| encode(&profile, &opts, tape, title, data);
            let rig = gate::Rig {
                name: "brother-pt",
                stride: tape.stride,
                rows: ROWS,
                // Per-row framing: `G` + 2 length bytes + at most 17 bytes (one literal
                // PackBits run around a 16-byte head line) per row.
                budget: ROWS as usize * (3 + 17) + 64,
                encode: &encode,
            };
            rig.run_both();
            let checked = framing::check_rasters(
                "brother-pt",
                &|job| framing::brother(job, framing::RowForm::Pt, Some(16)),
                &encode,
                &|raster| expected_raster(tape, raster),
                // One page of `ROWS` head lines of 16 bytes (`head_bytes` in the profile above).
                &[framing::Block {
                    stride: 16,
                    rows: ROWS as usize,
                }],
                &gate::row_rasters(tape.stride, ROWS),
            );
            assert!(
                checked >= 100,
                "brother-pt ({tape:?}, compression {compression}): only {checked} rasters"
            );
            for e in gate::entries_for(gate::Mode::Allow) {
                let data = gate::raster_with(&e.value, tape.stride, ROWS);
                let pages = print(&encode(&e.value, &data));
                let ctx = format!("{} ({tape:?}, compression {compression})", e.id);
                assert_eq!(pages.len(), 1, "{ctx}");
                assert_eq!((pages[0].0, pages[0].1), (128, ROWS), "{ctx}");
                assert_eq!(pages[0].2, expected_raster(tape, &data), "{ctx}");
            }
        }
    }
    const { assert!(reyin_driver_brother_pt::AUTOMATION_SAFE) };
    assert!(BrotherPtDriver.automation_safe());
}

/// Rows are `G` lines framed by the driver. In `M 02` mode an incompressible line becomes
/// one literal PackBits run (17 bytes), never plain value bytes.
#[test]
fn every_row_is_a_g_line_within_one_head_line() {
    let profile = profile(true);
    let opts = options(&profile, T24);
    // Alternating bytes never shrink under PackBits and 24 mm tape has no margin.
    let mut data = vec![0u8; T24.stride * ROWS as usize];
    for (i, b) in data.iter_mut().enumerate() {
        *b = if i % 2 == 0 { 0x55 } else { 0xAA };
    }
    let out = encode(&profile, &opts, T24, "t", &data);
    let (_, rows, term) = split_job(&out, true);
    assert_eq!(term, 0x1A);
    assert_only_rows(rows, "alternating", true);
    // Every row is the 17-byte literal run: header 0x0F, then the line.
    assert!(
        rows.chunks(20).all(|r| r[..4] == [b'G', 17, 0, 0x0F]),
        "{rows:02x?}"
    );
}

/// In `M 02` mode every row of every corpus value decodes as PackBits to exactly one head
/// line (16 bytes), and decodes to the line the head must print, on every tape.
#[test]
fn every_packbits_row_decodes_to_one_head_line() {
    let profile = profile(true);
    for tape in TAPES {
        let opts = options(&profile, tape);
        let mut rng = gate::Rng(0x1234_5678_9ABC_DEF0);
        let mut cases: Vec<(String, Vec<u8>)> = gate::corpus()
            .into_iter()
            .map(|e| (e.id, gate::raster_with(&e.value, tape.stride, ROWS)))
            .collect();
        for i in 0..100 {
            cases.push((
                format!("random-{i}"),
                rng.bytes(tape.stride * ROWS as usize),
            ));
        }
        for (id, data) in cases {
            let out = encode(&profile, &opts, tape, "t", &data);
            let (_, rows, _) = split_job(&out, true);
            assert_only_rows(rows, &format!("{id} {tape:?}"), true);
            let mut decoded = Vec::new();
            let mut at = 0;
            while at < rows.len() {
                if rows[at] == b'Z' {
                    decoded.extend_from_slice(&[0u8; 16]);
                    at += 1;
                    continue;
                }
                let len = usize::from(u16::from_le_bytes([rows[at + 1], rows[at + 2]]));
                decoded.extend(unpack_exact(&rows[at + 3..at + 3 + len]).expect("one head line"));
                at += 3 + len;
            }
            assert_eq!(decoded, expected_raster(tape, &data), "{id} {tape:?}");
        }
    }
}

/// Wide tapes: a row that the margins do not rescue is incompressible, and the emulator
/// still prints the hostile raster. This reaches the literal-run fallback.
#[test]
fn wide_tape_incompressible_rows_print() {
    let profile = profile(true);
    for tape in [T18, T24] {
        let opts = options(&profile, tape);
        let mut data = vec![0u8; tape.stride * ROWS as usize];
        for (i, b) in data.iter_mut().enumerate() {
            *b = 0x41 + (i % 31) as u8 * 2; // no two neighbours equal
        }
        let out = encode(&profile, &opts, tape, "t", &data);
        let (_, rows, _) = split_job(&out, true);
        assert!(
            rows.chunks(20).any(|r| r.len() == 20 && r[1] == 17),
            "{tape:?}: fallback row not reached"
        );
        let pages = print(&out);
        assert_eq!(pages.len(), 1, "{tape:?}");
        assert_eq!(pages[0].2, expected_raster(tape, &data), "{tape:?}");
    }
}

/// Raw passthrough stays refused: passing the raster-only gate opens no other path.
#[test]
fn raw_stays_unsupported() {
    let profile = profile(true);
    let opts = options(&profile, T12);
    let setup = JobSetup {
        job: JobId::new(),
        options: opts,
        copies: 1,
        pages: Some(1),
        title: String::new(),
    };
    let mut enc = BrotherPtDriver.new_job(&profile, &setup).unwrap();
    let mut out = Vec::new();
    assert!(enc.raw(b"\x1BiS", &mut out).is_err());
    assert!(out.is_empty());
    assert!(BrotherPtDriver.raw_filter(&profile).is_none());
}

/// Split a one-page job into the bytes before the raster rows (job start, `ESC i z`, the
/// mode commands, the margin and, with compression, `M 02`), the rows, and the terminator.
fn split_job(out: &[u8], compression: bool) -> (&[u8], &[u8], u8) {
    let at = out
        .windows(3)
        .position(|w| w == b"\x1Bid")
        .expect("feed margin command");
    let mut start = at + 5;
    if compression {
        assert_eq!(&out[start..start + 2], b"M\x02", "PackBits mode command");
        start += 2;
    }
    let end = out.len() - 1;
    (&out[..start], &out[start..end], out[end])
}

/// Walk the rows: exactly `ROWS` of them, each a `Z`, or a `G` with a 16-bit length and that
/// many bytes: at most one head line plain, or in `M 02` mode valid PackBits of exactly one
/// head line, at most 17 bytes. Anything else is not a raster row.
fn assert_only_rows(rows: &[u8], id: &str, compression: bool) {
    let (mut at, mut count) = (0, 0u32);
    while at < rows.len() {
        match rows[at] {
            b'Z' => at += 1,
            b'G' => {
                let len = usize::from(u16::from_le_bytes([rows[at + 1], rows[at + 2]]));
                let max = if compression { 17 } else { 16 };
                assert!((1..=max).contains(&len), "{id}: row {count} length {len}");
                if compression {
                    assert!(
                        unpack_exact(&rows[at + 3..at + 3 + len]).is_some(),
                        "{id}: row {count} is not PackBits of one head line"
                    );
                }
                at += 3 + len;
            }
            other => panic!("{id}: row {count} starts with {other:#04x}"),
        }
        count += 1;
    }
    assert_eq!(
        (at, count),
        (rows.len(), ROWS),
        "{id}: rows do not fill the block"
    );
}

/// The shared gate measures its skeleton from benign rasters and allows a size budget, so a
/// header byte that depends on the value could hide inside that tolerance. This check is
/// exact: everything before the first raster row is byte-identical to a blank job, the page
/// ends with the one terminator byte, and everything between is exactly `ROWS` well-formed
/// rows. It covers the Allow corpus and the gate's seeded random values and rasters.
#[test]
fn header_and_terminator_never_depend_on_values() {
    for (tape, compression) in TAPES.into_iter().flat_map(|t| [(t, true), (t, false)]) {
        let (profile, opts) = (profile(compression), options(&profile(compression), tape));
        let blank = encode(
            &profile,
            &opts,
            tape,
            "blank",
            &vec![0u8; tape.stride * ROWS as usize],
        );
        let (header, rows, term) = split_job(&blank, compression);
        assert_eq!(term, 0x1A);
        assert_only_rows(rows, "blank", compression);
        let header = header.to_vec();
        let check = |id: &str, title: &str, data: &[u8]| {
            let out = encode(&profile, &opts, tape, title, data);
            let (h, rows, term) = split_job(&out, compression);
            assert_eq!(
                h, header,
                "{id} ({compression}): bytes before the rows changed"
            );
            assert_eq!(term, 0x1A, "{id}: terminator");
            assert_only_rows(rows, id, compression);
        };
        for e in gate::entries_for(gate::Mode::Allow) {
            check(
                &e.id,
                &e.value,
                &gate::raster_with(&e.value, tape.stride, ROWS),
            );
        }
        let mut rng = gate::Rng(0xA5A5_5A5A_1234_5678);
        for i in 0..200 {
            let value = rng.value();
            check(
                &format!("random-value-{i}"),
                &value,
                &gate::raster_with(&value, tape.stride, ROWS),
            );
            let raster = rng.bytes(tape.stride * ROWS as usize);
            check(&format!("random-raster-{i}"), "t", &raster);
        }
    }
}
