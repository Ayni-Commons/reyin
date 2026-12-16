//! Reyin CLI: command tree, JSON output and exit codes.
//!
//! `reyin` is a scriptable tool over the [`reyin`] facade: it discovers printers,
//! prints files and data-merged label documents, inspects and controls jobs,
//! renders label previews, builds QR codes, lists/validates/imports profiles,
//! works with the built-in template catalog, serves IPP (optionally with the sync
//! hub), runs the TCP printer simulator and talks to a running `reyind`.
//!
//! Exit codes: `0` success, `1`
//! usage, `2` printer/job not found, `3` failed job with `--wait`, `4` paused
//! job with `--wait`, `5` transport or permission, `6` QR, `10` internal.
//!
//! ```
//! // The command tree is public so tests and wrappers can inspect its shape.
//! let tree = reyin_cli::command();
//! assert_eq!(tree.get_name(), "reyin");
//! ```
#![forbid(unsafe_code)]

#[macro_use]
mod output;
mod args;
mod commands;
mod device;
mod faults;
mod fsutil;
mod origin;
mod parse;
mod safe;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::ArgMatches;

/// The default data directory for this platform.
///
/// Journal, spool and control files live here, so the CLI and `reyind` agree on
/// the same directory when no `--data-dir` is given.
fn default_data_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Library/Application Support/Reyin");
        }
    } else if cfg!(windows) {
        if let Some(program_data) = std::env::var_os("ProgramData") {
            return PathBuf::from(program_data).join("Reyin");
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".local/share/reyin");
    }
    std::env::temp_dir().join("reyin-cli")
}

/// Global flags shared by every command.
pub(crate) struct Global {
    /// Machine output: one JSON document per command.
    pub(crate) json: bool,
    /// Data directory (journal, spool, profiles, control socket).
    pub(crate) data_dir: PathBuf,
    /// The control directory of the service-user mode as given (`--control-dir`, else the
    /// environment variable `REYIN_CONTROL_DIR`), unchecked: only the commands that talk to
    /// the daemon read it, and they refuse a value that is set but unusable.
    pub(crate) control_dir: Option<std::ffi::OsString>,
    /// Use simulator transports instead of hardware.
    pub(crate) sim: bool,
    /// Simulator fault specifications (`--sim-fault`, repeatable).
    pub(crate) sim_faults: Vec<String>,
    /// PDF input (`--pdf-input` only, never from the environment); off by default (SE-AR1).
    pub(crate) pdf_input: bool,
}

impl Global {
    fn from(matches: &ArgMatches) -> Self {
        let data_dir = matches
            .get_one::<PathBuf>("data-dir")
            .cloned()
            .unwrap_or_else(default_data_dir);
        Self {
            json: matches.get_flag("json"),
            data_dir,
            control_dir: matches
                .get_one::<std::ffi::OsString>("control-dir")
                .cloned()
                .or_else(|| std::env::var_os(reyin::control::CONTROL_DIR_ENV)),
            sim: matches.get_flag("sim"),
            sim_faults: matches
                .get_many::<String>("sim-fault")
                .into_iter()
                .flatten()
                .cloned()
                .collect(),
            pdf_input: matches.get_flag("pdf-input"),
        }
    }
}

/// Run one command tree invocation and return its process exit code.
pub async fn dispatch(matches: &ArgMatches) -> ExitCode {
    let global = Global::from(matches);
    let Some((name, sub)) = matches.subcommand() else {
        return output::usage(global.json, "a command is required");
    };
    match commands::run(&global, name, sub).await {
        Ok(code) => code,
        Err(error) => output::report(&global, &error),
    }
}

/// Print one JSON document to stdout, ending quietly on a closed pipe.
pub fn print_json(value: &serde_json::Value) {
    output::json_document(value);
}

/// Initialize the tracing subscriber from the global `--log-level` and
/// `--no-color` flags.
///
/// The level falls back to `RUST_LOG` and then `warn`, so normal command output
/// stays clean. Logs go to stderr; stdout is reserved for command output. An
/// invalid filter is a usage error (exit 1).
pub fn init_logging(matches: &ArgMatches) -> Result<(), ExitCode> {
    let level = matches
        .get_one::<String>("log-level")
        .cloned()
        .or_else(|| std::env::var("RUST_LOG").ok())
        .unwrap_or_else(|| "warn".to_string());
    let filter = match tracing_subscriber::EnvFilter::try_new(&level) {
        Ok(filter) => filter,
        Err(_) => {
            // Logging setup happens before dispatch, but the --json contract
            // covers every failure, so route it through the same error shape.
            return Err(output::cli_error(
                matches.get_flag("json"),
                &format!("invalid --log-level {level:?}"),
                1,
            ));
        }
    };
    let no_color = matches.get_flag("no-color") || std::env::var_os("NO_COLOR").is_some();
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(!no_color)
        .with_writer(std::io::stderr)
        .try_init();
    Ok(())
}

/// The command tree.
pub fn command() -> clap::Command {
    args::command()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_data_dir_is_home_relative() {
        let dir = default_data_dir();
        if cfg!(target_os = "macos") {
            assert!(
                dir.to_string_lossy()
                    .ends_with("Library/Application Support/Reyin")
            );
        } else if cfg!(windows) {
            assert!(dir.to_string_lossy().ends_with("Reyin"));
        } else {
            assert!(dir.to_string_lossy().ends_with(".local/share/reyin"));
        }
    }
}
