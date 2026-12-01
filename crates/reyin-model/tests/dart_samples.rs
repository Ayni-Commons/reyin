//! Cross-language interop: the Dart `reyin_types` package's checked-in test
//! samples must parse with this crate's serde types and re-serialize without
//! loss, so the two implementations cannot drift apart on the wire shape
//! (the schemas in `schemas/` are the shared contract).
//!
//! serde never skips defaulted fields, so the re-serialized JSON is a
//! superset of the sample: every sample key must survive with its value
//! (`assert_sample_covers`), and a full serde round trip must be a fixed
//! point (`assert_serde_fixed_point`).

use std::path::PathBuf;

use reyin_model::device::DeviceProfile;
use reyin_model::label::LabelDocument;
use reyin_model::media::MediaProfile;

fn sample(name: &str) -> String {
    let path: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "../../bindings/dart/reyin_types/test/samples",
        name,
    ]
    .iter()
    .collect();
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// Float fields in the model are `f32`, so a re-serialized value can differ
/// from the parsed text at f64 precision (e.g. `6.35` mm). Compare with every
/// float rounded through `f32` so checks are about shape, not precision.
fn round_f32(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Number(n) => {
            if let Some(f) = n.as_f64()
                && f.fract() != 0.0
                && let Some(r) = serde_json::Number::from_f64((f as f32) as f64)
            {
                return serde_json::Value::Number(r);
            }
            serde_json::Value::Number(n.clone())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(round_f32).collect())
        }
        serde_json::Value::Object(map) => {
            serde_json::Value::Object(map.iter().map(|(k, v)| (k.clone(), round_f32(v))).collect())
        }
        other => other.clone(),
    }
}

/// Serializing and parsing again must be a fixed point, so no serde
/// attribute on the model can drop or rename a field.
fn assert_serde_fixed_point<T>(name: &str, doc: &T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let value = serde_json::to_value(doc).expect("re-serialize the parsed sample");
    let back: T = serde_json::from_value(value).expect("re-parse the re-serialized sample");
    assert_eq!(&back, doc, "{name} must survive a serde round trip");
}

/// Every key of the sample must exist in the re-serialized JSON with an
/// equal value (after f32 rounding); serde may add defaulted keys but never
/// change or drop one the sample carries. This is what pins the wire shape.
fn assert_sample_covers(name: &str, sample: &serde_json::Value, full: &serde_json::Value) {
    match (sample, full) {
        (serde_json::Value::Object(want), serde_json::Value::Object(got)) => {
            for (key, want_v) in want {
                let got_v = got.get(key).unwrap_or_else(|| {
                    panic!("{name}: re-serialized JSON lost key {key:?} (had {want_v})")
                });
                assert_sample_covers(name, want_v, got_v);
            }
        }
        (serde_json::Value::Array(want), serde_json::Value::Array(got)) => {
            assert_eq!(
                want.len(),
                got.len(),
                "{name}: array length changed between sample and re-serialized JSON"
            );
            for (want_v, got_v) in want.iter().zip(got) {
                assert_sample_covers(name, want_v, got_v);
            }
        }
        (want, got) => {
            assert_eq!(
                round_f32(want),
                round_f32(got),
                "{name}: value changed between sample and re-serialized JSON"
            );
        }
    }
}

fn assert_interops<T>(name: &str, doc: &T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let original: serde_json::Value = serde_json::from_str(&sample(name)).expect("sample is JSON");
    let full = serde_json::to_value(doc).expect("re-serialize the parsed sample");
    assert_sample_covers(name, &original, &full);
    assert_serde_fixed_point(name, doc);
}

#[test]
fn label_document_sample_interops_with_serde() {
    let bytes = sample("label_document.json");
    // The depth-checked entry point bindings and template loaders must use.
    let doc = LabelDocument::from_json_slice(bytes.as_bytes()).expect("parse the Dart sample");
    assert!(
        doc.validate().is_empty(),
        "sample must pass validate(): {:?}",
        doc.validate()
    );
    assert_eq!(doc.variables.len(), 11);
    assert_eq!(doc.elements.len(), 14);
    assert_interops("label_document.json", &doc);
}

#[test]
fn media_profile_sample_interops_with_serde() {
    let text = sample("media_profile.json");
    let profile: MediaProfile = serde_json::from_str(&text).expect("parse the Dart sample");
    assert!(
        profile.validate().is_empty(),
        "sample must pass validate(): {:?}",
        profile.validate()
    );
    assert_interops("media_profile.json", &profile);
}

#[test]
fn device_profile_sample_interops_with_serde() {
    let text = sample("device_profile.toml.json");
    // The sample is the TOML profile's JSON form (snake_case keys), which
    // serde reads through the same attributes as `toml::from_str`.
    let profile: DeviceProfile = serde_json::from_str(&text).expect("parse the Dart sample");
    assert_interops("device_profile.toml.json", &profile);
}
