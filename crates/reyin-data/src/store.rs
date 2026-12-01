//! Preset stores: the [`PresetStore`] trait, an in-memory store and the
//! explicit import (spec C1 section 2.8, F2-040 to F2-044).
//!
//! Every store validates a preset by writing it canonically and parsing it
//! back before it keeps it, so what a store holds always parses. A store holds
//! at most 1,000 presets. Import is explicit and inert: the bytes are parsed
//! strictly, nothing is fetched or executed, foreign bytes are never copied
//! (the canonical form is written), and an existing id is never overwritten
//! unless the caller says so.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use crate::error::{PresetError, codes};
use crate::mapping::MappingPreset;
use crate::preset::MAX_PRESET_BYTES;

/// Most presets one store holds, and most directory entries a file store reads
/// (F2-043).
pub const MAX_STORE_ENTRIES: usize = 1000;

/// A validated preset id: `[a-z0-9][a-z0-9-]{0,62}`. It names a file, so it
/// can never hold a path separator, a dot or an upper-case letter.
///
/// ```
/// use reyin_data::PresetId;
/// assert!(PresetId::new("order-export").is_ok());
/// for bad in ["", "..", "a/b", "A", "a.b", "-a"] {
///     assert_eq!(PresetId::new(bad).unwrap_err().code(), "E-PRESET-ID");
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PresetId(String);

impl PresetId {
    /// Validate `id`.
    ///
    /// # Errors
    /// `E-PRESET-ID` when it is outside `[a-z0-9][a-z0-9-]{0,62}`.
    pub fn new(id: &str) -> Result<Self, PresetError> {
        let ok = crate::preset::valid_id(id);
        if ok {
            Ok(Self(id.to_owned()))
        } else {
            Err(PresetError::new(
                codes::PRESET_ID,
                "",
                "id is not [a-z0-9][a-z0-9-]{0,62}",
            ))
        }
    }

    /// The id text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PresetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&str> for PresetId {
    type Error = PresetError;
    fn try_from(s: &str) -> Result<Self, PresetError> {
        Self::new(s)
    }
}

/// One entry of [`PresetStore::list`]. An entry whose file does not parse has
/// `error` set and is never loaded (F2-042); its other fields are empty.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PresetSummary {
    /// The id (the file stem for a file store).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Last update, RFC 3339 UTC.
    pub updated: String,
    /// The template id the preset was saved for.
    pub template_id: Option<String>,
    /// Number of bindings.
    pub bindings: usize,
    /// Why the entry could not be read, if it could not.
    pub error: Option<PresetError>,
}

impl PresetSummary {
    /// The summary of a valid preset.
    #[must_use]
    pub fn of(p: &MappingPreset) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            updated: p.updated.clone(),
            template_id: p.template.as_ref().map(|t| t.id.clone()),
            bindings: p.mapping.bindings.len(),
            error: None,
        }
    }

    /// The summary of an entry that failed to parse.
    #[must_use]
    pub fn invalid(id: impl Into<String>, error: PresetError) -> Self {
        Self {
            id: id.into(),
            name: String::new(),
            updated: String::new(),
            template_id: None,
            bindings: 0,
            error: Some(error),
        }
    }
}

pub(crate) fn not_found() -> PresetError {
    PresetError::new(codes::PRESET_IO, "", "preset not found")
}

pub(crate) fn exists() -> PresetError {
    PresetError::new(
        codes::PRESET_EXISTS,
        "/id",
        "a preset with this id exists; import under a new id or replace explicitly",
    )
}

/// The canonical re-parse a store keeps: the same bytes a file store writes.
fn canonical_for_store(preset: &MappingPreset) -> Result<MappingPreset, PresetError> {
    let bytes = preset.to_bytes();
    if bytes.len() > MAX_PRESET_BYTES {
        return Err(PresetError::new(
            codes::PRESET_TOO_LARGE,
            "",
            "the preset is larger than 256 KiB",
        ));
    }
    MappingPreset::parse(&bytes)
}

pub(crate) fn too_many() -> PresetError {
    PresetError::new(
        codes::PRESET_LIMIT,
        "",
        "the store holds more than 1000 presets or entries",
    )
}

/// A place presets are kept. Synchronous; callers wrap calls in
/// `spawn_blocking`. Stores never search other places (F2-040).
pub trait PresetStore {
    /// The presets, sorted by id; an unreadable entry is listed with its error.
    ///
    /// # Errors
    /// `E-PRESET-IO`, or `E-PRESET-LIMIT` when the store is over its bound.
    fn list(&self) -> Result<Vec<PresetSummary>, PresetError>;

    /// One preset.
    ///
    /// # Errors
    /// `E-PRESET-IO` (also when it does not exist) or the parse error.
    fn load(&self, id: &PresetId) -> Result<MappingPreset, PresetError>;

    /// Save (create or replace) a preset under its own id, in canonical form.
    ///
    /// # Errors
    /// The validation error of the preset, `E-PRESET-LIMIT`, or `E-PRESET-IO`.
    fn save(&self, preset: &MappingPreset) -> Result<(), PresetError>;

    /// Save a preset only if its id is free, atomically: of several callers
    /// creating the same id at once, exactly one succeeds and the others get
    /// `E-PRESET-EXISTS`; an existing preset is never replaced (import uses
    /// this unless asked to replace).
    ///
    /// # Errors
    /// `E-PRESET-EXISTS`, or as [`save`](Self::save).
    fn create(&self, preset: &MappingPreset) -> Result<(), PresetError>;

    /// Delete a preset.
    ///
    /// # Errors
    /// `E-PRESET-IO` (also when it does not exist).
    fn delete(&self, id: &PresetId) -> Result<(), PresetError>;

    /// Whether an entry exists under `id`, valid or not.
    ///
    /// # Errors
    /// As [`list`](Self::list).
    fn exists(&self, id: &PresetId) -> Result<bool, PresetError> {
        Ok(self.list()?.iter().any(|s| s.id == id.as_str()))
    }

    /// Every preset that parses, in id order; unreadable entries are skipped
    /// (use [`list`](Self::list) to report them).
    ///
    /// # Errors
    /// As [`list`](Self::list), or a load error other than a parse error.
    fn load_all(&self) -> Result<Vec<MappingPreset>, PresetError> {
        let mut out = Vec::new();
        for s in self.list()? {
            if s.error.is_some() {
                continue;
            }
            out.push(self.load(&PresetId::new(&s.id)?)?);
        }
        Ok(out)
    }
}

/// A store that keeps presets in memory: for tests and hosts that hold
/// presets themselves. Same validation and bounds as the file store.
///
/// ```
/// use reyin_data::{MappingPreset, MemoryPresetStore, PresetId, PresetStore};
/// let store = MemoryPresetStore::new();
/// store.save(&MappingPreset::new("a", "A"))?;
/// assert_eq!(store.list()?.len(), 1);
/// assert_eq!(store.load(&PresetId::new("a")?)?.name, "A");
/// store.delete(&PresetId::new("a")?)?;
/// assert!(store.list()?.is_empty());
/// # Ok::<(), reyin_data::PresetError>(())
/// ```
#[derive(Debug, Default)]
pub struct MemoryPresetStore {
    presets: Mutex<BTreeMap<String, MappingPreset>>,
}

impl MemoryPresetStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, MappingPreset>> {
        // A panic elsewhere cannot leave the map half updated (single inserts).
        self.presets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl PresetStore for MemoryPresetStore {
    fn list(&self) -> Result<Vec<PresetSummary>, PresetError> {
        Ok(self.lock().values().map(PresetSummary::of).collect())
    }

    fn load(&self, id: &PresetId) -> Result<MappingPreset, PresetError> {
        self.lock().get(id.as_str()).cloned().ok_or_else(not_found)
    }

    fn save(&self, preset: &MappingPreset) -> Result<(), PresetError> {
        let canonical = canonical_for_store(preset)?;
        let mut map = self.lock();
        if !map.contains_key(&canonical.id) && map.len() >= MAX_STORE_ENTRIES {
            return Err(too_many());
        }
        map.insert(canonical.id.clone(), canonical);
        Ok(())
    }

    fn create(&self, preset: &MappingPreset) -> Result<(), PresetError> {
        use std::collections::btree_map::Entry;
        let canonical = canonical_for_store(preset)?;
        let mut map = self.lock();
        if map.len() >= MAX_STORE_ENTRIES && !map.contains_key(&canonical.id) {
            return Err(too_many());
        }
        match map.entry(canonical.id.clone()) {
            Entry::Vacant(v) => {
                v.insert(canonical);
                Ok(())
            }
            Entry::Occupied(_) => Err(exists()),
        }
    }

    fn delete(&self, id: &PresetId) -> Result<(), PresetError> {
        self.lock()
            .remove(id.as_str())
            .map(|_| ())
            .ok_or_else(not_found)
    }

    fn exists(&self, id: &PresetId) -> Result<bool, PresetError> {
        Ok(self.lock().contains_key(id.as_str()))
    }
}

/// How [`import_preset`] treats ids.
///
/// ```
/// use reyin_data::ImportOptions;
/// let o = ImportOptions::default();
/// assert!(!o.replace && o.rename.is_none()); // never overwrites unasked
/// ```
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ImportOptions {
    /// Store the preset under this id instead of the one in the file.
    pub rename: Option<PresetId>,
    /// Replace an existing preset with the same id. Without this, an id that
    /// already exists is refused (an import never overwrites by itself).
    pub replace: bool,
}

/// Bring a preset from outside into a store (F2-040, F2-043): parse it
/// strictly, optionally give it another id, refuse to overwrite an existing id
/// unless `opts.replace`, and write the canonical bytes (never the foreign
/// ones; `x-` fields are dropped). Nothing in the file is executed, fetched or
/// resolved; a path or URL in a header is only data.
///
/// ```
/// use reyin_data::{ImportOptions, MappingPreset, MemoryPresetStore, PresetId, import_preset};
/// let store = MemoryPresetStore::new();
/// let bytes = MappingPreset::new("shared", "Shared").to_bytes();
/// import_preset(&store, &bytes, &ImportOptions::default())?;
/// // The same id again is refused unless asked for.
/// assert!(import_preset(&store, &bytes, &ImportOptions::default()).is_err());
/// let mut o = ImportOptions::default();
/// o.rename = Some(PresetId::new("shared-2")?);
/// import_preset(&store, &bytes, &o)?;
/// # Ok::<(), reyin_data::PresetError>(())
/// ```
///
/// # Errors
/// The parse error, `E-PRESET-EXISTS` for an id that already exists, or the
/// store's error.
pub fn import_preset(
    store: &dyn PresetStore,
    bytes: &[u8],
    opts: &ImportOptions,
) -> Result<MappingPreset, PresetError> {
    let mut p = MappingPreset::parse(bytes)?;
    if let Some(id) = &opts.rename {
        p.id = id.as_str().to_owned();
    }
    PresetId::new(&p.id)?;
    // Create-only unless asked: the check and the write are one atomic step,
    // so a preset saved meanwhile is never replaced (S-1).
    if opts.replace {
        store.save(&p)?;
    } else {
        store.create(&p)?;
    }
    Ok(p)
}
