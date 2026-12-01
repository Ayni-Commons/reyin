//! XLSX import is disabled in the default build: it must fail with a
//! clear error, and no spreadsheet library is linked at all.
#![cfg(all(feature = "import-compat", not(feature = "xlsx")))]
#![allow(deprecated)]

use reyin_model::ErrorCode;
use reyin_templates::ImportError;
use reyin_templates::import;

#[test]
fn xlsx_is_rejected_with_unsupported_format() {
    // A ZIP local-file-header prefix, as a real workbook would start.
    let bytes = b"PK\x03\x04not really a workbook".to_vec();
    let Err(err) = import::xlsx(std::io::Cursor::new(bytes), None) else {
        panic!("xlsx must be rejected");
    };
    assert!(matches!(err, ImportError::UnsupportedFormat(_)));
    assert!(err.to_string().contains("export the sheet as CSV"));
    let model: reyin_model::Error = err.into();
    assert_eq!(model.code, ErrorCode::EUnsupportedFormat);
}

#[test]
fn calamine_is_not_linked() {
    let out = std::process::Command::new(env!("CARGO"))
        .args([
            "tree",
            "-p",
            "reyin-templates",
            "-e",
            "normal,build",
            "--prefix",
            "none",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap_or_else(|e| panic!("cargo tree: {e}"));
    assert!(out.status.success(), "cargo tree failed");
    let tree = String::from_utf8_lossy(&out.stdout);
    assert!(
        !tree.lines().any(|l| l.starts_with("calamine ")),
        "calamine linked"
    );
}
