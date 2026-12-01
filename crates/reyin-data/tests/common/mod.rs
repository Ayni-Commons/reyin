//! Shared helpers of the integration tests.
#![allow(dead_code, clippy::unwrap_used)]

use reyin_data::{DataError, Format, ReadOptions, Source, Table, read};

pub fn fixture_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

pub fn fixture(path: &str) -> Vec<u8> {
    std::fs::read(fixture_dir().join(path)).unwrap()
}

pub fn read_bytes(format: Format, bytes: &[u8]) -> Result<Table, DataError> {
    read(Source::Bytes(bytes), &ReadOptions::for_format(format))
}

pub fn csv(bytes: &[u8]) -> Table {
    read_bytes(Format::Csv, bytes).unwrap()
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

// ---- helpers of the validation and conversion tests ---------------

use reyin_data::{ColumnBinding, ColumnMapping, ColumnRef, Limits, SourceInfo, TableBuilder};
use reyin_model::label::{VariableDecl, VariableKind};

/// A CSV-like table: headers, then rows of text (the physical line is `row + 2`).
pub fn table(headers: &[&str], rows: &[&[&str]]) -> Table {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(headers.iter().copied()).unwrap();
    for (i, r) in rows.iter().enumerate() {
        b.push_text_row(i as u64 + 2, r.iter().copied()).unwrap();
    }
    b.finish()
}

pub fn decl(key: &str, kind: VariableKind) -> VariableDecl {
    VariableDecl {
        key: key.into(),
        kind,
        label: key.into(),
        required: false,
        default: None,
    }
}

pub fn required(key: &str, kind: VariableKind) -> VariableDecl {
    VariableDecl {
        required: true,
        ..decl(key, kind)
    }
}

pub fn text(max_len: Option<u32>) -> VariableKind {
    VariableKind::Text { max_len }
}

pub fn number() -> VariableKind {
    VariableKind::Number { pattern: None }
}

/// One binding per key, each to the header of the same name.
pub fn by_header(keys: &[&str]) -> ColumnMapping {
    ColumnMapping::new(
        keys.iter()
            .map(|k| ColumnBinding::new(*k, ColumnRef::ByHeader((*k).into())))
            .collect(),
    )
}
