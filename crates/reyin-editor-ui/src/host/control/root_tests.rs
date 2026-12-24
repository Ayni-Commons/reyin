//! Where the editor's engine and the daemon's endpoint are: one rule, shared with the other
//! programs, and not a copy of it. These tests run on every platform (the sibling `tests` module
//! is Unix only).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use reyin_paths::Program;
use std::ffi::OsString;

fn source(relative: &str) -> String {
    std::fs::read_to_string(format!("{}/{relative}", env!("CARGO_MANIFEST_DIR")))
        .unwrap_or_else(|error| panic!("{relative}: {error}"))
}

/// The folder literals live in `reyin-paths` only. A copy here is what used to drift, and what
/// made Windows answer "no folder" while the daemon answered another one.
#[test]
fn the_editor_holds_no_copy_of_the_rule() {
    let own = source("src/host/control.rs");
    for literal in [
        "Library/Application Support",
        "ProgramData",
        "/var/lib/reyin",
    ] {
        assert!(!own.contains(literal), "control.rs still holds {literal:?}");
    }
    assert!(
        own.contains("Program::Service"),
        "the engine's folder is the service's default"
    );
}

/// `reyind` and the command line still carry their own text until they call the rule (the
/// service will, with the Windows work to come). Until then this keeps their Unix defaults, which the
/// rule reproduces, from drifting unseen.
#[test]
fn the_other_programs_still_agree_with_the_rule() {
    let daemon = source("../../bins/reyind/src/config.rs");
    let start = daemon
        .find("pub fn default_data_dir()")
        .expect("default_data_dir in the daemon");
    let body = &daemon[start..start + daemon[start..].find("\n}\n").expect("end of function")];
    for literal in ["Library/Application Support/Reyin", "/var/lib/reyin"] {
        assert!(
            body.contains(literal),
            "the daemon no longer has {literal:?}"
        );
    }
    assert!(
        daemon.contains("env(\"REYIN_DATA_DIR\")"),
        "the daemon's override changed"
    );
    assert_eq!(paths::DATA_DIR_ENV, "REYIN_DATA_DIR");
    let cli = source("../../bins/reyin-cli/src/lib.rs");
    assert!(
        cli.contains("Program::Cli"),
        "the command line asks as the command line"
    );
}

/// The variable wins and an empty one does not count; otherwise the service's default.
#[test]
fn data_dir_from_takes_the_variable_then_the_default() {
    assert_eq!(
        data_dir_from(Some(OsString::from("/srv/reyin"))),
        Some(PathBuf::from("/srv/reyin"))
    );
    let default = paths::default_root(Program::Service).ok();
    assert_eq!(data_dir_from(Some(OsString::new())), default);
    assert_eq!(data_dir_from(None), default);
}

/// Off Windows the engine and the daemon are in the same folder, as they always were.
#[cfg(not(windows))]
#[test]
fn off_windows_the_endpoint_is_the_engines_folder() {
    assert_eq!(daemon_data_dir(), data_dir());
    assert!(data_dir().is_some());
}

/// On Windows the engine has its folder (so the batch screen shows it available) while the
/// daemon has no endpoint yet (no named-pipe transport): the two are separate answers.
#[cfg(windows)]
#[test]
fn on_windows_the_engine_has_a_folder_and_the_endpoint_has_none() {
    assert_eq!(data_dir(), paths::default_root(Program::Service).ok());
    assert!(data_dir().is_some());
    assert_eq!(daemon_data_dir(), None);
}
