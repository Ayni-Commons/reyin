//! What the editor saves: label files, and the user's library of label presets and
//! printer presets. Platform-independent text formats (JSON); the UI decides where
//! the text lives (a file, the app data folder, browser storage).
//!
//! A saved preset is the user's own template: the whole label document plus sample
//! values for its variables, so it previews as soon as it is chosen. Built-in
//! presets never live here ([`crate::library::builtin_presets`]), so no save or
//! rename path can overwrite one.

use reyin_model::label::LabelDocument;
use reyin_model::units::Um;
use serde::{Deserialize, Serialize};

use crate::DataRecord;
use crate::library::{Preset, PresetSource};

/// File name ending for a saved label.
pub const LABEL_EXTENSION: &str = "reyin.json";

/// Largest label or library file accepted (bytes); a label is a few kilobytes.
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;

/// Most presets of each kind kept in the user library.
pub const MAX_LIBRARY_ITEMS: usize = 500;

/// Newest user-library format this build reads and writes.
///
/// The library has its own version, apart from
/// [`reyin_model::label::LABEL_SCHEMA_VERSION`]: a new label format does not change
/// what a library file may hold until this number is raised on purpose. It was
/// raised to 4 with styled text runs, so a template can hold them. The
/// wrapper version follows the newest label stored in it; a file above this number
/// is refused.
pub const LIBRARY_SCHEMA_VERSION: u16 = 4;

/// Longest preset (template) name kept, in characters: it is shown on a card and
/// in the browse list, so it must stay one line and one card wide.
pub const MAX_PRESET_NAME_CHARS: usize = 80;

/// The largest `nextId` a library file may carry. A hand-edited or corrupted
/// counter above this is ignored (the next id continues from the highest saved
/// one), so a `nextId` near `u64::MAX` cannot make every later save fail.
pub const MAX_SANE_NEXT_ID: u64 = 1_000_000_000;

/// Why saved data could not be read.
#[derive(Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The text is larger than [`MAX_FILE_BYTES`].
    #[error("file is {0} bytes, at most {MAX_FILE_BYTES} are read")]
    TooLarge(usize),
    /// The text is not a valid label or library.
    #[error("not a valid Reyin file: {0}")]
    Invalid(String),
    /// The library is full.
    #[error("the library already holds {MAX_LIBRARY_ITEMS} items")]
    Full,
    /// Another preset already has that name (renaming never merges two templates).
    #[error("a template called \"{0}\" already exists")]
    NameTaken(String),
    /// The label file would be larger than [`MAX_FILE_BYTES`], so it could not be opened
    /// again: it is not written.
    #[error("This label is too large to save. Remove an image or some values.")]
    TooLargeToSave(usize),
}

/// Discard embedded images with no reference in this snapshot. Apply this to a
/// copy so an editor undo can still restore the corresponding element.
pub fn prune_embedded_images(doc: &mut LabelDocument) {
    use reyin_model::label::Element;

    if doc.meta.images.is_empty() {
        return;
    }
    fn references<'a>(elements: &'a [Element], used: &mut std::collections::BTreeSet<&'a str>) {
        for element in elements {
            match element {
                Element::Image(image) => {
                    used.insert(&image.source);
                }
                Element::Qr(qr) => {
                    if let Some(logo) = &qr.logo {
                        used.insert(logo);
                    }
                }
                Element::Group(group) => references(&group.children, used),
                _ => {}
            }
        }
    }
    let mut used = std::collections::BTreeSet::new();
    references(&doc.elements, &mut used);
    if doc
        .meta
        .images
        .keys()
        .any(|key| !used.contains(key.as_str()))
    {
        std::sync::Arc::make_mut(&mut doc.meta.images).retain(|key, _| used.contains(key.as_str()));
    }
}

/// The label as pretty JSON, for a label file.
pub fn label_to_json(doc: &LabelDocument) -> String {
    let mut doc = doc.clone();
    prune_embedded_images(&mut doc);
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string())
}

/// Read a label file, checking its size and structure.
pub fn label_from_json(text: &str) -> Result<LabelDocument, StoreError> {
    if text.len() > MAX_FILE_BYTES {
        return Err(StoreError::TooLarge(text.len()));
    }
    let doc = LabelDocument::from_json_slice(text.as_bytes())
        .map_err(|e| StoreError::Invalid(e.to_string()))?;
    let problems = doc.validate();
    if !problems.is_empty() {
        return Err(StoreError::Invalid(problems.join("; ")));
    }
    Ok(doc)
}

/// The key of a label file that holds the values typed in the editor (revision 5).
pub const EDITOR_VALUES_KEY: &str = "editorValues";

/// Longest text value kept in a label file, in bytes.
pub const MAX_KEPT_VALUE_BYTES: usize = 16 * 1024;

/// Most bytes of values kept in one label file; the values past it are not kept.
pub const MAX_KEPT_VALUES_BYTES: usize = 1024 * 1024;

/// Why a typed value is not kept in the label file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NotKeptReason {
    /// A secret is never written anywhere.
    Secret,
    /// A counter's position is the document's own `start`; a value would print a number twice.
    Counter,
    /// A QR payload is filled by its template or batch, and may hold a password.
    Qr,
    /// The picture itself is not in the file, so its reference would point at nothing.
    Image,
    /// The value does not fit its variable (wrong type, too long, not an option, not a date).
    Invalid,
    /// The value is past [`MAX_KEPT_VALUE_BYTES`] or [`MAX_KEPT_VALUES_BYTES`].
    TooLarge,
}

/// A typed value that is not kept in the label file, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotKept {
    /// The variable's key.
    pub key: String,
    /// Why it is not kept.
    pub reason: NotKeptReason,
}

/// The one rule for which typed values a label file may hold, used when writing and
/// when opening. A value is kept only under a key `doc` declares, for a kind a person
/// types (text, several lines, number, choice, true or false, date), and only when it
/// fits that declaration as the engine reads it. Secret, counter, QR code and image
/// values never are. Values are taken in declaration order until the size limits.
/// Values under undeclared keys are dropped without a word: they belong to a variable
/// that was renamed or deleted.
pub fn storable_values(doc: &LabelDocument, values: &DataRecord) -> (DataRecord, Vec<NotKept>) {
    use reyin_model::label::VariableKind as K;
    use serde_json::Value;
    let mut kept = DataRecord::new();
    let mut not_kept = Vec::new();
    let mut total = 0usize;
    for decl in &doc.variables {
        let Some(value) = values.get(&decl.key).filter(|v| !v.is_null()) else {
            continue;
        };
        let text_fits =
            |s: &str, max: &Option<u32>| max.is_none_or(|max| s.chars().count() <= max as usize);
        let fits = match (&decl.kind, value) {
            (K::Secret { .. }, _) => Err(NotKeptReason::Secret),
            (K::Counter { .. }, _) => Err(NotKeptReason::Counter),
            (K::Qr, _) => Err(NotKeptReason::Qr),
            (K::Image, _) => Err(NotKeptReason::Image),
            (K::Text { max_len } | K::Multiline { max_len }, Value::String(s)) => {
                Ok(text_fits(s, max_len))
            }
            (K::Number { .. }, Value::Number(n)) => Ok(n.as_f64().is_some_and(f64::is_finite)),
            (K::Choice { options }, Value::String(s)) => Ok(options.contains(s)),
            (K::Boolean, Value::Bool(_)) => Ok(true),
            (K::Date { .. }, Value::String(s)) => Ok(reyin_templates::is_date_value(s)),
            _ => Ok(false),
        };
        let size = match value {
            Value::String(s) => s.len(),
            _ => 32,
        };
        let reason = match fits {
            Err(reason) => Some(reason),
            Ok(false) => Some(NotKeptReason::Invalid),
            Ok(true) if size > MAX_KEPT_VALUE_BYTES || total + size > MAX_KEPT_VALUES_BYTES => {
                Some(NotKeptReason::TooLarge)
            }
            Ok(true) => None,
        };
        match reason {
            Some(reason) => not_kept.push(NotKept {
                key: decl.key.clone(),
                reason,
            }),
            None => {
                total += size;
                kept.insert(decl.key.clone(), value.clone());
            }
        }
    }
    (kept, not_kept)
}

/// The text of a label file: the document, and after it the values [`storable_values`]
/// keeps. With no value kept it is exactly [`label_to_json`], so a label without values is
/// written as before; with values the file says revision 5. The document's own number
/// is never raised in memory. Refused when the text would be too large to open again.
pub fn label_file_json(doc: &LabelDocument, values: &DataRecord) -> Result<String, StoreError> {
    let (kept, _) = storable_values(doc, values);
    let text = if kept.is_empty() {
        label_to_json(doc)
    } else {
        // Flattened, so the document keeps its own field order and the values come last
        // (a `Value` would sort every key).
        #[derive(Serialize)]
        struct LabelFile<'a> {
            #[serde(flatten)]
            document: &'a LabelDocument,
            #[serde(rename = "editorValues")]
            values: &'a DataRecord,
        }
        let mut document = doc.clone();
        prune_embedded_images(&mut document);
        document.schema_version = reyin_model::label::EDITOR_VALUES_SCHEMA_VERSION;
        let file = LabelFile {
            document: &document,
            values: &kept,
        };
        serde_json::to_string_pretty(&file).map_err(|e| StoreError::Invalid(e.to_string()))?
    };
    if text.len() > MAX_FILE_BYTES {
        return Err(StoreError::TooLargeToSave(text.len()));
    }
    Ok(text)
}

/// Read a label file and the values saved with it. The whole file is checked for depth
/// before the values are taken out, so a deep value refuses the file as any deep file is;
/// a value of the wrong shape, an undeclared key or one [`storable_values`] does not keep
/// is dropped and the file opens. A revision 5 file opens at the lowest number its
/// document needs, so clearing the values and saving again writes the original number.
pub fn open_label_file(text: &str) -> Result<(LabelDocument, DataRecord), StoreError> {
    if text.len() > MAX_FILE_BYTES {
        return Err(StoreError::TooLarge(text.len()));
    }
    let invalid = |e: &dyn std::fmt::Display| StoreError::Invalid(e.to_string());
    let mut file: serde_json::Value = serde_json::from_str(text).map_err(|e| invalid(&e))?;
    if reyin_model::label::json_too_deep(&file) {
        return Err(invalid(&reyin_model::label::LabelParseError::TooDeep));
    }
    let saved = file
        .as_object_mut()
        .and_then(|root| root.remove(EDITOR_VALUES_KEY));
    let mut doc = LabelDocument::from_json_value(file).map_err(|e| invalid(&e))?;
    lower_file_revision(&mut doc);
    let problems = doc.validate();
    if !problems.is_empty() {
        return Err(StoreError::Invalid(problems.join("; ")));
    }
    let values = match saved {
        Some(serde_json::Value::Object(saved)) => storable_values(&doc, &saved).0,
        _ => DataRecord::new(),
    };
    Ok((doc, values))
}

/// Revision 5 exists only in a label file's text, for its values: a document that says 5
/// is set to the lowest number it needs, so an opened label saved without values writes its
/// original number, and the user library (revision 4) never rises past what it reads.
fn lower_file_revision(doc: &mut LabelDocument) {
    if doc.schema_version == reyin_model::label::EDITOR_VALUES_SCHEMA_VERSION {
        doc.schema_version = doc.required_schema_version();
    }
}

/// A file name for `name`: letters, digits, `-` and `_` kept, the rest `-`.
pub fn file_name_for(name: &str) -> String {
    let mut out: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    let out = out.trim_matches('-');
    let out = if out.is_empty() { "label" } else { out };
    let out: String = out.chars().take(80).collect();
    // Windows reserves these device names whatever the extension.
    let reserved = ["con", "prn", "aux", "nul"]
        .iter()
        .any(|r| out.eq_ignore_ascii_case(r))
        || (out.len() == 4
            && (out[..3].eq_ignore_ascii_case("com") || out[..3].eq_ignore_ascii_case("lpt"))
            && out.as_bytes()[3].is_ascii_digit());
    if reserved {
        return format!("label-{out}.{LABEL_EXTENSION}");
    }
    format!("{out}.{LABEL_EXTENSION}")
}

/// A saved printer setup: which printer, which paper, which extra feed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrinterPreset {
    /// Display name the user chose.
    pub name: String,
    /// The printer selection as the Print tab stores it.
    pub printer: String,
    /// The printer's display name when it was saved.
    pub printer_name: String,
    /// Paper width.
    pub width: Um,
    /// Paper length (`None` for continuous stock).
    pub length: Option<Um>,
    /// Extra feed after each label.
    #[serde(default)]
    pub extra_feed: Um,
}

/// The user's saved presets.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserLibrary {
    /// Format version.
    #[serde(default = "schema_version")]
    pub schema_version: u16,
    /// Saved label presets (their `source` is [`PresetSource::User`]).
    #[serde(default)]
    pub presets: Vec<Preset>,
    /// Saved printer presets.
    #[serde(default)]
    pub printer_presets: Vec<PrinterPreset>,
    /// Next number for a `user:<n>` preset id.
    #[serde(default)]
    pub next_id: u64,
}

fn schema_version() -> u16 {
    1
}

impl UserLibrary {
    /// An empty library.
    pub fn new() -> Self {
        Self {
            schema_version: 1,
            ..Self::default()
        }
    }

    /// Read a saved library. An empty text is an empty library.
    pub fn from_json(text: &str) -> Result<Self, StoreError> {
        if text.trim().is_empty() {
            return Ok(Self::new());
        }
        if text.len() > MAX_FILE_BYTES {
            return Err(StoreError::TooLarge(text.len()));
        }
        // Parse entry by entry, so one damaged preset is dropped instead of
        // losing the whole library.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            #[serde(default = "schema_version")]
            schema_version: u16,
            #[serde(default)]
            presets: Vec<serde_json::Value>,
            #[serde(default)]
            printer_presets: Vec<serde_json::Value>,
            #[serde(default)]
            next_id: u64,
        }
        let raw: Raw =
            serde_json::from_str(text).map_err(|e| StoreError::Invalid(e.to_string()))?;
        if raw.schema_version > LIBRARY_SCHEMA_VERSION {
            return Err(StoreError::Invalid(format!(
                "saved by a newer Reyin (format {}); update the app to open it",
                raw.schema_version
            )));
        }
        let mut lib = Self::new();
        lib.schema_version = raw.schema_version.max(1);
        let mut seen = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for value in raw.presets.into_iter().take(MAX_LIBRARY_ITEMS) {
            let Ok(mut preset) = serde_json::from_value::<Preset>(value) else {
                continue;
            };
            // Only a canonical `user:<n>` id is a preset this library owns: a
            // hand-edited `builtin:`, `blank:` or malformed id is dropped, so no
            // file can pass itself off as one of the built-in templates.
            let Some(n) = user_id_number(&preset.id) else {
                continue;
            };
            lower_file_revision(&mut preset.document);
            // A label this build cannot read (damaged, or in a newer format) is dropped.
            if !preset.document.validate().is_empty() {
                continue;
            }
            if !seen.insert(n) {
                continue;
            }
            // A library file is text on disk: a name typed or edited outside the
            // app still has to pass the shared display rule before it is shown.
            preset.name = clean_preset_name(&preset.name);
            // Two entries whose names became the same after cleaning would be
            // ambiguous (save and rename replace by name): keep the first.
            if !names.insert(preset.name.clone()) {
                continue;
            }
            preset.description = clean_description(&preset.description);
            preset.source = PresetSource::User;
            preset.sample = sample_for(&preset.document, preset.sample);
            lib.schema_version = lib.schema_version.max(preset.document.schema_version);
            lib.next_id = lib.next_id.max(n);
            lib.presets.push(preset);
        }
        // A counter above the sane range is a hand-edited or corrupted value:
        // ignore it rather than let it make every later save fail.
        if raw.next_id <= MAX_SANE_NEXT_ID {
            lib.next_id = lib.next_id.max(raw.next_id);
        }
        lib.printer_presets = raw
            .printer_presets
            .into_iter()
            .filter_map(|v| serde_json::from_value::<PrinterPreset>(v).ok())
            .map(|mut preset| {
                preset.name = clean_preset_name(&preset.name);
                preset
            })
            .take(MAX_LIBRARY_ITEMS)
            .collect();
        Ok(lib)
    }

    /// The library as JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// Save `document` (with `sample` variable values) as a preset named `name`;
    /// returns its id. A preset with the same name is replaced.
    pub fn save_preset(
        &mut self,
        name: &str,
        description: &str,
        mut document: LabelDocument,
        sample: DataRecord,
    ) -> Result<String, StoreError> {
        let name = clean_preset_name(name);
        let description = clean_description(description);
        // Only values of declared, non-secret variables go into the library
        // file. A value left under a key that was renamed away, deleted, or
        // turned into a secret is stale: it is dropped, so a secret can never
        // reach the file through a variable edit.
        prune_embedded_images(&mut document);
        lower_file_revision(&mut document);
        let sample = sample_for(&document, sample);
        let problems = document.validate();
        if !problems.is_empty() {
            return Err(StoreError::Invalid(problems.join("; ")));
        }
        let format = document.schema_version;
        if let Some(existing) = self.presets.iter_mut().find(|p| p.name == name) {
            existing.description = description;
            existing.document = document;
            existing.sample = sample;
            self.schema_version = self.schema_version.max(format);
            return Ok(existing.id.clone());
        }
        if self.presets.len() >= MAX_LIBRARY_ITEMS {
            return Err(StoreError::Full);
        }
        self.next_id = self.next_id.checked_add(1).ok_or(StoreError::Full)?;
        let id = format!("user:{}", self.next_id);
        self.presets.push(Preset {
            id: id.clone(),
            name,
            description: description.to_string(),
            source: PresetSource::User,
            document,
            sample,
        });
        self.schema_version = self.schema_version.max(format);
        Ok(id)
    }

    /// Remove the preset with `id`; returns whether one was removed.
    pub fn remove_preset(&mut self, id: &str) -> bool {
        let before = self.presets.len();
        self.presets.retain(|p| p.id != id);
        before != self.presets.len()
    }

    /// Rename the preset with `id` to `name`, with the same rule as
    /// [`UserLibrary::save_preset`] (the shared display rule, one line, at most
    /// [`MAX_PRESET_NAME_CHARS`] characters); returns the name stored.
    ///
    /// Renaming never merges two templates: a name another preset already has is
    /// refused with [`StoreError::NameTaken`], because quietly replacing the other
    /// template would lose it.
    pub fn rename_preset(&mut self, id: &str, name: &str) -> Result<String, StoreError> {
        let name = clean_preset_name(name);
        let Some(at) = self.presets.iter().position(|p| p.id == id) else {
            return Err(StoreError::Invalid("no template with that id".into()));
        };
        if self.presets.iter().any(|p| p.id != id && p.name == name) {
            return Err(StoreError::NameTaken(name));
        }
        self.presets[at].name = name.clone();
        Ok(name)
    }

    /// The preset with `id`, if this library holds it.
    pub fn preset(&self, id: &str) -> Option<&Preset> {
        self.presets.iter().find(|p| p.id == id)
    }

    /// Save a printer preset; one with the same name is replaced.
    pub fn save_printer_preset(&mut self, mut preset: PrinterPreset) -> Result<(), StoreError> {
        preset.name = clean_preset_name(&preset.name);
        if let Some(existing) = self
            .printer_presets
            .iter_mut()
            .find(|p| p.name == preset.name)
        {
            *existing = preset;
            return Ok(());
        }
        if self.printer_presets.len() >= MAX_LIBRARY_ITEMS {
            return Err(StoreError::Full);
        }
        self.printer_presets.push(preset);
        Ok(())
    }

    /// Remove the printer preset called `name`; returns whether one was removed.
    pub fn remove_printer_preset(&mut self, name: &str) -> bool {
        let before = self.printer_presets.len();
        self.printer_presets.retain(|p| p.name != name);
        before != self.printer_presets.len()
    }
}

/// `text` through the shared display rule (control, direction and invisible
/// characters removed; a line break becomes a space), trimmed and cut to
/// `max_chars` characters at a character boundary.
fn clean_display_text(text: &str, max_chars: usize) -> String {
    // One character over the limit, so `display_text` marks the cut with its
    // ellipsis and the hard cut below never splits a character.
    let shown = crate::screens::display_text(text, max_chars.saturating_add(1));
    shown.as_str().trim().chars().take(max_chars).collect()
}

/// A preset (template) name as stored: `name` through the shared display rule,
/// one line and at most [`MAX_PRESET_NAME_CHARS`] characters, or "Untitled" when
/// nothing visible is left. The UI shows the result before it saves, so the
/// person sees the name they will get.
#[must_use]
pub fn clean_preset_name(name: &str) -> String {
    let cleaned = clean_display_text(name, MAX_PRESET_NAME_CHARS);
    if cleaned.is_empty() {
        "Untitled".to_string()
    } else {
        cleaned
    }
}

/// Whether `name` has no visible character at all (only spaces, control
/// characters or invisible format characters). A template needs a name a person
/// can read and find again; the store's "Untitled" fallback exists for calls
/// that must always produce a name, not as something to save by accident.
#[must_use]
pub fn preset_name_is_blank(name: &str) -> bool {
    clean_display_text(name, MAX_PRESET_NAME_CHARS).is_empty()
}

/// A preset description as stored: the shared display rule, cut to 500
/// characters (empty stays empty; a description is optional).
fn clean_description(description: &str) -> String {
    clean_display_text(description, 500)
}

/// The number of a canonical `user:<n>` preset id (`n` in decimal, no sign, no
/// leading zero, at least 1), or `None` for any other id.
fn user_id_number(id: &str) -> Option<u64> {
    let digits = id.strip_prefix("user:")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = digits.parse().ok()?;
    (n > 0 && n.to_string() == digits).then_some(n)
}

/// The sample values that may be stored with `document`: only the keys of
/// declared variables that are not secret. A value left under a renamed or
/// deleted key, and any secret value, is dropped here.
fn sample_for(document: &LabelDocument, sample: DataRecord) -> DataRecord {
    let allowed: std::collections::HashSet<&str> = document
        .variables
        .iter()
        .filter(|v| !matches!(v.kind, reyin_model::label::VariableKind::Secret { .. }))
        .map(|v| v.key.as_str())
        .collect();
    sample
        .into_iter()
        .filter(|(key, _)| allowed.contains(key.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::blank_document;

    fn doc() -> LabelDocument {
        blank_document("t", 40, 30).expect("blank")
    }

    #[test]
    fn a_label_file_round_trips() {
        let mut d = doc();
        d.elements.push(
            serde_json::from_value(serde_json::json!({
                "type": "text", "id": "t", "text": "Hi",
                "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}
            }))
            .expect("text"),
        );
        let text = label_to_json(&d);
        assert_eq!(label_from_json(&text).expect("reads back"), d);
    }

    #[test]
    fn bad_label_files_are_refused_with_a_reason() {
        assert!(matches!(
            label_from_json("not json"),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(label_from_json("{}"), Err(StoreError::Invalid(_))));
        let huge = "x".repeat(MAX_FILE_BYTES + 1);
        assert!(matches!(
            label_from_json(&huge),
            Err(StoreError::TooLarge(_))
        ));
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name_for("My label!"), "My-label.reyin.json");
        assert_eq!(file_name_for("../../etc/passwd"), "etc-passwd.reyin.json");
        assert_eq!(file_name_for("   "), "label.reyin.json");
        assert!(file_name_for(&"a".repeat(500)).len() < 100);
        assert_eq!(file_name_for("CON"), "label-CON.reyin.json");
        assert_eq!(file_name_for("lpt1"), "label-lpt1.reyin.json");
    }

    #[test]
    fn presets_save_replace_remove_and_round_trip() {
        let mut lib = UserLibrary::new();
        let id = lib
            .save_preset("Shelf tag", "", doc(), DataRecord::new())
            .expect("saved");
        assert_eq!(id, "user:1");
        // Same name replaces, keeping the id.
        let again = lib
            .save_preset("Shelf tag", "v2", doc(), DataRecord::new())
            .expect("replaced");
        assert_eq!(again, id);
        assert_eq!(lib.presets.len(), 1);
        lib.save_printer_preset(PrinterPreset {
            name: "Garage printer".into(),
            printer: "b|ble:x".into(),
            printer_name: "Generic TSPL".into(),
            width: Um(100_000),
            length: Some(Um(150_000)),
            extra_feed: Um(3000),
        })
        .expect("printer preset");
        let back = UserLibrary::from_json(&lib.to_json()).expect("reads back");
        assert_eq!(back, lib);
        let mut back = back;
        assert!(back.remove_preset(&id));
        assert!(!back.remove_preset(&id));
        assert!(back.remove_printer_preset("Garage printer"));
        assert!(
            UserLibrary::from_json("")
                .expect("empty")
                .presets
                .is_empty()
        );
        assert!(UserLibrary::from_json("[").is_err());
    }

    #[test]
    fn names_are_cleaned() {
        let mut lib = UserLibrary::new();
        lib.save_preset("  two\nlines  ", "", doc(), DataRecord::new())
            .expect("saved");
        assert_eq!(lib.presets[0].name, "two lines");
        lib.save_preset("", "", doc(), DataRecord::new())
            .expect("saved");
        assert_eq!(lib.presets[1].name, "Untitled");
    }

    /// A template name is text a person types (or edits into the library file),
    /// so it passes the shared display rule before it is stored or shown: no
    /// control, direction or invisible character survives, and the name is one
    /// line and bounded.
    #[test]
    fn a_hostile_template_name_loses_its_hidden_characters() {
        let hostile = "\u{202E}evil\u{200B} name\u{0}\u{2066}\u{2028}tag\u{E0041}";
        let mut lib = UserLibrary::new();
        let id = lib
            .save_preset(hostile, "", doc(), DataRecord::new())
            .expect("saved");
        let saved = lib.preset(&id).expect("the preset");
        assert_eq!(saved.name, "evil name tag");
        for smuggled in ['\u{202E}', '\u{200B}', '\u{0}', '\u{2066}', '\u{E0041}'] {
            assert!(
                !saved.name.contains(smuggled),
                "{smuggled:?} survived in {:?}",
                saved.name
            );
        }
        // The stored text carries none of them either, and reloads the same.
        let text = lib.to_json();
        for smuggled in ['\u{202E}', '\u{200B}', '\u{2066}', '\u{E0041}'] {
            assert!(!text.contains(smuggled));
        }
        assert_eq!(UserLibrary::from_json(&text).expect("reads back"), lib);
        // A name with nothing visible falls back to a name a person can read.
        let untitled = lib
            .save_preset("\u{202E}\u{200B}\u{2066} ", "", doc(), DataRecord::new())
            .expect("saved");
        assert_eq!(lib.preset(&untitled).expect("the preset").name, "Untitled");
        // The shared display rule also bounds the length; the cut never splits a
        // character and the stored name stays one line.
        let long = format!(
            "{}\u{20AC}{}",
            "a".repeat(MAX_PRESET_NAME_CHARS),
            "b".repeat(50)
        );
        let id = lib
            .save_preset(&long, "", doc(), DataRecord::new())
            .expect("saved");
        let name = &lib.preset(&id).expect("the preset").name;
        assert_eq!(name.chars().count(), MAX_PRESET_NAME_CHARS);
        assert!(!name.contains('\n'));
    }

    /// A library file is text on disk: a name put there by hand is cleaned when
    /// it is read, so a hand-edited or synced file cannot smuggle characters into
    /// the Templates list.
    #[test]
    fn a_hand_edited_library_name_is_cleaned_on_load() {
        let mut lib = UserLibrary::new();
        lib.save_preset("Clean", "", doc(), DataRecord::new())
            .expect("saved");
        let mut value: serde_json::Value = serde_json::from_str(&lib.to_json()).expect("json");
        value["presets"][0]["name"] = serde_json::json!("shop\u{202E}\u{200B} tag");
        value["presets"][0]["description"] = serde_json::json!("before\u{2066}after");
        let back = UserLibrary::from_json(&value.to_string()).expect("loads");
        assert_eq!(back.presets[0].name, "shop tag");
        assert_eq!(back.presets[0].description, "beforeafter");
    }

    /// The path that could leak: type a value, rename the variable key,
    /// mark it secret, save the template. The old value must not reach the file.
    #[test]
    fn a_value_left_under_a_renamed_or_secret_key_never_reaches_the_library() {
        use crate::Command;
        use reyin_model::label::{VariableDecl, VariableKind};
        fn decl(key: &str, kind: VariableKind) -> VariableDecl {
            VariableDecl {
                key: key.into(),
                kind,
                label: key.into(),
                required: true,
                default: None,
            }
        }
        let mut document = doc();
        document.variables = vec![decl("pin", VariableKind::Text { max_len: None })];
        let mut editor = crate::Editor::new(document);
        editor
            .apply(Command::SetVariable {
                name: "pin".into(),
                value: Some(serde_json::json!("1234")),
            })
            .expect("set the value");
        // Rename the key, same kind: the typed value follows to the new key.
        editor
            .update_variable("pin", decl("code", VariableKind::Text { max_len: None }))
            .expect("rename");
        assert_eq!(
            editor.variables().get("code").and_then(|v| v.as_str()),
            Some("1234"),
            "a rename keeps the value under the new key"
        );
        assert!(!editor.variables().contains_key("pin"), "no stale old key");
        // Mark it secret: the value must not be written with the template.
        editor
            .update_variable(
                "code",
                decl("code", VariableKind::Secret { multiline: false }),
            )
            .expect("secret");
        let mut lib = UserLibrary::new();
        lib.save_preset(
            "Badge",
            "with a secret",
            editor.document().clone(),
            editor.variables().clone(),
        )
        .expect("saved");
        let text = lib.to_json();
        assert!(!text.contains("1234"), "the secret value is not written");
        assert!(!lib.presets[0].sample.contains_key("code"));
        // Undoing the two declaration edits puts the value back under the old
        // key: a key nothing declares is never left holding a value.
        assert!(editor.undo().is_some(), "undo the secret change");
        assert!(editor.undo().is_some(), "undo the rename");
        assert_eq!(
            editor.variables().get("pin").and_then(|v| v.as_str()),
            Some("1234")
        );
        assert!(!editor.variables().contains_key("code"));
    }

    /// A value under a key the document no longer declares is dropped, on save
    /// and when a hand-edited library is read.
    #[test]
    fn only_declared_non_secret_values_are_kept() {
        use reyin_model::label::{VariableDecl, VariableKind};
        let mut document = doc();
        document.variables = vec![
            VariableDecl {
                key: "name".into(),
                kind: VariableKind::Text { max_len: None },
                label: "Name".into(),
                required: false,
                default: None,
            },
            VariableDecl {
                key: "pin".into(),
                kind: VariableKind::Secret { multiline: false },
                label: "PIN".into(),
                required: false,
                default: None,
            },
        ];
        let mut sample = DataRecord::new();
        sample.insert("name".into(), "Ana".into());
        sample.insert("pin".into(), "1234".into());
        sample.insert("old-key".into(), "leftover".into());
        let mut lib = UserLibrary::new();
        lib.save_preset("Tag", "", document, sample).expect("saved");
        assert_eq!(
            lib.presets[0].sample.get("name").and_then(|v| v.as_str()),
            Some("Ana")
        );
        assert!(!lib.presets[0].sample.contains_key("pin"));
        assert!(!lib.presets[0].sample.contains_key("old-key"));
        // The same filter runs when a library file is read.
        let mut value: serde_json::Value = serde_json::from_str(&lib.to_json()).expect("json");
        value["presets"][0]["sample"] = serde_json::json!({"pin": "9999", "gone": "x"});
        let back = UserLibrary::from_json(&value.to_string()).expect("loads");
        assert!(
            back.presets[0].sample.is_empty(),
            "no undeclared value survives"
        );
        // A hand-edited description is cleaned like the name.
        value["presets"][0]["description"] = serde_json::json!("before\u{2066}after");
        let back = UserLibrary::from_json(&value.to_string()).expect("loads");
        assert_eq!(back.presets[0].description, "beforeafter");
    }

    /// A library file cannot pass itself off as a built-in, reuse a number, or
    /// hijack the id counter; two names that clean to the same one keep the first.
    #[test]
    fn a_hand_edited_library_cannot_pose_as_a_builtin_or_hijack_the_ids() {
        let mut lib = UserLibrary::new();
        lib.save_preset("Mine", "", doc(), DataRecord::new())
            .expect("saved");
        let mut value: serde_json::Value = serde_json::from_str(&lib.to_json()).expect("json");
        let good = value["presets"][0].clone();
        let mut fake_builtin = good.clone();
        fake_builtin["id"] = serde_json::json!("builtin:shipping-4x6");
        fake_builtin["source"] = serde_json::json!("template");
        fake_builtin["name"] = serde_json::json!("Fake built-in");
        let mut fake_blank = good.clone();
        fake_blank["id"] = serde_json::json!("blank:50000x25000");
        fake_blank["name"] = serde_json::json!("Fake blank");
        let mut zero = good.clone();
        zero["id"] = serde_json::json!("user:0");
        zero["name"] = serde_json::json!("Zero");
        let mut padded = good.clone();
        padded["id"] = serde_json::json!("user:01");
        padded["name"] = serde_json::json!("Padded");
        let mut duplicate_name = good.clone();
        duplicate_name["id"] = serde_json::json!("user:9");
        duplicate_name["name"] = serde_json::json!("Mine\u{200B}");
        let presets = value["presets"].as_array_mut().expect("array");
        presets.extend([fake_builtin, fake_blank, zero, padded, duplicate_name]);
        value["nextId"] = serde_json::json!(u64::MAX);
        let mut back = UserLibrary::from_json(&value.to_string()).expect("loads");
        assert_eq!(
            back.presets.len(),
            1,
            "only the canonical user preset is kept"
        );
        assert_eq!(back.presets[0].name, "Mine");
        assert_eq!(back.presets[0].source, PresetSource::User);
        assert_eq!(back.presets[0].id, "user:1");
        // The absurd counter is ignored: the next save still works and never
        // produces a built-in id.
        let id = back
            .save_preset("Next", "", doc(), DataRecord::new())
            .expect("saved");
        assert_eq!(id, "user:2");
    }

    #[test]
    fn renaming_a_template_refuses_another_templates_name_and_cleans_the_new_one() {
        let mut lib = UserLibrary::new();
        let first = lib
            .save_preset("Shelf tag", "", doc(), DataRecord::new())
            .expect("saved");
        let second = lib
            .save_preset("Price tag", "", doc(), DataRecord::new())
            .expect("saved");
        // Renaming onto another template's name would lose that one: refused.
        assert_eq!(
            lib.rename_preset(&first, "Price tag"),
            Err(StoreError::NameTaken("Price tag".into()))
        );
        assert_eq!(lib.preset(&first).expect("kept").name, "Shelf tag");
        assert_eq!(lib.preset(&second).expect("kept").name, "Price tag");
        // The same name after cleaning is not a clash with itself.
        let renamed = lib
            .rename_preset(&first, "  Shelf\u{200B} tag  ")
            .expect("renamed");
        assert_eq!(renamed, "Shelf tag");
        // Renaming to its own current name is allowed and changes nothing.
        assert_eq!(
            lib.rename_preset(&first, "Shelf tag"),
            Ok("Shelf tag".into())
        );
        // An unknown id is refused rather than silently ignored.
        assert!(matches!(
            lib.rename_preset("user:999", "x"),
            Err(StoreError::Invalid(_))
        ));
        // The new name survives a round trip.
        let back = UserLibrary::from_json(&lib.to_json()).expect("reads back");
        assert_eq!(back.preset(&first).expect("kept").name, "Shelf tag");
    }

    #[test]
    fn a_damaged_or_hostile_library_loads_what_it_can() {
        let mut lib = UserLibrary::new();
        lib.save_preset("Good", "", doc(), DataRecord::new())
            .expect("saved");
        let mut value: serde_json::Value = serde_json::from_str(&lib.to_json()).expect("json");
        let good = value["presets"][0].clone();
        let mut dup = good.clone();
        dup["name"] = "Copy".into();
        let presets = value["presets"].as_array_mut().expect("array");
        presets.push(serde_json::json!({"broken": true}));
        presets.push(dup); // same id user:1: dropped
        value["nextId"] = serde_json::json!(0); // missing or low counter
        let back = UserLibrary::from_json(&value.to_string()).expect("loads");
        assert_eq!(back.presets.len(), 1);
        let mut back = back;
        let id = back
            .save_preset("New", "", doc(), DataRecord::new())
            .expect("saved");
        assert_eq!(id, "user:2", "never reuses an id");
        // A counter at the limit refuses instead of wrapping.
        let mut full = UserLibrary::new();
        full.next_id = u64::MAX;
        assert_eq!(
            full.save_preset("x", "", doc(), DataRecord::new()),
            Err(StoreError::Full)
        );
        // A newer format is refused rather than silently downgraded.
        assert!(UserLibrary::from_json(r#"{"schemaVersion":5}"#).is_err());
    }

    #[test]
    fn secret_values_are_not_saved_with_a_preset() {
        use reyin_model::label::{VariableDecl, VariableKind};
        let mut d = doc();
        d.variables = vec![
            VariableDecl {
                key: "pin".into(),
                kind: VariableKind::Secret { multiline: false },
                label: "PIN".into(),
                required: false,
                default: None,
            },
            VariableDecl {
                key: "name".into(),
                kind: VariableKind::Text { max_len: None },
                label: "Name".into(),
                required: false,
                default: None,
            },
        ];
        let mut sample = DataRecord::new();
        sample.insert("pin".into(), "1234".into());
        sample.insert("name".into(), "Ana".into());
        sample.insert("old".into(), "stale".into());
        let mut lib = UserLibrary::new();
        lib.save_preset("s", "", d, sample).expect("saved");
        assert!(!lib.to_json().contains("1234"));
        assert!(lib.presets[0].sample.contains_key("name"));
        assert!(
            !lib.presets[0].sample.contains_key("old"),
            "undeclared keys are dropped"
        );
    }
}

#[cfg(test)]
mod image_library_tests {
    use super::*;

    #[test]
    fn newer_label_versions_set_the_library_wrapper_version() {
        for version in [2, 3, 4] {
            let mut library = UserLibrary::new();
            let mut label = crate::library::blank_document("New format", 40, 40).expect("label");
            label.schema_version = version;
            library
                .save_preset("New format", "", label, DataRecord::new())
                .expect("save versioned label");
            let text = library.to_json();
            let json: serde_json::Value = serde_json::from_str(&text).expect("library JSON");
            assert_eq!(json["schemaVersion"], version);
            assert_eq!(
                UserLibrary::from_json(&text).expect("read").schema_version,
                version
            );
        }
    }

    #[test]
    fn the_library_holds_labels_with_styled_runs() {
        use reyin_model::label::{Element, LABEL_SCHEMA_VERSION, TEXT_RUNS_SCHEMA_VERSION};
        // Raised on purpose, together with the label format that has styled runs.
        assert_eq!(LIBRARY_SCHEMA_VERSION, 4);
        assert_eq!(LIBRARY_SCHEMA_VERSION, TEXT_RUNS_SCHEMA_VERSION);
        assert!(UserLibrary::from_json(r#"{"schemaVersion":4}"#).is_ok());
        assert!(UserLibrary::from_json(r#"{"schemaVersion":5}"#).is_err());

        // A label with part of a text in bold is saved and read back with its runs.
        let mut label = crate::library::blank_document("Styled", 40, 40).expect("label");
        let mut text: reyin_model::label::TextElement = serde_json::from_value(serde_json::json!({
            "id": "title", "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 8000},
            "text": "Hello world"
        }))
        .expect("text");
        crate::text_runs::toggle_range(&mut text, 6..11, crate::text_runs::TextAttr::Bold)
            .expect("bold");
        let runs = text.runs.clone();
        assert_eq!(runs.len(), 1);
        label.elements.push(Element::Text(text));
        label.schema_version = TEXT_RUNS_SCHEMA_VERSION;
        assert!(label.validate().is_empty(), "{:?}", label.validate());
        let mut library = UserLibrary::new();
        library
            .save_preset("Styled", "", label.clone(), DataRecord::new())
            .expect("saved");
        assert_eq!(library.schema_version, TEXT_RUNS_SCHEMA_VERSION);
        let back = UserLibrary::from_json(&library.to_json()).expect("reads back");
        assert_eq!(back.schema_version, TEXT_RUNS_SCHEMA_VERSION);
        assert_eq!(back.presets.len(), 1);
        match back.presets[0].document.elements.last() {
            Some(Element::Text(t)) => assert_eq!(t.runs, runs),
            other => panic!("text element, got {other:?}"),
        }

        // A label in a format this build does not read is refused, and one inside a
        // library file is dropped on load while the rest stays.
        let mut newer = label.clone();
        newer.schema_version = LABEL_SCHEMA_VERSION + 1;
        assert!(
            library
                .save_preset("Newer", "", newer, DataRecord::new())
                .is_err()
        );
        let mut value: serde_json::Value =
            serde_json::from_str(&library.to_json()).expect("library JSON");
        let mut extra = value["presets"][0].clone();
        extra["id"] = "user:2".into();
        extra["name"] = "Newer".into();
        extra["document"]["schemaVersion"] = (LABEL_SCHEMA_VERSION + 1).into();
        value["presets"].as_array_mut().expect("array").push(extra);
        let back = UserLibrary::from_json(&value.to_string()).expect("loads");
        assert_eq!(back.presets.len(), 1);
        assert_eq!(back.presets[0].name, "Styled");
        assert!(UserLibrary::from_json(&back.to_json()).is_ok());
    }
}
