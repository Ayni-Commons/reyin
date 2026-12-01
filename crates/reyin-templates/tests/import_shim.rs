//! The deprecated import forwards to `reyin-data` (no second parser).
#![cfg(feature = "csv")]
#![allow(deprecated, clippy::unwrap_used)]

use reyin_templates::ImportError;
use reyin_templates::import::{self, CsvEncoding, CsvOptions};

#[test]
fn csv_forwards_and_sniffs_the_delimiter() {
    let t = import::csv(&b"name;qty\nWidget;4\n"[..], CsvOptions::default()).unwrap();
    assert_eq!(t.headers, ["name", "qty"]);
    assert_eq!(t.rows, vec![vec!["Widget".to_owned(), "4".to_owned()]]);
}

#[test]
fn csv_without_headers_keeps_every_row() {
    let opts = CsvOptions {
        has_headers: false,
        ..CsvOptions::default()
    };
    let t = import::csv(&b"a,b\nc,d\n"[..], opts).unwrap();
    assert!(t.headers.is_empty());
    assert_eq!(t.rows.len(), 2);
}

#[test]
fn csv_ragged_row_is_an_error_with_its_row_number() {
    let err = import::csv(&b"a,b\n1,2\n3\n"[..], CsvOptions::default()).unwrap_err();
    assert!(matches!(err, ImportError::Csv { row: 2, .. }), "{err:?}");
}

#[test]
fn csv_explicit_utf16_is_forwarded() {
    let mut bytes = vec![0xFF, 0xFE];
    for u in "a,b\n1,2\n".encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let opts = CsvOptions {
        encoding: Some(CsvEncoding::Utf16Le),
        ..CsvOptions::default()
    };
    let t = import::csv(&bytes[..], opts).unwrap();
    assert_eq!(t.headers, ["a", "b"]);
}

#[test]
fn xlsx_bytes_given_as_csv_are_not_parsed_here() {
    let err = import::csv(&b"PK\x03\x04junk"[..], CsvOptions::default()).unwrap_err();
    assert!(
        matches!(err, ImportError::Data(_) | ImportError::Csv { .. }),
        "{err:?}"
    );
}

#[cfg(feature = "xlsx")]
#[test]
fn xlsx_forwards_to_the_strict_reader_and_rejects_garbage() {
    let err = import::xlsx(
        std::io::Cursor::new(b"PK\x03\x04not a workbook".to_vec()),
        None,
    )
    .unwrap_err();
    assert!(!matches!(err, ImportError::UnsupportedFormat(_)), "{err:?}");
}
