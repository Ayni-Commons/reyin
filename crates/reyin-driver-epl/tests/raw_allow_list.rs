//! The raw-payload allow-list through the EPL2 encoder (spec DRV-10).
//! The emulator runs carry no firmware coverage.

#![allow(clippy::unwrap_used)]

#[path = "../../../tests/corpus/raw_gate.rs"]
mod raw_gate;

use reyin_driver_epl::EplDriver;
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
    profile.driver = "epl".into();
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
    .resolve(&EplDriver.capabilities(profile))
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
    (EplDriver.new_job(&profile, &setup).unwrap(), opts)
}

fn filter() -> reyin_model::driver::RawFilter {
    EplDriver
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
    let checked = raw_gate::run_driver(&EplDriver, "epl");
    assert!(
        checked >= raw_gate::FLOOR,
        "only {checked} verdicts checked"
    );
}

/// Independent of the production tokenizer: a corpus payload is accepted and its print
/// triggers are counted by a separate scanner; the emulator must print as many labels.
async fn print_through_sim(bytes: &[u8]) -> usize {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::Epl, "zebra-lp2844-203", "SN1");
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
        b"q203\nQ812,16\nA20,20,0,3,1,1,N,\"hi\"\nP1\n",
        b"N\nq203\nQ812,16\nZT\nOD\nGW0,0,2,1,\x7f\xff\nP1\n",
    ];
    for payload in job {
        filter()(RawScope::Job, payload).unwrap();
        assert_accepted_by_encoder(RawScope::Job, payload);
    }
    let element = b"A0,0,0,3,1,1,N,\"raw\"\nLO0,0,10,2\n";
    filter()(RawScope::Element, element).unwrap();
    assert_accepted_by_encoder(RawScope::Element, element);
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
    // The driver writes the speed (`S`) and darkness (`D`) lines from the print options;
    // a raw payload may not carry them, so they are taken out of the header before the
    // rest (including the always-written `O` line) is checked.
    let graphic = out.windows(2).position(|w| w == b"GW").unwrap();
    let mut replay: Vec<u8> = out[..graphic]
        .split_inclusive(|&b| b == b'\n')
        .filter(|line| !matches!(line.first(), Some(b'S' | b'D')))
        .flatten()
        .copied()
        .collect();
    replay.extend_from_slice(&out[graphic..]);
    assert!(
        out[..graphic]
            .split(|&b| b == b'\n')
            .any(|line| line.first() == Some(&b'O')),
        "the O line is always written"
    );
    filter()(RawScope::Job, &replay).unwrap();
}

#[test]
fn raw_refuses_truncated_command() {
    let doc: &[u8] = b"N\nq203\nA20,20,0,3,1,1,N,\"hi\"\nP1\n";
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
        if matches!(byte, b'\n' | b'\r') {
            continue;
        }
        let token = [b"X0,0,1,1,1".as_slice(), &[byte], b"\n"].concat();
        assert_eq!(
            kind(RawScope::Element, &token),
            RawRefusalKind::ControlByte,
            "byte {byte:#04x}"
        );
        assert_refused_by_encoder(RawScope::Element, &token);
        assert_refused_by_encoder(RawScope::Job, &token);
        if byte != b'\t' {
            let string = [b"A1,1,0,3,1,1,N,\"a".as_slice(), &[byte], b"b\"\n"].concat();
            assert_eq!(
                kind(RawScope::Element, &string),
                RawRefusalKind::ControlByte,
                "byte {byte:#04x}"
            );
        }
    }
    assert_eq!(kind(RawScope::Job, b"\0\n"), RawRefusalKind::ControlByte);
}

#[test]
fn raw_limits_at_the_boundary() {
    // A fragment of exactly 64 KiB passes, one byte more is TooLarge.
    let mut element = b"A1,1,0,1,1,1,N,\"".to_vec();
    element.extend(std::iter::repeat_n(b'a', 16 * 1024 - 16 - 1 - 1));
    element.extend_from_slice(b"\"\n");
    assert_eq!(element.len(), 16 * 1024);
    let mut full = element.repeat(4);
    assert_eq!(full.len(), 64 * 1024);
    filter()(RawScope::Element, &full).unwrap();
    assert_accepted_by_encoder(RawScope::Element, &full);
    full.extend_from_slice(b"X");
    assert_eq!(kind(RawScope::Element, &full), RawRefusalKind::TooLarge);
    assert_refused_by_encoder(RawScope::Element, &full);
    // One line over 16 KiB is TooLarge although the payload is small.
    let mut long = b"A1,1,0,1,1,1,N,\"".to_vec();
    long.extend(std::iter::repeat_n(b'a', 16 * 1024));
    long.extend_from_slice(b"\"\n");
    assert_eq!(kind(RawScope::Element, &long), RawRefusalKind::TooLarge);
    // A whole job of 4 MiB passes, one byte more is TooLarge.
    let mut job = b"N\n".repeat(2 * 1024 * 1024);
    filter()(RawScope::Job, &job).unwrap();
    job.push(b'N');
    assert_eq!(kind(RawScope::Job, &job), RawRefusalKind::TooLarge);
    // 256 print triggers pass, 257 are TooManyPrints.
    filter()(RawScope::Job, &b"P1\n".repeat(256)).unwrap();
    assert_eq!(
        kind(RawScope::Job, &b"P1\n".repeat(257)),
        RawRefusalKind::TooManyPrints
    );
}

#[test]
fn raw_declared_length_is_consumed_exactly() {
    // The data holds a line feed and text that looks like a refused command: still data.
    let ok = [b"GW0,0,3,2,".as_slice(), b"\nFK\"x\"", b"\n"].concat();
    filter()(RawScope::Element, &ok).unwrap();
    assert_accepted_by_encoder(RawScope::Element, &ok);
    // A short declared length leaves the rest to be read as commands: refused.
    let lie = [b"GW0,0,1,1,".as_slice(), b"a\nFK\"x\"\n"].concat();
    assert_eq!(
        kind(RawScope::Element, &lie),
        RawRefusalKind::NotOnAllowList
    );
    assert_refused_by_encoder(RawScope::Element, &lie);
    // A long declared length that overruns the payload.
    assert_eq!(
        kind(RawScope::Element, b"GW0,0,9,9,abc\n"),
        RawRefusalKind::BadLength
    );
    assert_refused_by_encoder(RawScope::Job, b"GW0,0,9,9,abc\n");
    // The data block limit: 1 MiB passes, one more byte of width is TooLarge.
    let mut big = b"GW0,0,1024,1024,".to_vec();
    big.extend(std::iter::repeat_n(0u8, 1024 * 1024));
    big.push(b'\n');
    filter()(RawScope::Job, &big).unwrap();
    assert_eq!(
        kind(RawScope::Job, b"GW0,0,1025,1024,\n"),
        RawRefusalKind::TooLarge
    );
}

#[test]
fn form_store_and_delete_refused() {
    for line in [
        "FK\"F\"",
        "FS\"F\"",
        "FR\"F\"",
        "FE",
        "FI\"F\"",
        "GG0,0,\"G\"",
        "GM\"G\",10",
        "GK\"G\"",
        "GI",
        "^@",
        "^default",
        "^ee",
        "JF",
        "UN",
        "oR",
        "Y",
        "V00,10,N,\"x\"",
        "I8,1,001",
    ] {
        let payload = format!("{line}\n");
        for scope in [RawScope::Job, RawScope::Element] {
            assert_eq!(
                kind(scope, payload.as_bytes()),
                RawRefusalKind::NotOnAllowList,
                "{line}"
            );
            assert_refused_by_encoder(scope, payload.as_bytes());
        }
        // After valid content, and in lines that start like an allowed command.
        let mixed = format!("A1,1,0,1,1,1,N,\"x\"\r\n{line}\r\n");
        assert_eq!(
            kind(RawScope::Job, mixed.as_bytes()),
            RawRefusalKind::NotOnAllowList,
            "{line}"
        );
    }
}

#[test]
fn print_count_must_be_one() {
    for ok in ["P1\n", "P1,1\n", "P1\r\n"] {
        filter()(RawScope::Job, ok.as_bytes()).unwrap();
    }
    for bad in [
        "P2\n", "P1,2\n", "P0\n", "P\n", "P01\n", "P65535\n", "P1,1,1\n",
    ] {
        assert_eq!(
            kind(RawScope::Job, bad.as_bytes()),
            RawRefusalKind::BadParameter,
            "{bad}"
        );
        assert_refused_by_encoder(RawScope::Job, bad.as_bytes());
    }
}

#[test]
fn bare_cr_is_refused() {
    for bad in [
        &b"X0,0,1,1,1\rLO0,0,1,1\n"[..],
        b"X0,0,1,1,1\r\r\n",
        b"X0,0,1,1,1\r",
        b"A1,1,0,1,1,1,N,\"a\rb\"\n",
    ] {
        assert!(filter()(RawScope::Element, bad).is_err(), "{bad:?}");
        assert_refused_by_encoder(RawScope::Element, bad);
    }
    filter()(RawScope::Element, b"X0,0,1,1,1\r\nLO0,0,1,1\n").unwrap();
}

#[tokio::test]
async fn raw_tokenizer_and_emulator_scan_are_consistent() {
    // No firmware coverage. An independent scanner (not the production tokenizer) counts
    // the `P` lines of each accepted whole-job corpus payload that sets up a page; the
    // emulator must print that many labels.
    fn scan_prints(bytes: &[u8]) -> usize {
        let (mut prints, mut i) = (0usize, 0usize);
        while i < bytes.len() {
            let end = bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |n| i + n);
            let line = &bytes[i..end];
            if line.starts_with(b"GW") {
                let text = String::from_utf8_lossy(line).to_string();
                let nums: Vec<usize> = text[2..]
                    .splitn(5, ',')
                    .take(4)
                    .map(|v| v.parse().unwrap())
                    .collect();
                let data_at = i + 2 + text[2..].match_indices(',').nth(3).unwrap().0 + 1;
                i = data_at + nums[2] * nums[3] + 1;
                continue;
            }
            if line.first() == Some(&b'P') {
                prints += 1;
            }
            i = end + 1;
        }
        prints
    }
    let mut compared = 0;
    for entry in raw_gate::entries_for("epl") {
        let starts = |c: u8| {
            entry
                .bytes
                .split(|&b| b == b'\n')
                .any(|l| l.first() == Some(&c))
        };
        if !entry.accept
            || !entry.scopes.contains(&RawScope::Job)
            || entry.bytes.len() > 4096
            || !starts(b'q')
            || !starts(b'Q')
        {
            continue;
        }
        assert_eq!(
            print_through_sim(&entry.bytes).await,
            scan_prints(&entry.bytes),
            "{}",
            entry.id
        );
        compared += 1;
    }
    assert!(compared >= 1, "no payload was compared with the emulator");
}

/// M3: the driver always writes an `O` line, a bare `O` when no option applies, so an `O`
/// option a raw job set does not carry over into later jobs.
#[test]
fn every_page_writes_an_o_line_even_with_no_option() {
    let profile = profile();
    let mut opts = options(&profile);
    opts.print_method = reyin_model::options::PrintMethod::ThermalTransfer;
    opts.label_mode = reyin_model::options::LabelMode::TearOff;
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies: 1,
        pages: Some(1),
        title: "raw".into(),
    };
    let mut enc = EplDriver.new_job(&profile, &setup).unwrap();
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    enc.begin_page(&page(&opts, 16, 2), &mut out).unwrap();
    assert!(
        out.split(|&b| b == b'\n').any(|line| line == b"O"),
        "{}",
        String::from_utf8_lossy(&out)
    );
}
