use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use include_dir::{Dir, include_dir};
use reyin_model::device::DeviceProfile;
use reyin_model::document::Language;
use reyin_model::media::MediaProfile;

use crate::embedded::{IdentificationLead, ModelPickerFile, parse_leads, parse_model_picker};
use crate::validate::{ProfileIssue, validate_auxiliary_at, validate_device_at, validate_media_at};

const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_FILES: usize = 1024;
const MAX_DIRECTORIES: usize = 1024;
const MAX_ENTRIES: usize = 8192;
const MAX_PROFILES: usize = 4096;
const MAX_ISSUES: usize = 256;
const MAX_DEPTH: usize = 32;

static EMBEDDED_PROFILES: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/profiles");
static BUILTIN: OnceLock<Catalog> = OnceLock::new();

/// Device and media profiles, ordered by id.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub(crate) devices: Vec<DeviceProfile>,
    pub(crate) media: Vec<MediaProfile>,
}

impl Catalog {
    /// Return the lazily parsed built-in catalog.
    ///
    /// The catalog is allocated on first access and reused for the process lifetime.
    pub fn builtin() -> &'static Catalog {
        BUILTIN.get_or_init(load_builtin)
    }

    /// Load built-ins plus overrides from `dir`.
    ///
    /// Files are processed in lexicographic path order and later profiles replace earlier
    /// profiles with the same id. Invalid or unreadable files are skipped and reported in
    /// deterministic order. Device TOML files and media JSON arrays may be nested.
    pub fn with_overrides(dir: &Path) -> (Catalog, Vec<ProfileIssue>) {
        let mut catalog = Self::builtin().clone();
        let (loaded, issues) = load_directory(dir);
        catalog.merge(loaded);
        (catalog, issues)
    }

    /// Find a device profile by id.
    pub fn device(&self, id: &str) -> Option<&DeviceProfile> {
        self.devices
            .binary_search_by(|profile| profile.id.as_str().cmp(id))
            .ok()
            .map(|index| &self.devices[index])
    }

    /// Iterate over device profiles in ascending id order.
    pub fn devices(&self) -> impl Iterator<Item = &DeviceProfile> {
        self.devices.iter()
    }

    /// Iterate over media profiles in ascending id order.
    pub fn media(&self) -> impl Iterator<Item = &MediaProfile> {
        self.media.iter()
    }

    /// Return the designated generic fallback for `language`, if one is specified.
    ///
    /// ESC/POS uses the 58 mm fallback; use [`Catalog::device`] to select the 80 mm
    /// profile explicitly.
    pub fn generic(&self, language: Language) -> Option<&DeviceProfile> {
        let id = match language {
            Language::Zpl => "generic-zpl-203",
            Language::Epl => "generic-epl-203",
            Language::Tspl => "generic-tspl-203",
            Language::Cpcl => "generic-cpcl-203",
            Language::EscPos => "generic-escpos-58mm",
            Language::BrotherRaster
            | Language::DymoLw
            | Language::Niimbot
            | Language::CatPrinter
            | Language::Other(_) => return None,
        };
        self.device(id)
    }

    pub(crate) fn from_parts(
        mut devices: Vec<DeviceProfile>,
        mut media: Vec<MediaProfile>,
    ) -> Self {
        devices.sort_by(|left, right| left.id.cmp(&right.id));
        media.sort_by(|left, right| left.id.0.cmp(&right.id.0));
        Self { devices, media }
    }

    fn merge(&mut self, loaded: Loaded) {
        for profile in loaded.devices {
            upsert_device(&mut self.devices, profile);
        }
        for profile in loaded.media {
            upsert_media(&mut self.media, profile);
        }
    }
}

/// Validate every supported profile file below `dir` without changing a catalog.
///
/// Device, media and auxiliary structures are checked, including duplicate ids.
/// Driver-specific options require [`crate::validate`] with a driver instance.
pub fn validate_directory(dir: &Path) -> Vec<ProfileIssue> {
    let (loaded, mut issues) = load_directory(dir);
    issues.extend(duplicate_issues(&loaded, dir));
    sort_issues(&mut issues);
    issues
}

#[derive(Default)]
struct Loaded {
    devices: Vec<DeviceProfile>,
    media: Vec<MediaProfile>,
    picker_tables: Vec<(PathBuf, ModelPickerFile)>,
    leads: Vec<IdentificationLead>,
}

fn load_builtin() -> Catalog {
    let mut loaded = Loaded::default();
    let mut issues = Vec::new();
    load_embedded(&EMBEDDED_PROFILES, &mut loaded, &mut issues);
    issues.extend(duplicate_issues(&loaded, Path::new("profiles")));
    assert!(issues.is_empty(), "invalid embedded profiles: {issues:?}");
    Catalog::from_parts(loaded.devices, loaded.media)
}

fn load_embedded(dir: &Dir<'_>, loaded: &mut Loaded, issues: &mut Vec<ProfileIssue>) {
    for file in dir.files() {
        match std::str::from_utf8(file.contents()) {
            Ok(text) => parse_file(file.path(), text, loaded, issues),
            Err(error) => issues.push(ProfileIssue::new(
                file.path(),
                format!("embedded profile is not UTF-8: {error}"),
            )),
        }
    }
    for child in dir.dirs() {
        load_embedded(child, loaded, issues);
    }
}

fn load_directory(dir: &Path) -> (Loaded, Vec<ProfileIssue>) {
    let mut files = Vec::new();
    let mut issues = Vec::new();
    collect_files(dir, &mut files, &mut issues);
    files.sort();

    let mut loaded = Loaded::default();
    let mut remaining = MAX_TOTAL_BYTES;
    for path in files {
        match read_profile_file(&path, remaining) {
            Ok((text, bytes_read)) => {
                remaining = remaining.saturating_sub(bytes_read);
                parse_file(&path, &text, &mut loaded, &mut issues);
            }
            Err((issue, bytes_read)) => {
                remaining = remaining.saturating_sub(bytes_read);
                issues.push(issue);
            }
        }
        if remaining == 0 {
            issues.push(ProfileIssue::new(
                dir,
                format!("profile directory exceeds the {MAX_TOTAL_BYTES}-byte budget"),
            ));
            break;
        }
    }
    sort_issues(&mut issues);
    (loaded, issues)
}

fn read_profile_file(path: &Path, budget: u64) -> Result<(String, u64), (ProfileIssue, u64)> {
    let limit = budget.min(MAX_FILE_BYTES);
    let file = File::open(path).map_err(|error| {
        (
            ProfileIssue::new(path, format!("could not open profile file: {error}")),
            0,
        )
    })?;
    let mut bytes = Vec::new();
    if let Err(error) = file.take(limit.saturating_add(1)).read_to_end(&mut bytes) {
        let bytes_read = bytes.len() as u64;
        return Err((
            ProfileIssue::new(path, format!("could not read profile file: {error}")),
            bytes_read,
        ));
    }
    let bytes_read = bytes.len() as u64;
    if bytes_read > limit {
        return Err((
            ProfileIssue::new(
                path,
                format!("profile file exceeds the {limit}-byte budget"),
            ),
            bytes_read,
        ));
    }
    let text = String::from_utf8(bytes).map_err(|error| {
        (
            ProfileIssue::new(path, format!("could not read UTF-8 profile file: {error}")),
            bytes_read,
        )
    })?;
    Ok((text, bytes_read))
}

fn sort_issues(issues: &mut Vec<ProfileIssue>) {
    issues.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.message.cmp(&right.message))
    });
    issues.truncate(MAX_ISSUES);
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>, issues: &mut Vec<ProfileIssue>) {
    let mut pending = vec![(dir.to_path_buf(), 0)];
    let mut directories = 0;
    let mut entry_count = 0;
    while let Some((current, depth)) = pending.pop() {
        directories += 1;
        if directories > MAX_DIRECTORIES {
            issues.push(ProfileIssue::new(dir, "profile directory limit exceeded"));
            return;
        }
        if issues.len() >= MAX_ISSUES {
            return;
        }
        if depth > MAX_DEPTH {
            issues.push(ProfileIssue::new(
                &current,
                format!("profile directory exceeds depth {MAX_DEPTH}"),
            ));
            continue;
        }
        let entries = match fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) => {
                issues.push(ProfileIssue::new(
                    &current,
                    format!("could not read profile directory: {error}"),
                ));
                continue;
            }
        };
        for entry in entries {
            entry_count += 1;
            if entry_count > MAX_ENTRIES {
                issues.push(ProfileIssue::new(
                    dir,
                    "profile directory entry limit exceeded",
                ));
                return;
            }
            if files.len() >= MAX_FILES || issues.len() >= MAX_ISSUES {
                issues.push(ProfileIssue::new(
                    &current,
                    "profile directory exceeds the file or issue limit",
                ));
                return;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    issues.push(ProfileIssue::new(
                        &current,
                        format!("could not enumerate profile directory: {error}"),
                    ));
                    continue;
                }
            };
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push((path, depth + 1)),
                Ok(kind) if kind.is_file() && is_profile_file(&path) => files.push(path),
                Ok(_) => {}
                Err(error) => issues.push(ProfileIssue::new(
                    &path,
                    format!("could not inspect profile path: {error}"),
                )),
            }
        }
    }
}

fn is_profile_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("toml" | "json")
    )
}

fn parse_file(path: &Path, text: &str, loaded: &mut Loaded, issues: &mut Vec<ProfileIssue>) {
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("toml") if is_auxiliary_toml(path) => {
            let table_issues = validate_auxiliary_at(path, text);
            let name = path.file_name().and_then(|name| name.to_str());
            if table_issues.is_empty() {
                if name == Some("model-picker.toml")
                    && let Ok(table) = parse_model_picker(text)
                {
                    loaded.picker_tables.push((path.to_path_buf(), table));
                }
                if name == Some("identification-leads.toml")
                    && let Ok(table) = parse_leads(text)
                {
                    loaded.leads.extend(table.leads);
                }
            }
            issues.extend(table_issues);
        }
        Some("toml") => match toml::from_str::<DeviceProfile>(text) {
            Ok(profile) => {
                let profile_issues = validate_device_at(&profile, path);
                if !profile_issues.is_empty() {
                    issues.extend(profile_issues);
                } else if loaded.devices.len() + loaded.media.len() >= MAX_PROFILES {
                    issues.push(ProfileIssue::new(
                        path,
                        format!("profile catalog exceeds {MAX_PROFILES} entries"),
                    ));
                } else {
                    loaded.devices.push(profile);
                }
            }
            Err(error) => issues.push(ProfileIssue::new(path, format!("invalid TOML: {error}"))),
        },
        Some("json") => match serde_json::from_str::<Vec<MediaProfile>>(text) {
            Ok(profiles) => {
                let profile_issues = profiles
                    .iter()
                    .flat_map(|profile| validate_media_at(profile, path))
                    .take(MAX_ISSUES)
                    .collect::<Vec<_>>();
                if !profile_issues.is_empty() {
                    issues.extend(profile_issues);
                } else if loaded.devices.len() + loaded.media.len() + profiles.len() > MAX_PROFILES
                {
                    issues.push(ProfileIssue::new(
                        path,
                        format!("profile catalog exceeds {MAX_PROFILES} entries"),
                    ));
                } else {
                    loaded.media.extend(profiles);
                }
            }
            Err(error) => issues.push(ProfileIssue::new(path, format!("invalid JSON: {error}"))),
        },
        _ => {}
    }
}

fn duplicate_issues(loaded: &Loaded, path: &Path) -> Vec<ProfileIssue> {
    let mut issues = Vec::new();
    let mut device_ids = BTreeSet::new();
    for profile in &loaded.devices {
        if !device_ids.insert(&profile.id) {
            issues.push(ProfileIssue::new(
                path,
                format!("duplicate device profile id `{}`", profile.id),
            ));
        }
    }
    for (table_path, table) in &loaded.picker_tables {
        for row in &table.families {
            if !device_ids.contains(&row.profile_id) {
                issues.push(ProfileIssue::new(
                    table_path,
                    format!(
                        "model picker `{}` references missing profile `{}`",
                        row.id, row.profile_id
                    ),
                ));
            }
        }
    }
    for lead in &loaded.leads {
        if !lead.profile_hint.is_empty() && !device_ids.contains(&lead.profile_hint) {
            issues.push(ProfileIssue::new(
                path,
                format!(
                    "identification lead `{}` references missing profile `{}`",
                    lead.id, lead.profile_hint
                ),
            ));
        }
    }
    let mut media_ids = BTreeSet::new();
    for profile in &loaded.media {
        if !media_ids.insert(&profile.id) {
            issues.push(ProfileIssue::new(
                path,
                format!("duplicate media profile id `{}`", profile.id),
            ));
        }
    }
    issues
}

fn is_auxiliary_toml(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some(
            "ble-services.toml"
                | "brother-media.toml"
                | "model-picker.toml"
                | "identification-leads.toml"
        )
    )
}

fn upsert_device(profiles: &mut Vec<DeviceProfile>, profile: DeviceProfile) {
    match profiles.binary_search_by(|current| current.id.cmp(&profile.id)) {
        Ok(index) => profiles[index] = profile,
        Err(index) => profiles.insert(index, profile),
    }
}

fn upsert_media(profiles: &mut Vec<MediaProfile>, profile: MediaProfile) {
    match profiles.binary_search_by(|current| current.id.0.cmp(&profile.id.0)) {
        Ok(index) => profiles[index] = profile,
        Err(index) => profiles.insert(index, profile),
    }
}
