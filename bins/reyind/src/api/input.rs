//! Inputs by reference (spec section 4, CA-08).
//!
//! A path reference is opened relative to a directory handle, one component at a time,
//! with `O_NOFOLLOW` on every component (a symlink anywhere, in the configured
//! directory's own path included, is refused), `O_NONBLOCK` on the final open so a FIFO
//! cannot hold the daemon, and an `fstat` on the descriptor that must say "regular
//! file". There is no check-then-open step: the descriptor that was opened is the one
//! that is read and hashed, so a link swapped in while the request runs cannot redirect
//! it. The same per-component walk is used on Linux and macOS (it needs no `openat2`
//! and refuses exactly the same things).
//!
//! `input_dirs` is empty by default and path references are refused until it is set.
//! Directories that overlap each other, the data directory, the socket directory or the
//! secrets are refused at startup, so `control.token` and `secrets/` can never be read
//! as a table. Every refusal uses one error shape, so the answer is not an oracle for
//! what exists on disk.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::error::ApiError;

/// Largest inline input (flow documents, mapping presets).
pub const MAX_INLINE_BYTES: usize = 32 * 1024;
/// Largest file read through a path reference (the registry limit of 64 MiB).
pub const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
/// Longest path accepted.
pub const MAX_PATH_BYTES: usize = 4096;
/// Longest single path component (`NAME_MAX`).
const MAX_COMPONENT_BYTES: usize = 255;

/// An input reference: exactly one of a path or inline text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputRef {
    /// `{"path": "/abs/file.csv"}` (CA-08).
    Path(String),
    /// `{"inline": "<utf-8 text>"}`, at most [`MAX_INLINE_BYTES`].
    Inline(String),
}

impl InputRef {
    /// Parse the JSON form.
    ///
    /// # Errors
    /// `-32602` unless the value is an object with exactly one member, `path` or
    /// `inline`, a string within its limit.
    pub fn parse(value: &Value) -> Result<Self, ApiError> {
        let bad = || {
            ApiError::param(
                "source",
                "invalid_input_ref",
                "expected exactly one of path or inline",
            )
        };
        let object = value.as_object().ok_or_else(bad)?;
        if object.len() != 1 {
            return Err(bad());
        }
        match (object.get("path"), object.get("inline")) {
            (Some(Value::String(p)), None) if p.len() <= MAX_PATH_BYTES => {
                Ok(Self::Path(p.clone()))
            }
            (None, Some(Value::String(t))) if t.len() <= MAX_INLINE_BYTES => {
                Ok(Self::Inline(t.clone()))
            }
            _ => Err(bad()),
        }
    }
}

/// Why an input was not delivered. The API maps every variant but `TooLarge` to the
/// one `-32014` shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputError {
    /// No `input_dirs`, or the path is outside them.
    NotAllowed,
    /// Syntax, symlink, not a regular file, unreadable.
    Rejected,
    /// Larger than the limit.
    TooLarge,
}

impl From<InputError> for ApiError {
    fn from(e: InputError) -> Self {
        match e {
            InputError::NotAllowed | InputError::Rejected => ApiError::input_rejected(),
            InputError::TooLarge => ApiError::limit("the input is larger than the limit"),
        }
    }
}

/// The bytes of an input and its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputData {
    /// The content.
    pub bytes: Vec<u8>,
    /// SHA-256, lowercase hex.
    pub sha256: String,
}

/// A regular file opened through the walk, not yet read.
#[derive(Debug)]
pub struct OpenedInput {
    file: File,
    size: u64,
}

impl OpenedInput {
    /// Size reported by `fstat` on the opened descriptor.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Read the whole file through the same descriptor and hash it.
    ///
    /// # Errors
    /// [`InputError::TooLarge`] over `max` (also when the file grew while reading),
    /// [`InputError::Rejected`] on a read error.
    pub fn read_all(self, max: u64) -> Result<InputData, InputError> {
        if self.size > max {
            return Err(InputError::TooLarge);
        }
        let mut bytes = Vec::with_capacity(
            usize::try_from(self.size.min(max))
                .unwrap_or(0)
                .min(1 << 20),
        );
        let read = self
            .file
            .take(max.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| InputError::Rejected)?;
        if u64::try_from(read).unwrap_or(u64::MAX) > max {
            return Err(InputError::TooLarge);
        }
        Ok(InputData {
            sha256: hex(&Sha256::digest(&bytes)),
            bytes,
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Why a configured directory list is refused at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputDirsError {
    /// An entry is not an absolute path made of plain names.
    NotAbsolute,
    /// An entry is the filesystem root.
    Root,
    /// An entry does not exist or is not a directory.
    Missing,
    /// An entry is not its own canonical path (a symlink or a dot component in it).
    NotCanonical,
    /// Two entries are equal or one contains the other.
    Overlap,
    /// An entry contains, equals or lies inside a protected directory (data, secrets,
    /// socket).
    Protected,
}

impl std::fmt::Display for InputDirsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotAbsolute => "an input directory must be an absolute path of plain names",
            Self::Root => "the filesystem root cannot be an input directory",
            Self::Missing => "an input directory does not exist or is not a directory",
            Self::NotCanonical => {
                "an input directory must be written as its canonical path (no symbolic link, no . or ..)"
            }
            Self::Overlap => "input directories must not overlap each other",
            Self::Protected => {
                "an input directory must not overlap the data, secrets or socket directory"
            }
        })
    }
}

impl std::error::Error for InputDirsError {}

/// The configured input directories (empty by default).
#[derive(Debug, Clone, Default)]
pub struct InputDirs {
    dirs: Vec<Vec<String>>,
    /// `(device, inode)` of every protected path that existed at startup. A directory
    /// walked, or a file opened, with one of these identities is refused, whatever name
    /// reached it (firmlink, bind mount, hard link).
    protected_ids: std::collections::HashSet<FileId>,
}

/// `(st_dev, st_ino)`.
type FileId = (u64, u64);

fn meta_id(meta: &std::fs::Metadata) -> FileId {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

fn id_of(path: &Path) -> Option<FileId> {
    std::fs::metadata(path).ok().map(|m| meta_id(&m))
}

/// The identities of every prefix of `path` that exists, from `/` down (an
/// intermediate firmlink or mount point keeps its own, so the chain does not depend on
/// the spelling of the path).
fn chain_ids(path: &Path) -> Vec<FileId> {
    let mut out = Vec::new();
    let mut prefix = PathBuf::new();
    for c in path.components() {
        prefix.push(c);
        if let Some(id) = id_of(&prefix) {
            out.push(id);
        }
    }
    out
}

/// The spellings of a protected path: absolute, and with symlinks resolved (of the path
/// or of its nearest existing ancestor).
fn path_forms(path: &Path) -> Vec<PathBuf> {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut forms = vec![abs.clone()];
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut probe = abs;
    loop {
        if let Ok(real) = std::fs::canonicalize(&probe) {
            let mut full = real;
            for part in tail.iter().rev() {
                full.push(part);
            }
            forms.push(full);
            break;
        }
        match (
            probe.file_name().map(std::ffi::OsStr::to_owned),
            probe.parent(),
        ) {
            (Some(name), Some(parent)) => {
                tail.push(name);
                probe = parent.to_path_buf();
            }
            _ => break,
        }
    }
    forms
}

fn name_eq(a: &str, b: &str) -> bool {
    // macOS volumes are case-insensitive by default.
    if cfg!(target_os = "macos") {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Plain-name components of an absolute path; `None` for anything else.
fn components(path: &Path) -> Option<Vec<String>> {
    use std::path::Component;
    let mut out = Vec::new();
    let mut absolute = false;
    for c in path.components() {
        match c {
            Component::RootDir => absolute = true,
            Component::Normal(name) => out.push(name.to_str()?.to_owned()),
            _ => return None,
        }
    }
    absolute.then_some(out)
}

fn is_prefix(a: &[String], b: &[String]) -> bool {
    a.len() <= b.len() && a.iter().zip(b).all(|(x, y)| name_eq(x, y))
}

fn related(a: &[String], b: &[String]) -> bool {
    is_prefix(a, b) || is_prefix(b, a)
}

/// Every form a protected path can take: absolute lexical, and canonical (of the path or
/// of its nearest existing ancestor plus the rest, because the directory may not exist
/// yet).
fn protected_forms(path: &Path) -> Vec<Vec<String>> {
    let mut forms = Vec::new();
    if let Some(c) = std::path::absolute(path).ok().and_then(|p| components(&p)) {
        forms.push(c);
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut probe = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    loop {
        if let Ok(real) = std::fs::canonicalize(&probe) {
            let mut full = real;
            for part in tail.iter().rev() {
                full.push(part);
            }
            if let Some(c) = components(&full) {
                forms.push(c);
            }
            break;
        }
        match (
            probe.file_name().map(std::ffi::OsStr::to_owned),
            probe.parent(),
        ) {
            (Some(name), Some(parent)) => {
                tail.push(name);
                probe = parent.to_path_buf();
            }
            _ => break,
        }
    }
    forms
}

impl InputDirs {
    /// No directories: every path reference is refused (the default).
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Validate `dirs` and `protected` (the data directory, the socket directory, the
    /// secrets directory).
    ///
    /// # Errors
    /// The first [`InputDirsError`] found.
    pub fn new(dirs: &[PathBuf], protected: &[PathBuf]) -> Result<Self, InputDirsError> {
        let mut parsed: Vec<Vec<String>> = Vec::new();
        for dir in dirs {
            let comps = components(dir).ok_or(InputDirsError::NotAbsolute)?;
            if comps.is_empty() {
                return Err(InputDirsError::Root);
            }
            let canonical = std::fs::canonicalize(dir).map_err(|_| InputDirsError::Missing)?;
            if !canonical.is_dir() {
                return Err(InputDirsError::Missing);
            }
            if components(&canonical).as_deref() != Some(comps.as_slice())
                || dir
                    .as_os_str()
                    .to_str()
                    .is_none_or(|s| s.contains("//") || s.contains("/./"))
            {
                return Err(InputDirsError::NotCanonical);
            }
            parsed.push(comps);
        }
        let ids: Vec<(FileId, Vec<FileId>)> = parsed
            .iter()
            .map(|c| {
                let path = std::iter::once("/".to_owned())
                    .chain(c.iter().cloned())
                    .collect::<PathBuf>();
                let chain = chain_ids(&path);
                (chain.last().copied().unwrap_or((0, 0)), chain)
            })
            .collect();
        for (i, a) in parsed.iter().enumerate() {
            let (self_a, chain_a) = &ids[i];
            let overlaps = |j: usize| {
                let (self_b, chain_b) = &ids[j];
                related(a, &parsed[j]) || chain_a.contains(self_b) || chain_b.contains(self_a)
            };
            if (i + 1..parsed.len()).any(overlaps) {
                return Err(InputDirsError::Overlap);
            }
        }
        // Protected paths: by name (also when they do not exist yet) and by identity.
        let mut protected_ids = std::collections::HashSet::new();
        for p in protected {
            for form in protected_forms(p) {
                if parsed.iter().any(|d| related(d, &form)) {
                    return Err(InputDirsError::Protected);
                }
            }
            let self_p = id_of(p);
            let chains: Vec<Vec<FileId>> = path_forms(p).iter().map(|f| chain_ids(f)).collect();
            for (self_d, chain_d) in &ids {
                let contains_protected = chains.iter().any(|c| c.contains(self_d));
                let inside_protected = self_p.is_some_and(|id| chain_d.contains(&id));
                if contains_protected || inside_protected {
                    return Err(InputDirsError::Protected);
                }
            }
            if let Some(id) = self_p {
                protected_ids.insert(id);
            }
        }
        Ok(Self {
            dirs: parsed,
            protected_ids,
        })
    }

    /// True when no directory is configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty()
    }

    /// Open `path` (CA-08).
    ///
    /// # Errors
    /// [`InputError::NotAllowed`] with no directories or outside them,
    /// [`InputError::Rejected`] for a malformed path, a symlink anywhere, a missing or
    /// non-regular file, [`InputError::TooLarge`] above `max`.
    pub fn open(&self, path: &str, max: u64) -> Result<OpenedInput, InputError> {
        if self.dirs.is_empty() {
            return Err(InputError::NotAllowed);
        }
        let comps = split_strict(path)?;
        let root = self
            .dirs
            .iter()
            .find(|d| is_prefix(d, &comps))
            .ok_or(InputError::NotAllowed)?;
        let rest = comps.get(root.len()..).unwrap_or_default();
        if rest.is_empty() {
            return Err(InputError::Rejected);
        }
        let opened = walk(root, rest, &self.protected_ids)?;
        if opened.size > max {
            return Err(InputError::TooLarge);
        }
        Ok(opened)
    }
}

/// Split an absolute path on `/` with no leniency: no empty, `.` or `..` component, no
/// trailing slash, no NUL, bounded lengths.
fn split_strict(path: &str) -> Result<Vec<String>, InputError> {
    if path.len() > MAX_PATH_BYTES || path.contains('\0') {
        return Err(InputError::Rejected);
    }
    let rest = path.strip_prefix('/').ok_or(InputError::Rejected)?;
    let mut out = Vec::new();
    for part in rest.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.len() > MAX_COMPONENT_BYTES {
            return Err(InputError::Rejected);
        }
        out.push(part.to_owned());
    }
    Ok(out)
}

#[cfg(unix)]
fn walk(
    root: &[String],
    rest: &[String],
    protected: &std::collections::HashSet<FileId>,
) -> Result<OpenedInput, InputError> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::os::fd::OwnedFd;
    let dir_flags =
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY;
    let (last, parents) = rest.split_last().ok_or(InputError::Rejected)?;
    let mut current = open("/", dir_flags, Mode::empty()).map_err(|_| InputError::Rejected)?;
    for name in root.iter().chain(parents) {
        let next = openat(&current, name.as_str(), dir_flags, Mode::empty())
            .map_err(|_| InputError::Rejected)?;
        // Identity of the directory actually entered, not of its name.
        let dir = File::from(next);
        let meta = dir.metadata().map_err(|_| InputError::Rejected)?;
        if protected.contains(&meta_id(&meta)) {
            return Err(InputError::Rejected);
        }
        current = OwnedFd::from(dir);
    }
    let fd = openat(
        &current,
        last.as_str(),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|_| InputError::Rejected)?;
    let file = File::from(fd);
    let meta = file.metadata().map_err(|_| InputError::Rejected)?;
    if !meta.is_file() || protected.contains(&meta_id(&meta)) {
        return Err(InputError::Rejected);
    }
    Ok(OpenedInput {
        size: meta.len(),
        file,
    })
}

#[cfg(not(unix))]
fn walk(
    _root: &[String],
    _rest: &[String],
    _protected: &std::collections::HashSet<FileId>,
) -> Result<OpenedInput, InputError> {
    Err(InputError::NotAllowed)
}

/// The data of an inline input.
///
/// # Errors
/// Never in practice; the signature matches the file path.
pub fn inline_data(text: String) -> Result<InputData, ApiError> {
    let bytes = text.into_bytes();
    Ok(InputData {
        sha256: hex(&Sha256::digest(&bytes)),
        bytes,
    })
}
