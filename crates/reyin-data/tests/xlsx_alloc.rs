//! Allocation budget tests of the strict XLSX reader (F1-140, F1-171, V-F1-16):
//! a counting global allocator (the workspace-private `reyin-alloc-probe`) measures
//! the peak of live bytes and the largest single request of a read.
//!
//! The documented worst-case peak at the default limits is 320 MiB (module
//! comment of `xlsx/mod.rs`); the assertions below are about twice the measured peaks, so a
//! fourfold regression fails. The cap on one allocation is 8 MiB: the reader's
//! own storage is chunked at 4 MiB; the final `Table.rows` vector is one
//! allocation owned by the table model (about 100 bytes per row), so the
//! single-request tests stay below 65,536 rows.
#![cfg(feature = "xlsx")]
#![allow(clippy::unwrap_used, missing_docs, clippy::useless_format)]

mod xlsx_common;

use std::sync::Mutex;

use reyin_alloc_probe::{CountingAlloc, live_bytes, max_request, peak_bytes, reset};
use reyin_data::Limits;
use xlsx_common::*;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

static LOCK: Mutex<()> = Mutex::new(());

/// The counters are process-wide: every test holds this for its whole body, building its input included.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const MIB: usize = 1024 * 1024;

struct Measured<T> {
    value: T,
    peak: usize,
    biggest: usize,
}

/// Run `f` and report what it allocated above the live bytes at its start.
fn measure<T>(f: impl FnOnce() -> T) -> Measured<T> {
    let before = live_bytes();
    reset();
    let value = f();
    Measured {
        value,
        peak: peak_bytes().saturating_sub(before),
        biggest: max_request(),
    }
}

fn read_bytes(
    b: &[u8],
    o: &reyin_data::ReadOptions,
) -> Result<reyin_data::Table, reyin_data::DataError> {
    read_with(b, o)
}

fn col(i: u32) -> String {
    let mut n = i + 1;
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

#[test]
fn xlsx_incident_unique_count_allocates_nothing_large() {
    let _g = serial();
    for count in ["10000000000000", "18446744073709551615"] {
        let sst = format!(
            r#"<?xml version="1.0"?><sst xmlns="{NS}" count="1" uniqueCount="{count}"><si><t>a</t></si></sst>"#
        );
        let mut b = Book::one(sheet(
            &format!(
                "{}{}",
                row(1, &[s("A1", "h")]),
                row(2, &["<c r=\"A2\" t=\"s\"><v>0</v></c>".to_owned()])
            ),
            "",
            "",
        ));
        b.shared = Some(sst);
        let bytes = b.bytes();
        assert!(bytes.len() < 4096);
        let m = measure(|| read_bytes(&bytes, &opts()));
        assert!(m.value.is_ok());
        assert!(m.peak < 2 * MIB, "peak {} for uniqueCount {count}", m.peak);
        assert!(m.biggest < MIB, "largest request {}", m.biggest);
    }
}

#[test]
fn xlsx_styles_amplification_bounded() {
    let _g = serial();
    // The earlier library cloned a font, fill, border and format string per `xf`: 65,536 `xf`
    // under a 255-character code cost 100 MB there; here one class per `xf`.
    let code = "0".repeat(255);
    let fmts: String = (0..1024)
        .map(|i| format!("<numFmt numFmtId=\"{}\" formatCode=\"{code}\"/>", 164 + i))
        .collect();
    let xfs: String = (0..65_536)
        .map(|i| format!("<xf numFmtId=\"{}\" fontId=\"0\"/>", 164 + i % 1024))
        .collect();
    let styles = format!(
        r#"<?xml version="1.0"?><styleSheet xmlns="{NS}"><numFmts>{fmts}</numFmts><cellXfs>{xfs}</cellXfs></styleSheet>"#
    );
    let mut b = Book::one(sheet(
        &format!(
            "{}{}",
            row(1, &[s("A1", "h")]),
            row(2, &[ns("A2", "5", 700)])
        ),
        "",
        "",
    ));
    b.styles = Some(styles);
    let bytes = b.bytes_stored();
    let m = measure(|| read_bytes(&bytes, &opts()));
    let t = m.value.unwrap();
    assert_eq!(t.rows.len(), 1);
    assert!(m.peak < 8 * MIB, "peak {}", m.peak);
    assert!(m.biggest <= 4 * MIB, "largest request {}", m.biggest);
}

#[test]
fn xlsx_sst_reference_amplification() {
    let _g = serial();
    // 400 cells that each reference one 60 KiB item: refused by the output budget before any copy.
    let big = "y".repeat(60_000);
    let rows: String = (1..=400u32)
        .map(|r| row(r, &[format!(r#"<c r="A{r}" t="s"><v>0</v></c>"#)]))
        .collect();
    let mut b = Book::one(sheet(&rows, "", ""));
    b.shared = Some(format!(
        r#"<?xml version="1.0"?><sst xmlns="{NS}"><si><t>{big}</t></si></sst>"#
    ));
    let bytes = b.bytes();
    let mut o = opts();
    o.limits = Limits::builder().max_decoded_bytes(1_000_000).build();
    let m = measure(|| read_bytes(&bytes, &o));
    assert_eq!(m.value.err().unwrap().code(), "E-LIMIT-DECODED");
    // 16 items' worth of copies at most (1,000,000 / 60,000), not 400 (24 MB).
    assert!(m.peak < 4 * MIB, "peak {}", m.peak);
}

#[test]
fn xlsx_event_bound_limits_the_buffer() {
    let _g = serial();
    // One 3 MiB CDATA event: the parser never buffers more than the 2 MiB bound.
    let big = format!(
        "{WS}<extLst><![CDATA[{}]]></extLst></worksheet>",
        "y".repeat(3 * MIB)
    );
    let mut parts = Book::one(sheet("", "", "")).parts();
    for (n, d) in &mut parts {
        if n == "xl/worksheets/sheet1.xml" {
            *d = big.clone().into_bytes();
        }
    }
    let bytes = zip_with(&parts, zip::CompressionMethod::Stored);
    let m = measure(|| read_bytes(&bytes, &opts()));
    assert!(m.value.is_err());
    // The input copy is the test's own; the reader's largest request is the event buffer, doubling at most once.
    assert!(m.biggest <= 5 * MIB, "largest request {}", m.biggest);
}

const WS: &str = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#;

fn grid(rows: u32, cols: u32) -> Vec<u8> {
    let mut x = String::with_capacity(rows as usize * cols as usize * 24);
    for r in 1..=rows {
        x.push_str(&format!("<row r=\"{r}\">"));
        for c in 0..cols {
            x.push_str(&format!(
                "<c r=\"{}{r}\"><v>{}</v></c>",
                col(c),
                (r * 31 + c) % 1000
            ));
        }
        x.push_str("</row>");
    }
    Book::one(sheet(&x, "", "")).bytes()
}

#[test]
fn xlsx_chunked_storage_cap_and_peak_at_the_cell_maximum() {
    let _g = serial();
    // 40,000 rows by 25 columns: the 1,000,000-cell extent, below the 65,536-row vector doubling.
    let bytes = grid(40_000, 25);
    let mut o = opts();
    o.limits = Limits::builder().max_cells(1_000_000).build();
    let m = measure(|| read_bytes(&bytes, &o));
    let t = m.value.unwrap();
    assert_eq!(t.rows.len(), 39_999);
    eprintln!(
        "cells peak {} MiB, largest request {} KiB",
        m.peak / MIB,
        m.biggest / 1024
    );
    assert!(m.peak < 170 * MIB, "peak {}", m.peak);
    assert!(m.biggest <= 8 * MIB, "largest request {}", m.biggest);
}

#[test]
fn xlsx_shared_strings_peak_and_chunks() {
    let _g = serial();
    // 200,000 items of 40 bytes, each referenced once: the item overhead is measured and chunked.
    let n = 200_000u32;
    let items: String = (0..n)
        .map(|i| format!("<si><t>item-{i:0>34}</t></si>"))
        .collect();
    let mut rows = String::new();
    for r in 1..=n.min(40_000) {
        rows.push_str(&format!(
            "<row r=\"{r}\"><c r=\"A{r}\" t=\"s\"><v>{}</v></c></row>",
            (r * 5) % n
        ));
    }
    let mut b = Book::one(sheet(&rows, "", ""));
    b.shared = Some(format!(
        r#"<?xml version="1.0"?><sst xmlns="{NS}" count="1" uniqueCount="{n}">{items}</sst>"#
    ));
    let bytes = b.bytes();
    let m = measure(|| read_bytes(&bytes, &opts()));
    let t = m.value.unwrap();
    assert_eq!(t.rows.len(), 39_999);
    // About 56 bytes of text and overhead per item plus the table.
    assert!(m.peak < 40 * MIB, "peak {}", m.peak);
    assert!(m.biggest <= 8 * MIB, "largest request {}", m.biggest);
    eprintln!("sst peak {} MiB", m.peak / MIB);
}

#[test]
fn xlsx_shared_strings_at_the_item_limit() {
    // The 1,000,000-item maximum of F1-140: small items fit in the 64 MiB of XML.
    let _g = serial();
    let n = 1_000_000u32;
    let items: String = (0..n).map(|_| "<si><t>a</t></si>").collect();
    let mut b = Book::one(sheet(
        &format!(
            "{}{}",
            row(1, &[s("A1", "h")]),
            row(2, &["<c r=\"A2\" t=\"s\"><v>999999</v></c>".to_owned()])
        ),
        "",
        "",
    ));
    b.shared = Some(format!(
        r#"<?xml version="1.0"?><sst xmlns="{NS}">{items}</sst>"#
    ));
    drop(items);
    let bytes = b.bytes_stored();
    let m = measure(|| read_bytes(&bytes, &opts()));
    assert_eq!(texts(&m.value.unwrap()), [["a"]]);
    eprintln!(
        "1,000,000 items: peak {} MiB, largest request {} KiB",
        m.peak / MIB,
        m.biggest / 1024
    );
    assert!(m.peak < 40 * MIB, "peak {}", m.peak);
    assert!(m.biggest <= 4 * MIB, "largest request {}", m.biggest);
}

#[test]
fn xlsx_hostile_shapes_stay_small() {
    let _g = serial();
    // Many merges, hidden intervals and col elements at their caps: interval lists, not per-cell work.
    let merges: String = (0..100_000)
        .map(|i| format!("<mergeCell ref=\"Z{0}:AA{0}\"/>", i + 10))
        .collect();
    let rows: String = (1..=100_000u32)
        .map(|r| format!("<row r=\"{}\" hidden=\"1\"/>", r * 2))
        .collect();
    let cols: String = (0..16_384)
        .map(|i| format!("<col min=\"{0}\" max=\"{0}\" hidden=\"1\"/>", i + 1))
        .collect();
    let xml = format!(
        "{WS}<cols>{cols}</cols><sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>h</t></is></c></row>{rows}</sheetData><mergeCells>{merges}</mergeCells></worksheet>"
    );
    let bytes = Book::one(xml).bytes_stored();
    let m = measure(|| read_bytes(&bytes, &opts()));
    assert!(m.value.is_ok(), "{:?}", m.value.err());
    assert!(m.peak < 40 * MIB, "peak {}", m.peak);
    assert!(m.biggest <= 8 * MIB, "largest request {}", m.biggest);
}

/// The largest workbook the default limits admit: 64 MiB of XML in total (`E-LIMIT-ZIP-EXPANDED`), so
/// about 500,000 shared strings of 48 characters and a sheet of 500,000 cells that reference them
/// (the cell budget of 1,000,000 and the 64 MiB text budgets are then not the binding limits).
/// Run by hand in release mode to record the peak (V-F1-16):
/// `cargo test -p reyin-data --features xlsx --release --test xlsx_alloc -- --ignored --nocapture`.
#[test]
#[ignore = "builds a 60 MB workbook; run in release mode to record the peak"]
fn xlsx_peak_allocation_budget_at_the_maxima() {
    let _g = serial();
    let n = 500_000u32;
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut items = String::new();
    for _ in 0..n {
        items.push_str(&format!(
            "<si><t>{:016x}{:016x}{:016x}</t></si>",
            next(),
            next(),
            next()
        ));
    }
    let mut rows = String::new();
    for r in 1..=20_000u32 {
        rows.push_str(&format!("<row r=\"{r}\">"));
        for c in 0..25u32 {
            rows.push_str(&format!(
                "<c r=\"{}{r}\" t=\"s\"><v>{}</v></c>",
                col(c),
                next() % u64::from(n)
            ));
        }
        rows.push_str("</row>");
    }
    let mut b = Book::one(sheet(&rows, "", ""));
    b.shared = Some(format!(
        r#"<?xml version="1.0"?><sst xmlns="{NS}">{items}</sst>"#
    ));
    drop((items, rows));
    let bytes = b.bytes();
    let mut o = opts();
    o.limits = Limits::builder().max_cells(1_000_000).build();
    let m = measure(|| read_bytes(&bytes, &o));
    let ok = m.value.is_ok();
    let code = m.value.as_ref().err().map(|e| e.code().to_owned());
    eprintln!(
        "maxima: file {} MiB, ok={ok} {code:?}, peak {} MiB, largest request {} KiB",
        bytes.len() / MIB,
        m.peak / MIB,
        m.biggest / 1024
    );
    assert!(ok, "{code:?}");
    assert!(m.peak < 150 * MIB, "peak {}", m.peak);
    assert!(m.biggest <= 8 * MIB, "largest request {}", m.biggest);
}
