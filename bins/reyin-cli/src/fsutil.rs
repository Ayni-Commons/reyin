//! Small filesystem helpers shared by the service and content commands.

use std::path::Path;

use crate::parse::internal;

/// Create a directory with owner-only permissions (0700 on Unix).
pub(crate) fn create_private_dir(path: &Path) -> Result<(), reyin::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(path)
            .map_err(|error| internal(format!("cannot create {}: {error}", path.display())))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
            .map_err(|error| internal(format!("cannot create {}: {error}", path.display())))
    }
}

/// Restrict a file or directory to `mode` on Unix (a no-op elsewhere; Windows
/// has no POSIX mode bits).
///
/// A `NotFound` race is not an error: SQLite may remove its WAL/SHM side files
/// between the existence check and the chmod.
pub(crate) fn restrict_permissions(path: &Path, mode: u32) -> Result<(), reyin::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(internal(format!(
                "cannot restrict permissions on {}: {error}",
                path.display()
            ))),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn create_private_dir_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/private");
        create_private_dir(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn restrict_permissions_sets_mode_and_ignores_a_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, b"x").unwrap();
        restrict_permissions(&path, 0o600).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        restrict_permissions(&dir.path().join("missing"), 0o600).unwrap();
    }
}
