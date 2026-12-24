//! The file preset store (feature `fs`; spec F2-040 to F2-044).
//!
//! Layout: one file `<id>.reyin-mapping.json` per preset in one directory.
//! Nothing else is searched. Rules enforced here:
//!
//! * **No path from ids.** A file name is built only from a validated
//!   [`PresetId`] (`[a-z0-9-]`), so no separator, `..` or absolute path can
//!   come from an id or from the file's own `id` field.
//! * **No symbolic links.** The store directory itself, and every file read,
//!   replaced or deleted, must be a real directory or a regular file. On Unix
//!   files are opened with `O_NOFOLLOW | O_NONBLOCK` and checked again on the
//!   open descriptor, so a link or FIFO swapped in after the check is refused.
//! * **Owner only.** On Unix the directory is created with mode 0700 and files
//!   with 0600; on Windows the per-user default ACL applies.
//! * **Atomic saves.** A temporary file in the same directory is written,
//!   flushed to disk, then renamed over the target; a crash leaves the old
//!   file or the new one, never a partial file. Stray temporary files are
//!   never listed or loaded.
//! * **Bounded.** At most 1,000 directory entries are read and 256 KiB per
//!   file; a directory over the bound is an error, never a silent partial
//!   list (the OS order is arbitrary).
//! * **Directory permissions.** On Unix an existing store directory that is
//!   writable by group or others is refused (`E-PRESET-IO`): another local user
//!   could plant or replace presets. Ownership is not checked (that needs the
//!   effective uid, which std does not expose without `unsafe`); the hosts'
//!   default data directory is per-user on Unix and macOS but is
//!   `%ProgramData%\Reyin` on Windows (see F2-040), where the directory ACL is
//!   the host's responsibility.
//! * **Windows residual risk (accepted, S-7).** `O_NOFOLLOW` does not exist
//!   there: a link is refused by a `symlink_metadata` check before the open, so
//!   a process that can write the store directory can race it. The store
//!   directory must be writable only by the user (per-user ACL, F2-041).
//! * **Stale temporary files.** A crash can leave `.<id>.<pid>.<n>.tmp`; a save
//!   removes such files older than a day, and they never count toward the
//!   1,000-preset bound (only preset-named files do; the raw directory read is
//!   capped at 10,000 entries).
//! * **No secrets, no paths in errors.** Errors carry the I/O error kind only.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{PresetError, codes};
use crate::mapping::MappingPreset;
use crate::preset::{FILE_SUFFIX, MAX_PRESET_BYTES};
use crate::store::{
    ImportOptions, MAX_STORE_ENTRIES, PresetId, PresetStore, PresetSummary, exists, import_preset,
    not_found, too_many,
};

/// A preset store in one directory.
///
/// ```no_run
/// use reyin_data::{FsPresetStore, MappingPreset, PresetId, PresetStore};
/// let store = FsPresetStore::new("/var/lib/reyin/mapping-presets".into());
/// store.save(&MappingPreset::new("orders", "Orders"))?;
/// let p = store.load(&PresetId::new("orders")?)?;
/// # Ok::<(), reyin_data::PresetError>(())
/// ```
#[derive(Clone, Debug)]
pub struct FsPresetStore {
    dir: PathBuf,
}

/// Most directory entries read in one pass (temporary and foreign files included).
const RAW_ENTRY_CAP: usize = 10_000;
/// Temporary files older than this are leftovers of a crash.
const STALE_TEMP_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

fn io(e: &std::io::Error) -> PresetError {
    // The kind only: the OS message can carry a path (F1-088).
    PresetError::new(codes::PRESET_IO, "", format!("I/O error: {}", e.kind()))
}

fn io_msg(detail: &'static str) -> PresetError {
    PresetError::new(codes::PRESET_IO, "", detail)
}

#[cfg(unix)]
fn nofollow(opts: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    // Refuse a symbolic link at the last component and never block on a FIFO.
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
}

#[cfg(not(unix))]
fn nofollow(_opts: &mut OpenOptions) {}

impl FsPresetStore {
    /// A store in `dir`. Nothing is touched until the first call; the
    /// directory is created (0700 on Unix) by the first save.
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The store directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_of(&self, id: &PresetId) -> PathBuf {
        self.dir.join(format!("{id}{FILE_SUFFIX}"))
    }

    /// `Ok(true)` for an existing real directory, `Ok(false)` for none, an
    /// error for a symbolic link or anything that is not a directory.
    fn dir_state(&self) -> Result<bool, PresetError> {
        match fs::symlink_metadata(&self.dir) {
            Ok(m) if m.file_type().is_dir() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if m.permissions().mode() & 0o022 != 0 {
                        return Err(io_msg("the store directory is writable by others"));
                    }
                }
                Ok(true)
            }
            Ok(_) => Err(io_msg("the store path is not a plain directory")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io(&e)),
        }
    }

    fn ensure_dir(&self) -> Result<(), PresetError> {
        if self.dir_state()? {
            return Ok(());
        }
        if let Some(parent) = self.dir.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| io(&e))?;
        }
        #[cfg_attr(not(unix), allow(unused_mut, reason = "the mode is set on Unix only"))]
        let mut b = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        match b.create(&self.dir) {
            Ok(()) => Ok(()),
            // Lost a race with another creator: it must still be a real directory.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => self.dir_state().map(|_| ()),
            Err(e) => Err(io(&e)),
        }
    }

    /// Read a regular file, at most 256 KiB, never through a symbolic link.
    fn read_file(path: &Path) -> Result<Vec<u8>, PresetError> {
        let meta = fs::symlink_metadata(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                not_found()
            } else {
                io(&e)
            }
        })?;
        if !meta.file_type().is_file() {
            return Err(io_msg("not a regular file (symbolic links are refused)"));
        }
        if meta.len() > MAX_PRESET_BYTES as u64 {
            return Err(PresetError::new(
                codes::PRESET_TOO_LARGE,
                "",
                "the file is larger than 256 KiB",
            ));
        }
        let mut o = OpenOptions::new();
        o.read(true);
        nofollow(&mut o);
        let file = o.open(path).map_err(|e| io(&e))?;
        // Check again on the descriptor we actually hold.
        let held = file.metadata().map_err(|e| io(&e))?;
        if !held.is_file() {
            return Err(io_msg("not a regular file (symbolic links are refused)"));
        }
        let mut buf = Vec::new();
        file.take(MAX_PRESET_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .map_err(|e| io(&e))?;
        if buf.len() > MAX_PRESET_BYTES {
            return Err(PresetError::new(
                codes::PRESET_TOO_LARGE,
                "",
                "the file is larger than 256 KiB",
            ));
        }
        Ok(buf)
    }

    /// Ids (file stems) of the preset-named files, sorted. At most
    /// [`RAW_ENTRY_CAP`] directory entries are read, and only preset-named
    /// files count toward [`MAX_STORE_ENTRIES`]; a bigger directory is an
    /// error: the OS order is arbitrary, so a cut-off list would be too.
    fn stems(&self) -> Result<Vec<String>, PresetError> {
        let rd = fs::read_dir(&self.dir).map_err(|e| io(&e))?;
        let mut stems = Vec::new();
        let mut seen = 0usize;
        for entry in rd {
            seen += 1;
            if seen > RAW_ENTRY_CAP {
                return Err(too_many());
            }
            let entry = entry.map_err(|e| io(&e))?;
            let name = entry.file_name();
            if let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(FILE_SUFFIX)) {
                if stems.len() >= MAX_STORE_ENTRIES {
                    return Err(too_many());
                }
                stems.push(stem.to_owned());
            }
        }
        stems.sort();
        Ok(stems)
    }

    /// Remove temporary files of crashed saves older than a day (S-6).
    fn sweep_stale_temps(&self) {
        let Ok(rd) = fs::read_dir(&self.dir) else {
            return;
        };
        let now = std::time::SystemTime::now();
        for entry in rd.take(RAW_ENTRY_CAP).flatten() {
            let name = entry.file_name();
            let Some(n) = name.to_str() else { continue };
            if !(n.starts_with('.') && n.ends_with(".tmp")) {
                continue;
            }
            let Ok(m) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            let old = m
                .modified()
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age >= STALE_TEMP_AGE);
            if m.file_type().is_file() && old {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    fn read_preset(&self, id: &PresetId) -> Result<MappingPreset, PresetError> {
        let bytes = Self::read_file(&self.path_of(id))?;
        let p = MappingPreset::parse(&bytes)?;
        // The file's own id never decides where it lives (import rules).
        if p.id != id.as_str() {
            return Err(PresetError::new(
                codes::PRESET_ID,
                "/id",
                "the id inside the file differs from its file name",
            ));
        }
        Ok(p)
    }

    /// Import a preset from an explicit path (F2-040): the file is read like a
    /// store file (regular, not a link, at most 256 KiB), parsed strictly and
    /// written to this store in canonical form. See [`import_preset`].
    ///
    /// # Errors
    /// As [`import_preset`] and the read errors.
    pub fn import_file(
        &self,
        path: &Path,
        opts: &ImportOptions,
    ) -> Result<MappingPreset, PresetError> {
        let bytes = Self::read_file(path)?;
        import_preset(self, &bytes, opts)
    }

    /// Write the temporary file of a save and flush it to disk.
    fn write_temp(&self, id: &PresetId, bytes: &[u8]) -> Result<PathBuf, PresetError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .dir
            .join(format!(".{id}.{}.{n}.tmp", std::process::id()));
        let mut o = OpenOptions::new();
        // `create_new` is O_EXCL: it also refuses a planted symbolic link.
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f: File = o.open(&tmp).map_err(|e| io(&e))?;
        let written = f.write_all(bytes).and_then(|()| f.sync_all());
        drop(f);
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(io(&e));
        }
        Ok(tmp)
    }

    /// Write the preset in canonical form. `create_only`: the final step is
    /// a hard link, which fails when the target exists, so of several
    /// concurrent creators exactly one wins and nothing is replaced (S-1);
    /// otherwise the temporary file is renamed over the target.
    fn publish(&self, preset: &MappingPreset, create_only: bool) -> Result<(), PresetError> {
        // Validate by a canonical round trip; write the canonical bytes.
        let candidate = preset.to_bytes();
        if candidate.len() > MAX_PRESET_BYTES {
            return Err(PresetError::new(
                codes::PRESET_TOO_LARGE,
                "",
                "the preset is larger than 256 KiB",
            ));
        }
        let canonical = MappingPreset::parse(&candidate)?;
        let id = PresetId::new(&canonical.id)?;
        let bytes = canonical.to_bytes();
        self.ensure_dir()?;
        self.sweep_stale_temps();
        let target = self.path_of(&id);
        match fs::symlink_metadata(&target) {
            Ok(m) if m.file_type().is_file() => {
                if create_only {
                    return Err(exists());
                }
            }
            Ok(_) => {
                return Err(io_msg(
                    "refusing to replace something that is not a regular file",
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if self.stems()?.len() >= MAX_STORE_ENTRIES {
                    return Err(too_many());
                }
            }
            Err(e) => return Err(io(&e)),
        }
        let tmp = self.write_temp(&id, &bytes)?;
        let published = if create_only {
            let r = fs::hard_link(&tmp, &target);
            let _ = fs::remove_file(&tmp);
            r.map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    exists()
                } else {
                    io(&e)
                }
            })
        } else {
            fs::rename(&tmp, &target).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                io(&e)
            })
        };
        published?;
        self.sync_dir();
        Ok(())
    }

    fn sync_dir(&self) {
        #[cfg(unix)]
        if let Ok(d) = File::open(&self.dir) {
            let _ = d.sync_all();
        }
    }
}

impl PresetStore for FsPresetStore {
    fn list(&self) -> Result<Vec<PresetSummary>, PresetError> {
        if !self.dir_state()? {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for stem in self.stems()? {
            let summary = match PresetId::new(&stem) {
                // A file name is attacker-chosen: never show it raw (S-4).
                Err(e) => PresetSummary::invalid(crate::preset::segment(&stem), e),
                Ok(id) => match self.read_preset(&id) {
                    Ok(p) => PresetSummary::of(&p),
                    Err(e) => PresetSummary::invalid(&stem, e),
                },
            };
            out.push(summary);
        }
        Ok(out)
    }

    fn load(&self, id: &PresetId) -> Result<MappingPreset, PresetError> {
        if !self.dir_state()? {
            return Err(not_found());
        }
        self.read_preset(id)
    }

    fn save(&self, preset: &MappingPreset) -> Result<(), PresetError> {
        self.publish(preset, false)
    }

    fn create(&self, preset: &MappingPreset) -> Result<(), PresetError> {
        self.publish(preset, true)
    }

    fn delete(&self, id: &PresetId) -> Result<(), PresetError> {
        if !self.dir_state()? {
            return Err(not_found());
        }
        let path = self.path_of(id);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_file() => fs::remove_file(&path).map_err(|e| io(&e)),
            Ok(_) => Err(io_msg("not a regular file (symbolic links are refused)")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(not_found()),
            Err(e) => Err(io(&e)),
        }
    }

    fn exists(&self, id: &PresetId) -> Result<bool, PresetError> {
        if !self.dir_state()? {
            return Ok(false);
        }
        match fs::symlink_metadata(self.path_of(id)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io(&e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "reyin-data-fs-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn crash_between_temp_write_and_rename_keeps_the_old_file() {
        // ST-01: simulate the crash by stopping after the temporary file.
        let dir = scratch("crash");
        let store = FsPresetStore::new(dir.join("presets"));
        let mut p = MappingPreset::new("keep", "Old name");
        store.save(&p).unwrap();
        p.name = "New name".into();
        let id = PresetId::new("keep").unwrap();
        let tmp = store.write_temp(&id, &p.to_bytes()).unwrap();
        assert!(tmp.exists());
        // The old file is intact; the temporary file is neither listed nor loaded.
        assert_eq!(store.load(&id).unwrap().name, "Old name");
        let list = store.list().unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].error.is_none());
        fs::remove_dir_all(&dir).unwrap();
    }
}
