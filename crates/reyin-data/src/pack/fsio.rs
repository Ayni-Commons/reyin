//! Safe file access shared by the pack store and the binding store (LP-500, LP-505).
//!
//! The rules are those of the mapping preset store (F2-040 to F2-044): a file
//! name is built only from a validated id; the directory and every file read,
//! replaced or deleted must be a real directory or a regular file (opened with
//! `O_NOFOLLOW | O_NONBLOCK` on Unix and checked again on the open descriptor);
//! the directory is created 0700 and files 0600; saves are atomic (a temporary
//! file in the same directory, flushed, then renamed or hard-linked); a
//! directory that others can write is refused; at most 10,000 directory
//! entries are read. Errors carry the I/O error kind only, never a path.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A failure of the file layer, mapped by each store to its own error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FsError {
    /// An I/O error: its kind only.
    Io(String),
    /// A symbolic link, a FIFO or anything else that is not a regular file.
    NotRegular,
    /// The store path is not a plain directory.
    NotDir,
    /// The directory is accessible by group or others (mode must be 0700).
    // Only the Unix mode check builds it. Windows has no such check yet: a store folder there
    // has whatever access list it inherits.
    #[cfg_attr(
        not(unix),
        allow(dead_code, reason = "built by the Unix mode check only")
    )]
    DirWritable,
    /// The file is larger than the limit.
    TooLarge,
    /// The file does not exist.
    NotFound,
    /// A create-only publish found the target.
    Exists,
    /// More directory entries than the bound.
    TooMany,
}

fn io(e: &std::io::Error) -> FsError {
    FsError::Io(e.kind().to_string())
}

#[cfg(unix)]
fn nofollow(opts: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
}

// Windows has no `O_NOFOLLOW`: a link is not refused at open there yet (the file's type is
// checked on the handle, which follows a link).
#[cfg(not(unix))]
fn nofollow(_opts: &mut OpenOptions) {}

/// Most directory entries read in one pass.
pub(crate) const RAW_ENTRY_CAP: usize = 10_000;
const STALE_TEMP_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// A directory used as a store.
#[derive(Clone, Debug)]
pub(crate) struct SafeDir {
    dir: PathBuf,
}

/// Read a regular file of at most `max` bytes, never through a symbolic link.
pub(crate) fn read_file(path: &Path, max: usize) -> Result<Vec<u8>, FsError> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            FsError::NotFound
        } else {
            io(&e)
        }
    })?;
    if !meta.file_type().is_file() {
        return Err(FsError::NotRegular);
    }
    if meta.len() > max as u64 {
        return Err(FsError::TooLarge);
    }
    let mut o = OpenOptions::new();
    o.read(true);
    nofollow(&mut o);
    let file = o.open(path).map_err(|e| io(&e))?;
    // Check again on the descriptor we actually hold.
    if !file.metadata().map_err(|e| io(&e))?.is_file() {
        return Err(FsError::NotRegular);
    }
    let mut buf = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| io(&e))?;
    if buf.len() > max {
        return Err(FsError::TooLarge);
    }
    Ok(buf)
}

impl SafeDir {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.dir
    }

    /// `Ok(true)` for an existing real directory, `Ok(false)` for none.
    pub(crate) fn state(&self) -> Result<bool, FsError> {
        match fs::symlink_metadata(&self.dir) {
            Ok(m) if m.file_type().is_dir() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if m.permissions().mode() & 0o077 != 0 {
                        return Err(FsError::DirWritable);
                    }
                }
                Ok(true)
            }
            Ok(_) => Err(FsError::NotDir),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io(&e)),
        }
    }

    pub(crate) fn ensure(&self) -> Result<(), FsError> {
        if self.state()? {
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
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => self.state().map(|_| ()),
            Err(e) => Err(io(&e)),
        }
    }

    /// The stems of the files that end with `suffix`, sorted. At most
    /// [`RAW_ENTRY_CAP`] entries are read and at most `max` stems returned; a
    /// bigger directory is an error, because the OS order is arbitrary.
    pub(crate) fn stems(&self, suffix: &str, max: usize) -> Result<Vec<String>, FsError> {
        let rd = fs::read_dir(&self.dir).map_err(|e| io(&e))?;
        let mut stems = Vec::new();
        for (seen, entry) in rd.enumerate() {
            if seen + 1 > RAW_ENTRY_CAP {
                return Err(FsError::TooMany);
            }
            let entry = entry.map_err(|e| io(&e))?;
            let name = entry.file_name();
            if let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(suffix)) {
                if stems.len() >= max {
                    return Err(FsError::TooMany);
                }
                stems.push(stem.to_owned());
            }
        }
        stems.sort();
        Ok(stems)
    }

    /// Remove temporary files of crashed saves older than a day.
    pub(crate) fn sweep_stale_temps(&self) {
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

    fn write_temp(&self, stem: &str, bytes: &[u8]) -> Result<PathBuf, FsError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .dir
            .join(format!(".{stem}.{}.{n}.tmp", std::process::id()));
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

    /// Write `bytes` to `<stem><suffix>` atomically. With `create_only` the
    /// final step is a hard link, which fails when the target exists, so of
    /// several concurrent creators exactly one wins and nothing is replaced.
    /// `max_entries` bounds a new file (the caller counts existing ones).
    pub(crate) fn publish(
        &self,
        stem: &str,
        suffix: &str,
        bytes: &[u8],
        create_only: bool,
        max_entries: usize,
    ) -> Result<(), FsError> {
        self.ensure()?;
        self.sweep_stale_temps();
        let target = self.dir.join(format!("{stem}{suffix}"));
        match fs::symlink_metadata(&target) {
            Ok(m) if m.file_type().is_file() => {
                if create_only {
                    return Err(FsError::Exists);
                }
            }
            Ok(_) => return Err(FsError::NotRegular),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if self.stems(suffix, usize::MAX)?.len() >= max_entries {
                    return Err(FsError::TooMany);
                }
            }
            Err(e) => return Err(io(&e)),
        }
        let tmp = self.write_temp(stem, bytes)?;
        let published = if create_only {
            let r = fs::hard_link(&tmp, &target);
            let _ = fs::remove_file(&tmp);
            r.map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    FsError::Exists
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
        #[cfg(unix)]
        if let Ok(d) = File::open(&self.dir) {
            let _ = d.sync_all();
        }
        Ok(())
    }

    /// Delete `<stem><suffix>` (a regular file only).
    pub(crate) fn remove(&self, stem: &str, suffix: &str) -> Result<(), FsError> {
        let target = self.dir.join(format!("{stem}{suffix}"));
        let m = fs::symlink_metadata(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound
            } else {
                io(&e)
            }
        })?;
        if !m.file_type().is_file() {
            return Err(FsError::NotRegular);
        }
        fs::remove_file(&target).map_err(|e| io(&e))
    }

    pub(crate) fn file(&self, stem: &str, suffix: &str) -> PathBuf {
        self.dir.join(format!("{stem}{suffix}"))
    }
}
