//! Shared by the XLSX fuzz targets (F1-152): a structure-aware generator of near-valid
//! workbook parts and a stored-zip writer, so mutation reaches element structure
//! instead of dying in the deflate layer. Included with `#[path]`, not a target.
#![allow(dead_code)]

use libfuzzer_sys::arbitrary::Unstructured;
use reyin_alloc_probe::max_request;
use reyin_data::{Format, HeaderMode, Limits, ReadOptions, Table};

pub const NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
pub const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// Small limits keep each run fast and exercise the limit paths; the allocator cap is 8 MiB (F1-152).
pub fn options() -> ReadOptions {
    let mut o = ReadOptions::for_format(Format::Xlsx);
    o.header = HeaderMode::Present;
    o.limits = Limits::builder()
        .max_rows(2_000)
        .max_columns(64)
        .max_cell_bytes(4_096)
        .max_cells(20_000)
        .max_decoded_bytes(1 << 20)
        .max_zip_expanded_total(4 << 20)
        .max_zip_expanded_entry(2 << 20)
        .max_sst_items(5_000)
        .build();
    o.budget.wall_time = std::time::Duration::from_secs(5);
    o
}

/// The invariants of F1-152: no panic (the caller), no single allocation over 8 MiB, sane output.
pub fn check(r: &Result<Table, reyin_data::DataError>) {
    assert!(max_request() <= 8 * 1024 * 1024, "a single allocation of {} bytes", max_request());
    if let Ok(t) = r {
        assert!(t.rows.len() <= 2_000);
        for row in &t.rows {
            assert!(row.cells.len() <= 64);
            assert!(row.cells.iter().all(|c| c.text.len() <= 4_096));
        }
    }
}

fn pick<'a>(u: &mut Unstructured<'_>, xs: &[&'a str]) -> &'a str {
    xs[u.int_in_range(0..=xs.len() - 1).unwrap_or(0)]
}

/// A short text with entities, escapes, whitespace and, rarely, a control character.
pub fn text(u: &mut Unstructured<'_>) -> String {
    let n = u.int_in_range(0..=6).unwrap_or(0);
    let mut s = String::new();
    for _ in 0..n {
        s.push_str(pick(u, &[
            "a", "Z9", " ", "&amp;", "&lt;", "&#65;", "&#x1F600;", "&#0;", "&bogus;", "_x0041_", "_x005F_x0041_", "_xD800_",
            "\u{c}", "\r\n", "\t", "\u{e9}", "]]>", "<![CDATA[x]]>", "\u{0}",
        ]));
    }
    s
}

fn attr_ws(u: &mut Unstructured<'_>) -> &'static str {
    ["", " ", "\t", "\n", "\u{c}", "\r\n"][u.int_in_range(0..=5).unwrap_or(0).min(if u.ratio(1, 8).unwrap_or(false) { 5 } else { 4 })]
}

fn cell(u: &mut Unstructured<'_>, r: u32, c: u32) -> String {
    let at = format!("{}{}", (b'A' + (c % 26) as u8) as char, r);
    let ws = attr_ws(u);
    match u.int_in_range(0..=9).unwrap_or(0) {
        0 => format!("<c r=\"{at}\"{ws} t=\"inlineStr\"><is><t>{}</t></is></c>", text(u)),
        1 => format!("<c r=\"{at}\"><v>{}</v></c>", pick(u, &["1", "-2.5", "1e3", "0.30000000000000004", "abc", "", "1e999", "45292", "60", "99999999999"])),
        2 => format!("<c r=\"{at}\" t=\"s\"><v>{}</v></c>", u.int_in_range(0..=3).unwrap_or(0)),
        3 => format!("<c r=\"{at}\" t=\"b\"><v>{}</v></c>", pick(u, &["0", "1", "2"])),
        4 => format!("<c r=\"{at}\" t=\"e\"><v>{}</v></c>", pick(u, &["#N/A", "#DIV/0!", "junk", ""])),
        5 => format!("<c r=\"{at}\" s=\"{}\"><v>45292.5</v></c>", u.int_in_range(0..=3).unwrap_or(0)),
        6 => format!("<c r=\"{at}\"><f>{}</f><v>3</v></c>", text(u)),
        7 => format!("<c r=\"{at}\" t=\"str\"><v>{}</v></c>", text(u)),
        8 => format!("<c r=\"{at}\" t=\"d\"><v>{}</v></c>", pick(u, &["2024-02-29", "2023-02-29", "x"])),
        _ => format!("<c {at}x=\"1\"/>"),
    }
}

/// A near-valid worksheet part generated from the allowlist grammar.
pub fn sheet(u: &mut Unstructured<'_>) -> Vec<u8> {
    let (open, close) = match u.int_in_range(0..=3).unwrap_or(0) {
        0 => (format!("<worksheet xmlns=\"{NS}\">"), "</worksheet>".to_owned()),
        1 => (format!("<x:worksheet xmlns:x=\"{NS}\">"), "</x:worksheet>".to_owned()),
        2 => (format!("<worksheet xmlns=\"{NS}\" xmlns:r=\"{REL}\" xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\" mc:Ignorable=\"x\">"), "</worksheet>".to_owned()),
        _ => ("<worksheet>".to_owned(), "</worksheet>".to_owned()),
    };
    let mut x = String::new();
    if u.ratio(3, 4).unwrap_or(true) {
        x.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
    }
    if u.ratio(1, 30).unwrap_or(false) {
        x.push_str(pick(u, &["<!DOCTYPE a>", "<!-- c -->", "<?pi?>", "\u{c}"]));
    }
    x.push_str(&open);
    for _ in 0..u.int_in_range(0..=3).unwrap_or(0) {
        x.push_str(pick(u, &[
            "<dimension ref=\"A1:C3\"/>", "<sheetPr><tabColor rgb=\"FF0000\"/></sheetPr>", "<cols><col min=\"1\" max=\"3\" hidden=\"1\"/></cols>",
            "<extLst><ext uri=\"u\"><y a=\"1\">text</y></ext></extLst>", "<mergeCells><mergeCell ref=\"E5:F6\"/></mergeCells>", "<pageMargins left=\"1\"/>",
            "<oleObjects/>", "<sheetData/>",
        ]));
    }
    x.push_str("<sheetData>");
    let rows = u.int_in_range(0..=6).unwrap_or(0);
    for r in 1..=rows {
        let ws = attr_ws(u);
        x.push_str(&format!("<row r=\"{r}\"{ws}{}>", if u.ratio(1, 6).unwrap_or(false) { " hidden=\"1\"" } else { "" }));
        for c in 0..u.int_in_range(0..=4).unwrap_or(0) {
            x.push_str(&cell(u, r, c));
        }
        x.push_str("</row>");
    }
    x.push_str("</sheetData>");
    x.push_str(&close);
    x.into_bytes()
}

pub fn styles(u: &mut Unstructured<'_>) -> Vec<u8> {
    let code = pick(u, &["yyyy-mm-dd", "h:mm", "0.00", "00000", "@", "[h]:mm:ss", "\"d\"0", "General", "mm:ss.0", "[$-409]m/d/yy"]);
    let xfs: String = (0..u.int_in_range(0..=4).unwrap_or(0)).map(|_| format!("<xf numFmtId=\"{}\"/>", pick(u, &["0", "14", "49", "164", "165", "23"]))).collect();
    format!("<styleSheet xmlns=\"{NS}\"><numFmts><numFmt numFmtId=\"164\" formatCode=\"{code}\"/></numFmts><cellXfs>{xfs}</cellXfs></styleSheet>").into_bytes()
}

pub fn sst(u: &mut Unstructured<'_>) -> Vec<u8> {
    let items: String = (0..u.int_in_range(0..=4).unwrap_or(0)).map(|_| format!("<si><t>{}</t></si>", text(u))).collect();
    format!("<sst xmlns=\"{NS}\" count=\"{}\" uniqueCount=\"{}\">{items}</sst>", pick(u, &["1", "99999999999", "x"]), pick(u, &["1", "10000000000000"])).into_bytes()
}

pub fn parts(u: &mut Unstructured<'_>) -> Vec<(String, Vec<u8>)> {
    let ct = format!(
        "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/><Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/><Override PartName=\"/xl/sharedStrings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml\"/></Types>"
    );
    let rels = format!(
        "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"{REL}/worksheet\" Target=\"{}\"/><Relationship Id=\"rId2\" Type=\"{REL}/styles\" Target=\"styles.xml\"/><Relationship Id=\"rId3\" Type=\"{REL}/sharedStrings\" Target=\"sharedStrings.xml\"/></Relationships>",
        pick(u, &["worksheets/sheet1.xml", "worksheets/sheet1.xml", "/xl/worksheets/sheet1.xml", "worksheets/sheet%31.xml", "worksheets/sheet1.xml\n"])
    );
    let wb = format!(
        "<workbook xmlns=\"{NS}\" xmlns:r=\"{REL}\"><workbookPr date1904=\"{}\"/><sheets><sheet name=\"Data\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>",
        pick(u, &["0", "1", "true", "x"])
    );
    vec![
        ("[Content_Types].xml".into(), ct.into_bytes()),
        ("_rels/.rels".into(), format!("<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"{REL}/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>").into_bytes()),
        ("xl/workbook.xml".into(), wb.into_bytes()),
        ("xl/_rels/workbook.xml.rels".into(), rels.into_bytes()),
        ("xl/worksheets/sheet1.xml".into(), sheet(u)),
        ("xl/styles.xml".into(), styles(u)),
        ("xl/sharedStrings.xml".into(), sst(u)),
    ]
}

/// A stored zip of `parts` (no deflate: structure, not compression, is what mutation should reach).
pub fn stored_zip(parts: &[(String, Vec<u8>)]) -> Vec<u8> {
    let crc = |data: &[u8]| {
        let mut c = 0xFFFF_FFFFu32;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    };
    let mut out = Vec::new();
    let mut offs = Vec::new();
    for (name, data) in parts {
        offs.push(out.len() as u32);
        out.extend_from_slice(b"PK\x03\x04\x14\0\0\0\0\0\0\0\x21\0");
        out.extend_from_slice(&crc(data).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
    }
    let cd = out.len();
    for ((name, data), off) in parts.iter().zip(&offs) {
        out.extend_from_slice(b"PK\x01\x02\x14\0\x14\0\0\0\0\0\0\0\x21\0");
        out.extend_from_slice(&crc(data).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0; 12]);
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
    }
    let size = out.len() - cd;
    out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
    out.extend_from_slice(&(parts.len() as u16).to_le_bytes());
    out.extend_from_slice(&(parts.len() as u16).to_le_bytes());
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&(cd as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Mutate `bytes` a few times: flip, overwrite, insert, delete, truncate, duplicate a run.
pub fn mutate(u: &mut Unstructured<'_>, bytes: &mut Vec<u8>) {
    for _ in 0..u.int_in_range(0..=4).unwrap_or(0) {
        if bytes.is_empty() {
            return;
        }
        let at = u.int_in_range(0..=bytes.len() - 1).unwrap_or(0);
        match u.int_in_range(0..=5).unwrap_or(0) {
            0 => bytes[at] ^= 1 << u.int_in_range(0..=7).unwrap_or(0),
            1 => bytes[at] = u.arbitrary().unwrap_or(0),
            2 => bytes.insert(at, u.arbitrary().unwrap_or(0)),
            3 => {
                bytes.remove(at);
            }
            4 => bytes.truncate(at),
            _ => {
                let end = (at + u.int_in_range(1..=16).unwrap_or(1)).min(bytes.len());
                let run: Vec<u8> = bytes[at..end].to_vec();
                bytes.splice(at..at, run);
            }
        }
    }
}
