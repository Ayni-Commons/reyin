//! The raw-payload allow-list through the CPCL encoder (spec DRV-10).
//! The emulator runs carry no firmware coverage.

#![allow(clippy::unwrap_used)]

#[path = "../../../tests/corpus/raw_gate.rs"]
mod raw_gate;

use reyin_driver_cpcl::CpclDriver;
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
    profile.driver = "cpcl".into();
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
    .resolve(&CpclDriver.capabilities(profile))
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
    (CpclDriver.new_job(&profile, &setup).unwrap(), opts)
}

fn filter() -> reyin_model::driver::RawFilter {
    CpclDriver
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
    let checked = raw_gate::run_driver(&CpclDriver, "cpcl");
    assert!(
        checked >= raw_gate::FLOOR,
        "only {checked} verdicts checked"
    );
}

/// Independent of the production tokenizer: a corpus payload is accepted and its print
/// triggers are counted by a separate scanner; the emulator must print as many labels.
async fn print_through_sim(bytes: &[u8]) -> usize {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::Cpcl, "cpcl-sim", "SN1");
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

#[test]
fn raw_accepts_the_golden_payloads() {
    let job: &[&[u8]] = &[
        b"! 0 203 203 16 1\r\nPAGE-WIDTH 64\r\nPRINT\r\n",
        b"! 0 203 203 4 1\r\nPAGE-WIDTH 16\r\nEG 1 4 0 0 F0F0F0F0\r\nPRINT\r\n",
        b"! 0 203 203 4 1\r\nTEXT 4 0 0 0 hi\r\nFORM\r\nPRINT\r\n",
    ];
    for payload in job {
        filter()(RawScope::Job, payload).unwrap();
        assert_accepted_by_encoder(RawScope::Job, payload);
    }
    let element = b"TEXT 4 0 0 0 raw\r\nBOX 0 0 10 10 1\r\n";
    filter()(RawScope::Element, element).unwrap();
    assert_accepted_by_encoder(RawScope::Element, element);
    filter()(RawScope::Element, b"").unwrap();
}

#[test]
fn raw_refuses_the_drivers_own_setting_lines() {
    // The driver writes these itself; a raw payload may not (tone, speed, contrast and
    // tracking are device settings, not print content).
    for line in [
        "CONTRAST 1",
        "SPEED 3",
        "TONE 50",
        "GAP-SENSE",
        "BAR-SENSE",
        "JOURNAL",
    ] {
        let payload = format!("! 0 203 203 4 1\r\n{line}\r\nPRINT\r\n");
        assert_eq!(
            kind(RawScope::Job, payload.as_bytes()),
            RawRefusalKind::NotOnAllowList,
            "{line}"
        );
        assert_refused_by_encoder(RawScope::Job, payload.as_bytes());
    }
}

#[test]
fn raw_refuses_truncated_command() {
    let doc: &[u8] = b"! 0 200 200 100 1\r\nTEXT 4 0 0 0 hi\r\nPRINT\r\n";
    filter()(RawScope::Job, doc).unwrap();
    for cut in 1..doc.len() {
        let verdict = filter()(RawScope::Job, &doc[..cut]);
        if doc[cut - 1] == b'\n' {
            // A whole line but the session is still open.
            assert_eq!(
                verdict.unwrap_err().kind,
                RawRefusalKind::UnbalancedFormat,
                "cut {cut}"
            );
        } else {
            assert_eq!(
                verdict.unwrap_err().kind,
                RawRefusalKind::Truncated,
                "cut {cut}"
            );
        }
        assert_refused_by_encoder(RawScope::Job, &doc[..cut]);
    }
    assert_eq!(kind(RawScope::Job, b""), RawRefusalKind::Truncated);
}

#[test]
fn raw_refuses_nul_and_c0() {
    for byte in (0u8..0x20).chain([0x7F]) {
        if byte == b'\n' {
            continue;
        }
        let payload = [b"TEXT 4 0 0 0 a".as_slice(), &[byte], b"b\n"].concat();
        assert_eq!(
            kind(RawScope::Element, &payload),
            RawRefusalKind::ControlByte,
            "byte {byte:#04x}"
        );
        assert_refused_by_encoder(RawScope::Element, &payload);
    }
    assert_eq!(kind(RawScope::Job, b"\0\n"), RawRefusalKind::ControlByte);
}

#[test]
fn raw_limits_at_the_boundary() {
    // A fragment of exactly 64 KiB passes, one byte more is TooLarge.
    let mut line = b"TEXT 4 0 0 0 ".to_vec();
    line.extend(std::iter::repeat_n(b'a', 16 * 1024 - 13 - 1));
    line.push(b'\n');
    assert_eq!(line.len(), 16 * 1024);
    let mut full = line.repeat(4);
    filter()(RawScope::Element, &full).unwrap();
    assert_accepted_by_encoder(RawScope::Element, &full);
    full.push(b'x');
    assert_eq!(kind(RawScope::Element, &full), RawRefusalKind::TooLarge);
    assert_refused_by_encoder(RawScope::Element, &full);
    // One line over 16 KiB is TooLarge although the payload is small.
    let mut long = b"TEXT 4 0 0 0 ".to_vec();
    long.extend(std::iter::repeat_n(b'a', 16 * 1024));
    long.push(b'\n');
    assert_eq!(kind(RawScope::Element, &long), RawRefusalKind::TooLarge);
    // A whole job of exactly 4 MiB passes, one byte more is TooLarge.
    let mut job = b"! 0 200 200 1 1\nL 0 0 1 1 1\n".to_vec();
    job.extend(b"FORM\n".repeat(838_854));
    job.extend_from_slice(b"PRINT\n");
    assert_eq!(job.len(), 4 * 1024 * 1024);
    filter()(RawScope::Job, &job).unwrap();
    job.push(b'\n');
    assert_eq!(kind(RawScope::Job, &job), RawRefusalKind::TooLarge);
    // 256 print triggers pass, 257 are TooManyPrints.
    let session = b"! 0 200 200 1 1\nPRINT\n";
    filter()(RawScope::Job, &session.repeat(256)).unwrap();
    assert_eq!(
        kind(RawScope::Job, &session.repeat(257)),
        RawRefusalKind::TooManyPrints
    );
}

#[test]
fn raw_declared_length_is_consumed_exactly() {
    // The data holds a line feed and text that looks like a command: still data.
    let ok = [b"CG 4 1 0 0 ".as_slice(), b"\nPR\n", b"\n"].concat();
    filter()(RawScope::Element, &ok).unwrap();
    assert_accepted_by_encoder(RawScope::Element, &ok);
    let hex = b"EG 1 2 0 0 F00F\r\n";
    filter()(RawScope::Element, hex).unwrap();
    // A short declared length leaves the rest to be read as commands: refused.
    let lie = b"CG 1 1 0 0 a\nPRINT\n";
    assert_eq!(kind(RawScope::Element, lie), RawRefusalKind::NotOnAllowList);
    assert_refused_by_encoder(RawScope::Element, lie);
    assert_eq!(
        kind(RawScope::Element, b"CG 9 9 0 0 abc\n"),
        RawRefusalKind::BadLength
    );
    assert_eq!(
        kind(RawScope::Element, b"CG 1 1 0 0 ab\n"),
        RawRefusalKind::BadLength
    );
    assert_eq!(
        kind(RawScope::Element, b"EG 1 2 0 0 F0\n"),
        RawRefusalKind::BadLength
    );
    assert_refused_by_encoder(RawScope::Job, b"! 0 200 200 1 1\nCG 9 9 0 0 abc\nPRINT\n");
    // The data block limit: 1 MiB passes, one more byte of width is TooLarge.
    let mut big = b"! 0 200 200 1 1\nCG 1024 1024 0 0 ".to_vec();
    big.extend(std::iter::repeat_n(0u8, 1024 * 1024));
    big.extend_from_slice(b"\nPRINT\n");
    filter()(RawScope::Job, &big).unwrap();
    assert_eq!(
        kind(RawScope::Element, b"CG 1025 1024 0 0 \n"),
        RawRefusalKind::TooLarge
    );
}

#[test]
fn utilities_and_file_download_refused() {
    for line in [
        "! UTILITIES",
        "! U1 setvar \"device.languages\" \"line_print\"",
        "! U1 getvar \"allcv\"",
        "! U1 do \"file.dir\" \"e\"",
        "! DF X.TXT 4",
        "PCX 0 0",
        "TONE 50",
        "SPEED 3",
        "ON-FEED IGNORE",
    ] {
        let payload = format!("{line}\r\nPRINT\r\n");
        for scope in [RawScope::Job, RawScope::Element] {
            assert_eq!(
                kind(scope, payload.as_bytes()),
                RawRefusalKind::NotOnAllowList,
                "{line}"
            );
            assert_refused_by_encoder(scope, payload.as_bytes());
        }
        // After a valid header.
        let mixed = format!("! 0 200 200 1 1\r\n{line}\r\nPRINT\r\n");
        assert_eq!(
            kind(RawScope::Job, mixed.as_bytes()),
            RawRefusalKind::NotOnAllowList,
            "{line}"
        );
    }
}

#[test]
fn header_qty_must_be_one() {
    filter()(RawScope::Job, b"! 0 200 200 100 1\nPRINT\n").unwrap();
    for bad in [
        "! 0 200 200 100 2",
        "! 0 200 200 100 0",
        "! 0 200 200 100",
        "! 0 200 200 100 1 1",
        "! 0 200 200 100 01x",
    ] {
        let payload = format!("{bad}\nPRINT\n");
        assert_eq!(
            kind(RawScope::Job, payload.as_bytes()),
            RawRefusalKind::BadParameter,
            "{bad}"
        );
        assert_refused_by_encoder(RawScope::Job, payload.as_bytes());
    }
    // Content outside a session and sessions that never close are refused as a whole.
    assert_eq!(
        kind(RawScope::Job, b"TEXT 4 0 0 0 x\n"),
        RawRefusalKind::UnbalancedFormat
    );
    assert_eq!(
        kind(RawScope::Job, b"! 0 200 200 1 1\n"),
        RawRefusalKind::UnbalancedFormat
    );
    assert_eq!(
        kind(RawScope::Element, b"! 0 200 200 1 1\n"),
        RawRefusalKind::NotOnAllowList
    );
    assert_eq!(
        kind(RawScope::Element, b"PRINT\n"),
        RawRefusalKind::NotOnAllowList
    );
}

#[test]
fn bare_cr_is_refused() {
    for bad in [
        &b"TEXT 4 0 0 0 a\rTEXT 4 0 0 0 b\n"[..],
        b"FORM\r\r\n",
        b"FORM\r",
        b"TEXT 4 0 0 0 a\rb\n",
    ] {
        assert!(filter()(RawScope::Element, bad).is_err(), "{bad:?}");
        assert_refused_by_encoder(RawScope::Element, bad);
    }
    filter()(RawScope::Element, b"TEXT 4 0 0 0 a\r\nBOX 0 0 1 1 1\n").unwrap();
}

#[tokio::test]
async fn raw_tokenizer_and_emulator_scan_are_consistent() {
    // No firmware coverage. An independent scanner (not the production tokenizer) counts
    // the `PRINT` lines of each accepted small whole-job corpus payload; the emulator must
    // print that many labels.
    let mut compared = 0;
    for entry in raw_gate::entries_for("cpcl") {
        let small = entry.bytes.len() < 4096;
        if !entry.accept || !entry.scopes.contains(&RawScope::Job) || !small {
            continue;
        }
        let text = String::from_utf8_lossy(&entry.bytes).to_string();
        let prints = text.lines().filter(|l| l.trim_end() == "PRINT").count();
        assert_eq!(
            print_through_sim(&entry.bytes).await,
            prints,
            "{}",
            entry.id
        );
        compared += 1;
    }
    assert!(compared >= 1, "no payload was compared with the emulator");
}
