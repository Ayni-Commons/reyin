//! The control API client: one authenticated connection to a running `reyind`.
//!
//! Enable the `control-client` feature. [`ControlClient`] is the one client the editor and
//! other Rust hosts use; it is a concrete struct, not a trait, and has no typed wrapper per
//! method (a host that wants a fake wraps it in its own type).
//!
//! * **Endpoint.** The only input is the data directory (or, in the explicit service-user mode
//!   below, the control directory). The socket is
//!   `<data_dir>/reyind.sock` and the token `<data_dir>/control.token`; there is no host,
//!   port, URL or socket-name parameter anywhere (channel class L).
//! * **Token.** Read once at connect from an owner-only regular file of the same user that
//!   is not a link, at most 1 KiB, in a data directory that is not a link, belongs to the
//!   user of the process and is not writable by group or other. On macOS, when the daemon
//!   keeps it in the login keychain (it then leaves the file [`keychain::MARKER`] instead),
//!   it is read from there under the same content rules (see [`keychain`]). It is sent only in the
//!   `auth` line, after the server's user id was checked to be the user of this process. It
//!   lives in a [`ControlToken`] (no `Clone`, no `Serialize`, no text in `Debug`) and the
//!   client keeps no copy; the read buffer and the `auth` line are sized up front and
//!   zeroized on drop, so no freed block holds the token. **The user check stops other
//!   users only:** a process running as the same user can read the token file (or, with the
//!   person's "Allow", the keychain item) or stand in for the daemon (threat T142, an open
//!   High, reduced on macOS; `docs/guides/daemon.md`). A host must not
//!   hand the token, or this client, to a script running in a webview: scripts see only
//!   the view model the host builds.
//! * **Bounds.** A request line is at most 64 KiB and is refused before it is sent; a reply
//!   line at most 1 MiB and must carry the request's id; one call (the write and the read
//!   together) takes at most 15 seconds, more than the daemon's 10 second handler deadline, so its own timeout answer arrives
//!   instead of a client timeout.
//! * **Service-user mode (T142, CA-31).** [`ControlClient::connect_service`] and
//!   [`ControlClient::open_service_with`] take the control directory of a daemon that runs as
//!   the account `reyin` (a host reads it from `--control-dir` or `REYIN_CONTROL_DIR` with
//!   [`control_dir_setting`]). The mode is explicit, never detected, with no fall back in
//!   either direction; the account and group are looked up in the system databases, and the
//!   directory chain, socket, token and the server's user id are checked before any token byte
//!   is sent (see [`ServiceEndpoint`]).
//! * **Methods.** [`METHODS`] lists every method with its idempotency and confirmation
//!   rule. A name that is not in it (including the legacy methods and `auth`) is refused.
//! * **Keys.** A mutation takes an [`IdempotencyKey`]. When its outcome is unknown (timeout,
//!   closed socket, busy daemon) the error says to repeat the call with the same key.
//! * **Confirmation.** `confirm` in caller params is refused. The five methods that need a
//!   person's assertion go only through
//!   [`ControlClient::mutate_confirmed`], which takes a [`UserConfirmation`] by value.
//!   The facade cannot prove that a person gave it: the host creates it from the person's
//!   click and must be the only code that can do so (the daemon treats `confirm` as the
//!   client's assertion).
//!
//! * **Errors** are [`reyin_model::Error`]. The class a host matches on: usage
//!   (`EUnsupportedOption`: a refused request, a missing or unreadable token file, a
//!   rejected or conflicting daemon request), not found (`EPrinterNotFound`: an unknown
//!   flow, run or connection), permission (`EPermissionRequired`: the token was refused),
//!   transport (`ETransportPipe`: a data directory, token file or socket that is not
//!   acceptable, a closed socket; `ETransportTimeout`: no answer in time; `ETransportBusy`:
//!   the daemon is busy or unavailable), internal (`EInternal`: a reply that is not an
//!   answer, too large, or an unknown daemon code). Params and results are
//!   `serde_json::Value`: use the same major version (1) as this crate.
//!
//! ```no_run
//! # async fn run(data_dir: &std::path::Path) -> Result<(), reyin::Error> {
//! use reyin::control::{ControlClient, IdempotencyKey, Need, UserConfirmation};
//! use serde_json::json;
//!
//! let mut client = ControlClient::open(data_dir, Need::Flow).await?;
//! let flows = client.call("flow.list", json!({})).await?;
//! # let _ = flows;
//! let key = IdempotencyKey::generate();
//! client
//!     .mutate("flow.set_enabled", json!({"flow_id": "f", "enabled": false}), &key)
//!     .await?;
//! // Only from the handler of the person's own click:
//! client
//!     .mutate_confirmed(
//!         "flow.confirm_run",
//!         json!({"run_id": "r"}),
//!         &IdempotencyKey::generate(),
//!         UserConfirmation::from_person_action(),
//!     )
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! On a platform without Unix sockets the module compiles and [`ControlClient::connect`]
//! returns a usage-class error.
//!
//! ```compile_fail,E0277
//! // The client cannot be serialized.
//! fn f(c: &reyin::control::ControlClient) { let _ = serde_json::to_string(c); }
//! ```
//!
//! ```compile_fail,E0277
//! // The token cannot be copied.
//! fn needs_clone<T: Clone>() {}
//! needs_clone::<reyin::control::ControlToken>();
//! ```
//!
//! ```compile_fail,E0277
//! // The confirmation cannot be copied: one click, one use.
//! fn needs_clone<T: Clone>() {}
//! needs_clone::<reyin::control::UserConfirmation>();
//! ```
//!
//! ```compile_fail,E0277
//! // The token cannot be serialized.
//! fn f(t: &reyin::control::ControlToken) { let _ = serde_json::to_string(t); }
//! ```
//!
//! ```compile_fail,E0599
//! // The token text cannot leave the library: no other crate can name `auth_line`.
//! fn f(t: &reyin::control::ControlToken) { let _ = t.auth_line(1); }
//! ```
//!
//! ```compile_fail,E0599
//! // Nor can another crate read the service token: `read_token` is crate-private.
//! fn f(e: &reyin::control::ServiceEndpoint) { let _ = e.read_token(); }
//! ```
//!
//! ```compile_fail,E0277
//! // The confirmation cannot be serialized.
//! fn f(t: &reyin::control::UserConfirmation) { let _ = serde_json::to_string(t); }
//! ```

mod client;
mod error;
#[cfg(unix)]
pub mod keychain;
mod methods;
#[cfg(unix)]
mod service;
mod setting;
mod token;

#[cfg(test)]
mod tests;

#[cfg(unix)]
pub use client::authenticated_service_stream;
pub use client::{ControlClient, IdempotencyKey, Need, UserConfirmation};
pub use methods::{KeyRule, LEGACY_METHODS, METHODS, MethodInfo, lookup};
#[cfg(unix)]
pub use service::{CONTROL_GROUP, SERVICE_ACCOUNT, ServiceEndpoint};
pub use setting::{CONTROL_DIR_ENV, control_dir_setting};
pub use token::ControlToken;
