//! A synthetic workbook builder for the XLSX tests (F1 section 10.1: no real
//! data, no network). Workbooks are built from parts and zipped with the
//! `zip` crate; hostile archives are made by patching the bytes of a valid
//! one, so every fixture is small and reproducible.
#![allow(dead_code, clippy::unwrap_used)]

use std::io::{Cursor, Write};

use reyin_data::{DataError, Format, ReadOptions, Source, Table, read};
use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

pub const NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

pub fn fixture(path: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/xlsx")
            .join(path),
    )
    .unwrap()
}

/// An inline string cell.
pub fn s(r: &str, text: &str) -> String {
    format!(r#"<c r="{r}" t="inlineStr"><is><t>{text}</t></is></c>"#)
}

/// A numeric cell.
pub fn n(r: &str, v: &str) -> String {
    format!(r#"<c r="{r}"><v>{v}</v></c>"#)
}

/// A numeric cell with a style id.
pub fn ns(r: &str, v: &str, style: u32) -> String {
    format!(r#"<c r="{r}" s="{style}"><v>{v}</v></c>"#)
}

/// A formula cell with a cached numeric value (`None`: no cached value).
pub fn f(r: &str, formula: &str, cached: Option<&str>) -> String {
    match cached {
        Some(v) => format!(r#"<c r="{r}"><f>{formula}</f><v>{v}</v></c>"#),
        None => format!(r#"<c r="{r}"><f>{formula}</f></c>"#),
    }
}

/// An error cell.
pub fn e(r: &str, literal: &str) -> String {
    format!(r#"<c r="{r}" t="e"><v>{literal}</v></c>"#)
}

/// A row from cells.
pub fn row(r: u32, cells: &[String]) -> String {
    format!(r#"<row r="{r}">{}</row>"#, cells.concat())
}

pub fn row_attrs(r: u32, attrs: &str, cells: &[String]) -> String {
    format!(r#"<row r="{r}" {attrs}>{}</row>"#, cells.concat())
}

/// A worksheet around row XML, with markup before and after `sheetData`.
pub fn sheet(rows: &str, before: &str, after: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="{NS}">{before}<sheetData>{rows}</sheetData>{after}</worksheet>"#
    )
}

pub struct Sheet {
    pub name: String,
    pub state: &'static str,
    pub xml: String,
}

impl Sheet {
    pub fn new(name: &str, xml: String) -> Self {
        Self {
            name: name.into(),
            state: "visible",
            xml,
        }
    }

    pub fn state(mut self, state: &'static str) -> Self {
        self.state = state;
        self
    }
}

pub struct Book {
    pub sheets: Vec<Sheet>,
    pub date1904: bool,
    pub styles: Option<String>,
    pub shared: Option<String>,
    pub extra: Vec<(String, Vec<u8>)>,
    pub content_types_extra: String,
    pub workbook_extra: String,
}

impl Book {
    pub fn new(sheets: Vec<Sheet>) -> Self {
        Self {
            sheets,
            date1904: false,
            styles: None,
            shared: None,
            extra: Vec::new(),
            content_types_extra: String::new(),
            workbook_extra: String::new(),
        }
    }

    /// One sheet named `Data`.
    pub fn one(xml: String) -> Self {
        Self::new(vec![Sheet::new("Data", xml)])
    }

    pub fn parts(&self) -> Vec<(String, Vec<u8>)> {
        let mut ct = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>"#,
        );
        let mut rels = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        );
        let mut wb = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="{NS}" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><workbookPr{}/><sheets>"#,
            if self.date1904 {
                r#" date1904="1""#
            } else {
                ""
            }
        );
        let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
        for (i, sh) in self.sheets.iter().enumerate() {
            let id = i + 1;
            ct.push_str(&format!(r#"<Override PartName="/xl/worksheets/sheet{id}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#));
            rels.push_str(&format!(r#"<Relationship Id="rId{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet{id}.xml"/>"#));
            let state = if sh.state == "visible" {
                String::new()
            } else {
                format!(r#" state="{}""#, sh.state)
            };
            wb.push_str(&format!(
                r#"<sheet name="{}" sheetId="{id}"{state} r:id="rId{id}"/>"#,
                sh.name
            ));
            parts.push((
                format!("xl/worksheets/sheet{id}.xml"),
                sh.xml.clone().into_bytes(),
            ));
        }
        let mut next = self.sheets.len() + 1;
        if let Some(st) = &self.styles {
            ct.push_str(r#"<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>"#);
            rels.push_str(&format!(r#"<Relationship Id="rId{next}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#));
            parts.push(("xl/styles.xml".into(), st.clone().into_bytes()));
            next += 1;
        }
        if let Some(sst) = &self.shared {
            ct.push_str(r#"<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>"#);
            rels.push_str(&format!(r#"<Relationship Id="rId{next}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/>"#));
            parts.push(("xl/sharedStrings.xml".into(), sst.clone().into_bytes()));
        }
        ct.push_str(&self.content_types_extra);
        ct.push_str("</Types>");
        rels.push_str("</Relationships>");
        wb.push_str("</sheets>");
        wb.push_str(&self.workbook_extra);
        wb.push_str("</workbook>");
        let mut out = vec![
            ("[Content_Types].xml".to_owned(), ct.into_bytes()),
            (
                "_rels/.rels".to_owned(),
                br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#.to_vec(),
            ),
            ("xl/workbook.xml".to_owned(), wb.into_bytes()),
            ("xl/_rels/workbook.xml.rels".to_owned(), rels.into_bytes()),
        ];
        out.extend(parts);
        out.extend(self.extra.clone());
        out
    }

    pub fn bytes(&self) -> Vec<u8> {
        zip_parts(&self.parts())
    }

    /// The same workbook with stored (uncompressed) entries: a repetitive part must not trip the ratio limit.
    pub fn bytes_stored(&self) -> Vec<u8> {
        zip_with(&self.parts(), CompressionMethod::Stored)
    }
}

/// A styles part: `xfs` lists the `numFmtId` of each cell style; `custom`
/// lists custom number formats as `(id, code)`.
pub fn styles(custom: &[(u32, &str)], xfs: &[u32]) -> String {
    let fmts: String = custom
        .iter()
        .map(|(id, code)| format!(r#"<numFmt numFmtId="{id}" formatCode="{code}"/>"#))
        .collect();
    let xfs: String = xfs
        .iter()
        .map(|id| format!(r#"<xf numFmtId="{id}" fontId="0" fillId="0" borderId="0"/>"#))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><styleSheet xmlns="{NS}"><numFmts count="{}">{fmts}</numFmts><fonts count="1"><font><sz val="11"/></font></fonts><fills count="1"><fill><patternFill patternType="none"/></fill></fills><borders count="1"><border/></borders><cellXfs count="{}">{xfs}</cellXfs></styleSheet>"#,
        custom.len(),
        xfs.len()
    )
}

pub fn zip_parts(parts: &[(String, Vec<u8>)]) -> Vec<u8> {
    zip_with(parts, CompressionMethod::Deflated)
}

pub fn zip_with(parts: &[(String, Vec<u8>)], method: CompressionMethod) -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(method);
    for (name, data) in parts {
        w.start_file(name.as_str(), opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// Replace every occurrence of `from` with `to` (same length) in `bytes`.
pub fn patch(bytes: &mut [u8], from: &[u8], to: &[u8]) -> usize {
    assert_eq!(from.len(), to.len());
    let mut hits = 0;
    let mut i = 0;
    while i + from.len() <= bytes.len() {
        if &bytes[i..i + from.len()] == from {
            bytes[i..i + from.len()].copy_from_slice(to);
            hits += 1;
            i += from.len();
        } else {
            i += 1;
        }
    }
    hits
}

/// Byte offsets of every occurrence of `sig`.
pub fn find_all(bytes: &[u8], sig: &[u8]) -> Vec<usize> {
    (0..bytes.len().saturating_sub(sig.len() - 1))
        .filter(|&i| &bytes[i..i + sig.len()] == sig)
        .collect()
}

pub fn opts() -> ReadOptions {
    ReadOptions::for_format(Format::Xlsx)
}

pub fn read_with(bytes: &[u8], o: &ReadOptions) -> Result<Table, DataError> {
    read(Source::Bytes(bytes), o)
}

pub fn xlsx(bytes: &[u8]) -> Table {
    read_with(bytes, &opts()).unwrap()
}

pub fn err(bytes: &[u8]) -> DataError {
    read_with(bytes, &opts()).expect_err("expected an error")
}

pub fn err_with(bytes: &[u8], o: &ReadOptions) -> DataError {
    read_with(bytes, o).expect_err("expected an error")
}

pub fn texts(t: &Table) -> Vec<Vec<String>> {
    t.rows
        .iter()
        .map(|r| r.cells.iter().map(|c| c.text.clone()).collect())
        .collect()
}

pub fn codes(t: &Table) -> Vec<String> {
    t.diagnostics.iter().map(|d| d.code.clone()).collect()
}

pub fn diag<'a>(t: &'a Table, code: &str) -> &'a reyin_data::Diagnostic {
    t.diagnostics
        .iter()
        .find(|d| d.code == code)
        .unwrap_or_else(|| panic!("no diagnostic {code} in {:?}", codes(t)))
}

// ---- a raw zip writer for hostile archives -------------------------------------

/// One entry of a hand-built zip archive; every field can be made to lie.
#[derive(Clone)]
pub struct Raw {
    pub name: Vec<u8>,
    /// The bytes stored in the archive (already compressed for method 8).
    pub data: Vec<u8>,
    pub method: u16,
    pub flags: u16,
    pub crc: u32,
    pub csize: u32,
    pub size: u32,
    pub local_name: Option<Vec<u8>>,
    pub local_extra: Vec<u8>,
    pub central_extra: Vec<u8>,
    /// Write a data descriptor (flag bit 3) with these values (crc, csize, size).
    pub descriptor: Option<(u32, u32, u32)>,
    pub descriptor_signature: bool,
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = table[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

impl Raw {
    /// A stored entry with honest fields.
    pub fn stored(name: &str, data: &[u8]) -> Self {
        Self {
            name: name.as_bytes().to_vec(),
            data: data.to_vec(),
            method: 0,
            flags: 0,
            crc: crc32(data),
            csize: data.len() as u32,
            size: data.len() as u32,
            local_name: None,
            local_extra: Vec::new(),
            central_extra: Vec::new(),
            descriptor: None,
            descriptor_signature: true,
        }
    }
}

/// Archive-level knobs.
#[derive(Default, Clone)]
pub struct RawArchive {
    pub prefix: Vec<u8>,
    pub gap_after_entry: Option<(usize, Vec<u8>)>,
    pub comment: Vec<u8>,
    pub trailing: Vec<u8>,
    /// Replace the central directory offset in the end record.
    pub cd_offset_delta: i64,
    pub entries_in_eocd: Option<u16>,
    pub extra_eocd_before: Vec<u8>,
}

pub fn raw_zip(entries: &[Raw], a: &RawArchive) -> Vec<u8> {
    let mut out: Vec<u8> = a.prefix.clone();
    let mut offsets = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        offsets.push(out.len() as u32);
        let name = e.local_name.as_ref().unwrap_or(&e.name);
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        let lflags = if e.descriptor.is_some() {
            e.flags | 0x0008
        } else {
            e.flags
        };
        out.extend_from_slice(&lflags.to_le_bytes());
        out.extend_from_slice(&e.method.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0x21, 0]);
        let (crc, cs, sz) = if e.descriptor.is_some() {
            (0, 0, 0)
        } else {
            (e.crc, e.csize, e.size)
        };
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&cs.to_le_bytes());
        out.extend_from_slice(&sz.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(e.local_extra.len() as u16).to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&e.local_extra);
        out.extend_from_slice(&e.data);
        if let Some((c, cs, sz)) = e.descriptor {
            if e.descriptor_signature {
                out.extend_from_slice(b"PK\x07\x08");
            }
            out.extend_from_slice(&c.to_le_bytes());
            out.extend_from_slice(&cs.to_le_bytes());
            out.extend_from_slice(&sz.to_le_bytes());
        }
        if let Some((at, bytes)) = &a.gap_after_entry
            && *at == i
        {
            out.extend_from_slice(bytes);
        }
    }
    let cd_start = out.len();
    for (e, off) in entries.iter().zip(&offsets) {
        let flags = if e.descriptor.is_some() {
            e.flags | 0x0008
        } else {
            e.flags
        };
        out.extend_from_slice(b"PK\x01\x02");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&e.method.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0x21, 0]);
        let (crc, cs, sz) = match e.descriptor {
            Some((c, cs, sz)) => (c, cs, sz),
            None => (e.crc, e.csize, e.size),
        };
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&cs.to_le_bytes());
        out.extend_from_slice(&sz.to_le_bytes());
        out.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(e.central_extra.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&e.name);
        out.extend_from_slice(&e.central_extra);
    }
    let cd_size = out.len() - cd_start;
    out.extend_from_slice(&a.extra_eocd_before);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&[0, 0, 0, 0]);
    let n = a.entries_in_eocd.unwrap_or(entries.len() as u16);
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&(cd_size as u32).to_le_bytes());
    let cd_off = (cd_start as i64 + a.cd_offset_delta) as u32;
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&(a.comment.len() as u16).to_le_bytes());
    out.extend_from_slice(&a.comment);
    out.extend_from_slice(&a.trailing);
    out
}

/// The parts of a workbook as stored raw entries.
pub fn raw_from(parts: &[(String, Vec<u8>)]) -> Vec<Raw> {
    parts.iter().map(|(n, d)| Raw::stored(n, d)).collect()
}

/// A workbook with one part replaced (or added).
pub fn replace_part(book: &Book, name: &str, data: &[u8]) -> Vec<u8> {
    let mut parts = book.parts();
    match parts.iter_mut().find(|(n, _)| n == name) {
        Some(p) => p.1 = data.to_vec(),
        None => parts.push((name.to_owned(), data.to_vec())),
    }
    zip_parts(&parts)
}

/// Patch the declared uncompressed size of the entry `name` in a zip written by the `zip` crate,
/// in both the local header and the central directory.
pub fn patch_declared_size(bytes: &mut [u8], name: &str, size: u32) {
    for sig in [&b"PK\x03\x04"[..], b"PK\x01\x02"] {
        for at in find_all(bytes, sig) {
            let (fixed, size_at, len_at) = if sig == b"PK\x03\x04" {
                (30, at + 22, at + 26)
            } else {
                (46, at + 24, at + 28)
            };
            let name_len = u16::from_le_bytes([bytes[len_at], bytes[len_at + 1]]) as usize;
            if &bytes[at + fixed..at + fixed + name_len] == name.as_bytes() {
                bytes[size_at..size_at + 4].copy_from_slice(&size.to_le_bytes());
            }
        }
    }
}

/// A one-sheet book whose sheet part is `xml`.
pub fn with_sheet_xml(xml: &str) -> Vec<u8> {
    Book::one(xml.to_owned()).bytes()
}

// ---- generated producer-shaped workbooks (F1-151, F1-164) ------------------------------------------

const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const OD_REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn rel_entry(id: &str, ty: &str, target: &str) -> String {
    format!(r#"<Relationship Id="{id}" Type="{OD_REL}/{ty}" Target="{target}"/>"#)
}

/// The table every producer-shaped workbook must read back: a rich shared string, a currency
/// number whose code is written under the built-in id 44, a date under id 14, an inline string.
pub const PRODUCER_HEADERS: [&str; 4] = ["name", "amount", "when", "note"];
pub const PRODUCER_ROW: [&str; 4] = ["Rich Text", "4.5", "2024-01-01", "inline"];

fn producer_rows(sst_names: bool) -> String {
    let head = if sst_names {
        r#"<row r="1" spans="1:4"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1" t="s"><v>2</v></c><c r="D1" t="s"><v>3</v></c></row>"#.to_owned()
    } else {
        r#"<row r="1"><c r="A1" t="inlineStr"><is><t>name</t></is></c><c r="B1" t="inlineStr"><is><t>amount</t></is></c><c r="C1" t="inlineStr"><is><t>when</t></is></c><c r="D1" t="inlineStr"><is><t>note</t></is></c></row>"#.to_owned()
    };
    let rich = if sst_names {
        r#"<c r="A2" t="s"><v>4</v></c>"#
    } else {
        r#"<c r="A2" t="inlineStr"><is><r><rPr><b/></rPr><t xml:space="preserve">Rich </t></r><r><t>Text</t></r></is></c>"#
    };
    format!(
        r#"{head}<row r="2" spans="1:4">{rich}<c r="B2" s="1"><v>4.5</v></c><c r="C2" s="2"><v>45292</v></c><c r="D2" t="inlineStr"><is><t>inline</t></is></c></row>"#
    )
}

fn producer_sst() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><sst xmlns="{NS}" count="6" uniqueCount="5"><si><t>name</t></si><si><t>amount</t></si><si><t>when</t></si><si><t>note</t></si><si><r><rPr><b/><sz val="11"/><color theme="1"/><rFont val="Calibri"/><family val="2"/><scheme val="minor"/></rPr><t xml:space="preserve">Rich </t></r><r><rPr><sz val="11"/><rFont val="Calibri"/></rPr><t>Text</t></r><phoneticPr fontId="1"/></si></sst>"#
    )
}

fn producer_styles(extra_root: &str, tail: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><styleSheet xmlns="{NS}"{extra_root}><numFmts count="2"><numFmt numFmtId="44" formatCode="_(&quot;$&quot;* #,##0.00_);_(&quot;$&quot;* \(#,##0.00\);_(&quot;$&quot;* &quot;-&quot;??_);_(@_)"/><numFmt numFmtId="164" formatCode="yyyy\-mm\-dd"/></numFmts><fonts count="1"><font><sz val="11"/><color theme="1"/><name val="Calibri"/><family val="2"/><scheme val="minor"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="3"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="44" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="14" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs><cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles><dxfs count="0"/><tableStyles count="0" defaultTableStyle="TableStyleMedium2" defaultPivotStyle="PivotStyleLight16"/>{tail}</styleSheet>"#
    )
}

fn pkg(parts: Vec<(&str, String)>, bins: Vec<(&str, Vec<u8>)>) -> Vec<u8> {
    let mut all: Vec<(String, Vec<u8>)> = parts
        .into_iter()
        .map(|(n, d)| (n.to_owned(), d.into_bytes()))
        .collect();
    all.extend(bins.into_iter().map(|(n, d)| (n.to_owned(), d)));
    zip_parts(&all)
}

fn content_types(extra: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="bin" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.printerSettings"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>{extra}</Types>"#
    )
}

fn root_rels(with_docprops: bool) -> String {
    let doc = if with_docprops {
        r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>"#
    } else {
        ""
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{RELS_NS}">{doc}{}</Relationships>"#,
        rel_entry("rId1", "officeDocument", "xl/workbook.xml")
    )
}

const SST_CT: &str = r#"<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>"#;
const DOCPROPS_CT: &str = r#"<Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/><Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>"#;
const APP: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>Test</Application></Properties>"#;
const CORE: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>Example</dc:creator></cp:coreProperties>"#;

/// Workbooks shaped like the output of Excel 365, LibreOffice, Google Sheets, openpyxl and xlsxwriter
/// (package layout, root attributes, extension namespaces, part names). They are **generated** from
/// the published shapes of those producers and hold only synthetic values: no file written by the
/// real programs was available, and real exports are still to be added by hand (F1-049(b)).
pub fn producer_workbooks() -> Vec<(&'static str, Vec<u8>)> {
    let wb_open = format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#);
    let excel = {
        let ct = content_types(&format!(
            "{SST_CT}{DOCPROPS_CT}<Override PartName=\"/xl/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/><Override PartName=\"/xl/calcChain.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml\"/>"
        ));
        let wb = format!(
            r#"{wb_open}<workbook xmlns="{NS}" xmlns:r="{OD_REL}" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x15 xr xr6 xr10 xr2" xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:xr6="http://schemas.microsoft.com/office/spreadsheetml/2016/revision6" xmlns:xr10="http://schemas.microsoft.com/office/spreadsheetml/2016/revision10" xmlns:xr2="http://schemas.microsoft.com/office/spreadsheetml/2015/revision2"><fileVersion appName="xl" lastEdited="7" lowestEdited="7" rupBuild="22228"/><workbookPr defaultThemeVersion="166925"/><mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><mc:Choice Requires="x15"><x15ac:absPath xmlns:x15ac="http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac" url="/tmp/"/></mc:Choice></mc:AlternateContent><xr:revisionPtr revIDLastSave="0" documentId="8_{{00000000-0001-0000-0000-000000000000}}" xr6:coauthVersionLast="47" xr6:coauthVersionMax="47" xr10:uidLastSave="{{00000000-0000-0000-0000-000000000000}}"/><bookViews><workbookView xWindow="0" yWindow="0" windowWidth="28800" windowHeight="12300"/></bookViews><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets><definedNames><definedName name="_xlnm.Print_Area" localSheetId="0">Sheet1!$A$1:$D$2</definedName></definedNames><calcPr calcId="191029"/><extLst><ext uri="{{140A7094-0E35-4892-8432-C4D2E57EDEB5}}" xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main"><x15:workbookPr chartTrackingRefBase="1"/></ext></extLst></workbook>"#
        );
        let wrels = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{RELS_NS}">{}{}{}{}{}</Relationships>"#,
            rel_entry("rId1", "worksheet", "worksheets/sheet1.xml"),
            rel_entry("rId2", "theme", "theme/theme1.xml"),
            rel_entry("rId3", "styles", "styles.xml"),
            rel_entry("rId4", "sharedStrings", "sharedStrings.xml"),
            rel_entry("rId5", "calcChain", "calcChain.xml")
        );
        let sheet = format!(
            r#"{wb_open}<worksheet xmlns="{NS}" xmlns:r="{OD_REL}" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x14ac xr xr2 xr3" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:xr2="http://schemas.microsoft.com/office/spreadsheetml/2015/revision2" xmlns:xr3="http://schemas.microsoft.com/office/spreadsheetml/2016/revision3" xr:uid="{{00000000-0001-0000-0000-000000000000}}"><dimension ref="A1:D2"/><sheetViews><sheetView tabSelected="1" workbookViewId="0"><selection activeCell="E3" sqref="E3"/></sheetView></sheetViews><sheetFormatPr defaultRowHeight="14.4" x14ac:dyDescent="0.3"/><cols><col min="1" max="1" width="12.6640625" customWidth="1"/></cols><sheetData>{}</sheetData><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/><pageSetup orientation="portrait" r:id="rId1"/></worksheet>"#,
            producer_rows(true).replace(
                "<row r=\"1\" spans=\"1:4\">",
                "<row r=\"1\" spans=\"1:4\" x14ac:dyDescent=\"0.3\">"
            )
        );
        let styles = producer_styles(
            r#" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x14ac x16r2 xr" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac" xmlns:x16r2="http://schemas.microsoft.com/office/spreadsheetml/2015/02/main" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision""#,
            r#"<extLst><ext uri="{EB79DEF2-80B8-43e5-95BD-54CBDDF9020C}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><x14:slicerStyles defaultSlicerStyle="SlicerStyleLight1"/></ext></extLst>"#,
        );
        pkg(
            vec![
                ("[Content_Types].xml", ct),
                ("_rels/.rels", root_rels(true)),
                ("docProps/app.xml", APP.into()),
                ("docProps/core.xml", CORE.into()),
                ("xl/workbook.xml", wb),
                ("xl/_rels/workbook.xml.rels", wrels),
                ("xl/worksheets/sheet1.xml", sheet),
                ("xl/worksheets/_rels/sheet1.xml.rels", format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{RELS_NS}">{}</Relationships>"#, rel_entry("rId1", "printerSettings", "../printerSettings/printerSettings1.bin"))),
                ("xl/theme/theme1.xml", r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme"/>"#.into()),
                ("xl/styles.xml", styles),
                ("xl/sharedStrings.xml", producer_sst()),
                ("xl/calcChain.xml", format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><calcChain xmlns="{NS}"/>"#)),
            ],
            vec![("xl/printerSettings/printerSettings1.bin", vec![1, 2, 3])],
        )
    };
    let libre = {
        let ct = content_types(&format!("{SST_CT}{DOCPROPS_CT}"));
        let wb = format!(
            r#"{wb_open}<workbook xmlns="{NS}" xmlns:r="{OD_REL}"><workbookPr backupFile="false" showObjects="all" date1904="false"/><workbookProtection/><bookViews><workbookView showHorizontalScroll="true" showVerticalScroll="true" showSheetTabs="true" xWindow="0" yWindow="0" windowWidth="16384" windowHeight="8192" tabRatio="500" firstSheet="0" activeTab="0"/></bookViews><sheets><sheet name="Sheet1" sheetId="1" state="visible" r:id="rId2"/></sheets><calcPr iterateCount="100" refMode="A1" iterate="false" iterateDelta="0.001"/><extLst><ext xmlns:loext="http://schemas.libreoffice.org/" uri="{{7626C862-2A13-11E5-B345-FEFF819CDC9F}}"><loext:extCalcPr stringRefSyntax="CalcA1"/></ext></extLst></workbook>"#
        );
        let wrels = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="{RELS_NS}">{}{}{}</Relationships>"#,
            rel_entry("rId1", "styles", "styles.xml"),
            rel_entry("rId2", "worksheet", "worksheets/sheet1.xml"),
            rel_entry("rId3", "sharedStrings", "sharedStrings.xml")
        );
        let sheet = format!(
            r#"{wb_open}<worksheet xmlns="{NS}" xmlns:r="{OD_REL}"><sheetPr filterMode="false"><pageSetUpPr fitToPage="false"/></sheetPr><dimension ref="A1:D2"/><sheetViews><sheetView showFormulas="false" showGridLines="true" showRowColHeaders="true" showZeros="true" rightToLeft="false" tabSelected="true" showOutlineSymbols="true" defaultGridColor="true" view="normal" topLeftCell="A1" colorId="64" zoomScale="100" zoomScaleNormal="100" zoomScalePageLayoutView="100" workbookViewId="0"><selection pane="topLeft" activeCell="A1" activeCellId="0" sqref="A1"/></sheetView></sheetViews><sheetFormatPr defaultColWidth="11.52" defaultRowHeight="12.8" zeroHeight="false" outlineLevelRow="0" outlineLevelCol="0"></sheetFormatPr><cols><col collapsed="false" customWidth="true" hidden="false" outlineLevel="0" max="1025" min="1" style="0" width="11.52"/></cols><sheetData>{}</sheetData><printOptions headings="false" gridLines="false" gridLinesSet="true" horizontalCentered="false" verticalCentered="false"/><pageMargins left="0.7875" right="0.7875" top="1.05277777777778" bottom="1.05277777777778" header="0.7875" footer="0.7875"/><pageSetup paperSize="9" scale="100" fitToWidth="1" fitToHeight="1" pageOrder="downThenOver" orientation="portrait" blackAndWhite="false" draft="false" cellComments="none" horizontalDpi="300" verticalDpi="300" copies="1"/><headerFooter differentFirst="false" differentOddEven="false"><oddHeader>&amp;C&amp;"Times New Roman,Regular"&amp;12&amp;A</oddHeader><oddFooter>&amp;C&amp;"Times New Roman,Regular"&amp;12Page &amp;P</oddFooter></headerFooter></worksheet>"#,
            producer_rows(true).replace("<row r=\"1\" spans=\"1:4\">", "<row r=\"1\" customFormat=\"false\" ht=\"12.8\" hidden=\"false\" customHeight=\"false\" outlineLevel=\"0\" collapsed=\"false\">")
        );
        pkg(
            vec![
                ("[Content_Types].xml", ct),
                ("_rels/.rels", root_rels(true)),
                ("docProps/app.xml", APP.into()),
                ("docProps/core.xml", CORE.into()),
                ("xl/workbook.xml", wb),
                ("xl/_rels/workbook.xml.rels", wrels),
                ("xl/worksheets/sheet1.xml", sheet),
                ("xl/styles.xml", producer_styles("", "")),
                ("xl/sharedStrings.xml", producer_sst()),
            ],
            vec![],
        )
    };
    let google = {
        let ct = content_types(&format!(
            "{SST_CT}<Override PartName=\"/xl/drawings/drawing1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.drawing+xml\"/>"
        ));
        let wb = format!(
            r#"{wb_open}<workbook xmlns:r="{OD_REL}" xmlns="{NS}"><workbookPr/><sheets><sheet state="visible" name="Sheet1" sheetId="1" r:id="rId4"/></sheets><definedNames/><calcPr/></workbook>"#
        );
        let wrels = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{RELS_NS}">{}{}{}</Relationships>"#,
            rel_entry("rId1", "styles", "styles.xml"),
            rel_entry("rId2", "sharedStrings", "sharedStrings.xml"),
            rel_entry("rId4", "worksheet", "worksheets/sheet1.xml")
        );
        let sheet = format!(
            r#"{wb_open}<worksheet xmlns="{NS}" xmlns:r="{OD_REL}"><sheetPr><outlinePr summaryBelow="0" summaryRight="0"/></sheetPr><sheetViews><sheetView workbookViewId="0"/></sheetViews><sheetFormatPr customHeight="1" defaultColWidth="12.63" defaultRowHeight="15.75"/><sheetData>{}</sheetData><drawing r:id="rId1"/></worksheet>"#,
            producer_rows(true).replace(" spans=\"1:4\"", "")
        );
        pkg(
            vec![
                ("[Content_Types].xml", ct),
                ("_rels/.rels", root_rels(false)),
                ("xl/workbook.xml", wb),
                ("xl/_rels/workbook.xml.rels", wrels),
                ("xl/worksheets/sheet1.xml", sheet),
                ("xl/worksheets/_rels/sheet1.xml.rels", format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{RELS_NS}">{}</Relationships>"#, rel_entry("rId1", "drawing", "../drawings/drawing1.xml"))),
                ("xl/drawings/drawing1.xml", r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing"/>"#.into()),
                ("xl/styles.xml", producer_styles("", "")),
                ("xl/sharedStrings.xml", producer_sst()),
            ],
            vec![],
        )
    };
    let openpyxl = {
        let ct = content_types(&format!(
            "{DOCPROPS_CT}<Override PartName=\"/xl/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>"
        ));
        let wb = format!(
            r#"<workbook xmlns="{NS}"><workbookPr/><workbookProtection/><bookViews><workbookView visibility="visible" minimized="0" showHorizontalScroll="1" showVerticalScroll="1" showSheetTabs="1" tabRatio="600" firstSheet="0" activeTab="0" autoFilterDateGrouping="1"/></bookViews><sheets><sheet xmlns:r="{OD_REL}" name="Sheet" sheetId="1" state="visible" r:id="rId1"/></sheets><definedNames/><calcPr calcId="124519" fullCalcOnLoad="1"/></workbook>"#
        );
        let wrels = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{RELS_NS}">{}{}{}</Relationships>"#,
            rel_entry("rId1", "worksheet", "worksheets/sheet1.xml"),
            rel_entry("rId2", "styles", "styles.xml"),
            rel_entry("rId3", "theme", "theme/theme1.xml")
        );
        let sheet = format!(
            r#"<worksheet xmlns="{NS}"><sheetPr><outlinePr summaryBelow="1" summaryRight="1"/><pageSetUpPr/></sheetPr><dimension ref="A1:D2"/><sheetViews><sheetView workbookViewId="0"><selection activeCell="A1" sqref="A1"/></sheetView></sheetViews><sheetFormatPr baseColWidth="8" defaultRowHeight="15"/><sheetData>{}</sheetData><pageMargins left="0.75" right="0.75" top="1" bottom="1" header="0.5" footer="0.5"/></worksheet>"#,
            producer_rows(false)
                .replace(" spans=\"1:4\"", "")
                .replace(r#"<c r="B2" s="1">"#, r#"<c r="B2" s="1" t="n">"#)
        );
        pkg(
            vec![
                ("[Content_Types].xml", ct),
                ("_rels/.rels", root_rels(true)),
                ("docProps/app.xml", APP.into()),
                ("docProps/core.xml", CORE.into()),
                ("xl/workbook.xml", wb),
                ("xl/_rels/workbook.xml.rels", wrels),
                ("xl/worksheets/sheet1.xml", sheet),
                ("xl/theme/theme1.xml", r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme"/>"#.into()),
                ("xl/styles.xml", producer_styles("", "")),
            ],
            vec![],
        )
    };
    let xlsxwriter = {
        let ct = content_types(&format!(
            "{SST_CT}{DOCPROPS_CT}<Override PartName=\"/xl/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>"
        ));
        let wb = format!(
            r#"{wb_open}<workbook xmlns="{NS}" xmlns:r="{OD_REL}"><fileVersion appName="xl" lastEdited="4" lowestEdited="4" rupBuild="4505"/><workbookPr defaultThemeVersion="124226"/><bookViews><workbookView xWindow="240" yWindow="15" windowWidth="16095" windowHeight="9660"/></bookViews><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets><calcPr calcId="124519" fullCalcOnLoad="1"/></workbook>"#
        );
        let wrels = format!(
            r#"{wb_open}<Relationships xmlns="{RELS_NS}">{}{}{}{}</Relationships>"#,
            rel_entry("rId1", "worksheet", "worksheets/sheet1.xml"),
            rel_entry("rId2", "theme", "theme/theme1.xml"),
            rel_entry("rId3", "styles", "styles.xml"),
            rel_entry("rId4", "sharedStrings", "sharedStrings.xml")
        );
        let sheet = format!(
            r#"{wb_open}<worksheet xmlns="{NS}" xmlns:r="{OD_REL}"><dimension ref="A1:D2"/><sheetViews><sheetView tabSelected="1" workbookViewId="0"/></sheetViews><sheetFormatPr defaultRowHeight="15"/><sheetData>{}</sheetData><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/></worksheet>"#,
            producer_rows(true)
        );
        pkg(
            vec![
                ("[Content_Types].xml", ct),
                ("_rels/.rels", root_rels(true)),
                ("docProps/app.xml", APP.into()),
                ("docProps/core.xml", CORE.into()),
                ("xl/workbook.xml", wb),
                ("xl/_rels/workbook.xml.rels", wrels),
                ("xl/worksheets/sheet1.xml", sheet),
                ("xl/theme/theme1.xml", r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme"/>"#.into()),
                ("xl/styles.xml", producer_styles("", "")),
                ("xl/sharedStrings.xml", producer_sst()),
            ],
            vec![],
        )
    };
    vec![
        ("producer-excel365", excel),
        ("producer-libreoffice", libre),
        ("producer-googlesheets", google),
        ("producer-openpyxl", openpyxl),
        ("producer-xlsxwriter", xlsxwriter),
    ]
}
