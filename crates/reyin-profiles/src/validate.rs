use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use regex_lite::Regex;
use reyin_model::capabilities::IntRange;
use reyin_model::device::DeviceProfile;
use reyin_model::driver::Driver;
use reyin_model::media::{DpiChoice, MediaProfile};
use serde::Deserialize;

use crate::embedded::{
    BleServicesFile, ModelPickerFile, parse_ble_services, parse_leads, parse_model_picker,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrotherMedia {
    schema_version: u16,
    head_dots: u32,
    dpi: u16,
    media: Vec<BrotherMedium>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrotherMedium {
    width_mm: u16,
    printable_dots: u32,
    left_margin_dots: Option<u32>,
    verification: String,
}

pub(crate) fn validate_auxiliary_at(path: &Path, text: &str) -> Vec<ProfileIssue> {
    let mut messages = match path.file_name().and_then(|name| name.to_str()) {
        Some("model-picker.toml") => match parse_model_picker(text) {
            Ok(table) => validate_model_picker(&table),
            Err(error) => vec![format!("invalid model picker TOML: {error}")],
        },
        Some("ble-services.toml") => match parse_ble_services(text) {
            Ok(catalog) => validate_ble_services(&catalog),
            Err(error) => vec![format!("invalid BLE services TOML: {error}")],
        },
        Some("brother-media.toml") => match toml::from_str::<BrotherMedia>(text) {
            Ok(catalog) => validate_brother_media(&catalog),
            Err(error) => vec![format!("invalid Brother media TOML: {error}")],
        },
        Some("identification-leads.toml") => match parse_leads(text) {
            Ok(table) => validate_leads(&table),
            Err(error) => vec![format!("invalid identification leads TOML: {error}")],
        },
        _ => return Vec::new(),
    };
    messages
        .drain(..)
        .map(|message| ProfileIssue::new(path, message))
        .collect()
}

fn validate_ble_services(catalog: &BleServicesFile) -> Vec<String> {
    let mut issues = Vec::new();
    if catalog.schema_version != 1 {
        issues.push(format!(
            "unsupported schema_version {}; expected 1",
            catalog.schema_version
        ));
    }
    if catalog.services.is_empty() {
        issues.push("services must not be empty".to_string());
    }
    let mut ids = BTreeSet::new();
    let mut service_uuids = BTreeSet::new();
    for service in &catalog.services {
        if !is_kebab_case(&service.id) || !ids.insert(&service.id) {
            issues.push(format!(
                "service id `{}` is invalid or duplicated",
                service.id
            ));
        }
        if service.service_uuid.is_nil() || !service_uuids.insert(service.service_uuid) {
            issues.push(format!(
                "service UUID for `{}` is nil or duplicated",
                service.id
            ));
        }
        if service.write_characteristic_uuid.is_nil() {
            issues.push(format!("write characteristic for `{}` is nil", service.id));
        }
        if service.notify_characteristic_uuids.is_empty()
            || service
                .notify_characteristic_uuids
                .iter()
                .any(|uuid| uuid.is_nil())
        {
            issues.push(format!(
                "notify characteristics for `{}` are invalid",
                service.id
            ));
        }
        if service.used_by.is_empty() || service.used_by.iter().any(|name| name.trim().is_empty()) {
            issues.push(format!("used_by for `{}` must not be empty", service.id));
        }
        validate_verification(&mut issues, &service.id, &service.verification);
    }
    issues
}

fn validate_brother_media(catalog: &BrotherMedia) -> Vec<String> {
    let mut issues = Vec::new();
    if catalog.schema_version != 1 {
        issues.push(format!(
            "unsupported schema_version {}; expected 1",
            catalog.schema_version
        ));
    }
    if catalog.head_dots == 0 || catalog.dpi == 0 {
        issues.push("head_dots and dpi must be positive".to_string());
    }
    if catalog.media.is_empty() {
        issues.push("media must not be empty".to_string());
    }
    let mut widths = BTreeSet::new();
    for medium in &catalog.media {
        let name = format!("{} mm medium", medium.width_mm);
        if medium.width_mm == 0 || !widths.insert(medium.width_mm) {
            issues.push(format!("{name} has an invalid or duplicate width"));
        }
        if medium.printable_dots == 0 || medium.printable_dots > catalog.head_dots {
            issues.push(format!(
                "{name} printable_dots must be within the print head"
            ));
        }
        if medium
            .left_margin_dots
            .is_some_and(|left| left.saturating_add(medium.printable_dots) > catalog.head_dots)
        {
            issues.push(format!("{name} printable area exceeds the print head"));
        }
        validate_verification(&mut issues, &name, &medium.verification);
    }
    issues
}

fn validate_verification(issues: &mut Vec<String>, name: &str, verification: &str) {
    if !matches!(verification, "documented" | "verify") {
        issues.push(format!(
            "verification for `{name}` must be documented or verify"
        ));
    }
}

/// A non-fatal problem found while loading or validating a profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileIssue {
    /// File containing the problem, or the profile id for in-memory validation.
    pub path: PathBuf,
    /// Human-readable description of the problem.
    pub message: String,
}

impl ProfileIssue {
    pub(crate) fn new(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// Validate a device profile's structure and its driver-specific options.
///
/// The returned issues use the profile id as their path. Driver option messages are
/// supplied by [`Driver::validate_options`].
pub fn validate(profile: &DeviceProfile, driver: &dyn Driver) -> Vec<ProfileIssue> {
    let path = PathBuf::from(&profile.id);
    let mut issues = structural_issues(profile)
        .into_iter()
        .map(|message| ProfileIssue::new(&path, message))
        .collect::<Vec<_>>();

    if driver.id() != profile.driver {
        issues.push(ProfileIssue::new(
            &path,
            format!(
                "driver `{}` does not match profile driver `{}`",
                driver.id(),
                profile.driver
            ),
        ));
    }
    issues.extend(
        driver
            .validate_options(&profile.driver_options)
            .into_iter()
            .map(|message| ProfileIssue::new(&path, format!("driver_options: {message}"))),
    );
    issues
}

pub(crate) fn validate_device_at(profile: &DeviceProfile, path: &Path) -> Vec<ProfileIssue> {
    structural_issues(profile)
        .into_iter()
        .map(|message| ProfileIssue::new(path, message))
        .collect()
}

pub(crate) fn validate_media_at(profile: &MediaProfile, path: &Path) -> Vec<ProfileIssue> {
    let mut messages = Vec::new();
    if profile.schema_version != 1 {
        messages.push(format!(
            "unsupported schema_version {}; expected 1",
            profile.schema_version
        ));
    }
    if profile.id.0.trim().is_empty() {
        messages.push("id must not be empty".to_string());
    }
    if profile.gap_or_mark.is_some_and(|length| length.0 < 0) {
        messages.push("gapOrMark must not be negative".to_string());
    }
    if profile.column_gap.0 < 0 {
        messages.push("columnGap must not be negative".to_string());
    }
    if profile.corner_radius.0 < 0 {
        messages.push("cornerRadius must not be negative".to_string());
    }
    if let DpiChoice::Fixed(dpi) = profile.dpi
        && (dpi.x == 0 || dpi.y == 0)
    {
        messages.push("dpi fixed resolution values must be positive".to_string());
    }
    for (name, length) in [
        ("margins.top", profile.margins.top),
        ("margins.right", profile.margins.right),
        ("margins.bottom", profile.margins.bottom),
        ("margins.left", profile.margins.left),
    ] {
        if length.0 < 0 {
            messages.push(format!("{name} must not be negative"));
        }
    }
    messages.extend(profile.validate());
    messages
        .into_iter()
        .map(|message| ProfileIssue::new(path, message))
        .collect()
}

fn structural_issues(profile: &DeviceProfile) -> Vec<String> {
    let mut issues = Vec::new();
    if profile.schema_version != 1 {
        issues.push(format!(
            "unsupported schema_version {}; expected 1",
            profile.schema_version
        ));
    }
    if !is_kebab_case(&profile.id) {
        issues.push("id must be non-empty lowercase kebab-case".to_string());
    }
    for (name, value) in [
        ("vendor", &profile.vendor),
        ("model", &profile.model),
        ("driver", &profile.driver),
    ] {
        if value.trim().is_empty() {
            issues.push(format!("{name} must not be empty"));
        }
    }
    if !profile.driver_options.is_object() {
        issues.push("driver_options must be a table/object".to_string());
    }

    for rule in &profile.match_rules.ieee1284 {
        if let Err(error) = Regex::new(&rule.mdl) {
            issues.push(format!("match.ieee1284 mdl regex is invalid: {error}"));
        }
    }
    for rule in &profile.match_rules.usb {
        for (name, pattern) in [
            ("product", &rule.product),
            ("manufacturer", &rule.manufacturer),
        ] {
            if let Some(pattern) = pattern
                && let Err(error) = Regex::new(pattern)
            {
                issues.push(format!("match.usb {name} regex is invalid: {error}"));
            }
        }
    }
    for pattern in &profile.match_rules.bt_name {
        if let Err(error) = Regex::new(pattern) {
            issues.push(format!("match.bt_name regex is invalid: {error}"));
        }
    }
    for pattern in &profile.match_rules.bt_name_hint {
        if let Err(error) = Regex::new(pattern) {
            issues.push(format!("match.bt_name_hint regex is invalid: {error}"));
        }
    }

    if profile.media.resolutions.is_empty() {
        issues.push("media.resolutions must contain at least one resolution".to_string());
    }
    for resolution in &profile.media.resolutions {
        if resolution.x == 0 || resolution.y == 0 {
            issues.push("media.resolutions values must be positive".to_string());
        }
    }
    if profile.media.max_width_dots == 0 {
        issues.push("media.max_width_dots must be positive".to_string());
    }
    if profile.media.print_area_offset_dots >= profile.media.max_width_dots {
        issues.push(
            "media.print_area_offset_dots must be less than media.max_width_dots".to_string(),
        );
    }
    if profile.media.min_length.0 <= 0 {
        issues.push("media.min_length_mm must be positive".to_string());
    }
    if profile.media.max_length.0 <= 0 {
        issues.push("media.max_length_mm must be positive".to_string());
    }
    if profile.media.min_length > profile.media.max_length {
        issues.push("media.min_length_mm must not exceed media.max_length_mm".to_string());
    }

    let darkness = &profile.ranges.darkness;
    validate_range(
        &mut issues,
        "ranges.darkness",
        IntRange {
            min: darkness.min,
            max: darkness.max,
            default: darkness.default,
        },
    );
    if darkness.min < 0 || darkness.max > 100 {
        issues.push("ranges.darkness min and max must be within 0..=100".to_string());
    }
    if darkness.native_min > darkness.native_max {
        issues.push("ranges.darkness native_min must not exceed native_max".to_string());
    }
    validate_range(
        &mut issues,
        "ranges.speed_ips_x10",
        profile.ranges.speed_ips_x10,
    );
    let speed = profile.ranges.speed_ips_x10;
    if speed.min < 0 || speed.max > i32::from(u16::MAX) {
        issues.push("ranges.speed_ips_x10 min and max must be within 0..=65535".to_string());
    }
    if let Some(range) = profile.ranges.tear_offset_um {
        validate_range(&mut issues, "ranges.tear_offset_um", range);
    }
    if let Some(range) = profile.ranges.media_offset_um {
        validate_range(&mut issues, "ranges.media_offset_um", range);
    }
    if profile.transport.chunk_bytes == Some(0) {
        issues.push("transport.chunk_bytes must be positive".to_string());
    }
    issues
}

fn validate_range(issues: &mut Vec<String>, name: &str, range: IntRange) {
    if range.min > range.max {
        issues.push(format!("{name}.min must not exceed {name}.max"));
    }
    if !range.contains(range.default) {
        issues.push(format!("{name}.default must be within min..=max"));
    }
}

fn validate_leads(table: &crate::embedded::LeadsFile) -> Vec<String> {
    let mut issues = Vec::new();
    if table.schema_version != 1 {
        issues.push("identification-leads schema_version must be 1".into());
    }
    if table.leads.is_empty() {
        issues.push("identification leads must not be empty".into());
    }
    let mut ids = BTreeSet::new();
    let mut service_uuids = BTreeSet::new();
    for lead in &table.leads {
        if !is_kebab_case(&lead.id) || !ids.insert(&lead.id) {
            issues.push(format!("invalid or duplicate lead id '{}'", lead.id));
        }
        if lead.vendor.trim().is_empty() {
            issues.push(format!("vendor for '{}' must not be empty", lead.id));
        }
        if lead.models.is_empty() || lead.models.iter().any(|model| model.trim().is_empty()) {
            issues.push(format!("models for '{}' must not be empty", lead.id));
        }
        if !lead.profile_hint.is_empty() && !is_kebab_case(&lead.profile_hint) {
            issues.push(format!("invalid profile_hint for '{}'", lead.id));
        }
        for rule in &lead.usb {
            if rule.vid == 0 || rule.pid == 0 {
                issues.push(format!("USB ids for '{}' must be nonzero", lead.id));
            }
            for pattern in [&rule.product, &rule.manufacturer].into_iter().flatten() {
                if Regex::new(pattern).is_err() {
                    issues.push(format!(
                        "USB pattern for '{}' is invalid: {pattern}",
                        lead.id
                    ));
                }
            }
        }
        for rule in &lead.ieee1284 {
            if rule.mfg.trim().is_empty() {
                issues.push(format!("ieee1284 mfg for '{}' must not be empty", lead.id));
            }
            if Regex::new(&rule.mdl).is_err() {
                issues.push(format!(
                    "ieee1284 mdl regex for '{}' is invalid: {}",
                    lead.id, rule.mdl
                ));
            }
        }
        for pattern in &lead.bt_names {
            if Regex::new(pattern).is_err() {
                issues.push(format!(
                    "bt_name regex for '{}' is invalid: {pattern}",
                    lead.id
                ));
            }
        }
        for service in &lead.ble_services {
            if service.is_nil() || !service_uuids.insert(service.to_string()) {
                issues.push(format!(
                    "BLE service for '{}' is nil or duplicated",
                    lead.id
                ));
            }
        }
        if lead.sources.is_empty() || lead.sources.iter().any(|source| source.trim().is_empty()) {
            issues.push(format!("sources for '{}' must not be empty", lead.id));
        }
        if lead.disclaimer.trim().is_empty() {
            issues.push(format!("disclaimer for '{}' must not be empty", lead.id));
        }
    }
    issues
}

fn is_kebab_case(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
}

fn validate_model_picker(table: &ModelPickerFile) -> Vec<String> {
    let mut issues = Vec::new();
    if table.schema_version != 1 {
        issues.push("model picker schema_version must be 1".into());
    }
    if table.families.is_empty() {
        issues.push("model picker families must not be empty".into());
    }
    let mut ids = BTreeSet::new();
    for row in &table.families {
        if !is_kebab_case(&row.id) || !ids.insert(&row.id) {
            issues.push(format!("invalid or duplicate model picker id `{}`", row.id));
        }
        if !is_kebab_case(&row.profile_id) {
            issues.push(format!("invalid profile_id for `{}`", row.id));
        }
        if row.usb_vid == 0 || row.usb_pid == 0 {
            issues.push(format!("USB ids for `{}` must be nonzero", row.id));
        }
        for (name, values) in [("models", &row.models), ("brand_hints", &row.brand_hints)] {
            let mut seen = BTreeSet::new();
            if values.is_empty()
                || values.iter().any(|value| {
                    value.trim().is_empty()
                        || value.trim() != value
                        || !seen.insert(value.to_lowercase())
                })
            {
                issues.push(format!(
                    "{name} for `{}` must be nonempty and unique",
                    row.id
                ));
            }
        }
        if row.claimed_specs.trim().is_empty() || row.source.trim().is_empty() {
            issues.push(format!(
                "specifications and source for `{}` must not be empty",
                row.id
            ));
        }
        if row.verification != "claimed" {
            issues.push(format!("verification for `{}` must be claimed", row.id));
        }
    }
    issues
}
