//! Explicit-choice leads must never become automatic hardware matches.
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use reyin_profiles::{Catalog, model_picker_rows, validate_directory};

const TABLE: &str = include_str!("../profiles/model-picker.toml");

fn bundled_profiles() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles")
}

#[test]
fn all_claimed_families_resolve_without_inventing_brand_model_pairs() {
    let rows = model_picker_rows();
    assert_eq!(rows.len(), 23);
    assert_eq!(rows.iter().map(|row| row.models.len()).sum::<usize>(), 53);
    let mut models = BTreeSet::new();
    for row in rows {
        assert_eq!((row.usb_vid, row.usb_pid), (0x0416, 0x5011));
        assert_eq!(row.verification, "claimed");
        assert!(!row.source.trim().is_empty());
        assert!(Catalog::builtin().device(&row.profile_id).is_some());
        for model in &row.models {
            assert!(models.insert(model), "duplicate model {model}");
        }
    }
    assert!(models.contains(&"XP-58IIH".to_owned()));
    assert!(models.contains(&"ZD421".to_owned()));
    assert!(validate_directory(&bundled_profiles()).is_empty());
}

#[test]
fn model_hints_do_not_change_generic_fallbacks() {
    // Picker rows are selection hints only; they must not become match rules.
    // This deliberately does not feed a model name into match_device: the
    // bundled device profiles keep their own rules, and a shared generic USB
    // family is not evidence of a model.
    let catalog = Catalog::builtin();
    assert_eq!(
        catalog
            .generic(reyin_model::document::Language::EscPos)
            .expect("fallback")
            .id,
        "generic-escpos-58mm"
    );
    assert!(!model_picker_rows().is_empty());
}

#[test]
fn explicit_choice_uses_the_active_catalog_override() {
    let row = &model_picker_rows()[0];
    let dir = tempfile::tempdir().expect("temp directory");
    let original =
        fs::read_to_string(bundled_profiles().join("devices/generic/generic-escpos-58mm.toml"))
            .expect("profile");
    // Change a real profile field without introducing another model or match rule.
    let mut profile: toml::Value = toml::from_str(&original).expect("profile TOML");
    profile["model"] = toml::Value::String("Configured receipt family".into());
    fs::write(
        dir.path().join("receipt.toml"),
        toml::to_string(&profile).expect("serialize"),
    )
    .expect("write");
    let (catalog, issues) = Catalog::with_overrides(dir.path());
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(
        catalog
            .device(&row.profile_id)
            .expect("selected profile")
            .model,
        "Configured receipt family"
    );
    assert_eq!(model_picker_rows()[0].profile_id, row.profile_id);
}

#[test]
fn malformed_picker_metadata_is_rejected_by_directory_validation() {
    let cases = [
        (
            TABLE.replace("schema_version = 1", "schema_version = 2"),
            "schema_version",
        ),
        (
            TABLE.replace("schema_version = 1", "schema_version = 1\nunknown = true"),
            "invalid model picker TOML",
        ),
        (
            TABLE.replace("f2-receipt-bluetooth-58", "f1-receipt-usb-58"),
            "duplicate",
        ),
        (TABLE.replace("f1-receipt-usb-58", "Invalid ID"), "invalid"),
        (
            TABLE.replace("verification = \"claimed\"", "verification = \"verified\""),
            "must be claimed",
        ),
        (
            TABLE.replace(
                "models = [\"POS-5890K\", \"ZJ-5890K\", \"NT-5890K\"]",
                "models = []",
            ),
            "models",
        ),
        (TABLE.replace("ZJ-5890K", "pos-5890k"), "unique"),
        (
            TABLE.replace(
                "brand_hints = [\"Xprinter\", \"DEKETE\"]",
                "brand_hints = [\" \"]",
            ),
            "brand_hints",
        ),
        (TABLE.replace("usb_vid = 1046", "usb_vid = 0"), "nonzero"),
        (
            TABLE.replace("generic-escpos-80mm", "missing-profile"),
            "missing profile",
        ),
    ];
    for (text, expected) in cases.into_iter().chain([
        (
            "schema_version = 1\nfamilies = []\n".to_owned(),
            "families must not be empty",
        ),
        (
            TABLE.replace("usb_pid = 20497", "usb_pid = 65536"),
            "invalid model picker TOML",
        ),
        (
            TABLE
                .lines()
                .map(|line| {
                    if line.starts_with("source =") {
                        "source = \"\""
                    } else {
                        line
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"),
            "source",
        ),
        (
            TABLE
                .lines()
                .map(|line| {
                    if line.starts_with("claimed_specs =") {
                        "claimed_specs = \"\""
                    } else {
                        line
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"),
            "specifications",
        ),
        (
            TABLE.replace(
                "verification = \"claimed\"",
                "verification = \"claimed\"\nunknown = 1",
            ),
            "invalid model picker TOML",
        ),
    ]) {
        assert_ne!(text, TABLE, "mutation must apply: {expected}");
        let dir = tempfile::tempdir().expect("temp directory");
        fs::write(dir.path().join("model-picker.toml"), text).expect("write");
        let issues = validate_directory(dir.path());
        assert!(
            issues.iter().any(|issue| issue.message.contains(expected)),
            "{expected}: {issues:?}"
        );
    }
}
