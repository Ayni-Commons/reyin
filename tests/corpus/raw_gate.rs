//! Shared raw-payload gate for the printer drivers (included by each driver test with
//! `#[path = "../../../tests/corpus/raw_gate.rs"] mod raw_gate;`).
//!
//! Corpus: `hostile-raw.json`. Unlike `hostile-values.json` (values that must stay data
//! inside a graphic), its entries are printer commands and each carries the verdict the
//! driver's `Driver::raw_filter` must give: accept, or refuse with a named
//! `RawRefusalKind`. The gate runs every entry of a language in the scope(s) it names.
//! Emulator-free: it proves what the allow-list decides, **no firmware coverage**.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, missing_docs)]

use reyin_model::driver::{Driver, RawFilter, RawRefusalKind, RawScope};
use serde_json::Value;

pub const CORPUS_JSON: &str = include_str!("hostile-raw.json");

/// Languages the corpus must cover with at least [`FLOOR`] entries each.
pub const COVERED: &[&str] = &["zpl", "dymo", "epl", "cpcl", "tspl", "escpos"];
/// Corpus-size floor per covered language.
pub const FLOOR: usize = 25;

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub language: String,
    /// The scopes the verdict applies to.
    pub scopes: Vec<RawScope>,
    pub bytes: Vec<u8>,
    pub accept: bool,
    pub kind: Option<RawRefusalKind>,
}

fn kind_named(name: &str) -> RawRefusalKind {
    match name {
        "NotOnAllowList" => RawRefusalKind::NotOnAllowList,
        "Truncated" => RawRefusalKind::Truncated,
        "ControlByte" => RawRefusalKind::ControlByte,
        "FormatDelimiterInFragment" => RawRefusalKind::FormatDelimiterInFragment,
        "UnbalancedFormat" => RawRefusalKind::UnbalancedFormat,
        "TooLarge" => RawRefusalKind::TooLarge,
        "TooManyPrints" => RawRefusalKind::TooManyPrints,
        "BadParameter" => RawRefusalKind::BadParameter,
        "BadLength" => RawRefusalKind::BadLength,
        other => panic!("unknown refusal kind {other}"),
    }
}

fn unhex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    assert!(digits.len().is_multiple_of(2), "odd hex length");
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

/// A payload is `prefix + unit * count + suffix`, each part text or hex.
fn payload(entry: &Value) -> Vec<u8> {
    let part = |text: &str, hex: &str| -> Vec<u8> {
        match (entry.get(text), entry.get(hex)) {
            (Some(t), None) => t.as_str().expect("text").as_bytes().to_vec(),
            (None, Some(h)) => unhex(h.as_str().expect("hex")),
            (None, None) => Vec::new(),
            (Some(_), Some(_)) => panic!("both {text} and {hex}"),
        }
    };
    let mut bytes = part("text", "hex");
    let unit = part("unit", "unit_hex");
    let count = entry.get("count").and_then(Value::as_u64).unwrap_or(0);
    for _ in 0..count {
        bytes.extend_from_slice(&unit);
    }
    bytes.extend_from_slice(&part("suffix", "suffix_hex"));
    bytes
}

/// The corpus entries; asserts the corpus floor for every covered language.
pub fn corpus() -> Vec<Entry> {
    let doc: Value = serde_json::from_str(CORPUS_JSON).expect("corpus is valid JSON");
    assert_eq!(doc["version"], 1, "corpus version");
    let entries: Vec<Entry> = doc["entries"]
        .as_array()
        .expect("entries array")
        .iter()
        .map(|e| {
            let scopes = match e["scope"].as_str().expect("scope") {
                "job" => vec![RawScope::Job],
                "element" => vec![RawScope::Element],
                "both" => vec![RawScope::Job, RawScope::Element],
                other => panic!("unknown scope {other}"),
            };
            let accept = match e["expect"].as_str().expect("expect") {
                "accept" => true,
                "refuse" => false,
                other => panic!("unknown verdict {other}"),
            };
            let kind = e.get("kind").and_then(Value::as_str).map(kind_named);
            assert_eq!(accept, kind.is_none(), "entry {}: kind iff refuse", e["id"]);
            Entry {
                id: e["id"].as_str().expect("id").to_string(),
                language: e["language"].as_str().expect("language").to_string(),
                scopes,
                bytes: payload(e),
                accept,
                kind,
            }
        })
        .collect();
    for language in COVERED {
        let of: Vec<_> = entries.iter().filter(|e| e.language == *language).collect();
        assert!(of.len() >= FLOOR, "the {language} corpus lost entries");
        assert!(of.iter().any(|e| e.accept), "{language}: no accept entries");
        assert!(
            of.iter().filter(|e| !e.accept).count() >= FLOOR / 2,
            "{language}: too few refuse entries"
        );
    }
    entries
}

/// The entries of one language.
pub fn entries_for(language: &str) -> Vec<Entry> {
    corpus()
        .into_iter()
        .filter(|e| e.language == language)
        .collect()
}

/// Run every entry of `language` through `filter`. Returns how many verdicts were checked.
pub fn run(filter: RawFilter, language: &str) -> usize {
    let mut checked = 0;
    for entry in entries_for(language) {
        for &scope in &entry.scopes {
            let verdict = filter(scope, &entry.bytes);
            match (entry.accept, verdict) {
                (true, Ok(())) => {}
                (true, Err(refusal)) => panic!(
                    "{} ({scope:?}) should be accepted, refused: {:?} at {}",
                    entry.id, refusal.kind, refusal.offset
                ),
                (false, Ok(())) => panic!("{} ({scope:?}) should be refused", entry.id),
                (false, Err(refusal)) => assert_eq!(
                    Some(refusal.kind),
                    entry.kind,
                    "{} ({scope:?}): wrong kind at byte {}",
                    entry.id,
                    refusal.offset
                ),
            }
            checked += 1;
        }
    }
    checked
}

/// Run the corpus through a driver's own accessor.
pub fn run_driver(driver: &dyn Driver, language: &str) -> usize {
    let filter = driver
        .raw_filter(&reyin_model::testing::test_profile())
        .expect("a raw-capable driver exposes a filter");
    run(filter, language)
}
