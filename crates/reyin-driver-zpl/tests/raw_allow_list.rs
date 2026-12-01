//! The raw-payload allow-list through the ZPL encoder (spec DRV-10).
//! Every verdict is also asserted through `Driver::raw_filter`, the accessor core and
//! the connector call. The emulator runs carry no firmware coverage.

#![allow(clippy::unwrap_used)]

#[path = "../../../tests/corpus/raw_gate.rs"]
mod raw_gate;

use reyin_driver_zpl::ZplDriver;
use reyin_model::ErrorCode;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::{Driver, JobEncoder, RawRefusalKind, RawScope};
use reyin_model::ids::JobId;
use reyin_model::media::MediaSize;
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup};
use reyin_model::testing::test_profile;
use reyin_model::units::{Dots, Um};
use reyin_sim::zpl::{ZplAction, ZplEmulator};

const KIB: usize = 1024;

fn profile() -> DeviceProfile {
    let mut profile = test_profile();
    profile.driver = "zpl".into();
    profile.driver_options = serde_json::json!({"compression": "hex"});
    profile
}

fn options(profile: &DeviceProfile) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(100),
            length: Some(Um::from_mm(150)),
        }),
        media_tracking: Some(MediaTracking::Gap),
        ..Default::default()
    }
    .resolve(&ZplDriver.capabilities(profile))
    .unwrap()
}

fn encoder() -> (Box<dyn JobEncoder>, PageSetup) {
    let profile = profile();
    let opts = options(&profile);
    let setup = JobSetup {
        job: JobId::new(),
        options: opts.clone(),
        copies: 1,
        pages: Some(1),
        title: "raw".into(),
    };
    let page = PageSetup {
        index: 0,
        width: Dots(8),
        length: Dots(1),
        dpi: opts.resolution,
        options: opts,
        last: true,
    };
    (ZplDriver.new_job(&profile, &setup).unwrap(), page)
}

/// An encoder in the state the scope implies: `Job` right after `begin_job`, `Element`
/// inside an open page. Returns the bytes written so far.
fn encoder_in(scope: RawScope) -> (Box<dyn JobEncoder>, Vec<u8>) {
    let (mut enc, page) = encoder();
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    if scope == RawScope::Element {
        enc.begin_page(&page, &mut out).unwrap();
    }
    (enc, out)
}

fn filter() -> reyin_model::driver::RawFilter {
    ZplDriver
        .raw_filter(&reyin_model::testing::test_profile())
        .unwrap()
}

fn kind(scope: RawScope, data: &[u8]) -> RawRefusalKind {
    filter()(scope, data).unwrap_err().kind
}

/// Refused through the encoder: `EUnsupportedOption`, `out` untouched.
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

/// The wrapper a scope needs around a fragment.
fn framed(scope: RawScope, fragment: &str) -> String {
    match scope {
        RawScope::Job => format!("^XA{fragment}^XZ"),
        RawScope::Element => fragment.to_string(),
    }
}

#[test]
fn raw_filter_applies_outside_page() {
    // The encoder is in `begin_job` state: no page is open. Before this package the
    // allow-list was only checked inside a page and these passed unchanged.
    for payload in [
        &b"^XA^PQ5^XZ"[..],
        b"~HS",
        b"^XA^DFE:X.ZPL^XZ",
        b"~SD15^CC!^xa^FO10,10^FDhello^FS^XZ^",
    ] {
        let (mut enc, mut out) = encoder_in(RawScope::Job);
        let error = enc.raw(payload, &mut out).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption, "{payload:?}");
        assert!(out.is_empty(), "nothing is written: {payload:?}");
        assert!(filter()(RawScope::Job, payload).is_err());
    }
}

#[test]
fn raw_allow_list_rejects_pq_df_is_md_network() {
    let names = [
        "PQ", "DF", "IS", "MD", "NC", "ND", "NI", "NN", "NP", "NS", "NT", "WA", "WE", "WI", "WL",
        "WP", "WR", "WS",
    ];
    for scope in [RawScope::Job, RawScope::Element] {
        for name in names {
            for spelled in [
                name.to_string(),
                name.to_lowercase(),
                format!("{}{}", &name[..1], name[1..].to_lowercase()),
            ] {
                for gap in ["", " ", "\r\n", "\n\t "] {
                    let payload = framed(
                        scope,
                        &format!("^FO1,1^FDa^FS{gap}^{spelled}1,2,3{gap}^FO2,2^FDb^FS"),
                    );
                    assert_eq!(
                        kind(scope, payload.as_bytes()),
                        RawRefusalKind::NotOnAllowList,
                        "{payload:?} ({scope:?})"
                    );
                    assert_refused_by_encoder(scope, payload.as_bytes());
                }
            }
        }
    }
}

#[test]
fn raw_accepts_the_golden_payloads() {
    let goldens: &[(RawScope, &[u8])] = &[
        (RawScope::Job, b"^XA^XZ"),
        (RawScope::Job, b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,F0^FS^XZ"),
        (RawScope::Job, b"^XA^FO10,10^A0N,30,30^FDHELLO^FS^XZ"),
        (RawScope::Job, b"^XA^FO10,10^FDraw^FS^XZ"),
        (RawScope::Element, b"^FO10,10^FDhello^FS"),
        (RawScope::Element, b"^FO50,50^FDX^FS"),
    ];
    for &(scope, payload) in goldens {
        filter()(scope, payload).unwrap();
        let (mut enc, mut out) = encoder_in(scope);
        let before = out.len();
        enc.raw(payload, &mut out).unwrap();
        assert_eq!(&out[before..], payload, "accepted bytes pass unchanged");
    }
}

#[test]
fn raw_refuses_truncated_command() {
    let doc = b"^XA^FO10,10^A0N,30,30^FDhello^FS^GFA,1,1,1,F0^FS^XZ";
    filter()(RawScope::Job, doc).unwrap();
    for cut in 0..doc.len() {
        assert!(
            filter()(RawScope::Job, &doc[..cut]).is_err(),
            "a document cut at byte {cut} is refused whole"
        );
    }
    let fragment = b"^FO10,10^FDhello^FS^";
    assert_eq!(kind(RawScope::Element, fragment), RawRefusalKind::Truncated);
    assert_eq!(kind(RawScope::Element, b"^F"), RawRefusalKind::Truncated);
}

#[test]
fn raw_refuses_nul_and_c0() {
    for byte in (0u8..0x20).chain([0x7F]) {
        if matches!(byte, b'\t' | b'\r' | b'\n') {
            continue;
        }
        for scope in [RawScope::Job, RawScope::Element] {
            let payload = framed(scope, &format!("^FO1,1^FDa{}b^FS", byte as char));
            assert_eq!(
                kind(scope, payload.as_bytes()),
                RawRefusalKind::ControlByte,
                "byte {byte:#04x} ({scope:?})"
            );
            assert_refused_by_encoder(scope, payload.as_bytes());
        }
    }
    // Tab, CR and LF are whitespace and stay legal inside field data.
    filter()(RawScope::Element, b"^FDa\tb\r\nc^FS").unwrap();
}

#[test]
fn raw_limits_at_the_boundary() {
    // Element body: 64 KiB passes, one more byte is TooLarge.
    let mut exact = "^FS".repeat(64 * KIB / 3).into_bytes();
    exact.resize(64 * KIB, b'\n');
    assert_eq!(exact.len(), 64 * KIB);
    filter()(RawScope::Element, &exact).unwrap();
    exact.push(b'\n');
    assert_eq!(kind(RawScope::Element, &exact), RawRefusalKind::TooLarge);
    assert_refused_by_encoder(RawScope::Element, &exact);
    // One command: 16 KiB passes, one more is TooLarge.
    let mut command = b"^FD".to_vec();
    command.resize(16 * KIB, b'a');
    filter()(RawScope::Element, &command).unwrap();
    command.push(b'a');
    assert_eq!(kind(RawScope::Element, &command), RawRefusalKind::TooLarge);
    // A job: 4 MiB of fields passes the size check, one byte more does not.
    let mut job = b"^XA".to_vec();
    job.extend(b"^FS".repeat((4 * KIB * KIB - 6) / 3));
    job.resize(4 * KIB * KIB - 3, b'\n');
    job.extend_from_slice(b"^XZ");
    assert_eq!(job.len(), 4 * KIB * KIB);
    filter()(RawScope::Job, &job).unwrap();
    job.push(b'\n');
    assert_eq!(kind(RawScope::Job, &job), RawRefusalKind::TooLarge);
}

#[test]
fn raw_declared_length_is_consumed_exactly() {
    // Exactly the declared bytes: fine.
    filter()(RawScope::Element, b"^GFA,4,4,2,DEADBEEF^FS").unwrap();
    // Short data: the printer would read the following bytes as data, so refuse.
    for bad in [
        &b"^GFA,4,4,2,DEAD^FS"[..],
        b"^GFA,4,4,2,DEADBEEFAA^FS",
        b"^GFA,4,4,2,DEAD^PQ99^FS",
        b"^GFA,4,4,2,DEADBE^XZ",
    ] {
        assert_eq!(
            kind(RawScope::Element, bad),
            RawRefusalKind::BadLength,
            "{bad:?}"
        );
    }
    // Data that looks like commands is not hex, so it cannot hide behind a length.
    assert_eq!(
        kind(RawScope::Element, b"^GFA,4,4,2,^FS^PQ9^FS"),
        RawRefusalKind::BadLength
    );
}

#[test]
fn tilde_refused_everywhere() {
    for payload in [
        "~HS",
        "^FO1,1^FDa~b^FS",
        "^FS~JA",
        "^FD~",
        "^FX~DGR:X.GRF,8,1,FFFFFFFFFFFFFFFF",
        "^GFA,1,1,1,F~^FS",
    ] {
        for scope in [RawScope::Job, RawScope::Element] {
            let wrapped = framed(scope, payload);
            assert!(filter()(scope, wrapped.as_bytes()).is_err(), "{wrapped:?}");
            assert_refused_by_encoder(scope, wrapped.as_bytes());
        }
    }
    assert_eq!(
        kind(RawScope::Element, b"^FDa~b"),
        RawRefusalKind::NotOnAllowList
    );
    assert_eq!(
        filter()(RawScope::Element, b"^FDa~b").unwrap_err().offset,
        4
    );
}

#[test]
fn format_frame_must_balance_in_job_scope() {
    for (payload, want) in [
        (&b"^XA^FO1,1"[..], RawRefusalKind::UnbalancedFormat),
        (b"^XZ", RawRefusalKind::UnbalancedFormat),
        (b"^XA^XA^XZ", RawRefusalKind::UnbalancedFormat),
        (b"^XA^XZ^XZ", RawRefusalKind::UnbalancedFormat),
        (b"^FO1,1^FDa^FS", RawRefusalKind::UnbalancedFormat),
        (b"^XA^XZ^FO1,1", RawRefusalKind::UnbalancedFormat),
        (b"", RawRefusalKind::Truncated),
        (b"  \r\n", RawRefusalKind::Truncated),
    ] {
        assert_eq!(kind(RawScope::Job, payload), want, "{payload:?}");
        assert_refused_by_encoder(RawScope::Job, payload);
    }
    filter()(RawScope::Job, b"^XA^XZ\r\n^XA^FO1,1^FDa^FS^XZ\r\n").unwrap();
}

#[test]
fn xa_xz_refused_in_element_scope() {
    for payload in ["^XA", "^xz", "^FO1,1^XZ", "^XA^FO1,1^FDa^FS^XZ"] {
        assert_eq!(
            kind(RawScope::Element, payload.as_bytes()),
            RawRefusalKind::FormatDelimiterInFragment,
            "{payload:?}"
        );
        assert_refused_by_encoder(RawScope::Element, payload.as_bytes());
    }
    // Page geometry belongs to the driver inside a page.
    for payload in [
        "^PW100", "^LL100", "^LH0,0", "^LT5", "^LS5", "^PO", "^PMY", "^LRY",
    ] {
        assert_eq!(
            kind(RawScope::Element, payload.as_bytes()),
            RawRefusalKind::NotOnAllowList
        );
        filter()(RawScope::Job, framed(RawScope::Job, payload).as_bytes()).unwrap();
    }
}

#[test]
fn prefix_change_cannot_reach_tokenizer() {
    // `^CC` and `^CT` would move `^` or `~` under the tokenizer; they are not on the list,
    // so the command prefix stays fixed for everything this tokenizer reads.
    for payload in ["^CC!^FO1,1^FDa^FS!PQ5", "^CT!!HS", "^cc*", "^CD,", "^CT~"] {
        for scope in [RawScope::Job, RawScope::Element] {
            let wrapped = framed(scope, payload);
            assert!(filter()(scope, wrapped.as_bytes()).is_err(), "{wrapped:?}");
        }
    }
    // Multi-byte code pages could swallow a `^` as a trail byte; the lists keep to
    // single-byte pages and UTF-8, with no remapping.
    for charset in ["13", "14", "15", "16", "26", "28,1,2", "0,5,6"] {
        let result = filter()(RawScope::Element, format!("^CI{charset}").as_bytes());
        assert!(result.is_err(), "^CI{charset}");
    }
    for charset in ["0", "12", "27", "28"] {
        filter()(RawScope::Element, format!("^CI{charset}").as_bytes()).unwrap();
    }
}

#[test]
fn gfa_charset_and_counts() {
    filter()(RawScope::Element, b"^GFA,2,2,1,00ff^FS").unwrap();
    for (payload, want) in [
        (&b"^GFA,2,2,1,00gg^FS"[..], RawRefusalKind::BadParameter),
        (b"^GFA,2,2,1,00 f^FS", RawRefusalKind::BadParameter),
        (b"^GFA,2,3,1,00FF^FS", RawRefusalKind::BadLength),
        (b"^GFA,3,3,2,00FF00^FS", RawRefusalKind::BadLength),
        (b"^GFA,2,2,0,00FF^FS", RawRefusalKind::BadLength),
        (b"^GFA,x,2,1,00FF^FS", RawRefusalKind::BadParameter),
        (b"^GFB,2,2,1,00FF^FS", RawRefusalKind::NotOnAllowList),
        (b"^GFA,2,2,1,:Z64:eJw=:0000^FS", RawRefusalKind::BadLength),
        (b"^GFA,2,2,1,!,^FS", RawRefusalKind::BadLength),
        (b"^GFA,1048577,1048577,1,00^FS", RawRefusalKind::TooLarge),
    ] {
        assert_eq!(kind(RawScope::Element, payload), want, "{payload:?}");
    }
}

#[test]
fn print_trigger_cap() {
    let cap = "^XA^XZ".repeat(256);
    filter()(RawScope::Job, cap.as_bytes()).unwrap();
    let over = "^XA^XZ".repeat(257);
    assert_eq!(
        kind(RawScope::Job, over.as_bytes()),
        RawRefusalKind::TooManyPrints
    );
    assert_refused_by_encoder(RawScope::Job, over.as_bytes());
}

#[test]
fn an_element_that_passes_also_passes_framed_as_a_job() {
    for entry in raw_gate::entries_for("zpl") {
        if entry.accept && entry.scopes == [RawScope::Element] && entry.bytes.len() < 4096 {
            let mut doc = b"^XA".to_vec();
            doc.extend_from_slice(&entry.bytes);
            doc.extend_from_slice(b"^XZ");
            filter()(RawScope::Job, &doc)
                .unwrap_or_else(|e| panic!("{} framed: {:?} at {}", entry.id, e.kind, e.offset));
        }
    }
}

#[test]
fn raw_corpus_gate() {
    let checked = raw_gate::run_driver(&ZplDriver, "zpl");
    assert!(
        checked >= 2 * raw_gate::FLOOR,
        "only {checked} verdicts checked"
    );
}

/// An independent scanner, written without the production tokenizer: the command names
/// in a payload, upper-cased, `^A` taking one letter.
fn scan_names(payload: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    for piece in payload.split(|&b| b == b'^').skip(1) {
        // `^A0N` is named `A0` by the emulator; the first two bytes are the name for
        // every command we accept.
        let name: String = piece
            .iter()
            .take(2)
            .map(|b| char::from(b.to_ascii_uppercase()))
            .collect();
        names.push(name);
    }
    names
}

#[test]
fn raw_tokenizer_and_emulator_scan_are_consistent() {
    // No firmware coverage: this compares our command sequence with what the Reyin
    // emulator reads from the same bytes, for every accepted whole-job payload.
    let mut compared = 0;
    for entry in raw_gate::entries_for("zpl") {
        if !entry.accept || !entry.scopes.contains(&RawScope::Job) || entry.bytes.len() > 4096 {
            continue;
        }
        let names = scan_names(&entry.bytes);
        let actions = ZplEmulator::new().feed(&entry.bytes);
        assert!(
            !actions.iter().any(|a| matches!(a, ZplAction::Error(_))),
            "{}: the emulator rejected an accepted payload: {actions:?}",
            entry.id
        );
        let formats: Vec<_> = actions
            .iter()
            .filter_map(|a| match a {
                ZplAction::Format(f) => Some(f),
                _ => None,
            })
            .collect();
        assert_eq!(
            formats.len(),
            names.iter().filter(|n| *n == "XZ").count(),
            "{}: formats printed",
            entry.id
        );
        // Every command the emulator recorded is one we found, and none is a denied one.
        for format in formats {
            for key in format.options_seen.keys() {
                let name = key.trim_start_matches('^').to_string();
                assert!(
                    names.contains(&name),
                    "{}: the emulator saw {key}, the scanner did not ({names:?})",
                    entry.id
                );
            }
            assert!(!format.options_seen.contains_key("^PQ"));
        }
        assert!(!names.iter().any(|n| n == "PQ"), "{}", entry.id);
        compared += 1;
    }
    assert!(compared >= 4, "only {compared} payloads compared");
}

/// L1: a raw job may set reverse print, mirror and the label shifts and the printer keeps
/// them, so the driver resets them on every page, zero included.
#[test]
fn every_page_resets_the_geometry_a_raw_job_may_have_set() {
    let (mut enc, page) = encoder();
    let mut out = Vec::new();
    enc.begin_job(&mut out).unwrap();
    enc.begin_page(&page, &mut out).unwrap();
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("^LRN^PMN^LT0^LS0"), "{text}");
}
