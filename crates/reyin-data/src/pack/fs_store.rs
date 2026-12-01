//! The file pack store and the local binding store (feature `fs`; LP-500, LP-505).
//!
//! Layout: one file `<id>.reyin-pack.json` per pack in one directory
//! (`<data directory>/label-packs/`), and one file `<pack id>.json` per pack in
//! the binding directory (`<data directory>/label-pack-bindings/`). The file
//! rules are those of the preset store; see [`fsio`](super::fsio). Nothing else
//! is searched. A file named `builtin-*.reyin-pack.json` is listed as invalid
//! and ignored (LP-801).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::pack::builtin::BuiltinPacks;
use crate::pack::error::{PackError, codes};
use crate::pack::fsio::{FsError, SafeDir, read_file};
use crate::pack::model::{BUILTIN_PREFIX, FILE_SUFFIX, LabelPack, MAX_PACK_BYTES, MAX_PACKS};
use crate::pack::store::{
    ImportOptions, PackId, PackStore, PackSummary, canonical_for_store, clash, guard_write,
    import_pack, not_found, too_many,
};
use crate::preset::segment;

fn map_fs(e: FsError) -> PackError {
    match e {
        FsError::Io(kind) => PackError::new(codes::IO, "", format!("I/O error: {kind}")),
        FsError::NotRegular => PackError::new(
            codes::IO,
            "",
            "not a regular file (symbolic links are refused)",
        ),
        FsError::NotDir => PackError::new(codes::IO, "", "the store path is not a plain directory"),
        FsError::DirWritable => PackError::new(
            codes::IO,
            "",
            "the store directory is not private (mode 0700)",
        ),
        FsError::TooLarge => {
            PackError::new(codes::TOO_LARGE, "", "the file is larger than 512 KiB")
        }
        FsError::NotFound => not_found(),
        FsError::Exists => clash(),
        FsError::TooMany => too_many(),
    }
}

/// A pack store in one directory.
///
/// ```no_run
/// use reyin_data::pack::{FsPackStore, PackId, PackStore};
/// let store = FsPackStore::new("/var/lib/reyin/label-packs".into());
/// let all = store.list()?; // the built-in packs, then the stored ones
/// let keys = store.load(&PackId::new("builtin-key-set-list")?)?;
/// # Ok::<(), reyin_data::pack::PackError>(())
/// ```
#[derive(Clone, Debug)]
pub struct FsPackStore {
    dir: SafeDir,
}

impl FsPackStore {
    /// A store in `dir`. Nothing is touched until the first call; the
    /// directory is created (0700 on Unix) by the first save.
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir: SafeDir::new(dir),
        }
    }

    /// The store directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    fn read_pack(&self, id: &PackId) -> Result<LabelPack, PackError> {
        let bytes =
            read_file(&self.dir.file(id.as_str(), FILE_SUFFIX), MAX_PACK_BYTES).map_err(map_fs)?;
        let p = LabelPack::parse(&bytes)?;
        // The file's own id never decides where it lives (import rules).
        if p.id != id.as_str() {
            return Err(PackError::new(
                codes::ID,
                "/id",
                "the id inside the file differs from its file name",
            ));
        }
        Ok(p)
    }

    /// Import a pack from an explicit path (LP-501): the file is read like a
    /// store file (regular, not a link, at most 512 KiB), parsed strictly and
    /// written to this store in canonical form. See [`import_pack`].
    ///
    /// # Errors
    /// As [`import_pack`] and the read errors.
    pub fn import_file(&self, path: &Path, opts: &ImportOptions) -> Result<LabelPack, PackError> {
        let bytes = read_file(path, MAX_PACK_BYTES).map_err(map_fs)?;
        import_pack(self, &bytes, opts)
    }

    fn publish(&self, pack: &LabelPack, create_only: bool) -> Result<(), PackError> {
        guard_write(&pack.id)?;
        let canonical = canonical_for_store(pack)?;
        let id = PackId::new(&canonical.id)?;
        let bytes = canonical.to_bytes();
        self.dir
            .publish(id.as_str(), FILE_SUFFIX, &bytes, create_only, MAX_PACKS)
            .map_err(map_fs)
    }
}

impl PackStore for FsPackStore {
    fn list(&self) -> Result<Vec<PackSummary>, PackError> {
        let mut out: Vec<PackSummary> = BuiltinPacks::list().iter().map(PackSummary::of).collect();
        if !self.dir.state().map_err(map_fs)? {
            return Ok(out);
        }
        for stem in self
            .dir
            .stems(FILE_SUFFIX, MAX_PACKS + 64)
            .map_err(map_fs)?
        {
            let summary = match PackId::new(&stem) {
                // A file name is attacker-chosen: never show it raw.
                Err(e) => PackSummary::invalid(segment(&stem), e),
                Ok(_) if stem.starts_with(BUILTIN_PREFIX) => PackSummary::invalid(
                    &stem,
                    PackError::new(
                        codes::ID_RESERVED,
                        "/id",
                        "a stored file with a reserved id is ignored",
                    ),
                ),
                Ok(id) => match self.read_pack(&id) {
                    Ok(p) => PackSummary::of(&p),
                    Err(e) => PackSummary::invalid(&stem, e),
                },
            };
            out.push(summary);
        }
        if out.iter().filter(|s| !s.builtin).count() > MAX_PACKS {
            return Err(too_many());
        }
        Ok(out)
    }

    fn load(&self, id: &PackId) -> Result<LabelPack, PackError> {
        if let Some(b) = BuiltinPacks::get(id.as_str()) {
            return Ok(b.clone());
        }
        if id.as_str().starts_with(BUILTIN_PREFIX) {
            // A stored file with a reserved id is never loaded.
            return Err(not_found());
        }
        if !self.dir.state().map_err(map_fs)? {
            return Err(not_found());
        }
        self.read_pack(id)
    }

    fn save(&self, pack: &LabelPack) -> Result<(), PackError> {
        self.publish(pack, false)
    }

    fn create(&self, pack: &LabelPack) -> Result<(), PackError> {
        self.publish(pack, true)
    }

    fn delete(&self, id: &PackId) -> Result<(), PackError> {
        guard_write(id.as_str())?;
        if !self.dir.state().map_err(map_fs)? {
            return Err(not_found());
        }
        self.dir.remove(id.as_str(), FILE_SUFFIX).map_err(map_fs)
    }

    fn exists(&self, id: &PackId) -> Result<bool, PackError> {
        if BuiltinPacks::is_builtin_id(id.as_str()) {
            return Ok(true);
        }
        if id.as_str().starts_with(BUILTIN_PREFIX) || !self.dir.state().map_err(map_fs)? {
            return Ok(false);
        }
        match std::fs::symlink_metadata(self.dir.file(id.as_str(), FILE_SUFFIX)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(map_fs(FsError::Io(e.kind().to_string()))),
        }
    }
}

// ---- the local binding store (LP-505) -------------------------------------------

/// The file suffix of a binding file.
pub const BINDING_SUFFIX: &str = ".json";
const BINDINGS_FORMAT: &str = "reyin-pack-bindings";
const MAX_BINDING_BYTES: usize = 64 * 1024;
const MAX_ID_CHARS: usize = 128;

/// What a user chose at run time for one pack: the printer of each role and the
/// local template of each member (LP-505). Printer ids and template ids only:
/// no row data, no secret, never exported and never part of the pack file.
///
/// ```
/// use reyin_data::pack::PackBindings;
/// let mut b = PackBindings::new("order-pack");
/// b.printers.insert("shipping".into(), "printer-1".into());
/// let again = PackBindings::parse(&b.to_bytes())?;
/// assert_eq!(again, b);
/// # Ok::<(), reyin_data::pack::PackError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackBindings {
    /// The pack these choices belong to.
    pub pack_id: String,
    /// Role to printer id.
    pub printers: BTreeMap<String, String>,
    /// Member id to template id.
    pub templates: BTreeMap<String, String>,
}

impl PackBindings {
    /// An empty set for `pack_id`.
    #[must_use]
    pub fn new(pack_id: impl Into<String>) -> Self {
        Self {
            pack_id: pack_id.into(),
            printers: BTreeMap::new(),
            templates: BTreeMap::new(),
        }
    }

    /// Strict parse: one object, no unknown field, no duplicate key, ids only.
    ///
    /// # Errors
    /// An `E-PACK-*` code.
    pub fn parse(bytes: &[u8]) -> Result<Self, PackError> {
        use crate::pack::parse::conv;
        use crate::preset::{Bounds, bounded, members, required, str_of};
        use crate::preset_json::{self as json, Json};
        if bytes.len() > MAX_BINDING_BYTES {
            return Err(PackError::new(
                codes::TOO_LARGE,
                "",
                "the file is larger than 64 KiB",
            ));
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| PackError::new(codes::SYNTAX, "", "the file is not valid UTF-8"))?;
        let root = json::parse(text).map_err(|e| {
            PackError::new(
                codes::SYNTAX,
                "",
                format!("{} at byte {}", e.detail, e.offset),
            )
        })?;
        let m = members(
            &root,
            "",
            &["format", "version", "packId", "printers", "templates"],
            false,
        )
        .map_err(conv)?;
        if str_of(required(m, "format", "").map_err(conv)?, "/format").map_err(conv)?
            != BINDINGS_FORMAT
        {
            return Err(PackError::new(
                codes::FORMAT,
                "/format",
                "not a binding file",
            ));
        }
        if !matches!(root.get("version"), Some(Json::Int(1))) {
            return Err(PackError::new(
                codes::VERSION,
                "/version",
                "version is not 1",
            ));
        }
        let pack_id = str_of(required(m, "packId", "").map_err(conv)?, "/packId").map_err(conv)?;
        PackId::new(pack_id)?;
        let id_bounds = Bounds {
            min: 1,
            max: MAX_ID_CHARS,
            min_code: codes::FIELD_TYPE,
            max_code: codes::FIELD_TYPE,
        };
        let read_map = |name: &str, limit: usize| -> Result<BTreeMap<String, String>, PackError> {
            let mut out = BTreeMap::new();
            let Some(Json::Obj(items)) = root.get(name) else {
                return if root.get(name).is_none() {
                    Ok(out)
                } else {
                    Err(PackError::new(
                        codes::FIELD_TYPE,
                        format!("/{name}"),
                        "expected an object",
                    ))
                };
            };
            if items.len() > limit {
                return Err(PackError::new(
                    codes::TOO_LARGE,
                    format!("/{name}"),
                    "too many entries",
                ));
            }
            for (k, v) in items {
                let p = format!("/{name}/{}", segment(k));
                if k.is_empty() || k.chars().count() > 32 {
                    return Err(PackError::new(
                        codes::FIELD_TYPE,
                        p,
                        "key is empty or too long",
                    ));
                }
                let value = bounded(v, &p, &id_bounds).map_err(conv)?;
                if crate::pack::keymat::key_material_shape(value).is_some() {
                    return Err(PackError::new(
                        codes::KEY_MATERIAL,
                        p,
                        "an id looks like key material",
                    ));
                }
                out.insert(k.clone(), value.to_owned());
            }
            Ok(out)
        };
        let printers = read_map("printers", crate::pack::model::MAX_ROLES)?;
        let templates = read_map("templates", crate::pack::model::MAX_MEMBERS)?;
        Ok(Self {
            pack_id: pack_id.to_owned(),
            printers,
            templates,
        })
    }

    /// The file bytes: canonical, ids only.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        use crate::preset::{object, quote};
        let map = |m: &BTreeMap<String, String>| {
            if m.is_empty() {
                "{}".to_owned()
            } else {
                let items: Vec<String> = m
                    .iter()
                    .map(|(k, v)| format!("{}: {}", quote(k), quote(v)))
                    .collect();
                format!("{{ {} }}", items.join(", "))
            }
        };
        let f = vec![
            format!("\"format\": {}", quote(BINDINGS_FORMAT)),
            "\"version\": 1".to_owned(),
            format!("\"packId\": {}", quote(&self.pack_id)),
            format!("\"printers\": {}", map(&self.printers)),
            format!("\"templates\": {}", map(&self.templates)),
        ];
        let mut out = object("", &f);
        out.push('\n');
        out.into_bytes()
    }

    /// Keep only the choices that name a printer and a template that exist now
    /// (LP-505): a stored binding that names an unknown printer or template is
    /// ignored and shown as unbound. Returns the roles and members dropped.
    pub fn retain_known(
        &mut self,
        printer_known: impl Fn(&str) -> bool,
        template_known: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let mut dropped = Vec::new();
        self.printers.retain(|role, id| {
            let keep = printer_known(id);
            if !keep {
                dropped.push(format!("role:{role}"));
            }
            keep
        });
        self.templates.retain(|member, id| {
            let keep = template_known(id);
            if !keep {
                dropped.push(format!("member:{member}"));
            }
            keep
        });
        dropped
    }
}

/// The binding store in one directory (`<data directory>/label-pack-bindings/`).
/// Mode 0700 directory, 0600 files, atomic saves, strictly parsed. Export of a
/// pack never reads it.
///
/// ```no_run
/// use reyin_data::pack::{FsBindingStore, PackBindings};
/// let store = FsBindingStore::new("/var/lib/reyin/label-pack-bindings".into());
/// let mut b = PackBindings::new("order-pack");
/// b.printers.insert("shipping".into(), "printer-1".into());
/// store.save(&b)?;
/// assert_eq!(store.load("order-pack")?, Some(b));
/// # Ok::<(), reyin_data::pack::PackError>(())
/// ```
#[derive(Clone, Debug)]
pub struct FsBindingStore {
    dir: SafeDir,
}

impl FsBindingStore {
    /// A store in `dir`.
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir: SafeDir::new(dir),
        }
    }

    /// The store directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The saved choices for `pack_id`, or `None` when there are none.
    ///
    /// # Errors
    /// The parse error or `E-PACK-IO`.
    pub fn load(&self, pack_id: &str) -> Result<Option<PackBindings>, PackError> {
        let id = PackId::new(pack_id)?;
        if !self.dir.state().map_err(map_fs)? {
            return Ok(None);
        }
        match read_file(
            &self.dir.file(id.as_str(), BINDING_SUFFIX),
            MAX_BINDING_BYTES,
        ) {
            Ok(bytes) => {
                let b = PackBindings::parse(&bytes)?;
                if b.pack_id != id.as_str() {
                    return Err(PackError::new(
                        codes::ID,
                        "/packId",
                        "the pack id inside the file differs from its file name",
                    ));
                }
                Ok(Some(b))
            }
            Err(FsError::NotFound) => Ok(None),
            Err(e) => Err(map_fs(e)),
        }
    }

    /// Save (create or replace) the choices of one pack.
    ///
    /// # Errors
    /// `E-PACK-IO` or `E-PACK-TOO-LARGE`.
    pub fn save(&self, bindings: &PackBindings) -> Result<(), PackError> {
        let id = PackId::new(&bindings.pack_id)?;
        let bytes = bindings.to_bytes();
        // What is written must parse.
        PackBindings::parse(&bytes)?;
        self.dir
            .publish(id.as_str(), BINDING_SUFFIX, &bytes, false, MAX_PACKS)
            .map_err(map_fs)
    }

    /// Delete the choices of one pack.
    ///
    /// # Errors
    /// `E-PACK-IO` (also when there are none).
    pub fn delete(&self, pack_id: &str) -> Result<(), PackError> {
        let id = PackId::new(pack_id)?;
        if !self.dir.state().map_err(map_fs)? {
            return Err(not_found());
        }
        self.dir.remove(id.as_str(), BINDING_SUFFIX).map_err(map_fs)
    }
}
