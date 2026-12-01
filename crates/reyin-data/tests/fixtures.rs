//! Golden test over the synthetic fixtures (F1 section 10.1): every case of
//! `tests/fixtures/MANIFEST.toml` is checked against its recorded hash, its
//! expected outcome and its sidecar `expected/<id>.json`. Regenerate sidecars
//! with `REYIN_BLESS=1 cargo test -p reyin-data --test fixtures` and review the diff.
#![cfg(all(feature = "csv", feature = "json"))]
#![allow(clippy::unwrap_used)]

mod common;

use reyin_data::{EncodingLabel, Format, HeaderMode, RaggedMode, ReadOptions, Source, read};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
struct Manifest {
    case: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    file: String,
    format: String,
    sha256: String,
    expect: String,
    generator: String,
    #[serde(default)]
    options: Options,
}

#[derive(Deserialize, Default)]
struct Options {
    encoding: Option<String>,
    header: Option<String>,
    ragged: Option<String>,
    #[serde(default)]
    header_hints: Vec<String>,
}

fn opts(c: &Case) -> ReadOptions {
    let format = match c.format.as_str() {
        "csv" => Format::Csv,
        "tsv" => Format::Tsv,
        "json" => Format::Json,
        "ndjson" => Format::Ndjson,
        other => panic!("unknown format {other}"),
    };
    let mut o = ReadOptions::for_format(format);
    o.encoding = c.options.encoding.clone().map(EncodingLabel);
    o.header = match c.options.header.as_deref() {
        Some("auto") => HeaderMode::Auto,
        Some("absent") => HeaderMode::Absent,
        _ => HeaderMode::Present,
    };
    if c.options.ragged.as_deref() == Some("pad") {
        o.ragged = RaggedMode::Pad;
    }
    o.header_hints = c.options.header_hints.clone();
    o
}

#[test]
fn every_fixture_matches_its_manifest_and_sidecar() {
    let dir = common::fixture_dir();
    let manifest: Manifest =
        toml::from_str(&std::fs::read_to_string(dir.join("MANIFEST.toml")).unwrap()).unwrap();
    assert!(manifest.case.len() >= 40, "the vector list is covered");
    let bless = std::env::var_os("REYIN_BLESS").is_some();
    let mut ids = std::collections::HashSet::new();
    for c in &manifest.case {
        assert!(ids.insert(c.id.clone()), "duplicate case id {}", c.id);
        assert_eq!(c.generator, "tests/data/gen_fixtures.py");
        let bytes = common::fixture(&c.file);
        let digest = Sha256::digest(&bytes);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, c.sha256, "{}: fixture drifted from the manifest", c.id);

        let result = read(Source::Bytes(&bytes), &opts(c));
        let actual = match (&result, c.expect.as_str()) {
            (Ok(t), "ok") => serde_json::json!({ "table": t }),
            (Err(e), code) if code != "ok" => {
                assert_eq!(e.code(), code, "{}: wrong error {e}", c.id);
                serde_json::json!({ "error": { "code": e.code(), "message": e.to_string() } })
            }
            (Ok(_), code) => panic!("{}: expected {code}, got a table", c.id),
            (Err(e), _) => panic!("{}: expected ok, got {e}", c.id),
        };
        let side = dir.join("expected").join(format!("{}.json", c.id));
        if bless {
            let mut text = serde_json::to_string_pretty(&actual).unwrap();
            text.push('\n');
            std::fs::write(&side, text).unwrap();
            continue;
        }
        let want: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&side)
                .unwrap_or_else(|_| panic!("{}: missing sidecar; run with REYIN_BLESS=1", c.id)),
        )
        .unwrap();
        assert_eq!(
            actual,
            want,
            "{}: parse differs from {}",
            c.id,
            side.display()
        );
    }
    // No stale sidecars.
    for e in std::fs::read_dir(dir.join("expected")).unwrap() {
        let name = e.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            name.strip_suffix(".json")
                .is_some_and(|id| ids.contains(id)),
            "stale sidecar {name}"
        );
    }
}
