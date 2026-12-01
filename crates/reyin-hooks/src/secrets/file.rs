//! The owner-only file backend (the preferred store, HK-S3 and HK-S10).

use std::fmt;
use std::path::{Path, PathBuf};

use super::{SecretSet, SecretStoreError};

/// Whether `name` is a valid file name of the store: `[a-z0-9][a-z0-9_.-]{0,63}` without
/// `..` (so no separator, no traversal, no hidden file).
#[must_use]
pub(crate) fn valid_file_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
        })
        && !name.contains("..")
}

/// Parent directory rule: not group- or world-writable, and owned by the running user or root
/// (anyone else could rename the secrets directory away).
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn parent_ok(uid: u32, mode: u32, euid: u32) -> bool {
    mode & 0o022 == 0 && (uid == euid || uid == 0)
}

/// Secrets directory rule: owned by the running user, mode 0700 or stricter.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn dir_ok(uid: u32, mode: u32, euid: u32) -> bool {
    uid == euid && mode & 0o077 == 0
}

/// Secret file rule: owned by the running user, mode 0600 or stricter, one name only (a
/// second hard link would be a second name for the secret).
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn file_ok(uid: u32, mode: u32, nlink: u64, euid: u32) -> bool {
    uid == euid && mode & 0o177 == 0 && nlink == 1
}

/// A directory of secret files, one file per name, one value per line (at most two).
///
/// Unix only; elsewhere [`FileSecrets::open`] returns [`SecretStoreError::Unsupported`].
///
/// **Every read re-checks everything** (HK-S10), not only the first:
///
/// * the parent of the directory is a directory that is not group- or world-writable;
/// * the secrets directory is a real directory (never a symlink), owned by the running
///   user, mode 0700 or stricter;
/// * the file is opened without following a symlink, through the directory just checked, and
///   the checks run on the opened file itself (no gap between check and read): a regular
///   file, owned by the running user, mode 0600 or stricter.
///
/// Anything else is [`SecretStoreError::InsecurePermissions`] and nothing is read. At start
/// the host treats that as fatal (it calls [`FileSecrets::open`] and
/// [`FileSecrets::check`]); later it blocks the connection and reports health.
pub struct FileSecrets {
    dir: PathBuf,
}

impl FileSecrets {
    /// Opens the store at `dir` and checks the directory and its parent.
    ///
    /// # Errors
    ///
    /// [`SecretStoreError::InsecurePermissions`] (fatal at start), [`SecretStoreError::NotFound`]
    /// when the directory does not exist, [`SecretStoreError::Unavailable`] on other I/O
    /// errors, [`SecretStoreError::Unsupported`] off Unix.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self, SecretStoreError> {
        // `..` would make `parent()` name the wrong directory, so the real parent would go
        // unchecked.
        if dir
            .as_ref()
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(SecretStoreError::InsecurePermissions);
        }
        let dir = std::path::absolute(dir.as_ref()).map_err(|_| SecretStoreError::Unavailable)?;
        let store = Self { dir };
        store.open_dir()?;
        Ok(store)
    }

    /// Checks the directory and the file `name` as a read would, without reading it.
    /// `Ok(true)` when the file exists and passes, `Ok(false)` when it does not exist.
    ///
    /// # Errors
    ///
    /// [`SecretStoreError::InsecurePermissions`] and the other errors of [`FileSecrets::get_set`],
    /// except that a missing file is `Ok(false)`.
    pub fn check(&self, name: &str) -> Result<bool, SecretStoreError> {
        match self.open_file(name) {
            Ok(_) => Ok(true),
            Err(SecretStoreError::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Reads and parses the file `name` (blocking).
    ///
    /// # Errors
    ///
    /// [`SecretStoreError::InvalidName`], [`SecretStoreError::NotFound`],
    /// [`SecretStoreError::InsecurePermissions`], the value errors of [`SecretSet::parse`],
    /// [`SecretStoreError::Unavailable`].
    pub fn get_set(&self, name: &str) -> Result<SecretSet, SecretStoreError> {
        use std::io::Read;
        use zeroize::Zeroizing;

        // Two values of the maximum size, a CR and an LF each, and a little room.
        let cap = 2 * (reyin_flow::limits::MAX_SECRET_BYTES + 2) + 1;
        let file = self.open_file(name)?;
        // Allocated at its final size so no growth leaves an unwiped copy behind.
        let mut buf = Zeroizing::new(Vec::with_capacity(cap + 1));
        file.take(u64::try_from(cap + 1).unwrap_or(u64::MAX))
            .read_to_end(&mut buf)
            .map_err(|_| SecretStoreError::Unavailable)?;
        if buf.len() > cap {
            return Err(SecretStoreError::TooLong);
        }
        SecretSet::parse(&buf)
    }
}

impl fmt::Debug for FileSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileSecrets").finish_non_exhaustive()
    }
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::os::unix::fs::MetadataExt;

    use rustix::fs::{Mode, OFlags};
    use rustix::io::Errno;

    use super::{FileSecrets, SecretStoreError, dir_ok, file_ok, parent_ok, valid_file_name};

    fn map_open_error(e: Errno) -> SecretStoreError {
        // A symlink (`LOOP`, `MLINK` on BSD) or a non-directory where a directory is
        // expected (`NOTDIR`) is a policy failure; a missing entry is `NotFound`.
        if e == Errno::NOENT {
            SecretStoreError::NotFound
        } else if matches!(
            e,
            Errno::LOOP | Errno::MLINK | Errno::NOTDIR | Errno::ACCESS | Errno::PERM
        ) {
            SecretStoreError::InsecurePermissions
        } else {
            SecretStoreError::Unavailable
        }
    }

    impl FileSecrets {
        /// Opens the directory itself (no symlink) and runs the directory checks.
        pub(super) fn open_dir(&self) -> Result<File, SecretStoreError> {
            // The parent: a directory that others cannot write to (else they could swap
            // the secrets directory).
            let parent = self
                .dir
                .parent()
                .ok_or(SecretStoreError::InsecurePermissions)?;
            let pm = std::fs::metadata(parent).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => SecretStoreError::NotFound,
                _ => SecretStoreError::Unavailable,
            })?;
            if !pm.is_dir() || !parent_ok(pm.uid(), pm.mode(), rustix::process::geteuid().as_raw())
            {
                return Err(SecretStoreError::InsecurePermissions);
            }
            let fd = rustix::fs::open(
                &self.dir,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(map_open_error)?;
            let dir = File::from(fd);
            let m = dir.metadata().map_err(|_| SecretStoreError::Unavailable)?;
            if !m.is_dir() || !dir_ok(m.uid(), m.mode(), rustix::process::geteuid().as_raw()) {
                return Err(SecretStoreError::InsecurePermissions);
            }
            Ok(dir)
        }

        /// Opens the file `name` through the checked directory and runs the file checks on
        /// the opened file.
        pub(super) fn open_file(&self, name: &str) -> Result<File, SecretStoreError> {
            if !valid_file_name(name) {
                return Err(SecretStoreError::InvalidName);
            }
            let dir = self.open_dir()?;
            let fd = rustix::fs::openat(
                &dir,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(map_open_error)?;
            let file = File::from(fd);
            let m = file.metadata().map_err(|_| SecretStoreError::Unavailable)?;
            let euid = rustix::process::geteuid().as_raw();
            if !m.is_file() || !file_ok(m.uid(), m.mode(), m.nlink(), euid) {
                return Err(SecretStoreError::InsecurePermissions);
            }
            Ok(file)
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use std::fs::File;

    use super::{FileSecrets, SecretStoreError};

    impl FileSecrets {
        pub(super) fn open_dir(&self) -> Result<File, SecretStoreError> {
            let _ = &self.dir;
            Err(SecretStoreError::Unsupported)
        }

        pub(super) fn open_file(&self, _name: &str) -> Result<File, SecretStoreError> {
            Err(SecretStoreError::Unsupported)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u32 = 501;
    const OTHER: u32 = 502;

    #[test]
    fn file_ok_table() {
        // (uid, mode, nlink, expected)
        for (uid, mode, nlink, ok) in [
            (ME, 0o600, 1, true),
            (ME, 0o400, 1, true),
            (ME, 0o200, 1, true),
            (OTHER, 0o600, 1, false),
            (0, 0o600, 1, false), // root-owned is not "the running user"
            (ME, 0o700, 1, false),
            (ME, 0o640, 1, false),
            (ME, 0o604, 1, false),
            (ME, 0o660, 1, false),
            (ME, 0o606, 1, false),
            (ME, 0o600, 2, false),
            (ME, 0o600, 0, false),
        ] {
            assert_eq!(file_ok(uid, mode, nlink, ME), ok, "{uid} {mode:o} {nlink}");
        }
    }

    #[test]
    fn dir_ok_table() {
        for (uid, mode, ok) in [
            (ME, 0o700, true),
            (ME, 0o500, true),
            (OTHER, 0o700, false),
            (0, 0o700, false),
            (ME, 0o710, false),
            (ME, 0o770, false),
            (ME, 0o701, false),
            (ME, 0o707, false),
            (ME, 0o750, false),
        ] {
            assert_eq!(dir_ok(uid, mode, ME), ok, "{uid} {mode:o}");
        }
    }

    #[test]
    fn parent_ok_table() {
        for (uid, mode, ok) in [
            (ME, 0o700, true),
            (ME, 0o755, true),
            (0, 0o755, true),
            (OTHER, 0o755, false),
            (ME, 0o775, false),
            (ME, 0o757, false),
            (ME, 0o777, false),
            (0, 0o777, false),
            (0, 0o1777, false),
        ] {
            assert_eq!(parent_ok(uid, mode, ME), ok, "{uid} {mode:o}");
        }
    }
}
