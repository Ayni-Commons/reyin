//! The one rule that names Reyin's data folder.
//!
//! The command line, the background service and the editor's engine all keep their journal,
//! spool, profiles and control files in one folder, and they must agree on which. Before this
//! crate each program carried its own copy of the rule and a test that read the other copy's
//! source text. Now they all ask here.
//!
//! * **Order, the same for every program and platform:** the `--data-dir` flag, else the
//!   `REYIN_DATA_DIR` variable, else the platform default ([`resolve`]).
//! * **Nothing moves where a person's data already is.** [`default_root`] takes the kind of
//!   program ([`Program`]) and gives each kind the folder it always used on Linux and macOS.
//!   The command line's Linux default is under `HOME`; the service's is `/var/lib/reyin`. They
//!   differ on purpose and merging them would strand data, so they stay two answers.
//! * **Windows has one root for both kinds:** `<local application data>\Reyin`, with the base
//!   from the system's known-folder lookup. The `LOCALAPPDATA` variable is never read, because
//!   a program that can change its own environment must not be able to move the root. When the
//!   known folder is missing the answer is a refusal ([`PathsError`]); there is no fall back to
//!   a temporary or shared folder.
//!
//! This crate only names folders. It creates nothing and checks nothing about them.
//!
//! ```
//! use reyin_paths::{resolve, Program};
//! use std::ffi::OsString;
//! use std::path::PathBuf;
//!
//! // The flag wins over the variable.
//! let root = resolve(
//!     Some(PathBuf::from("/srv/a")),
//!     Some(OsString::from("/srv/b")),
//!     Program::Cli,
//! );
//! assert_eq!(root, Ok(PathBuf::from("/srv/a")));
//! ```
#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

/// The environment variable that names the data folder when no flag does.
pub const DATA_DIR_ENV: &str = "REYIN_DATA_DIR";

/// The folder name under the platform's data base.
const ROOT_NAME: &str = "Reyin";

/// Which kind of program asks, because two kinds already have different Linux defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Program {
    /// The command line.
    Cli,
    /// The background service, and the editor's engine, which runs on the service's folder.
    Service,
}

/// The data folder cannot be named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PathsError {
    /// Windows gave no local application-data folder to build the root on.
    LocalDataFolderMissing,
}

impl PathsError {
    /// A short fixed code for logs and screens; it never carries a path.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::LocalDataFolderMissing => "local_data_folder_missing",
        }
    }
}

impl fmt::Display for PathsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LocalDataFolderMissing => f.write_str(
                "Windows did not give Reyin a local application-data folder, so it has no data folder to use",
            ),
        }
    }
}

impl std::error::Error for PathsError {}

/// The operating systems whose defaults differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    MacOs,
    Windows,
    Other,
}

impl Platform {
    const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

/// The platform default root for a kind of program.
///
/// # Errors
/// On Windows, when the system has no local application-data folder.
pub fn default_root(program: Program) -> Result<PathBuf, PathsError> {
    default_root_with(
        Platform::current(),
        program,
        std::env::var_os("HOME"),
        known_local_data,
    )
}

/// The data folder to use: the flag, else the variable (an empty one counts as unset), else
/// [`default_root`]. A flag or variable is returned as given; the default is only asked for
/// when neither is present, so a person who names a folder is never refused on its account.
///
/// # Errors
/// When neither is given and [`default_root`] refuses.
pub fn resolve(
    flag: Option<PathBuf>,
    variable: Option<OsString>,
    program: Program,
) -> Result<PathBuf, PathsError> {
    if let Some(flag) = flag {
        return Ok(flag);
    }
    match variable.filter(|value| !value.is_empty()) {
        Some(value) => Ok(PathBuf::from(value)),
        None => default_root(program),
    }
}

/// The person's local application-data folder, from the system's known-folder lookup.
/// Windows only: the root, the check that the folder is private to the person and the web
/// view's profile folder are all built on it.
///
/// # Errors
/// When the system has none.
#[cfg(windows)]
pub fn local_data_base() -> Result<PathBuf, PathsError> {
    known_local_data().ok_or(PathsError::LocalDataFolderMissing)
}

#[cfg(windows)]
fn known_local_data() -> Option<PathBuf> {
    dirs::data_local_dir()
}

// Off Windows nothing asks, and the crate has no `dirs` dependency to ask with.
#[cfg(not(windows))]
fn known_local_data() -> Option<PathBuf> {
    None
}

/// [`default_root`] with the platform, `HOME` and the known-folder lookup given, so a test can
/// reach every platform's answer, and a missing Windows folder, without touching the process
/// environment.
fn default_root_with(
    platform: Platform,
    program: Program,
    home: Option<OsString>,
    known_folder: impl FnOnce() -> Option<PathBuf>,
) -> Result<PathBuf, PathsError> {
    // Where the command line goes when it has no home: a folder of its own under the system's
    // temporary folder (what it always did; the service never used it).
    let cli_fallback = || std::env::temp_dir().join("reyin-cli");
    match (platform, program) {
        (Platform::Windows, _) => known_folder()
            .map(|base| base.join(ROOT_NAME))
            .ok_or(PathsError::LocalDataFolderMissing),
        (Platform::MacOs, Program::Cli) => Ok(home.map_or_else(cli_fallback, |home| {
            PathBuf::from(home).join("Library/Application Support/Reyin")
        })),
        // The service has always read a missing `HOME` as the working folder.
        (Platform::MacOs, Program::Service) => Ok(home
            .map_or_else(|| PathBuf::from("."), PathBuf::from)
            .join("Library/Application Support/Reyin")),
        (Platform::Other, Program::Cli) => Ok(home.map_or_else(cli_fallback, |home| {
            PathBuf::from(home).join(".local/share/reyin")
        })),
        (Platform::Other, Program::Service) => Ok(PathBuf::from("/var/lib/reyin")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn root(platform: Platform, program: Program, home: Option<&str>) -> PathBuf {
        default_root_with(platform, program, home.map(OsString::from), || None)
            .expect("a root off Windows")
    }

    /// The test that nothing moves: these folders are what each program used before the rule
    /// existed. They are literals on purpose; a change here moves a person's data.
    #[test]
    fn linux_and_macos_keep_the_folders_they_always_had() {
        assert_eq!(
            root(Platform::Other, Program::Cli, Some("/home/ana")),
            Path::new("/home/ana/.local/share/reyin")
        );
        assert_eq!(
            root(Platform::Other, Program::Service, Some("/home/ana")),
            Path::new("/var/lib/reyin")
        );
        assert_eq!(
            root(Platform::Other, Program::Service, None),
            Path::new("/var/lib/reyin")
        );
        for program in [Program::Cli, Program::Service] {
            assert_eq!(
                root(Platform::MacOs, program, Some("/Users/ana")),
                Path::new("/Users/ana/Library/Application Support/Reyin")
            );
        }
    }

    /// With no `HOME` each program fell back differently, and still does.
    #[test]
    fn without_home_each_program_keeps_its_old_fallback() {
        let temp = std::env::temp_dir().join("reyin-cli");
        assert_eq!(root(Platform::Other, Program::Cli, None), temp);
        assert_eq!(root(Platform::MacOs, Program::Cli, None), temp);
        assert_eq!(
            root(Platform::MacOs, Program::Service, None),
            Path::new("./Library/Application Support/Reyin")
        );
    }

    /// A known folder never changes a Linux or macOS answer (it is a Windows-only input).
    #[test]
    fn the_known_folder_is_ignored_off_windows() {
        for platform in [Platform::MacOs, Platform::Other] {
            for program in [Program::Cli, Program::Service] {
                let with = default_root_with(platform, program, Some("/h".into()), || {
                    Some(PathBuf::from("/elsewhere"))
                });
                assert_eq!(
                    with,
                    default_root_with(platform, program, Some("/h".into()), || None)
                );
            }
        }
    }

    #[test]
    fn windows_builds_the_root_on_the_known_folder_for_both_programs() {
        for program in [Program::Cli, Program::Service] {
            let got = default_root_with(
                Platform::Windows,
                program,
                Some("C:/Users/ana".into()),
                || Some(PathBuf::from("C:/Users/ana/AppData/Local")),
            );
            assert_eq!(
                got,
                Ok(Path::new("C:/Users/ana/AppData/Local").join("Reyin"))
            );
        }
    }

    #[test]
    fn windows_without_the_known_folder_refuses_and_never_falls_back() {
        for program in [Program::Cli, Program::Service] {
            let got = default_root_with(
                Platform::Windows,
                program,
                Some("C:/Users/ana".into()),
                || None,
            );
            assert_eq!(got, Err(PathsError::LocalDataFolderMissing));
        }
        assert_eq!(
            PathsError::LocalDataFolderMissing.code(),
            "local_data_folder_missing"
        );
    }

    #[test]
    fn the_flag_wins_then_the_variable_then_the_default() {
        for program in [Program::Cli, Program::Service] {
            let flag = Some(PathBuf::from("/flag"));
            let var = Some(OsString::from("/variable"));
            assert_eq!(
                resolve(flag, var.clone(), program),
                Ok(PathBuf::from("/flag"))
            );
            assert_eq!(resolve(None, var, program), Ok(PathBuf::from("/variable")));
            assert_eq!(resolve(None, None, program), default_root(program));
        }
    }

    /// An empty variable is the same as none (the editor always read it so).
    #[test]
    fn an_empty_variable_counts_as_unset() {
        assert_eq!(
            resolve(None, Some(OsString::new()), Program::Service),
            default_root(Program::Service)
        );
    }

    /// Windows only: the real known-folder lookup gives `<base>\Reyin`, whatever `LOCALAPPDATA`
    /// says (the function has no way to read it).
    #[cfg(windows)]
    #[test]
    fn windows_uses_the_known_folder_lookup() {
        let base = local_data_base().expect("a known local application-data folder");
        assert_eq!(default_root(Program::Cli), Ok(base.join("Reyin")));
        assert_eq!(default_root(Program::Service), Ok(base.join("Reyin")));
    }
}
