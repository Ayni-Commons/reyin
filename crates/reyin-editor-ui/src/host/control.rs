//! The control API of the daemon, as [`AutomationApi`]: the only file that names the control
//! client, its token or the daemon's feature needs.
//!
//! * **One session, one connection.** `session` holds the connection (made lazily on the first
//!   call, dropped after a transport error so the next call connects again) and the idempotency key
//!   of each person action; every area's calls go through it (`hub.rs` is the hub's, one file per
//!   later area). `ControlAutomationApi` here is the entry: `api.info` and the data directory.
//! * **Confirmed and unconfirmed calls.** The five calls that need a person ask the host's
//!   `ConfirmPort` first (the native dialog); the ones that do not are listed in
//!   [`UNCONFIRMED_MUTATIONS`] (BA-23).
//! * **The token stays in the facade.** The client reads it once, uses it in the `auth` line
//!   and keeps no copy; this type holds the client and a path, nothing else, and its `Debug`
//!   shows neither (test `control_api_state_holds_no_token`).
//! * **Fixed sentences.** An error becomes an [`ApiError`] with the sentence of its kind and
//!   at most a short code; no daemon text reaches the screens, and the text of an answer goes
//!   through `display_text` (via [`ApiInfo::from_parts`]).
//! * **Where the daemon lives.** [`data_dir`] copies the daemon's rule: `REYIN_DATA_DIR`, else
//!   the platform default of `bins/reyind/src/config.rs` (`default_data_dir`, and the
//!   `REYIN_DATA_DIR` override in `load_with_env`). It does not read the daemon's configuration
//!   file, so a data directory set there is not found; set `REYIN_DATA_DIR` for both. The test
//!   `data_dir_matches_the_daemon_rule` compares the three platform strings with the daemon's
//!   source so the two cannot drift. Windows has no named-pipe transport yet: it reports
//!   "not on this platform".

use async_trait::async_trait;
use reyin_editor_core::screens::{ApiError, ApiErrorKind, ApiInfo, AutomationApi};
use reyin_model::ErrorCode;
use std::path::{Path, PathBuf};

mod answers;
mod batch;
mod builder;
mod connections;
mod history;
mod hub;
mod import;
mod inbound;
mod pending;
mod session;
use crate::host::choices::{LibraryChoices, LocalChoices};
use crate::host::confirm::ConfirmPort;
use crate::host::pick::{FilePicker, PickedFiles};
use std::rc::Rc;

/// The directory of the macOS default, below the home directory.
const MACOS_DEFAULT: &str = "Library/Application Support/Reyin";
/// The Windows default is `%ProgramData%\Reyin`, with this fallback for the base.
const WINDOWS_BASE_FALLBACK: &str = "C:/ProgramData";
/// The directory name of the Windows default.
const WINDOWS_DIR: &str = "Reyin";
/// The default on every other Unix.
const UNIX_DEFAULT: &str = "/var/lib/reyin";

/// The operating systems the default depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    /// macOS.
    MacOs,
    /// Windows.
    Windows,
    /// Linux and the other Unixes.
    Other,
}

impl Platform {
    /// The platform this program runs on.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

/// The platform default data directory, as the daemon computes it.
#[must_use]
pub fn default_data_dir(
    platform: Platform,
    home: Option<&Path>,
    program_data: Option<&Path>,
) -> PathBuf {
    match platform {
        Platform::MacOs => home.unwrap_or_else(|| Path::new(".")).join(MACOS_DEFAULT),
        Platform::Windows => program_data
            .map_or_else(|| PathBuf::from(WINDOWS_BASE_FALLBACK), Path::to_path_buf)
            .join(WINDOWS_DIR),
        Platform::Other => PathBuf::from(UNIX_DEFAULT),
    }
}

/// The data directory to look for the daemon in, or `None` where there is no way to reach it
/// (Windows). `REYIN_DATA_DIR` wins when it is set to something.
#[must_use]
pub fn data_dir() -> Option<PathBuf> {
    data_dir_from(
        Platform::current(),
        std::env::var_os("REYIN_DATA_DIR"),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
    )
}

/// [`data_dir`] with its inputs given, so tests need no process-wide environment changes.
#[must_use]
pub fn data_dir_from(
    platform: Platform,
    override_dir: Option<std::ffi::OsString>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if platform == Platform::Windows {
        return None;
    }
    match override_dir.filter(|d| !d.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => Some(default_data_dir(platform, home, None)),
    }
}

/// How far a call got when it failed (the two stages mean different things for the screens).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Opening the socket and authenticating.
    Connect,
    /// A call on an open connection.
    Call,
}

/// Map a facade error to a screen error: a kind and a fixed sentence, never the text.
fn map_error(error: &reyin_model::Error, stage: Stage) -> ApiError {
    match (error.code, stage) {
        (ErrorCode::EPermissionRequired, _) => {
            ApiError::new(ApiErrorKind::Permission).with_code("permission")
        }
        (ErrorCode::ETransportBusy, _) => {
            ApiError::new(ApiErrorKind::Busy).with_code("transport_busy")
        }
        (ErrorCode::EPrinterNotFound, _) => {
            ApiError::new(ApiErrorKind::NotFound).with_code("not_found")
        }
        // A refused call on an open connection: the daemon does not serve `api.info` (too old,
        // or built without automation).
        (ErrorCode::EUnsupportedOption, Stage::Call) => {
            ApiError::new(ApiErrorKind::Unavailable).with_code(ApiError::CODE_FEATURE_OFF)
        }
        // At connect, a usage error is a missing or unreadable token file: no daemon here.
        (ErrorCode::EUnsupportedOption, Stage::Connect) => {
            ApiError::new(ApiErrorKind::Transport).with_code("no_daemon")
        }
        (ErrorCode::ETransportTimeout, _) => {
            ApiError::new(ApiErrorKind::Transport).with_code("transport_timeout")
        }
        _ => ApiError::new(ApiErrorKind::Transport).with_code("transport"),
    }
}

/// The mutating calls the screens make without a native confirmation (BA-23), by method name.
/// Script that drives the page can fire the handlers of these, as only the five confirmed calls
/// (`flow.approve_import`, `flow.confirm_run`, `flow.resolve_run`, `automation.resume`,
/// `connection.release`) sit behind the native dialog. Each later package adds its own, with the
/// reason; `tests/unconfirmed_calls.rs` checks that this list is exactly the set of `.mutate(`
/// names under `host/control*`, and that no confirmed method is called without the dialog.
pub const UNCONFIRMED_MUTATIONS: &[&str] = &[
    // Turning a flow on needs an approved revision, so it cannot start an unreviewed flow.
    "flow.set_enabled",
    // Asks an in-app dialog first (keeps the run history); the daemon needs no confirmation.
    "flow.delete",
    // Stops new runs; deliveries held past the body retention are dropped without a run
    // (control-api A-h(9)), so a script-fired pause can lose orders, not only delay them.
    "automation.pause",
    // Stops a connection's deliveries from starting runs; held deliveries expire as above.
    "connection.quarantine",
    // Saves a flow. The daemon holds every put that is not a continuation of the approved
    // flow as `imported_inactive` (CA-20): nothing a put stores runs before `flow.approve_import`,
    // which asks the native dialog. A script-fired put can still replace the held draft.
    "flow.put",
    // Starts a dry run: the call always carries `mode: dry`, so nothing is printed or
    // sent, and the service refuses it for a flow that is off. A script-fired call can still make
    // runs (the service caps runs in flight) and fills the run history with them.
    "flow.run",
    // Holds a flow file the person chose (inline, with bindings) and stores nothing: a held
    // flow runs only after `flow.approve_import`, which asks the native dialog. A script-fired call
    // can only replace the held draft of a flow with the content of a file the person already chose
    // in this session (the host holds at most 16 entries for 15 minutes).
    "flow.import",
    // Ends a run the service holds (the call is not limited to a waiting or interrupted
    // one: the daemon cancels any run it holds, a running one included). It prints nothing and
    // starts nothing: a script can stop a run a person wanted to answer or a job in progress, never
    // make anything print.
    "flow.cancel_run",
    // Removes only the held draft the person reviewed (its revision, hash and bindings), never the
    // stored revision: it stores, enables and runs nothing. A script-fired call can only throw away
    // unapproved outside content, which the person can import again.
    "flow.discard_held",
    // Stops a flow's batch for good; labels already sent stay sent. A script can end a
    // batch the person wanted.
    "batch.cancel",
];

/// The mutating calls the editor asks the person about in a native window although the daemon does
/// not confirm them (BA-23), by method name. A script can still call the daemon directly with the
/// token only if it holds the token (it does not); it cannot press the native window, so the page
/// path is closed. `tests/unconfirmed_calls.rs` checks that this list is exactly the set of
/// `.mutate_asked(` names, that each is paired with a kind in `session::asked_method_of`, and that
/// none is a method the daemon confirms.
pub const ASKED_MUTATIONS: &[&str] = &[
    // Starts a batch a flow made and left waiting (RR-14): it prints, so the person is asked
    // first ([`ConfirmKind::ReleaseBatch`](crate::host::confirm::ConfirmKind::ReleaseBatch)).
    "batch.release",
];

/// The control API adapter.
pub struct ControlAutomationApi {
    /// The connection and the idempotency keys (shared with the batch side, so there is one
    /// connection).
    session: Rc<session::Session>,
    /// Asks the person; only a native dialog's answer confirms a call that needs one.
    port: Rc<dyn ConfirmPort>,
    /// The flow whose last `flow.put` ended with an unknown outcome: it is read again
    /// before another put of it.
    unknown_put: std::sync::Mutex<Option<String>>,
    /// The label designs and printers the builder offers (the editor's own).
    local: Rc<dyn LocalChoices>,
    /// The native file dialogs (open a flow file, save an export).
    picker: Rc<dyn FilePicker>,
    /// The flow files the person chose, by handle (their own table: choosing a flow never drops a
    /// batch's data file).
    flow_files: PickedFiles,
    /// The flows and reviews held for the person, and the only source of an approval's parameters.
    tables: import::ImportTables,
    /// Which flow each listed run belongs to (a bounded memory, to name it in a dialog).
    run_flows: std::sync::Mutex<std::collections::VecDeque<(String, String, Option<String>)>>,
}

impl std::fmt::Debug for ControlAutomationApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The data directory is a path, not a secret, but the connection is not shown either.
        f.debug_struct("ControlAutomationApi")
            .field("endpoint", &self.session.endpoint())
            .finish_non_exhaustive()
    }
}

impl ControlAutomationApi {
    /// An adapter for `data_dir` (`None`: not on this platform), asking `port` for the
    /// confirmation of the calls that need a person.
    #[must_use]
    pub fn new(data_dir: Option<PathBuf>, port: Rc<dyn ConfirmPort>) -> Self {
        Self {
            session: Rc::new(session::Session::new(data_dir.map(session::Endpoint::Data))),
            port,
            unknown_put: std::sync::Mutex::new(None),
            local: Rc::new(LibraryChoices),
            picker: crate::host::pick::default_picker(),
            flow_files: PickedFiles::new(),
            tables: import::ImportTables::default(),
            run_flows: std::sync::Mutex::new(std::collections::VecDeque::new()),
        }
    }

    /// An adapter for the service-user mode (T142, CA-31): `control_dir` is the control
    /// directory of the daemon that runs as the account `reyin`. The facade checks the
    /// directory chain, the socket, the token file and the server's user id before any token
    /// byte is sent; this adapter holds the path and nothing else, so the token isolation
    /// (`tests/token_isolation.rs`) is unchanged.
    #[must_use]
    pub fn new_service(control_dir: PathBuf, port: Rc<dyn ConfirmPort>) -> Self {
        let mut api = Self::new(None, port);
        api.session = Rc::new(session::Session::new(Some(session::Endpoint::Service(
            control_dir,
        ))));
        api
    }

    /// The same adapter with other file dialogs (tests).
    #[must_use]
    pub fn with_picker(mut self, picker: Rc<dyn FilePicker>) -> Self {
        self.picker = picker;
        self
    }

    /// The same adapter with other lists of designs and printers (tests).
    #[must_use]
    pub fn with_local_choices(mut self, local: Rc<dyn LocalChoices>) -> Self {
        self.local = local;
        self
    }

    /// The service's batches over this adapter's connection.
    #[must_use]
    pub fn batches(self: &Rc<Self>) -> Rc<dyn crate::host::run::DaemonBatches> {
        Rc::new(batch::ControlBatches::new(Rc::clone(self)))
    }

    /// An adapter for this machine. The service-user mode is explicit: when
    /// `REYIN_CONTROL_DIR` is set (to anything, even a value the facade will refuse) it is the
    /// only place tried and the data directory is never used; when it is not set the default
    /// mode applies with the data directory of [`data_dir`], and no service directory is looked
    /// for. There is no fall back in either direction.
    #[must_use]
    pub fn from_environment(port: Rc<dyn ConfirmPort>) -> Self {
        Self::from_settings(
            std::env::var_os(reyin::control::CONTROL_DIR_ENV).as_deref(),
            data_dir(),
            port,
        )
    }

    /// [`ControlAutomationApi::from_environment`] with its inputs given (tests).
    #[must_use]
    pub fn from_settings(
        control_dir: Option<&std::ffi::OsStr>,
        data_dir: Option<PathBuf>,
        port: Rc<dyn ConfirmPort>,
    ) -> Self {
        match control_dir {
            // A value that is set but unusable (empty, relative) stays a service endpoint and
            // fails at connect with the facade's usage error: it never turns into the default.
            Some(dir) => Self::new_service(PathBuf::from(dir), port),
            None => Self::new(data_dir, port),
        }
    }
}

#[async_trait(?Send)]
impl AutomationApi for ControlAutomationApi {
    async fn info(&self) -> Result<ApiInfo, ApiError> {
        let reply = self
            .session
            .read("api.info", serde_json::json!({}))
            .await
            .map_err(session::Failure::into_probe_error)?;
        let info = parse_info(&reply);
        // The client speaks control API 1.x only; another major version is not served.
        if info.api_version.as_str().split('.').next() != Some("1") {
            return Err(
                ApiError::new(ApiErrorKind::Unavailable).with_code(ApiError::CODE_FEATURE_OFF)
            );
        }
        Ok(info)
    }
}

/// Read an `api.info` reply: every text is cleaned and bounded.
fn parse_info(reply: &serde_json::Value) -> ApiInfo {
    let text = |key: &str| {
        reply
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let features: Vec<String> = reply
        .get("features")
        .and_then(serde_json::Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|f| f.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let features: Vec<&str> = features.iter().map(String::as_str).collect();
    ApiInfo::from_parts(&text("api_version"), &text("daemon_version"), &features)
}

#[cfg(test)]
mod answers_tests;
#[cfg(test)]
mod batch_tests;
#[cfg(test)]
mod builder_tests;
#[cfg(test)]
mod connections_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod hub_tests;
#[cfg(test)]
mod import_tests;
#[cfg(test)]
mod inbound_tests;
#[cfg(test)]
mod tests;
