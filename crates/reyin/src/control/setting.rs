//! Where a host reads the control directory of the service-user mode from (CA-31).

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use reyin_model::Error;

use super::error::usage;

/// The environment variable that names the control directory of the service mode.
pub const CONTROL_DIR_ENV: &str = "REYIN_CONTROL_DIR";

/// Read a control directory setting (the value of `--control-dir` or of
/// [`CONTROL_DIR_ENV`]).
///
/// `None` is "not set": the default mode applies and the service mode is never tried. A value
/// that is set must be usable: an empty value or a relative path is a usage error, never a
/// quiet fall back to the default mode.
///
/// # Errors
/// Usage class when the value is empty, relative or has `.` or `..` parts.
pub fn control_dir_setting(value: Option<&OsStr>) -> Result<Option<PathBuf>, Error> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_empty() {
        return Err(usage(
            "the control directory is set but empty; give an absolute path, or leave it unset for the default mode",
        ));
    }
    let path = PathBuf::from(value);
    clean_absolute(&path)?;
    Ok(Some(path))
}

/// The path must be absolute and made of names only (no `.`, no `..`), so the lexical
/// ancestors that are checked are the real ancestors.
pub(crate) fn clean_absolute(path: &Path) -> Result<(), Error> {
    let mut parts = path.components();
    let absolute = parts.next() == Some(Component::RootDir);
    if !absolute || !parts.all(|c| matches!(c, Component::Normal(_))) || path.parent().is_none() {
        return Err(usage(
            "the control directory must be an absolute path without . or .. parts",
        ));
    }
    Ok(())
}
