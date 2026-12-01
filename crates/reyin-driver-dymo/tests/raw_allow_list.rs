//! The raw-payload allow-list through the DYMO lw4 encoder (spec DRV-10).
//! The emulator runs carry no firmware coverage.

#![allow(clippy::unwrap_used)]

#[path = "../../../tests/corpus/raw_gate.rs"]
mod raw_gate;

use reyin_driver_dymo::{DymoDriver, MAX_BYTES_PER_ROW};
use reyin_model::ErrorCode;
use reyin_model::capabilities::Features;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::{Driver, JobEncoder, RawRefusalKind, RawScope};
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::testing::test_profile;
use reyin_model::transport::{DeviceAddress, TransportKind, TransportProvider};
use reyin_model::units::{Dots, Dpi, Um};
use reyin_sim::{Emulator, SimDevice, SimProvider};

const ESC: u8 = 0x1B;
const SYN: u8 = 0x16;
const ETB: u8 = 0x17;

fn profile() -> DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "dymo".into();
    profile.driver_options = serde_json::json!({"generation": "lw4"});
    profile.media.resolutions = vec![Dpi::square(300), Dpi { x: 300, y: 600 }];
    profile.media.max_width_dots = 672;
    profile.features |= Features::CONTINUOUS;
    profile
}

fn options(profile: &DeviceProfile) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(28),
            length: Some(Um::from_mm(89)),
        }),
        media_tracking: Some(MediaTracking::Gap),
        ..Default::default()
    }
    .resolve(&DymoDriver.capabilities(profile))
    .unwrap()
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

fn encoder() -> (Box<dyn JobEncoder>, ResolvedOptions) {
    let profile = profile();
    let opts = options(&profile);
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies: 1,
        pages: Some(1),
        title: "raw".into(),
    };
    (DymoDriver.new_job(&profile, &setup).unwrap(), opts)
}

fn filter() -> reyin_model::driver::RawFilter {
    DymoDriver
        .raw_filter(&reyin_model::testing::test_profile())
        .unwrap()
}

fn kind(scope: RawScope, data: &[u8]) -> RawRefusalKind {
    filter()(scope, data).unwrap_err().kind
}

/// An encoder positioned for `scope`; returns what it has written so far.
fn encoder_in(scope: RawScope) -> (Box<dyn JobEncoder>, Vec<u8>) {
    let (mut enc, opts) = encoder();
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    if scope == RawScope::Element {
        enc.begin_page(&page(&opts, 16, 4), &mut out).unwrap();
    }
    (enc, out)
}

fn assert_refused_by_encoder(scope: RawScope, data: &[u8]) {
    let (mut enc, mut out) = encoder_in(scope);
    let before = out.clone();
    let error = enc.raw(data, &mut out).unwrap_err();
    assert_eq!(error.code, ErrorCode::EUnsupportedOption, "{data:?}");
    assert_eq!(
        out, before,
        "refused payload must not reach `out`: {data:?}"
    );
}

#[test]
fn raw_filter_outside_page() {
    // Status request: the reply would linger in the transport.
    assert_eq!(
        kind(RawScope::Job, &[ESC, b'A']),
        RawRefusalKind::NotOnAllowList
    );
    // Roll select out of range.
    assert_eq!(
        kind(RawScope::Job, &[ESC, b'q', b'9']),
        RawRefusalKind::BadParameter
    );
    // A bare SYN or ETB with no `ESC D` before it.
    assert_eq!(
        kind(RawScope::Job, &[SYN, 1, 2]),
        RawRefusalKind::BadParameter
    );
    assert_eq!(
        kind(RawScope::Job, &[ETB, 0x81]),
        RawRefusalKind::BadParameter
    );
    // A short SYN row.
    assert_eq!(
        kind(RawScope::Job, &[ESC, b'D', 4, SYN, 1, 2, 3]),
        RawRefusalKind::BadLength
    );
    // An over-long ETB run: 0x7F is a run of 128 bytes in a 4-byte row.
    assert_eq!(
        kind(RawScope::Job, &[ESC, b'D', 4, ETB, 0x7F]),
        RawRefusalKind::BadLength
    );
    // Through the encoder, in `begin_job` state: refused, `out` untouched.
    for payload in [
        &[ESC, b'A'][..],
        &[ESC, b'q', b'9'],
        &[SYN, 1, 2],
        &[ESC, b'D', 4, SYN, 1, 2, 3],
        &[ESC, b'D', 4, ETB, 0x7F],
    ] {
        assert_refused_by_encoder(RawScope::Job, payload);
    }
    // An element body is refused: inside a page the stream is already raster rows.
    for payload in [&[0x41][..], &[ESC, b'@'], &[SYN, 1], &[ETB, 0x81]] {
        assert_eq!(
            kind(RawScope::Element, payload),
            RawRefusalKind::NotOnAllowList
        );
        assert_refused_by_encoder(RawScope::Element, payload);
    }
    // The driver's own output replayed through `raw` is accepted unchanged (SYN rows from
    // a checkerboard, ETB rows from solid black, a form feed).
    for name in ["checkerboard_384x128", "full_black_384x64", "odd_203x37"] {
        let raster = reyin_fixtures::raster(name);
        let (mut enc, opts) = encoder();
        let setup_page = page(&opts, raster.width, raster.height);
        let mut own = Vec::new();
        enc.begin_job(&mut own).unwrap();
        enc.begin_page(&setup_page, &mut own).unwrap();
        enc.band(
            &RasterBand {
                y: 0,
                rows: raster.height,
                width: raster.width,
                stride: raster.stride,
                data: &raster.data,
            },
            &mut own,
        )
        .unwrap();
        enc.end_page(&setup_page, &mut own).unwrap();
        filter()(RawScope::Job, &own)
            .unwrap_or_else(|e| panic!("{name}: own output refused: {:?} at {}", e.kind, e.offset));
        let (mut replay, mut out) = encoder_in(RawScope::Job);
        let before = out.len();
        replay.raw(&own, &mut out).unwrap();
        assert_eq!(&out[before..], &own[..]);
    }
}

#[test]
fn raw_accepts_the_golden_payloads() {
    // The lw4 header the driver writes, then one row and a form feed.
    let golden = [
        ESC, b'@', ESC, b'B', 2, ESC, b'D', 2, ESC, b'L', 0, 8, ESC, b'h', ESC, b'e', ESC, b'q',
        b'1', SYN, 0xAA, 0x55, ETB, 0x81, ESC, b'E',
    ];
    filter()(RawScope::Job, &golden).unwrap();
    filter()(RawScope::Element, b"").unwrap();
}

#[test]
fn raw_refuses_truncated_command() {
    let doc = [
        ESC, b'@', ESC, b'D', 2, ESC, b'L', 0, 8, ESC, b'h', SYN, 0xAA, 0x55, ETB, 0x81, ESC, b'E',
    ];
    filter()(RawScope::Job, &doc).unwrap();
    // Every strict prefix that ends inside a command or a row is refused; a prefix cut at a
    // command boundary is itself a valid (shorter) stream.
    let boundaries = [0usize, 2, 5, 9, 11, 14, 16, 18];
    for cut in 0..doc.len() {
        let verdict = filter()(RawScope::Job, &doc[..cut]);
        if cut == 0 {
            assert_eq!(verdict.unwrap_err().kind, RawRefusalKind::Truncated);
        } else if boundaries.contains(&cut) {
            assert!(verdict.is_ok(), "cut at the command boundary {cut}");
        } else {
            assert!(verdict.is_err(), "cut at byte {cut} is inside a command");
        }
    }
}

#[test]
fn raw_refuses_nul_and_c0() {
    for byte in (0u8..0x20).chain([0x7F, 0x80, 0xFF]) {
        if matches!(byte, ESC | SYN | ETB) {
            continue;
        }
        let payload = [ESC, b'@', byte];
        assert!(
            filter()(RawScope::Job, &payload).is_err(),
            "byte {byte:#04x}"
        );
        assert_refused_by_encoder(RawScope::Job, &payload);
    }
    assert_eq!(kind(RawScope::Job, &[0]), RawRefusalKind::ControlByte);
}

#[test]
fn raw_limits_at_the_boundary() {
    // 4 MiB passes, one byte more is TooLarge.
    let mut job = [ESC, b'@'].repeat(2 * 1024 * 1024);
    assert_eq!(job.len(), 4 * 1024 * 1024);
    filter()(RawScope::Job, &job).unwrap();
    job.push(ESC);
    assert_eq!(kind(RawScope::Job, &job), RawRefusalKind::TooLarge);
    // Form feeds: 256 pass, 257 are TooManyPrints.
    filter()(RawScope::Job, &[ESC, b'E'].repeat(256)).unwrap();
    assert_eq!(
        kind(RawScope::Job, &[ESC, b'E'].repeat(257)),
        RawRefusalKind::TooManyPrints
    );
    // `ESC D` at the protocol bound passes, one over is refused.
    let mut wide = vec![ESC, b'D', MAX_BYTES_PER_ROW as u8, SYN];
    wide.resize(4 + MAX_BYTES_PER_ROW as usize, 0xAA);
    filter()(RawScope::Job, &wide).unwrap();
    assert_eq!(
        kind(RawScope::Job, &[ESC, b'D', MAX_BYTES_PER_ROW as u8 + 1]),
        RawRefusalKind::BadParameter
    );
}

#[test]
fn raw_declared_length_is_consumed_exactly() {
    // Row data that looks like commands stays data; the byte after the row is a command.
    filter()(
        RawScope::Job,
        &[ESC, b'D', 3, SYN, ESC, b'A', ESC, ESC, b'E'],
    )
    .unwrap();
    // A command right after a short row is read as row data (the printer does the same):
    // `ESC A` here is the row's own three bytes, and the first byte after the declared
    // width is the next command, which the second payload makes a refused `ESC A`.
    filter()(RawScope::Job, &[ESC, b'D', 3, SYN, 1, ESC, b'A']).unwrap();
    assert_eq!(
        kind(RawScope::Job, &[ESC, b'D', 3, SYN, 1, ESC, b'A', ESC, b'A']),
        RawRefusalKind::NotOnAllowList
    );
    // ETB runs count exactly: 2 + 2 bytes fill a 4-byte row; a third code is a command
    // position (and not a valid one).
    filter()(RawScope::Job, &[ESC, b'D', 4, ETB, 1, 1]).unwrap();
    assert_eq!(
        kind(RawScope::Job, &[ESC, b'D', 4, ETB, 1, 1, 1]),
        RawRefusalKind::ControlByte
    );
}

#[test]
fn raw_corpus_gate() {
    let checked = raw_gate::run_driver(&DymoDriver, "dymo");
    assert!(
        checked >= raw_gate::FLOOR,
        "only {checked} verdicts checked"
    );
}

/// Independent scanner, not the production code: the number of `ESC E` form feeds in a
/// payload that is already known to be well framed (rows skipped by their declared width).
fn count_form_feeds(payload: &[u8]) -> usize {
    let (mut feeds, mut width, mut i) = (0, 0usize, 0usize);
    while i < payload.len() {
        match payload[i] {
            ESC => {
                match payload[i + 1] {
                    b'E' => feeds += 1,
                    b'D' => width = usize::from(payload[i + 2]),
                    _ => {}
                }
                i += match payload[i + 1] {
                    b'B' | b'D' | b'q' => 3,
                    b'L' => 4,
                    _ => 2,
                };
            }
            SYN => i += 1 + width,
            _ => {
                // ETB: run codes until `width` bytes are covered.
                let mut covered = 0;
                i += 1;
                while covered < width {
                    covered += usize::from(payload[i] & 0x7F) + 1;
                    i += 1;
                }
            }
        }
    }
    feeds
}

#[tokio::test]
async fn raw_tokenizer_and_emulator_scan_are_consistent() {
    // No firmware coverage: for every accepted whole-job payload that sets a line width and
    // label length, the Reyin lw4 emulator prints as many labels as the independent scanner
    // counts form feeds.
    let mut compared = 0;
    for entry in raw_gate::entries_for("dymo") {
        let small = entry.bytes.len() < 4096;
        let sets_up = entry.bytes.windows(2).any(|w| w == [ESC, b'L'])
            && entry.bytes.windows(2).any(|w| w == [ESC, b'D']);
        if !entry.accept || !entry.scopes.contains(&RawScope::Job) || !small || !sets_up {
            continue;
        }
        let provider = SimProvider::new();
        let dev = SimDevice::new(Emulator::DymoLw4, "dymo-lw450", "SN1").with_dpi(300);
        provider.add(dev.clone());
        let link = provider
            .open(
                &DeviceAddress {
                    kind: TransportKind::Sim,
                    address: dev.address(),
                },
                &Default::default(),
            )
            .await
            .unwrap();
        link.write_all(&entry.bytes).await.unwrap();
        assert_eq!(
            dev.printed().len(),
            count_form_feeds(&entry.bytes),
            "{}",
            entry.id
        );
        compared += 1;
    }
    assert!(compared >= 1, "no payload was compared with the emulator");
}

/// L2 and L6: the encoder's own check uses the filter for the profile's head. The test
/// profile has a 672-dot head (84 bytes per row), so a 100-byte row is refused by the
/// encoder, while the 4XL-width filter (156) would pass it.
#[test]
fn the_encoder_uses_the_profiles_row_width() {
    let mut row = vec![ESC, b'D', 100, SYN];
    row.extend(std::iter::repeat_n(0u8, 100));
    DymoDriver
        .raw_filter(&{
            let mut wide = profile();
            wide.media.max_width_dots = 1248;
            wide
        })
        .unwrap()(RawScope::Job, &row)
    .unwrap();
    assert_refused_by_encoder(RawScope::Job, &row);
    let mut ok = vec![ESC, b'D', 84, SYN];
    ok.extend(std::iter::repeat_n(0u8, 84));
    let (mut enc, mut out) = encoder_in(RawScope::Job);
    enc.raw(&ok, &mut out).unwrap();
}
