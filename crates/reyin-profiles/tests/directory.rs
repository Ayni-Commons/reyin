//! Integration tests for embedded catalogs and runtime profile directories.

use std::fs;
use std::path::Path;

use reyin_model::document::Language;
use reyin_profiles::{Catalog, validate_directory};
use tempfile::TempDir;

fn tempdir() -> TempDir {
    match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(error) => panic!("could not create test directory: {error}"),
    }
}

fn write(path: &Path, contents: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        panic!("could not create {}: {error}", parent.display());
    }
    if let Err(error) = fs::write(path, contents) {
        panic!("could not write {}: {error}", path.display());
    }
}

fn device_toml(id: &str, vendor: &str) -> String {
    format!(
        r#"
schema_version = 1
id = "{id}"
vendor = "{vendor}"
model = "Printer"
driver = "zpl"
driver_options = {{ compression = "z64" }}

[media]
resolutions = [{{ x = 203, y = 203 }}]
max_width_dots = 832
min_length_mm = 6.35
max_length_mm = 990

[ranges]
darkness = {{ min = 0, max = 100, default = 50, native_min = 0, native_max = 30 }}
speed_ips_x10 = {{ min = 20, max = 60, default = 40 }}
"#
    )
}

fn media_json(id: &str, name: &str, labels_across: u8) -> String {
    format!(
        r#"[
  {{
    "schemaVersion": 1,
    "id": "{id}",
    "name": "{name}",
    "kind": "die-cut",
    "size": {{ "width": 101600, "length": 152400 }},
    "gapOrMark": null,
    "labelsAcross": {labels_across},
    "columnGap": 0,
    "cornerRadius": 0,
    "margins": {{ "top": 0, "right": 0, "bottom": 0, "left": 0 }},
    "dpi": "use-printer",
    "options": {{}},
    "pinnedPrinter": null,
    "vendorCode": null
  }}
]"#
    )
}

#[test]
fn builtin_is_cached_sorted_and_has_generic_fallbacks() {
    let first = Catalog::builtin();
    let second = Catalog::builtin();
    assert!(std::ptr::eq(first, second));
    assert!(first.devices().count() > 0);
    assert!(first.media().count() > 0);
    assert!(first.generic(Language::Zpl).is_some());
    assert!(first.generic(Language::BrotherRaster).is_none());

    let ids = first
        .devices()
        .map(|profile| profile.id.as_str())
        .collect::<Vec<_>>();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted);
}

#[test]
fn later_device_paths_win_and_bad_files_are_not_fatal() {
    let dir = tempdir();
    write(
        &dir.path().join("devices/a/first.toml"),
        device_toml("test-printer", "First"),
    );
    write(
        &dir.path().join("devices/b/second.toml"),
        device_toml("test-printer", "Second"),
    );
    write(
        &dir.path().join("devices/c/other.toml"),
        device_toml("test-other", "Other"),
    );
    write(
        &dir.path().join("devices/z/invalid.toml"),
        device_toml("test-invalid", "Invalid").replace("model =", "misspelt_model ="),
    );
    write(&dir.path().join("media/broken.json"), "not JSON");

    let (catalog, issues) = Catalog::with_overrides(dir.path());
    assert_eq!(
        catalog
            .device("test-printer")
            .map(|profile| profile.vendor.as_str()),
        Some("Second")
    );
    assert!(catalog.device("test-other").is_some());
    assert!(catalog.device("test-invalid").is_none());
    assert_eq!(
        catalog
            .devices()
            .filter(|profile| profile.id == "test-printer")
            .count(),
        1
    );
    assert_eq!(issues.len(), 2);
    assert!(
        issues
            .iter()
            .any(|issue| issue.path.ends_with("invalid.toml"))
    );
    assert!(
        issues
            .iter()
            .any(|issue| issue.path.ends_with("broken.json"))
    );
}

#[test]
fn media_overrides_use_the_same_ordering_and_replace_by_id() {
    let dir = tempdir();
    write(
        &dir.path().join("media/a.json"),
        media_json("test-media", "First", 1),
    );
    write(
        &dir.path().join("media/z.json"),
        media_json("test-media", "Second", 1),
    );
    let (catalog, issues) = Catalog::with_overrides(dir.path());
    assert!(issues.is_empty(), "{issues:?}");
    let media = catalog
        .media()
        .filter(|profile| profile.id.0 == "test-media")
        .collect::<Vec<_>>();
    assert_eq!(media.len(), 1);
    assert_eq!(media[0].name, "Second");
}

#[test]
fn structurally_invalid_profiles_are_skipped_with_all_issues() {
    let dir = tempdir();
    let invalid = device_toml("Not--Valid", "Test")
        .replace(
            "driver_options = { compression = \"z64\" }",
            "driver_options = false",
        )
        .replace("max_width_dots = 832", "max_width_dots = 0")
        .replace(
            "speed_ips_x10 = { min = 20, max = 60, default = 40 }",
            "speed_ips_x10 = { min = 60, max = 20, default = 40 }",
        );
    write(&dir.path().join("devices/invalid.toml"), invalid);
    write(
        &dir.path().join("media/invalid.json"),
        media_json("test-media", "Invalid", 0),
    );

    let (catalog, issues) = Catalog::with_overrides(dir.path());
    assert!(catalog.device("Not--Valid").is_none());
    assert!(!catalog.media().any(|profile| profile.id.0 == "test-media"));
    assert!(
        issues
            .iter()
            .any(|issue| issue.message.contains("kebab-case"))
    );
    assert!(
        issues
            .iter()
            .any(|issue| issue.message.contains("driver_options"))
    );
    assert!(
        issues
            .iter()
            .any(|issue| issue.message.contains("max_width_dots"))
    );
    assert!(
        issues
            .iter()
            .any(|issue| issue.message.contains("speed_ips_x10"))
    );
    assert!(
        issues
            .iter()
            .any(|issue| issue.message.contains("labelsAcross"))
    );
}

#[test]
fn validate_directory_checks_auxiliary_schema_and_malformed_utf8() {
    let dir = tempdir();
    write(&dir.path().join("ble-services.toml"), "[services]\n");
    write(&dir.path().join("brother-media.toml"), "[broken\n");
    write(&dir.path().join("devices/binary.toml"), [0xFF, 0xFE]);
    write(
        &dir.path().join("devices/valid.toml"),
        device_toml("valid", "Test"),
    );

    let issues = validate_directory(dir.path());
    assert_eq!(issues.len(), 3, "{issues:?}");
    assert!(
        issues
            .iter()
            .any(|issue| issue.path.ends_with("brother-media.toml"))
    );
    assert!(
        issues
            .iter()
            .any(|issue| issue.path.ends_with("binary.toml"))
    );
    assert!(
        issues
            .iter()
            .any(|issue| issue.path.ends_with("ble-services.toml"))
    );

    let (catalog, load_issues) = Catalog::with_overrides(dir.path());
    assert_eq!(load_issues, issues);
    assert!(catalog.device("valid").is_some());
}

#[test]
fn invalid_regular_expressions_are_validation_errors() {
    let dir = tempdir();
    let invalid = device_toml("invalid-regex", "Test").replace(
        "[media]",
        "[match]\nbt_name = [\"[\"]\nieee1284 = [{ mfg = \"Test\", mdl = \"(\" }]\n\n[media]",
    );
    write(&dir.path().join("devices/invalid.toml"), invalid);
    let issues = validate_directory(dir.path());
    assert_eq!(issues.len(), 2, "{issues:?}");
    assert!(issues.iter().all(|issue| issue.message.contains("regex")));
}

#[test]
fn repository_profile_files_validate() {
    let profiles = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/profiles"));
    let issues = validate_directory(profiles);
    assert!(issues.is_empty(), "{issues:?}");
}

#[test]
fn missing_directories_are_reported_without_panicking() {
    let dir = tempdir();
    let missing = dir.path().join("missing");
    let issues = validate_directory(&missing);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].path, missing);
    assert!(
        issues[0]
            .message
            .contains("could not read profile directory")
    );
}

#[test]
fn auxiliary_and_media_validation_reject_hostile_values() {
    let dir = tempdir();
    write(
        &dir.path().join("ble-services.toml"),
        r#"
schema_version = 1
[[services]]
id = "test"
service_uuid = "6e400001-b5a3-f393-e0a9-e50e24dcca9e"
write_characteristic_uuid = "6e400002-b5a3-f393-e0a9-e50e24dcca9e"
notify_characteristic_uuids = ["6e400003-b5a3-f393-e0a9-e50e24dcca9e"]
used_by = ["test"]
verification = "documented"
misspelt = true
"#,
    );
    write(
        &dir.path().join("brother-media.toml"),
        r#"
schema_version = 1
head_dots = 720
dpi = 300
[[media]]
width_mm = 62
printable_dots = 696
verification = "verify"
[[media]]
width_mm = 62
printable_dots = 696
verification = "verify"
[[media]]
width_mm = 29
printable_dots = 719
left_margin_dots = 2
verification = "verify"
"#,
    );
    write(
        &dir.path().join("media/negative.json"),
        media_json("negative", "Negative", 1)
            .replace(r#""columnGap": 0"#, r#""columnGap": -1"#)
            .replace(r#""cornerRadius": 0"#, r#""cornerRadius": -1"#)
            .replace(r#""top": 0"#, r#""top": -1"#),
    );

    let issues = validate_directory(dir.path());
    let messages = issues
        .iter()
        .map(|issue| issue.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "unknown field",
        "duplicate width",
        "exceeds the print head",
        "columnGap",
        "cornerRadius",
        "margins.top",
    ] {
        assert!(
            messages.contains(expected),
            "missing {expected:?} in {messages}"
        );
    }
}

#[test]
fn repository_duplicates_are_rejected_but_runtime_overrides_still_win() {
    let dir = tempdir();
    write(
        &dir.path().join("devices/a/first.toml"),
        device_toml("duplicate", "First"),
    );
    write(
        &dir.path().join("devices/z/second.toml"),
        device_toml("duplicate", "Second"),
    );

    let issues = validate_directory(dir.path());
    assert!(
        issues.iter().any(|issue| issue
            .message
            .contains("duplicate device profile id `duplicate`")),
        "{issues:?}"
    );
    let (catalog, override_issues) = Catalog::with_overrides(dir.path());
    assert!(override_issues.is_empty(), "{override_issues:?}");
    assert_eq!(
        catalog
            .device("duplicate")
            .map(|profile| profile.vendor.as_str()),
        Some("Second")
    );
}

#[test]
fn oversized_files_and_deep_directories_are_bounded() {
    let dir = tempdir();
    write(
        &dir.path().join("media/oversized.json"),
        vec![b' '; 1024 * 1024 + 1],
    );
    let mut deep = dir.path().to_path_buf();
    for index in 0..34 {
        deep.push(format!("d{index}"));
    }
    write(&deep.join("device.toml"), device_toml("deep", "Deep"));

    let issues = validate_directory(dir.path());
    assert!(
        issues
            .iter()
            .any(|issue| issue.message.contains("1048576-byte budget")),
        "{issues:?}"
    );
    assert!(
        issues
            .iter()
            .any(|issue| issue.message.contains("exceeds depth 32")),
        "{issues:?}"
    );
}

#[test]
fn invalid_files_still_consume_the_aggregate_read_budget() {
    let dir = tempdir();
    for index in 0..17 {
        write(
            &dir.path().join(format!("media/invalid-{index:02}.json")),
            vec![0xFF; 1024 * 1024],
        );
    }

    let issues = validate_directory(dir.path());
    assert!(
        issues
            .iter()
            .any(|issue| issue.message.contains("16777216-byte budget")),
        "{issues:?}"
    );
}

#[test]
fn empty_directory_fanout_is_bounded() {
    let dir = tempdir();
    for index in 0..1025 {
        let path = dir.path().join(format!("empty-{index:04}"));
        if let Err(error) = fs::create_dir(&path) {
            panic!("could not create {}: {error}", path.display());
        }
    }

    let issues = validate_directory(dir.path());
    assert!(
        issues
            .iter()
            .any(|issue| issue.message.contains("directory limit")),
        "{issues:?}"
    );
}
