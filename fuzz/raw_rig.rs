//! Shared rig for the raw allow-list fuzz targets (`fuzz_<driver>_raw`, spec DRV-10).
//! The first input byte picks the scope; the rest is the payload. Properties:
//!
//! 1. never panics, and no single allocation over 8 MiB (`reyin-alloc-probe`);
//! 2. deterministic: the same input gets the same verdict twice;
//! 3. for any accepted input, an independent scanner (written here, not the production
//!    tokenizer) finds none of the denied commands;
//! 4. an `Element`-scope accept stays an accept once the body is wrapped in the language's
//!    frame and checked as a `Job`.
//!
//! The emulators carry no firmware coverage; this proves what the allow-list decides.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, missing_docs)]

use reyin_alloc_probe::{max_request, reset};
use reyin_model::driver::{Driver, RawScope};

/// ZPL command names that must never appear in an accepted payload (a few of the families
/// the allow-list omits; the list is deliberately independent of the production table).
const ZPL_DENIED: &[&str] = &[
    "PQ", "PR", "PH", "PP", "DF", "DG", "DY", "DS", "DT", "DU", "DB", "DN", "XF", "XG", "XB", "XS",
    "XD", "IL", "IM", "IS", "ID", "FN", "MD", "MN", "MT", "MM", "MF", "MP", "MU", "JU", "JZ", "JB",
    "JC", "JD", "JE", "JF", "JG", "JH", "JI", "JJ", "JL", "JM", "JS", "JT", "JW", "JA", "CC", "CT",
    "CD", "CM", "CV", "CW", "CN", "SC", "SE", "SF", "SL", "SN", "SO", "SP", "SQ", "SR", "SS", "SX",
    "SZ", "HT", "HV", "HW", "HY", "HZ", "HG", "HH", "HF", "HU", "NC", "NI", "NP", "NS", "NT", "ND",
    "NN", "WA", "WE", "WI", "WL", "WP", "WR", "WS", "FC",
];

fn zpl_scan(payload: &[u8], scope: RawScope) {
    assert!(
        !payload.contains(&b'~'),
        "an accepted payload holds a tilde"
    );
    for piece in payload.split(|&b| b == b'^').skip(1) {
        let name: String = piece
            .iter()
            .take(2)
            .map(|b| char::from(b.to_ascii_uppercase()))
            .collect();
        assert!(
            !ZPL_DENIED.contains(&name.as_str()),
            "accepted denied ^{name}"
        );
        if scope == RawScope::Element {
            assert!(
                name != "XA" && name != "XZ",
                "a frame command in a fragment"
            );
        }
    }
}

/// Walk a payload the way an lw4 printer does and assert `ESC A` never sits at a command
/// boundary (rows are skipped by their declared width).
fn dymo_scan(payload: &[u8]) {
    let (mut width, mut i) = (0usize, 0usize);
    while i < payload.len() {
        match payload[i] {
            0x1B => {
                let f = *payload.get(i + 1).expect("accepted ESC has a function");
                assert!(f != b'A', "accepted a status request");
                if f == b'D' {
                    width = usize::from(payload[i + 2]);
                }
                i += match f {
                    b'B' | b'D' | b'q' => 3,
                    b'L' => 4,
                    _ => 2,
                };
            }
            0x16 => i += 1 + width,
            0x17 => {
                let mut covered = 0;
                i += 1;
                while covered < width {
                    covered += usize::from(payload[i] & 0x7F) + 1;
                    i += 1;
                }
            }
            other => panic!("accepted a bare byte {other:#04x}"),
        }
    }
}

/// Split a line language payload into lines, skipping a binary data block after a header
/// (`GW`, `CG`, `EG`, `BITMAP`) by its declared size. `header` returns the data size when
/// the line (cut at the data) is a data header, with the offset where the data starts.
fn lines_of<'a>(
    payload: &'a [u8],
    header: impl Fn(&[u8]) -> Option<(usize, usize)>,
) -> Vec<&'a [u8]> {
    let (mut lines, mut i) = (Vec::new(), 0usize);
    while i < payload.len() {
        if let Some((data_at, size)) = header(&payload[i..]) {
            lines.push(&payload[i..i + data_at]);
            i += data_at + size;
            // The terminator after the data.
            i += if payload.get(i) == Some(&b'\r') { 2 } else { 1 };
            continue;
        }
        let end = payload[i..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(payload.len(), |n| i + n);
        lines.push(
            payload[i..end]
                .strip_suffix(b"\r")
                .unwrap_or(&payload[i..end]),
        );
        i = end + 1;
    }
    lines
}

fn number_at(text: &[u8]) -> Option<(usize, usize)> {
    let n = text.iter().take_while(|b| b.is_ascii_digit()).count();
    let value = std::str::from_utf8(&text[..n]).ok()?.parse().ok()?;
    Some((value, n))
}

/// EPL2: every line starts with an allowed command letter, `P` prints one, `Z` is `ZT`/`ZB`.
fn epl_scan(payload: &[u8], scope: RawScope) {
    let gw = |rest: &[u8]| -> Option<(usize, usize)> {
        let body = rest.strip_prefix(b"GW")?;
        let (mut at, mut v) = (0usize, [0usize; 4]);
        for slot in &mut v {
            let (n, len) = number_at(&body[at..])?;
            *slot = n;
            at += len + 1;
        }
        Some((2 + at, v[2] * v[3]))
    };
    for line in lines_of(payload, gw) {
        match line.first() {
            Some(b'A' | b'B' | b'b' | b'X' | b'G') => {}
            Some(b'L') => assert!(
                matches!(line.get(1), Some(b'O' | b'E' | b'W' | b'S')),
                "EPL L command"
            ),
            Some(b'N' | b'q' | b'Q' | b'S' | b'D' | b'R' | b'O') => {
                assert!(scope == RawScope::Job, "setup command in a fragment");
            }
            Some(b'Z') => assert!(line == b"ZT" || line == b"ZB", "EPL Z command"),
            Some(b'P') => {
                assert!(
                    line == b"P1" || line == b"P1,1",
                    "a print count other than one"
                );
            }
            other => panic!("accepted EPL line starting {other:?}"),
        }
    }
}

/// CPCL: no denied command word, headers carry quantity one.
const CPCL_BARCODE_TYPES: &[&str] = &[
    "UPCA", "UPCA2", "UPCA5", "UPCE", "UPCE2", "UPCE5", "EAN13", "EAN132", "EAN135", "EAN8",
    "EAN82", "EAN85", "39", "39C", "F39", "F39C", "93", "CODABAR", "CODABAR16", "I2OF5",
    "I2OF5C", "I2OF58", "128", "UCCEAN128", "MSI", "MSI10", "MSI1010", "MSI1110", "POSTNET", "FIM",
];

const CPCL_DENIED: &[&str] = &[
    "UTILITIES",
    "TONE",
    "SPEED",
    "CONTRAST",
    "PCX",
    "PREFEED",
    "POSTFEED",
    "ON-FEED",
    "GAP-SENSE",
    "BAR-SENSE",
    "JOURNAL",
    "GG",
    "VG",
    "UNITS",
    "DF",
    "U1",
];

fn cpcl_scan(payload: &[u8]) {
    let gr = |rest: &[u8]| -> Option<(usize, usize)> {
        let hex = rest
            .get(..3)
            .filter(|h| *h == b"CG " || *h == b"EG ")?;
        let hex = hex[0].eq_ignore_ascii_case(&b'E');
        let (mut at, mut v) = (3usize, [0usize; 4]);
        for slot in &mut v {
            let (n, len) = number_at(rest.get(at..)?)?;
            *slot = n;
            at += len + 1;
        }
        Some((at, v[0] * v[1] * if hex { 2 } else { 1 }))
    };
    let mut in_qr = false;
    for line in lines_of(payload, gr) {
        let text = String::from_utf8_lossy(line).to_string();
        let words: Vec<&str> = text.split_whitespace().collect();
        if in_qr {
            in_qr = !text.eq_ignore_ascii_case("ENDQR");
            continue;
        }
        let first = words
            .first()
            .map(|w| w.to_ascii_uppercase())
            .unwrap_or_default();
        assert!(
            !CPCL_DENIED.contains(&first.as_str()),
            "accepted denied {first}"
        );
        if first == "!" {
            assert!(
                words.len() == 6 && words[5] == "1",
                "a header with another quantity"
            );
            assert!(
                words[1].bytes().all(|b| b.is_ascii_digit()),
                "a utility header"
            );
        }
        if matches!(first.as_str(), "BARCODE" | "B" | "VBARCODE" | "VB") {
            let kind = words.get(1).map(|w| w.to_ascii_uppercase()).unwrap_or_default();
            if kind == "QR" {
                in_qr = true;
            } else {
                // Only the 1D symbologies: MAXICODE, PDF-417 and AZTEC open blocks that
                // end at a keyword (security review H1).
                assert!(
                    CPCL_BARCODE_TYPES.contains(&kind.as_str()),
                    "accepted barcode type {kind}"
                );
            }
        }
    }
}

/// TSPL: no denied command word, `PRINT` prints one.
const TSPL_DENIED: &[&str] = &[
    "DOWNLOAD",
    "FILES",
    "KILL",
    "MOVE",
    "RUN",
    "EOP",
    "PUTBMP",
    "PUTPCX",
    "SET",
    "SPEED",
    "DENSITY",
    "SELFTEST",
    "INITIALPRINTER",
    "OUT",
    "NET",
    "WLAN",
    "CUT",
    "BACKFEED",
    "LIMITFEED",
];

fn tspl_scan(payload: &[u8]) {
    let bm = |rest: &[u8]| -> Option<(usize, usize)> {
        let body = rest
            .get(..7)
            .filter(|h| *h == b"BITMAP ")?;
        let _ = body;
        let (mut at, mut v) = (7usize, [0usize; 5]);
        for slot in &mut v {
            let (n, len) = number_at(rest.get(at..)?)?;
            *slot = n;
            at += len + 1;
        }
        Some((at, v[2] * v[3]))
    };
    for line in lines_of(payload, bm) {
        let text = String::from_utf8_lossy(line).to_string();
        let name = text.split(' ').next().unwrap_or("").to_ascii_uppercase();
        assert!(
            !TSPL_DENIED.contains(&name.as_str()),
            "accepted denied {name}"
        );
        if name == "PRINT" {
            let rest = text[5..].trim();
            assert!(rest == "1" || rest == "1,1", "a print count other than one");
        }
    }
}

/// ESC/POS: walk the commands by their lengths; no denied opcode at a command boundary
/// (cash drawer, NV memory, macros, status requests, vendor `1F`).
fn escpos_scan(payload: &[u8]) {
    let (mut i, n) = (0usize, payload.len());
    while i < n {
        match payload[i] {
            0x1B => {
                let f = payload[i + 1];
                assert!(
                    !matches!(
                        f,
                        b'p' | b'=' | b'&' | b'%' | b'*' | b'u' | b'v' | b'c' | b'N' | b'L'
                    ),
                    "accepted ESC {f:#04x}"
                );
                if f == b'D' {
                    i += 2;
                    while payload[i] != 0 {
                        i += 1;
                    }
                    i += 1;
                    continue;
                }
                i += match f {
                    b'@' | b'2' => 2,
                    b'$' | b'\\' => 4,
                    _ => 3,
                };
            }
            0x1D => {
                let f = payload[i + 1];
                assert!(
                    !matches!(f, b'*' | b'r' | b'a' | b'^' | b':' | b'+' | b'I' | b'g'),
                    "accepted GS {f:#04x}"
                );
                match f {
                    b'(' => {
                        assert_eq!(
                            payload[i + 2],
                            b'k',
                            "accepted GS ( {:#04x}",
                            payload[i + 2]
                        );
                        assert!(payload[i + 6] != 82, "accepted GS ( k function 82");
                        i += 5 + usize::from(payload[i + 3]) + 256 * usize::from(payload[i + 4]);
                    }
                    b'v' => {
                        let (x, y) = (
                            usize::from(payload[i + 4]) + 256 * usize::from(payload[i + 5]),
                            usize::from(payload[i + 6]) + 256 * usize::from(payload[i + 7]),
                        );
                        i += 8 + x * y;
                    }
                    b'k' => {
                        if payload[i + 2] <= 6 {
                            i += 3;
                            while payload[i] != 0 {
                                i += 1;
                            }
                            i += 1;
                        } else {
                            i += 4 + usize::from(payload[i + 3]);
                        }
                    }
                    b'V' => {
                        i += if matches!(payload[i + 2], 65 | 66) {
                            4
                        } else {
                            3
                        }
                    }
                    0x0C => i += 2,
                    b'L' | b'W' => i += 4,
                    _ => i += 3,
                }
            }
            b => {
                assert!(
                    !matches!(b, 0x10 | 0x1C | 0x1F),
                    "accepted {b:#04x} at a command boundary"
                );
                i += 1;
            }
        }
    }
    assert_eq!(i, n, "the scanner and the filter disagree about the end");
}

pub fn fuzz_raw(id: &str, data: &[u8]) {
    let driver: Box<dyn Driver> = match id {
        "zpl" => Box::new(reyin_driver_zpl::ZplDriver),
        "dymo" => Box::new(reyin_driver_dymo::DymoDriver),
        "epl" => Box::new(reyin_driver_epl::EplDriver),
        "cpcl" => Box::new(reyin_driver_cpcl::CpclDriver),
        "tspl" => Box::new(reyin_driver_tspl::TsplDriver),
        "escpos" => Box::new(reyin_driver_escpos::EscPosDriver),
        _ => unreachable!(),
    };
    let filter = driver
        .raw_filter(&reyin_model::testing::test_profile())
        .expect("a raw-capable driver exposes a filter");
    let Some((&first, payload)) = data.split_first() else {
        return;
    };
    let scope = if first & 1 == 0 {
        RawScope::Job
    } else {
        RawScope::Element
    };
    reset();
    let verdict = filter(scope, payload);
    assert!(
        max_request() <= 8 * 1024 * 1024,
        "a single allocation of {} bytes",
        max_request()
    );
    assert_eq!(
        verdict,
        filter(scope, payload),
        "the verdict is deterministic"
    );
    if verdict.is_err() {
        return;
    }
    match id {
        "zpl" => {
            zpl_scan(payload, scope);
            if scope == RawScope::Element {
                let mut framed = b"^XA".to_vec();
                framed.extend_from_slice(payload);
                framed.extend_from_slice(b"^XZ");
                assert!(
                    filter(RawScope::Job, &framed).is_ok(),
                    "an accepted fragment, framed, is refused"
                );
            }
        }
        "dymo" => {
            if scope == RawScope::Element {
                assert!(payload.is_empty(), "a Dymo element body must be empty");
            } else {
                dymo_scan(payload);
            }
        }
        "epl" => {
            epl_scan(payload, scope);
            if scope == RawScope::Element && !payload.is_empty() {
                assert!(
                    filter(RawScope::Job, payload).is_ok(),
                    "an accepted fragment is refused as a job"
                );
            }
        }
        "cpcl" => {
            cpcl_scan(payload);
            if scope == RawScope::Element {
                let mut framed = b"! 0 200 200 1 1\n".to_vec();
                framed.extend_from_slice(payload);
                framed.extend_from_slice(b"PRINT\n");
                assert!(
                    filter(RawScope::Job, &framed).is_ok(),
                    "an accepted fragment, framed, is refused"
                );
            }
        }
        "tspl" => {
            tspl_scan(payload);
            if scope == RawScope::Element && !payload.is_empty() {
                assert!(
                    filter(RawScope::Job, payload).is_ok(),
                    "an accepted fragment is refused as a job"
                );
            }
        }
        "escpos" => {
            escpos_scan(payload);
            if scope == RawScope::Element && !payload.is_empty() {
                assert!(
                    filter(RawScope::Job, payload).is_ok(),
                    "an accepted fragment is refused as a job"
                );
            }
        }
        _ => unreachable!(),
    }
}
