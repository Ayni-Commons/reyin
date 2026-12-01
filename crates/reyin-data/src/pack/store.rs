//! Pack stores, import, export and duplicate (LP1 section 8, LP-500 to LP-503, LP-801, LP-802).
//!
//! Every store validates a pack by writing it canonically and parsing it back
//! before it keeps it, and lists the two built-in packs first with
//! `builtin = true`. The id prefix `builtin-` is reserved: no store creates,
//! replaces or deletes a pack with such an id, and a built-in pack wins over a
//! stored file with the same id. Import is explicit and inert; it never
//! overwrites an id unasked.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use crate::pack::builtin::BuiltinPacks;
use crate::pack::error::{PackError, codes};
use crate::pack::model::{BUILTIN_PREFIX, LabelPack, MAX_PACK_BYTES, MAX_PACKS};
use crate::preset::valid_id;

/// A validated pack id: `[a-z0-9][a-z0-9-]{0,62}`, not a Windows device name.
/// It names a file, so it can never hold a path separator, a dot or an
/// upper-case letter. The reserved prefix `builtin-` is allowed here (the
/// built-in packs have such ids); the stores refuse to write it.
///
/// ```
/// use reyin_data::pack::PackId;
/// assert!(PackId::new("order-pack").is_ok());
/// for bad in ["", "..", "a/b", "A", "a.b", "-a", "nul"] {
///     assert_eq!(PackId::new(bad).unwrap_err().code(), "E-PACK-ID");
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PackId(String);

impl PackId {
    /// Validate `id`.
    ///
    /// # Errors
    /// `E-PACK-ID`.
    pub fn new(id: &str) -> Result<Self, PackError> {
        if valid_id(id) {
            Ok(Self(id.to_owned()))
        } else {
            Err(PackError::new(
                codes::ID,
                "",
                "id is not [a-z0-9][a-z0-9-]{0,62} or is a reserved device name",
            ))
        }
    }

    /// The id text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PackId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&str> for PackId {
    type Error = PackError;
    fn try_from(s: &str) -> Result<Self, PackError> {
        Self::new(s)
    }
}

/// One entry of [`PackStore::list`]. An entry whose file does not parse has
/// `error` set and is never loaded (LP-500); its other fields are empty.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackSummary {
    /// The id (the file stem for a file store).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Last update, RFC 3339 UTC.
    pub updated: String,
    /// Number of members.
    pub members: usize,
    /// True for the embedded read-only packs.
    pub builtin: bool,
    /// Why the entry could not be read, if it could not.
    pub error: Option<PackError>,
}

impl PackSummary {
    /// The summary of a valid pack.
    #[must_use]
    pub fn of(p: &LabelPack) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            updated: p.updated.clone(),
            members: p.members.len(),
            builtin: p.builtin,
            error: None,
        }
    }

    /// The summary of an entry that failed to parse.
    #[must_use]
    pub fn invalid(id: impl Into<String>, error: PackError) -> Self {
        Self {
            id: id.into(),
            name: String::new(),
            updated: String::new(),
            members: 0,
            builtin: false,
            error: Some(error),
        }
    }
}

pub(crate) fn not_found() -> PackError {
    PackError::new(codes::IO, "", "pack not found")
}

pub(crate) fn clash() -> PackError {
    PackError::new(
        codes::ID_CLASH,
        "/id",
        "a pack with this id exists; import with keep both, or replace explicitly",
    )
}

pub(crate) fn too_many() -> PackError {
    PackError::new(codes::TOO_LARGE, "", "the store holds more than 500 packs")
}

/// Refuse to create, replace or delete a built-in id or any id with the
/// reserved prefix (LP-801, LP-802).
pub(crate) fn guard_write(id: &str) -> Result<(), PackError> {
    if BuiltinPacks::is_builtin_id(id) {
        Err(PackError::new(
            codes::BUILTIN_READONLY,
            "/id",
            "a built-in pack is read-only; duplicate it to change it",
        ))
    } else if id.starts_with(BUILTIN_PREFIX) {
        Err(PackError::new(
            codes::ID_RESERVED,
            "/id",
            "the id prefix builtin- is reserved",
        ))
    } else {
        Ok(())
    }
}

/// The canonical re-parse a store keeps: the same bytes a file store writes.
pub(crate) fn canonical_for_store(pack: &LabelPack) -> Result<LabelPack, PackError> {
    let bytes = pack.to_bytes();
    if bytes.len() > MAX_PACK_BYTES {
        return Err(PackError::new(
            codes::TOO_LARGE,
            "",
            "the pack is larger than 512 KiB",
        ));
    }
    LabelPack::parse(&bytes)
}

/// A place packs are kept. Synchronous; callers wrap calls in
/// `spawn_blocking`. Stores never search other places (LP-500).
///
/// New methods are added only with default bodies (LP-701).
pub trait PackStore {
    /// The built-in packs first, then the stored packs sorted by id; an
    /// unreadable entry is listed with its error.
    ///
    /// # Errors
    /// `E-PACK-IO`, or `E-PACK-TOO-LARGE` when the store is over its bound.
    fn list(&self) -> Result<Vec<PackSummary>, PackError>;

    /// One pack (a built-in id returns the built-in pack).
    ///
    /// # Errors
    /// `E-PACK-IO` (also when it does not exist) or the parse error.
    fn load(&self, id: &PackId) -> Result<LabelPack, PackError>;

    /// Save (create or replace) a pack under its own id, in canonical form.
    /// This is the edit path: it is for an open pack with that same id, never
    /// for an import.
    ///
    /// # Errors
    /// `E-PACK-BUILTIN-READONLY` or `E-PACK-ID-RESERVED` for a reserved id, the
    /// validation error of the pack, or `E-PACK-IO`.
    fn save(&self, pack: &LabelPack) -> Result<(), PackError>;

    /// Save a pack only if its id is free, atomically; an existing pack is
    /// never replaced (import uses this unless asked to replace).
    ///
    /// # Errors
    /// `E-PACK-ID-CLASH`, or as [`save`](Self::save).
    fn create(&self, pack: &LabelPack) -> Result<(), PackError>;

    /// Delete a pack.
    ///
    /// # Errors
    /// `E-PACK-BUILTIN-READONLY` for a built-in id, `E-PACK-IO`.
    fn delete(&self, id: &PackId) -> Result<(), PackError>;

    /// Whether an entry exists under `id`, valid or not (built-in ids exist).
    ///
    /// # Errors
    /// As [`list`](Self::list).
    fn exists(&self, id: &PackId) -> Result<bool, PackError> {
        Ok(self.list()?.iter().any(|s| s.id == id.as_str()))
    }

    /// Every pack that parses, built-in first then by id; unreadable entries
    /// are skipped (use [`list`](Self::list) to report them).
    ///
    /// # Errors
    /// As [`list`](Self::list), or a load error other than a parse error.
    fn load_all(&self) -> Result<Vec<LabelPack>, PackError> {
        let mut out = Vec::new();
        for s in self.list()? {
            if s.error.is_some() {
                continue;
            }
            out.push(self.load(&PackId::new(&s.id)?)?);
        }
        Ok(out)
    }
}

/// A store that keeps packs in memory: for tests and hosts that hold packs
/// themselves. Same validation and bounds as the file store.
///
/// ```
/// use reyin_data::pack::{BuiltinPacks, MemoryPackStore, PackId, PackStore};
/// let store = MemoryPackStore::new();
/// assert_eq!(store.list()?.len(), BuiltinPacks::list().len()); // built-ins only
/// let id = PackId::new("builtin-key-backup-set")?;
/// assert!(store.load(&id)?.builtin);
/// assert_eq!(store.delete(&id).unwrap_err().code(), "E-PACK-BUILTIN-READONLY");
/// # Ok::<(), reyin_data::pack::PackError>(())
/// ```
#[derive(Debug, Default)]
pub struct MemoryPackStore {
    packs: Mutex<BTreeMap<String, LabelPack>>,
}

impl MemoryPackStore {
    /// An empty store (the built-in packs are always listed).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, LabelPack>> {
        // A panic elsewhere cannot leave the map half updated (single inserts).
        self.packs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl PackStore for MemoryPackStore {
    fn list(&self) -> Result<Vec<PackSummary>, PackError> {
        let mut out: Vec<PackSummary> = BuiltinPacks::list().iter().map(PackSummary::of).collect();
        out.extend(self.lock().values().map(PackSummary::of));
        Ok(out)
    }

    fn load(&self, id: &PackId) -> Result<LabelPack, PackError> {
        if let Some(b) = BuiltinPacks::get(id.as_str()) {
            return Ok(b.clone());
        }
        self.lock().get(id.as_str()).cloned().ok_or_else(not_found)
    }

    fn save(&self, pack: &LabelPack) -> Result<(), PackError> {
        guard_write(&pack.id)?;
        let canonical = canonical_for_store(pack)?;
        let mut map = self.lock();
        if !map.contains_key(&canonical.id) && map.len() >= MAX_PACKS {
            return Err(too_many());
        }
        map.insert(canonical.id.clone(), canonical);
        Ok(())
    }

    fn create(&self, pack: &LabelPack) -> Result<(), PackError> {
        use std::collections::btree_map::Entry;
        guard_write(&pack.id)?;
        let canonical = canonical_for_store(pack)?;
        let mut map = self.lock();
        if map.len() >= MAX_PACKS && !map.contains_key(&canonical.id) {
            return Err(too_many());
        }
        match map.entry(canonical.id.clone()) {
            Entry::Vacant(v) => {
                v.insert(canonical);
                Ok(())
            }
            Entry::Occupied(_) => Err(clash()),
        }
    }

    fn delete(&self, id: &PackId) -> Result<(), PackError> {
        guard_write(id.as_str())?;
        self.lock()
            .remove(id.as_str())
            .map(|_| ())
            .ok_or_else(not_found)
    }

    fn exists(&self, id: &PackId) -> Result<bool, PackError> {
        Ok(BuiltinPacks::is_builtin_id(id.as_str()) || self.lock().contains_key(id.as_str()))
    }
}

/// How [`import_pack`] treats ids (LP-501).
///
/// ```
/// use reyin_data::pack::ImportOptions;
/// let o = ImportOptions::default();
/// assert!(!o.replace && !o.keep_both && o.rename.is_none()); // never overwrites unasked
/// ```
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ImportOptions {
    /// Store the pack under this id instead of the one in the file.
    pub rename: Option<PackId>,
    /// Replace an existing pack with the same id: a separate explicit act. A
    /// non-interactive caller must set it knowingly.
    pub replace: bool,
    /// On an id clash write a new id, `<id>-2`, `<id>-3` and so on.
    pub keep_both: bool,
}

/// Bring a pack from outside into a store (LP-501): parse it strictly, show
/// nothing and fetch nothing, optionally give it another id, refuse to
/// overwrite an existing id unless `opts.replace`, and write the canonical
/// bytes (never the foreign ones; `x-` fields are dropped). The file is inert:
/// no URL, host or path in it is followed and nothing in it prints. Import
/// binds no template and no printer.
///
/// ```
/// use reyin_data::pack::{BuiltinPacks, ImportOptions, MemoryPackStore, PackStore, import_pack};
/// let store = MemoryPackStore::new();
/// let mut p = BuiltinPacks::list()[0].clone();
/// p.id = "my-keys".into();
/// p.builtin = false;
/// let bytes = p.to_bytes();
/// import_pack(&store, &bytes, &ImportOptions::default())?;
/// // The same id again is refused unless asked for.
/// assert_eq!(import_pack(&store, &bytes, &ImportOptions::default()).unwrap_err().code(), "E-PACK-ID-CLASH");
/// let mut o = ImportOptions::default();
/// o.keep_both = true;
/// assert_eq!(import_pack(&store, &bytes, &o)?.id, "my-keys-2");
/// # Ok::<(), reyin_data::pack::PackError>(())
/// ```
///
/// # Errors
/// The parse error, `E-PACK-ID-RESERVED` for a `builtin-` id,
/// `E-PACK-BUILTIN-READONLY` when replacing a built-in, `E-PACK-ID-CLASH` for an
/// id that exists, or the store's error.
pub fn import_pack(
    store: &dyn PackStore,
    bytes: &[u8],
    opts: &ImportOptions,
) -> Result<LabelPack, PackError> {
    let mut p = LabelPack::parse(bytes)?;
    if let Some(id) = &opts.rename {
        p.id = id.as_str().to_owned();
    }
    p.builtin = false;
    PackId::new(&p.id)?;
    if opts.replace && BuiltinPacks::is_builtin_id(&p.id) {
        return Err(PackError::new(
            codes::BUILTIN_READONLY,
            "/id",
            "a built-in pack cannot be replaced by an import",
        ));
    }
    if p.id.starts_with(BUILTIN_PREFIX) {
        return Err(PackError::new(
            codes::ID_RESERVED,
            "/id",
            "the id prefix builtin- is reserved",
        ));
    }
    if opts.replace {
        store.save(&p)?;
        return Ok(p);
    }
    match store.create(&p) {
        Err(e) if e.code() == codes::ID_CLASH && opts.keep_both => {}
        other => return other.map(|()| p),
    }
    for n in 2..=MAX_PACKS + 1 {
        let suffix = format!("-{n}");
        // Keep the whole id within 63 characters.
        let base: String = p.id.chars().take(63 - suffix.len()).collect();
        let mut candidate = format!("{base}{suffix}");
        // Never a reserved id: the id `builtin` would get `builtin-2`.
        if candidate.starts_with(BUILTIN_PREFIX) {
            let kept = format!("kept-{candidate}");
            candidate = kept.chars().take(63).collect();
        }
        let mut q = p.clone();
        q.id = candidate;
        match store.create(&q) {
            Ok(()) => return Ok(q),
            Err(e) if e.code() == codes::ID_CLASH => {}
            Err(e) => return Err(e),
        }
    }
    Err(clash())
}

/// The canonical bytes of a stored pack and nothing else (LP-502): no run
/// history, printer id, template content, path, sample value or host name.
/// The pack is re-validated and the export is refused rather than writing
/// bytes that break a rule (a stored pack that now holds key material, say).
///
/// ```
/// use reyin_data::pack::{MemoryPackStore, PackId, export_pack};
/// let bytes = export_pack(&MemoryPackStore::new(), &PackId::new("builtin-key-set-list")?)?;
/// assert!(bytes.ends_with(b"}\n"));
/// # Ok::<(), reyin_data::pack::PackError>(())
/// ```
///
/// # Errors
/// The load or validation error.
pub fn export_pack(store: &dyn PackStore, id: &PackId) -> Result<Vec<u8>, PackError> {
    let p = store.load(id)?;
    let bytes = p.to_bytes();
    // Parse what will be written: it must be a valid pack of this version.
    LabelPack::parse(&bytes)?;
    Ok(bytes)
}

/// The "duplicate" action (LP-802): a user pack with a new id, a new name and
/// fresh `created` and `updated`, otherwise the same canonical content. Every
/// rule of the pack file applies to the duplicate as to any pack.
///
/// ```
/// use reyin_data::pack::{BuiltinPacks, duplicate_pack};
/// let b = &BuiltinPacks::list()[0];
/// let d = duplicate_pack(b, "my-copy", "My copy", "2026-11-19T10:00:00Z")?;
/// assert!(!d.builtin && d.members == b.members);
/// assert_eq!(d.created, "2026-11-19T10:00:00Z");
/// # Ok::<(), reyin_data::pack::PackError>(())
/// ```
///
/// # Errors
/// `E-PACK-ID-RESERVED` for a `builtin-` id, or the validation error.
pub fn duplicate_pack(
    source: &LabelPack,
    new_id: &str,
    new_name: &str,
    now: &str,
) -> Result<LabelPack, PackError> {
    PackId::new(new_id)?;
    if new_id.starts_with(BUILTIN_PREFIX) {
        return Err(PackError::new(
            codes::ID_RESERVED,
            "/id",
            "the id prefix builtin- is reserved",
        ));
    }
    let mut d = source.clone();
    d.id = new_id.to_owned();
    d.name = new_name.to_owned();
    d.created = now.to_owned();
    d.updated = now.to_owned();
    d.builtin = false;
    canonical_for_store(&d)
}
