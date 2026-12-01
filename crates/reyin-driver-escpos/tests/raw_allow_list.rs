//! The raw-payload allow-list through the ESC/POS encoder (spec DRV-10).
//! The emulator runs carry no firmware coverage.

#![allow(clippy::unwrap_used)]

#[path = "../../../tests/corpus/raw_gate.rs"]
mod raw_gate;

use reyin_driver_escpos::EscPosDriver;
use reyin_model::ErrorCode;
use reyin_model::capabilities::Features;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::{Driver, JobEncoder, RawRefusalKind, RawScope};
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup};
use reyin_model::testing::test_profile;
use reyin_model::transport::{DeviceAddress, TransportKind, TransportProvider};
use reyin_model::units::{Dots, Um};
use reyin_sim::{Emulator, SimDevice, SimProvider};

fn profile() -> DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "escpos".into();
    profile.driver_options = serde_json::json!({});
    profile.features |= Features::CONTINUOUS;
    profile
}

fn options(profile: &DeviceProfile) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(48),
            length: Some(Um::from_mm(16)),
        }),
        media_tracking: Some(MediaTracking::Gap),
        ..Default::default()
    }
    .resolve(&EscPosDriver.capabilities(profile))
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
    (EscPosDriver.new_job(&profile, &setup).unwrap(), opts)
}

fn filter() -> reyin_model::driver::RawFilter {
    EscPosDriver
        .raw_filter(&reyin_model::testing::test_profile())
        .unwrap()
}

fn kind(scope: RawScope, data: &[u8]) -> RawRefusalKind {
    filter()(scope, data).unwrap_err().kind
}

/// An encoder positioned for `scope`; returns what it has written so far.
fn encoder_in(scope: RawScope) -> (Box<dyn JobEncoder>, ResolvedOptions, Vec<u8>) {
    let (mut enc, opts) = encoder();
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    if scope == RawScope::Element {
        enc.begin_page(&page(&opts, 128, 64), &mut out).unwrap();
    }
    (enc, opts, out)
}

/// The encoder refuses `data` with `E_UNSUPPORTED_OPTION` and writes nothing.
fn assert_refused_by_encoder(scope: RawScope, data: &[u8]) {
    let (mut enc, _, mut out) = encoder_in(scope);
    let before = out.clone();
    let error = enc.raw(data, &mut out).unwrap_err();
    assert_eq!(error.code, ErrorCode::EUnsupportedOption, "{data:?}");
    assert_eq!(
        out, before,
        "a refused payload must not reach `out`: {data:?}"
    );
}

/// The encoder accepts `data` in `scope` and the bytes land exactly as given.
fn assert_accepted_by_encoder(scope: RawScope, data: &[u8]) {
    let (mut enc, opts, mut out) = encoder_in(scope);
    let before = out.len();
    enc.raw(data, &mut out).unwrap();
    if scope == RawScope::Element {
        // Some drivers hold element bytes until the page ends.
        enc.end_page(&page(&opts, 128, 64), &mut out).unwrap();
    }
    let written = &out[before..];
    assert!(
        written.windows(data.len()).any(|w| w == data),
        "accepted bytes are written unchanged: {data:?}"
    );
}

#[test]
fn raw_corpus_gate() {
    let checked = raw_gate::run_driver(&EscPosDriver, "escpos");
    assert!(
        checked >= raw_gate::FLOOR,
        "only {checked} verdicts checked"
    );
}

/// Independent of the production tokenizer: a corpus payload is accepted and its print
/// triggers are counted by a separate scanner; the emulator must print as many labels.
async fn print_through_sim(bytes: &[u8]) -> usize {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::EscPos, "phomemo-m110", "SN1");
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
    link.write_all(bytes).await.unwrap();
    dev.printed().len()
}

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn raw_accepts_the_golden_payloads() {
    let job = [
        0x1Bu8, 0x40, // ESC @
        0x1D, 0x76, 0x30, 0, 1, 0, 1, 0, 0x80, // one black row, 8 dots
        0x1B, 0x4A, 0, // no feed
        0x1D, 0x56, 0, // full cut
    ];
    filter()(RawScope::Job, &job).unwrap();
    assert_accepted_by_encoder(RawScope::Job, &job);
    // Inside a page the cut is the driver's: a code table select passes, the cut does not.
    let code_page = [0x1B, 0x74, 0x00];
    filter()(RawScope::Element, &code_page).unwrap();
    assert_accepted_by_encoder(RawScope::Element, &code_page);
    assert_refused_by_encoder(RawScope::Element, &[0x1D, 0x56, 0x00]);
    filter()(RawScope::Element, b"").unwrap();
}

#[test]
fn raw_accepts_the_drivers_own_output_as_a_job() {
    let (mut enc, opts) = encoder();
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    let p = page(&opts, 16, 2);
    enc.begin_page(&p, &mut out).unwrap();
    let data = [0xAAu8, 0x55, 0xAA, 0x55];
    let band = reyin_model::raster::RasterBand {
        y: 0,
        rows: 2,
        width: 16,
        stride: 2,
        data: &data,
    };
    enc.band(&band, &mut out).unwrap();
    enc.end_page(&p, &mut out).unwrap();
    enc.end_job(&mut out).unwrap();
    // The default profile is the generic variant: no Phomemo bytes, nothing refused.
    filter()(RawScope::Job, &out).unwrap();
}

#[test]
fn raw_refuses_truncated_command() {
    // ESC @, ESC ! n, text, QR store, cut.
    let doc = hex("1b40 1b2108 48 1d286b0400315030 41 1d5600");
    filter()(RawScope::Job, &doc).unwrap();
    let boundaries = [2usize, 5, 6, 15, 18];
    for cut in 1..doc.len() {
        let verdict = filter()(RawScope::Job, &doc[..cut]);
        if boundaries.contains(&cut) {
            assert!(verdict.is_ok(), "cut at the command boundary {cut}");
        } else {
            let found = verdict.unwrap_err().kind;
            assert!(
                matches!(found, RawRefusalKind::Truncated | RawRefusalKind::BadLength),
                "cut {cut}: {found:?}"
            );
            assert_refused_by_encoder(RawScope::Job, &doc[..cut]);
        }
    }
    assert_eq!(kind(RawScope::Job, b""), RawRefusalKind::Truncated);
}

#[test]
fn raw_refuses_nul_and_c0() {
    for byte in 0u8..0x20 {
        if matches!(byte, b'\n' | b'\r' | b'\t' | 0x1B | 0x1D) {
            filter()(
                RawScope::Job,
                &[
                    b'A',
                    if byte == 0x1B || byte == 0x1D {
                        b'A'
                    } else {
                        byte
                    },
                ],
            )
            .unwrap();
            continue;
        }
        let payload = [0x1B, 0x40, byte];
        let expected = if matches!(byte, 0x10 | 0x1C | 0x1F) {
            RawRefusalKind::NotOnAllowList
        } else {
            RawRefusalKind::ControlByte
        };
        assert_eq!(kind(RawScope::Job, &payload), expected, "byte {byte:#04x}");
        assert_refused_by_encoder(RawScope::Job, &payload);
        assert_refused_by_encoder(RawScope::Element, &payload);
    }
    assert_eq!(kind(RawScope::Job, &[0]), RawRefusalKind::ControlByte);
}

#[test]
fn raw_limits_at_the_boundary() {
    // A fragment of exactly 64 KiB passes, one byte more is TooLarge.
    let mut full = vec![b'\n'; 64 * 1024];
    filter()(RawScope::Element, &full).unwrap();
    assert_accepted_by_encoder(RawScope::Element, &full);
    full.push(b'\n');
    assert_eq!(kind(RawScope::Element, &full), RawRefusalKind::TooLarge);
    assert_refused_by_encoder(RawScope::Element, &full);
    // A whole job of 4 MiB passes, one byte more is TooLarge.
    let mut job = vec![b'\n'; 4 * 1024 * 1024];
    filter()(RawScope::Job, &job).unwrap();
    job.push(b'\n');
    assert_eq!(kind(RawScope::Job, &job), RawRefusalKind::TooLarge);
    // 256 cuts pass, 257 are TooManyPrints.
    filter()(RawScope::Job, &hex("1d5600").repeat(256)).unwrap();
    assert_eq!(
        kind(RawScope::Job, &hex("1d5600").repeat(257)),
        RawRefusalKind::TooManyPrints
    );
    // A `GS ( k` block of 16 KiB passes, one byte more is TooLarge.
    let mut qr = hex("1d286b 0040 31 50 30");
    qr.extend(std::iter::repeat_n(b'A', 16 * 1024 - 3));
    filter()(RawScope::Job, &qr).unwrap();
    let mut qr_big = hex("1d286b 0140 31 50 30");
    qr_big.extend(std::iter::repeat_n(b'A', 16 * 1024 - 2));
    assert_eq!(kind(RawScope::Job, &qr_big), RawRefusalKind::TooLarge);
}

#[test]
fn raw_declared_length_is_consumed_exactly() {
    // Raster data that looks like commands (ESC p, GS r) is data.
    let ok = hex("1d763000 0400 0100 1b7000 1d");
    filter()(RawScope::Element, &ok).unwrap();
    assert_accepted_by_encoder(RawScope::Element, &ok);
    // A short declared length leaves the rest to be read as commands: refused.
    let lie = hex("1d763000 0100 0100 80 1b7000 19 fa");
    assert_eq!(
        kind(RawScope::Element, &lie),
        RawRefusalKind::NotOnAllowList
    );
    assert_refused_by_encoder(RawScope::Element, &lie);
    // A long declared length that overruns the payload.
    assert_eq!(
        kind(RawScope::Element, &hex("1d763000 ffff 0100 00")),
        RawRefusalKind::BadLength
    );
    assert_refused_by_encoder(RawScope::Job, &hex("1d763000 0200 0100 00"));
    assert_eq!(
        kind(RawScope::Job, &hex("1d763000 ffff ffff")),
        RawRefusalKind::TooLarge
    );
    // QR: the declared length covers the symbol data exactly; control bytes are refused.
    filter()(RawScope::Element, &hex("1d286b0700315030 41424344")).unwrap();
    assert_eq!(
        kind(RawScope::Element, &hex("1d286b0500315030 41")),
        RawRefusalKind::BadLength
    );
    assert_eq!(
        kind(RawScope::Element, &hex("1d286b0400315030 1b")),
        RawRefusalKind::ControlByte
    );
    // The data block limit: 1 MiB passes, one more byte of width is TooLarge.
    let mut big = hex("1d763000 0004 0004");
    big.extend(std::iter::repeat_n(0u8, 1024 * 1024));
    filter()(RawScope::Job, &big).unwrap();
    assert_eq!(
        kind(RawScope::Job, &hex("1d763000 0104 0004")),
        RawRefusalKind::TooLarge
    );
}

#[test]
fn cash_drawer_refused() {
    for payload in [
        "1b70 00 19 fa",
        "1b70 01 32 32",
        "1014 01 00 01",
        "1014 02 01 07",
    ] {
        let bytes = hex(payload);
        for scope in [RawScope::Job, RawScope::Element] {
            assert_eq!(
                kind(scope, &bytes),
                RawRefusalKind::NotOnAllowList,
                "{payload}"
            );
            assert_refused_by_encoder(scope, &bytes);
        }
        // Behind valid content, and glued to text.
        let mixed = [hex("1b40 48 0a"), bytes.clone()].concat();
        assert_eq!(
            kind(RawScope::Job, &mixed),
            RawRefusalKind::NotOnAllowList,
            "{payload}"
        );
    }
}

#[test]
fn nv_write_and_user_setup_refused() {
    for payload in [
        "1c67 31 00 00 00 00 01 00 41",
        "1c67 32 00 00 00 00 01 00",
        "1c71 01 01 00 01 00 ff",
        "1c26",
        "1c43 01",
        "1d2845 0300 01 02 03",
        "1d2843 0200 00 01",
        "1d2841 0200 00 01",
        "1d284c 0b00 30 70 20 01 01 31 08 00 08 00 ff",
        "1d284d 0200 00 01",
        "1d2a 01 01 ff",
        "1b26 03 20 20",
        "1b25 01",
        "1d5e 01 01 00",
        "1d3a",
        "1d2b",
    ] {
        let bytes = hex(payload);
        for scope in [RawScope::Job, RawScope::Element] {
            assert_eq!(
                kind(scope, &bytes),
                RawRefusalKind::NotOnAllowList,
                "{payload}"
            );
            assert_refused_by_encoder(scope, &bytes);
        }
    }
}

#[test]
fn status_requests_refused() {
    for payload in [
        "1d72 01",
        "1d61 ff",
        "1b75 00",
        "1b76",
        "1004 01",
        "1005 01",
        "1d49 01",
        "1d286b 0300 31 52 30",
        "1d286b 0300 30 52 30",
    ] {
        let bytes = hex(payload);
        for scope in [RawScope::Job, RawScope::Element] {
            assert_eq!(
                kind(scope, &bytes),
                RawRefusalKind::NotOnAllowList,
                "{payload}"
            );
            assert_refused_by_encoder(scope, &bytes);
        }
    }
}

#[test]
fn phomemo_0x1f_commands_refused_for_every_variant() {
    // `raw_filter(profile)` returns one list for every variant: the
    // Phomemo vendor commands (media type, feed, density) are the driver's, never raw.
    let phomemo = serde_json::json!({"variant": "phomemo"});
    let mut profile = profile();
    profile.driver_options = phomemo;
    let opts = options(&profile);
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies: 1,
        pages: Some(1),
        title: "raw".into(),
    };
    let mut enc = EscPosDriver.new_job(&profile, &setup).unwrap();
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    for payload in [
        "1f11 0a",
        "1f11 26",
        "1ff0 05 00",
        "1ff0 03 00",
        "1b4e 04 08",
        "1f",
    ] {
        let before = out.clone();
        let error = enc.raw(&hex(payload), &mut out).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption, "{payload}");
        assert_eq!(out, before);
        assert!(filter()(RawScope::Job, &hex(payload)).is_err(), "{payload}");
    }
}

#[tokio::test]
async fn raw_tokenizer_and_emulator_scan_are_consistent() {
    // No firmware coverage. An independent scanner (not the production tokenizer) counts
    // the feed and cut commands that follow a raster image, skipping raster data by its
    // declared size; the emulator prints one label per flush.
    fn flushes(bytes: &[u8]) -> usize {
        let (mut count, mut i) = (0usize, 0usize);
        while i < bytes.len() {
            match bytes[i..] {
                [0x1B, 0x40, ..] => i += 2,
                [0x1D, 0x76, 0x30, _, xl, xh, yl, yh, ..] => {
                    let size = (usize::from(xl) + 256 * usize::from(xh))
                        * (usize::from(yl) + 256 * usize::from(yh));
                    i += 8 + size;
                }
                [0x1B, 0x4A, _, ..] | [0x1D, 0x56, _, ..] => {
                    count += 1;
                    i += 3;
                }
                [0x1D, 0x0C, ..] => {
                    count += 1;
                    i += 2;
                }
                _ => i += 1,
            }
        }
        count
    }
    let mut payloads: Vec<Vec<u8>> = vec![hex("1b40 1d763000 0100 0100 80 1b4a00 1d5600")];
    payloads.push(hex(
        "1d763000 0100 0100 80 1d5600 1d763000 0100 0100 40 1d5600",
    ));
    for entry in raw_gate::entries_for("escpos") {
        if entry.accept
            && entry.scopes.contains(&RawScope::Job)
            && entry.bytes.windows(3).any(|w| w == [0x1D, 0x76, 0x30])
            && entry.bytes.len() < 256
        {
            payloads.push(entry.bytes);
        }
    }
    let mut compared = 0;
    for payload in &payloads {
        filter()(RawScope::Job, payload).unwrap();
        let expected = flushes(payload).min(
            payload
                .windows(3)
                .filter(|w| *w == [0x1D, 0x76, 0x30])
                .count(),
        );
        assert_eq!(print_through_sim(payload).await, expected, "{payload:02x?}");
        compared += 1;
    }
    assert!(compared >= 2, "no payload was compared with the emulator");
}
