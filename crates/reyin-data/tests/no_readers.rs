//! A build with no reader feature still compiles; `read` says `E-UNSUPPORTED`
//! (spec C1 section 2.1, `no_default_features_builds`).
#![cfg(not(any(feature = "csv", feature = "json", feature = "xlsx")))]
#![allow(clippy::unwrap_used)]

use reyin_data::{Format, ReadOptions, Source, read};

#[test]
fn every_format_is_unsupported_without_readers() {
    for f in [
        Format::Csv,
        Format::Tsv,
        Format::Json,
        Format::Ndjson,
        Format::Xlsx,
        Format::Ods,
    ] {
        let e = read(Source::Bytes(b"a\n1\n"), &ReadOptions::for_format(f))
            .err()
            .unwrap_or_else(|| panic!("{f:?} should be unsupported"));
        assert_eq!(e.code(), "E-UNSUPPORTED");
    }
}
