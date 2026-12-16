//! Fuzz target for the number-format classifier of the XLSX reader (F1-152): any format
//! code never panics, and whether a numeric cell comes back as a date or time agrees with an
//! independent test-side reference (never the classifier itself).
//! `cargo +nightly fuzz run fuzz_xlsx_numfmt`.
#![no_main]

#[path = "../xlsx_gen.rs"]
mod xgen;

use libfuzzer_sys::fuzz_target;
use reyin_alloc_probe::{CountingAlloc, reset};
use reyin_data::{Source, SourceKind};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

/// A deliberately simple reference: does any section of the code read as a date, time or duration?
/// The reader classifies every section (F1-135), so `;y` is temporal although its first section is
/// empty. Strip quoted text, `\x`, `_x`, `*x` and bracket groups other than `[h]`, `[m]`, `[s]`;
/// then look for y, d, h, s or m anywhere outside them.
fn reference_is_temporal(code: &str) -> bool {
    let mut stripped = String::new();
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                for q in chars.by_ref() {
                    if q == '"' {
                        break;
                    }
                }
            }
            '\\' | '_' | '*' => {
                chars.next();
            }
            '[' => {
                let inner: String = chars.by_ref().take_while(|&q| q != ']').collect();
                if matches!(
                    inner.to_ascii_lowercase().as_str(),
                    "h" | "hh" | "m" | "mm" | "s" | "ss"
                ) {
                    stripped.push('h');
                }
            }
            ';' => stripped.push(';'),
            c => stripped.push(c),
        }
    }
    let lower = stripped
        .to_ascii_lowercase()
        .replace("am/pm", "")
        .replace("a/p", "");
    lower
        .chars()
        .any(|c| matches!(c, 'y' | 'd' | 'h' | 'm' | 's'))
}

fuzz_target!(|data: &[u8]| {
    let Ok(code) = std::str::from_utf8(data) else {
        return;
    };
    // Only codes that fit an XML attribute value and the 255-character bound.
    if code.chars().count() > 255
        || code
            .chars()
            .any(|c| matches!(c, '<' | '&' | '"' | '\'') || (c < ' ' && !matches!(c, '\t' | '\n')))
        || code.contains(['\u{FFFE}', '\u{FFFF}'])
    {
        return;
    }
    let mut parts = xgen::parts(&mut libfuzzer_sys::arbitrary::Unstructured::new(&[]));
    for (n, d) in &mut parts {
        match n.as_str() {
            "xl/styles.xml" => {
                *d = format!("<styleSheet xmlns=\"{}\"><numFmts><numFmt numFmtId=\"164\" formatCode=\"{code}\"/></numFmts><cellXfs><xf numFmtId=\"0\"/><xf numFmtId=\"164\"/></cellXfs></styleSheet>", xgen::NS).into_bytes();
            }
            "xl/worksheets/sheet1.xml" => {
                *d = format!("<worksheet xmlns=\"{0}\"><sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>h</t></is></c></row><row r=\"2\"><c r=\"A2\" s=\"1\"><v>45292.75</v></c></row></sheetData></worksheet>", xgen::NS).into_bytes();
            }
            "xl/sharedStrings.xml" => *d = format!("<sst xmlns=\"{}\"/>", xgen::NS).into_bytes(),
            _ => {}
        }
    }
    let zip = xgen::stored_zip(&parts);
    reset();
    let r = reyin_data::read(Source::Bytes(&zip), &xgen::options());
    xgen::check(&r);
    if let Ok(t) = r {
        if let Some(cell) = t.rows.first().and_then(|r| r.cells.first()) {
            let temporal = matches!(
                cell.kind,
                SourceKind::Date | SourceKind::DateTime | SourceKind::Time | SourceKind::Duration
            );
            // `@` and all-zeros are classified by the reader first; the reference decides only the temporal question.
            if !matches!(cell.kind, SourceKind::Text) {
                assert_eq!(
                    temporal,
                    reference_is_temporal(code),
                    "format code {code:?}"
                );
            }
        }
    }
});
