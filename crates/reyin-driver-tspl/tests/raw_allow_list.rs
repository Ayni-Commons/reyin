//! The raw-payload allow-list through the TSPL encoder (spec DRV-10).
//! The emulator runs carry no firmware coverage.

#![allow(clippy::unwrap_used)]

#[path = "../../../tests/corpus/raw_gate.rs"]
mod raw_gate;

use reyin_driver_tspl::TsplDriver;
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
    profile.driver = "tspl".into();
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
    .resolve(&TsplDriver.capabilities(profile))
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
    (TsplDriver.new_job(&profile, &setup).unwrap(), opts)
}

fn filter() -> reyin_model::driver::RawFilter {
    TsplDriver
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
    let checked = raw_gate::run_driver(&TsplDriver, "tspl");
    assert!(
        checked >= raw_gate::FLOOR,
        "only {checked} verdicts checked"
    );
}

/// Independent of the production tokenizer: a corpus payload is accepted and its print
/// triggers are counted by a separate scanner; the emulator must print as many labels.
async fn print_through_sim(bytes: &[u8]) -> usize {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::Tspl, "tsc-te210", "SN1");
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
        b"SIZE 4,2\r\nCLS\r\nPRINT 1\r\n",
        b"SIZE 25.4 mm,25.4 mm\r\nCLS\r\nBITMAP 0,0,1,1,0,\x7F\r\nPRINT 1\r\n",
    ];
    for payload in job {
        filter()(RawScope::Job, payload).unwrap();
        assert_accepted_by_encoder(RawScope::Job, payload);
    }
    let element: &[&[u8]] = &[
        b"BARCODE 0,0,\"128\",40,40\r\n",
        b"TEXT 0,0,\"3\",0,1,1,\"x\"\r\n",
    ];
    for payload in element {
        filter()(RawScope::Element, payload).unwrap();
        assert_accepted_by_encoder(RawScope::Element, payload);
    }
    filter()(RawScope::Element, b"").unwrap();
}

#[test]
fn a_refused_raw_element_is_never_buffered_and_a_refused_job_never_writes_the_codepage() {
    let (mut enc, opts, mut out) = encoder_in(RawScope::Element);
    let p = page(&opts, 128, 64);
    enc.raw(b"KILL \"A.BAS\"\r\n", &mut out).unwrap_err();
    enc.end_page(&p, &mut out).unwrap();
    let text = String::from_utf8_lossy(&out).to_string();
    assert!(
        !text.contains("KILL") && !text.contains("CODEPAGE"),
        "{text}"
    );
    // A refused raw job leaves the codepage line for the next accepted one.
    let (mut enc, _, mut out) = encoder_in(RawScope::Job);
    enc.raw(b"DOWNLOAD \"A\",1,x\r\n", &mut out).unwrap_err();
    assert!(out.is_empty());
    enc.raw(b"CLS\r\n", &mut out).unwrap();
    assert!(
        String::from_utf8_lossy(&out).starts_with("CODEPAGE"),
        "{out:?}"
    );
}

#[test]
fn raw_refuses_truncated_command() {
    let doc: &[u8] = b"SIZE 4,2\r\nCLS\r\nTEXT 1,1,\"1\",0,1,1,\"hi\"\r\nPRINT 1\r\n";
    filter()(RawScope::Job, doc).unwrap();
    for cut in 1..doc.len() {
        let verdict = filter()(RawScope::Job, &doc[..cut]);
        if doc[cut - 1] == b'\n' {
            assert!(verdict.is_ok(), "cut at the line boundary {cut}");
        } else {
            assert_eq!(
                verdict.unwrap_err().kind,
                RawRefusalKind::Truncated,
                "cut {cut}"
            );
            assert_refused_by_encoder(RawScope::Job, &doc[..cut]);
        }
    }
    assert_eq!(kind(RawScope::Job, b""), RawRefusalKind::Truncated);
}

#[test]
fn raw_refuses_nul_and_c0() {
    for byte in (0u8..0x20).chain([0x7F]) {
        if matches!(byte, b'\n' | b'\t') {
            continue;
        }
        if byte != b'\r' {
            // A CR before the LF is the CR LF terminator.
            let token = [b"BAR 0,0,1,1".as_slice(), &[byte], b"\r\n"].concat();
            assert_eq!(
                kind(RawScope::Element, &token),
                RawRefusalKind::ControlByte,
                "byte {byte:#04x}"
            );
            assert_refused_by_encoder(RawScope::Element, &token);
        }
        let string = [b"TEXT 1,1,\"1\",0,1,1,\"a".as_slice(), &[byte], b"b\"\r\n"].concat();
        assert_eq!(
            kind(RawScope::Element, &string),
            RawRefusalKind::ControlByte,
            "byte {byte:#04x}"
        );
        assert_refused_by_encoder(RawScope::Job, &string);
    }
    assert_eq!(kind(RawScope::Job, b"\0\r\n"), RawRefusalKind::ControlByte);
}

#[test]
fn raw_limits_at_the_boundary() {
    // A fragment of exactly 64 KiB passes, one byte more is TooLarge.
    let mut line = b"TEXT 1,1,\"1\",0,1,1,\"".to_vec();
    line.extend(std::iter::repeat_n(b'a', 16 * 1024 - 20 - 3));
    line.extend_from_slice(b"\"\r\n");
    assert_eq!(line.len(), 16 * 1024);
    let mut full = line.repeat(4);
    filter()(RawScope::Element, &full).unwrap();
    assert_accepted_by_encoder(RawScope::Element, &full);
    full.push(b'x');
    assert_eq!(kind(RawScope::Element, &full), RawRefusalKind::TooLarge);
    assert_refused_by_encoder(RawScope::Element, &full);
    // One line over 16 KiB is TooLarge although the payload is small.
    let mut long = b"TEXT 1,1,\"1\",0,1,1,\"".to_vec();
    long.extend(std::iter::repeat_n(b'a', 16 * 1024));
    long.extend_from_slice(b"\"\r\n");
    assert_eq!(kind(RawScope::Element, &long), RawRefusalKind::TooLarge);
    // A whole job of 4 MiB passes, one byte more is TooLarge.
    let mut job = b"BAR 0,0,1,1\r\n".repeat(322_638);
    job.extend_from_slice(b"CLS\r\nCLS\r\n");
    assert_eq!(job.len(), 4 * 1024 * 1024);
    filter()(RawScope::Job, &job).unwrap();
    job.push(b'\n');
    assert_eq!(kind(RawScope::Job, &job), RawRefusalKind::TooLarge);
    // 256 print triggers pass, 257 are TooManyPrints.
    filter()(RawScope::Job, &b"PRINT 1\r\n".repeat(256)).unwrap();
    assert_eq!(
        kind(RawScope::Job, &b"PRINT 1\r\n".repeat(257)),
        RawRefusalKind::TooManyPrints
    );
}

#[test]
fn raw_declared_length_is_consumed_exactly() {
    // The data holds a line feed and text that looks like a refused command: still data.
    let ok = [b"BITMAP 0,0,5,1,0,".as_slice(), b"\nKILL", b"\r\n"].concat();
    filter()(RawScope::Element, &ok).unwrap();
    assert_accepted_by_encoder(RawScope::Element, &ok);
    // A short declared length leaves the rest to be read as commands: refused.
    let lie = b"BITMAP 0,0,1,1,0,a\r\nKILL \"A\"\r\n";
    assert_eq!(kind(RawScope::Element, lie), RawRefusalKind::NotOnAllowList);
    assert_refused_by_encoder(RawScope::Element, lie);
    assert_eq!(
        kind(RawScope::Element, b"BITMAP 0,0,9,9,0,abc\n"),
        RawRefusalKind::BadLength
    );
    assert_eq!(
        kind(RawScope::Element, b"BITMAP 0,0,1,1,0,ab\n"),
        RawRefusalKind::BadLength
    );
    assert_refused_by_encoder(RawScope::Job, b"BITMAP 0,0,9,9,0,abc\n");
    // The data block limit: 1 MiB passes, one more byte of width is TooLarge.
    let mut big = b"BITMAP 0,0,1024,1024,0,".to_vec();
    big.extend(std::iter::repeat_n(0u8, 1024 * 1024));
    big.extend_from_slice(b"\r\n");
    filter()(RawScope::Job, &big).unwrap();
    assert_eq!(
        kind(RawScope::Job, b"BITMAP 0,0,1025,1024,0,\n"),
        RawRefusalKind::TooLarge
    );
}

#[test]
fn download_kill_move_run_set_refused() {
    for line in [
        "DOWNLOAD F,\"A.BAS\",10,0123456789",
        "FILES",
        "KILL \"A.BAS\"",
        "MOVE",
        "RUN \"A.BAS\"",
        "EOP",
        "PUTBMP 0,0,\"A.BMP\"",
        "PUTPCX 0,0,\"A.PCX\"",
        "SET TEAR ON",
        "SET CUTTER ON",
        "SPEED 4",
        "DENSITY 8",
        "SELFTEST",
        "INITIALPRINTER",
        "OUT \"X\"",
        "NET",
        "WLAN",
        "CUT",
        "BACKFEED 10",
        "LIMITFEED 10",
    ] {
        let payload = format!("{line}\r\n");
        for scope in [RawScope::Job, RawScope::Element] {
            assert_eq!(
                kind(scope, payload.as_bytes()),
                RawRefusalKind::NotOnAllowList,
                "{line}"
            );
            assert_refused_by_encoder(scope, payload.as_bytes());
        }
        // Lower case and after valid content.
        let mixed = format!("SIZE 4,2\r\nCLS\r\n{}\r\n", line.to_lowercase());
        assert_eq!(
            kind(RawScope::Job, mixed.as_bytes()),
            RawRefusalKind::NotOnAllowList,
            "{line}"
        );
    }
}

#[test]
fn print_count_must_be_one() {
    for ok in ["PRINT 1\r\n", "PRINT 1,1\r\n", "print 1\r\n"] {
        filter()(RawScope::Job, ok.as_bytes()).unwrap();
    }
    for bad in [
        "PRINT 2\r\n",
        "PRINT 1,2\r\n",
        "PRINT 0\r\n",
        "PRINT\r\n",
        "PRINT 01\r\n",
        "PRINT 65535,1\r\n",
        "PRINT 1,1,1\r\n",
    ] {
        assert_eq!(
            kind(RawScope::Job, bad.as_bytes()),
            RawRefusalKind::BadParameter,
            "{bad}"
        );
        assert_refused_by_encoder(RawScope::Job, bad.as_bytes());
    }
    assert_eq!(
        kind(RawScope::Element, b"PRINT 1\r\n"),
        RawRefusalKind::NotOnAllowList
    );
}

#[test]
fn bare_cr_is_refused() {
    for bad in [
        &b"BAR 0,0,1,1\rBAR 0,0,1,1\n"[..],
        b"CLS\r\r\n",
        b"CLS\r",
        b"TEXT 1,1,\"1\",0,1,1,\"a\rb\"\n",
    ] {
        assert!(filter()(RawScope::Job, bad).is_err(), "{bad:?}");
        assert_refused_by_encoder(RawScope::Job, bad);
    }
    filter()(RawScope::Job, b"CLS\r\nBAR 0,0,1,1\r\n").unwrap();
}

#[tokio::test]
async fn raw_tokenizer_and_emulator_scan_are_consistent() {
    // No firmware coverage. An independent scanner (not the production tokenizer) counts
    // the `PRINT` lines of each accepted small whole-job corpus payload that sets a size;
    // the emulator must print that many labels.
    let mut compared = 0;
    for entry in raw_gate::entries_for("tspl") {
        let text = String::from_utf8_lossy(&entry.bytes).to_string();
        if !entry.accept
            || !entry.scopes.contains(&RawScope::Job)
            || entry.bytes.len() > 4096
            || !text.starts_with("SIZE")
        {
            continue;
        }
        let prints = text
            .lines()
            .filter(|l| l.to_ascii_uppercase().starts_with("PRINT"))
            .count();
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
