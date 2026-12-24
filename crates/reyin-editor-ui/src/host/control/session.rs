//! The one control session of the host: the lazily made connection, the three ways to call the
//! daemon, and the idempotency keys of person actions. Every area's adapter (`hub.rs` today,
//! one file per later area) calls the daemon only through [`Session`].
//!
//! * [`Session::read`] calls a read method. [`Session::mutate`] calls a method that changes
//!   state and needs no confirmation. [`Session::mutate_confirmed`] calls one of the five that
//!   need a person: it asks the [`ConfirmPort`] first, and only an answer for the same
//!   [`Operation`] (kind, target, revision and digest) is turned into the daemon's confirmation
//!   (through the one mint point, [`crate::host::origin`]); a declined dialog sends nothing. The
//!   operation must also be the one the call's own parameters name ([`params_name`]): what the
//!   person was shown is what is sent.
//! * **One connection**, made on the first call; a transport or permission error drops it, so
//!   the next call connects again (a daemon that restarted is found again). A refusal of the
//!   call itself (not found, a conflict) keeps it.
//! * **An action key.** One idempotency key per person action. A call that reaches the daemon and
//!   ends with an unknown outcome (transport, timeout, busy, internal) keeps its key for one
//!   immediate retry of the same call (same method and parameters). The key is gone when the retry
//!   uses it (whatever its outcome), when any other mutating call succeeds or itself ends unknown
//!   (something else may have been applied since; the daemon replays a
//!   finished key for 24 hours without acting, so a key kept past a later action would make the
//!   same button press a no-op: Pause after Resume must pause), and after [`KEY_TTL`]. A failure
//!   before anything was sent (no connection) keeps nothing; a definite refusal drops the key.
//!   A retried confirmed call asks a new native dialog: the confirmation is never kept.
//! * **An unknown outcome says so.** Such a failure reaches the screens as
//!   [`ApiErrorKind::UnknownOutcome`], not as "could not reach the service": the call may have
//!   been applied.
//! * **Method and kind are paired.** [`method_of`] says which dialog each confirmed method needs;
//!   [`Session::mutate_confirmed`] refuses any other pair before it asks the person, and refuses a
//!   call whose parameters do not name the operation the dialog is about.
//! * The error rule: this file maps nothing to text. A failure is an error class plus the stage
//!   it happened in; the area decides which fixed sentence it becomes.

use super::{Stage, map_error};
use crate::host::confirm::{ConfirmKind, ConfirmPort, ConfirmSummary, Operation};
use crate::host::origin::{self, HostConfirmed};
use reyin::control::{ControlClient, IdempotencyKey};
use reyin_editor_core::screens::{ApiError, ApiErrorKind};
use reyin_model::ErrorCode;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, MutexGuard};

/// The most keys kept for a retry at once (a person does not have more than a few failed
/// actions in flight).
const MAX_KEPT_KEYS: usize = 16;

/// How long a kept key waits for its retry. A person presses the same button again within
/// seconds; after this the key belongs to an action that is over.
pub(super) const KEY_TTL: Duration = Duration::from_secs(120);

/// The kind of dialog each confirmed method needs, and `None` for a kind that confirms no control
/// call. Exhaustive on purpose: a new `ConfirmKind` does not compile until it has its row here.
pub(super) const fn method_of(kind: ConfirmKind) -> Option<&'static str> {
    match kind {
        // The person's start, and the two calls of step 5 that the host asks about itself: none
        // is a control call the daemon confirms.
        ConfirmKind::StartBatch
        | ConfirmKind::ResolveBatch
        | ConfirmKind::ReleaseBatch
        | ConfirmKind::StartPack
        | ConfirmKind::QueuePack
        | ConfirmKind::ResumePack
        | ConfirmKind::PrintQueue
        | ConfirmKind::ContinueQueueGroup
        | ConfirmKind::SecretTransport
        | ConfirmKind::ImportPack
        | ConfirmKind::DeletePack
        | ConfirmKind::RestorePack => None,
        ConfirmKind::ApproveImport => Some("flow.approve_import"),
        ConfirmKind::ConfirmRun => Some("flow.confirm_run"),
        ConfirmKind::ResolveRun => Some("flow.resolve_run"),
        ConfirmKind::ResumeAutomation => Some("automation.resume"),
        ConfirmKind::ReleaseConnection => Some("connection.release"),
    }
}

/// The code of a refusal because what the dialog stated changed while it was open.
pub(super) const CODE_CHANGED: &str = "changed";

/// Whether the parameters of a confirmed call name the operation its dialog is about. The target is
/// the flow, run or connection the call acts on; an approval also names its revision and the hash
/// the person was shown, and a decision names its action. A call whose parameters differ is refused
/// before any dialog, so what the person is shown is what is sent.
pub(super) fn params_name(method: &str, params: &Value, operation: &Operation) -> bool {
    let text = |key: &str| params.get(key).and_then(Value::as_str);
    match method {
        "flow.approve_import" => {
            // The digest holds the hash and the bindings of the call, so a call with other bindings
            // than the dialog stated is refused.
            text("flow_id") == Some(operation.target())
                && params.get("revision").and_then(Value::as_u64) == Some(operation.revision())
                && text("summary_hash").is_some_and(|hash| {
                    super::import::approval_digest(
                        hash,
                        params.get("bindings").unwrap_or(&Value::Null),
                    ) == operation.digest()
                })
        }
        "flow.confirm_run" => text("run_id") == Some(operation.target()),
        "flow.resolve_run" => {
            text("run_id") == Some(operation.target()) && text("action") == Some(operation.digest())
        }
        "connection.release" => text("connection") == Some(operation.target()),
        "automation.resume" => operation.target().is_empty(),
        _ => false,
    }
}

/// The method each host-asked kind of dialog goes with, and `None` for any other kind. These are
/// calls the daemon does not confirm itself: the editor asks the person before sending one
/// ([`Session::mutate_asked`]). Not part of [`method_of`], which covers exactly the methods the
/// daemon confirms.
pub(super) const fn asked_method_of(kind: ConfirmKind) -> Option<&'static str> {
    match kind {
        ConfirmKind::ReleaseBatch => Some("batch.release"),
        _ => None,
    }
}

/// A call that did not return an answer.
#[derive(Debug)]
pub(super) enum Failure {
    /// The adapter knows what it is already (a platform without a transport).
    Api(ApiError),
    /// The facade's error and how far the call got.
    Daemon(reyin_model::Error, Stage),
}

impl Failure {
    /// The facade error, when there is one.
    pub(super) fn daemon(&self) -> Option<&reyin_model::Error> {
        match self {
            Self::Daemon(error, _) => Some(error),
            Self::Api(_) => None,
        }
    }

    /// Whether the call reached the daemon and may or may not have been applied.
    fn outcome_unknown(&self) -> bool {
        matches!(self, Self::Daemon(error, Stage::Call) if outcome_unknown(error))
    }

    /// Whether the failure happened before anything was sent (the platform has no transport, or
    /// connecting failed).
    fn nothing_sent(&self) -> bool {
        matches!(self, Self::Api(_) | Self::Daemon(_, Stage::Connect))
    }

    /// The error of a connect or of a call whose usage-class refusal means "not offered here"
    /// (the `api.info` probe).
    pub(super) fn into_probe_error(self) -> ApiError {
        match self {
            Self::Api(error) => error,
            Self::Daemon(error, stage) => map_error(&error, stage),
        }
    }

    /// The error of a hub call: a usage-class refusal on an open connection is "refused" (the
    /// daemon looked at the request and said no), never "not offered".
    pub(super) fn into_call_error(self) -> ApiError {
        match self {
            Self::Api(error) => error,
            Self::Daemon(error, Stage::Call) if error.code == ErrorCode::EUnsupportedOption => {
                ApiError::new(ApiErrorKind::Refused).with_code("refused")
            }
            Self::Daemon(error, stage) => map_error(&error, stage),
        }
    }
}

/// Whether the outcome of a call that failed with `error` may be unknown: the daemon may or may
/// not have acted, so the same key must be used to repeat it.
fn outcome_unknown(error: &reyin_model::Error) -> bool {
    matches!(
        error.code,
        ErrorCode::ETransportPipe
            | ErrorCode::ETransportBusy
            | ErrorCode::ETransportTimeout
            | ErrorCode::EInternal
    )
}

/// What identifies "the same person action": the method and a 128-bit digest of its parameters.
/// The digest, not the text: a kept key must not keep a copy of what the person typed (the sample
/// of a dry run), even for the two minutes it waits for a retry.
pub(super) fn action_id(method: &str, params: &Value) -> String {
    use std::hash::{Hash, Hasher};
    let text = params.to_string();
    let lane = |seed: u8| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        seed.hash(&mut hasher);
        method.hash(&mut hasher);
        text.hash(&mut hasher);
        hasher.finish()
    };
    format!("{method}\u{1}{:016x}{:016x}", lane(1), lane(2))
}

/// Where the daemon is, and which mode reaches it. The two are never mixed: a service
/// directory is never tried after a data directory failed, nor the reverse (CA-31).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Endpoint {
    /// The default mode: the data directory of a daemon run by this user.
    Data(PathBuf),
    /// The service-user mode (T142): the control directory of the daemon of the account
    /// `reyin`. The value is as given; the library refuses one that is empty or relative.
    Service(PathBuf),
}

/// The control session.
pub(super) struct Session {
    /// Where to connect; `None` where the platform has no transport.
    endpoint: Option<Endpoint>,
    /// The open connection, if any.
    client: Mutex<Option<ControlClient>>,
    /// Keys kept for one retry, oldest first.
    kept: StdMutex<Vec<(String, IdempotencyKey, Instant)>>,
}

impl Session {
    /// A session for `endpoint` (`None`: not on this platform).
    pub(super) fn new(endpoint: Option<Endpoint>) -> Self {
        Self {
            endpoint,
            client: Mutex::new(None),
            kept: StdMutex::new(Vec::new()),
        }
    }

    /// The endpoint, for `Debug`.
    pub(super) fn endpoint(&self) -> Option<&Endpoint> {
        self.endpoint.as_ref()
    }

    /// The connection slot, connected: the first call connects, later calls reuse it.
    async fn connected(&self) -> Result<MutexGuard<'_, Option<ControlClient>>, Failure> {
        let Some(endpoint) = &self.endpoint else {
            return Err(Failure::Api(
                ApiError::new(ApiErrorKind::Unavailable)
                    .with_code(ApiError::CODE_NOT_ON_THIS_PLATFORM),
            ));
        };
        let mut slot = self.client.lock().await;
        if slot.is_none() {
            // One mode per session, no fall back: the facade checks everything before any
            // token byte is sent, and the token never leaves it.
            let client = match endpoint {
                Endpoint::Data(dir) => ControlClient::connect(dir).await,
                Endpoint::Service(dir) => ControlClient::connect_service(dir).await,
            }
            .map_err(|e| Failure::Daemon(e, Stage::Connect))?;
            *slot = Some(client);
        }
        Ok(slot)
    }

    /// The client in a connected slot.
    fn client_of(slot: &mut Option<ControlClient>) -> Result<&mut ControlClient, Failure> {
        slot.as_mut()
            .ok_or_else(|| Failure::Api(ApiError::new(ApiErrorKind::Transport)))
    }

    /// The end of a call: a transport or permission error drops the connection (the next call
    /// connects again); a refusal of the call itself keeps it.
    fn settle<T>(
        mut slot: MutexGuard<'_, Option<ControlClient>>,
        result: Result<T, reyin_model::Error>,
    ) -> Result<T, Failure> {
        result.map_err(|error| {
            if !matches!(
                error.code,
                ErrorCode::EUnsupportedOption | ErrorCode::EPrinterNotFound
            ) {
                *slot = None;
            }
            Failure::Daemon(error, Stage::Call)
        })
    }

    /// Call a read method.
    pub(super) async fn read(&self, method: &str, params: Value) -> Result<Value, Failure> {
        let mut slot = self.connected().await?;
        let result = Self::client_of(&mut slot)?.call(method, params).await;
        Self::settle(slot, result)
    }

    /// The key for the action `id`: the one kept after an unknown outcome (if it has not expired),
    /// else a new one. The `Option` holds the time a kept key was kept at (`Some` means a retry).
    fn key_for(&self, id: &str) -> (IdempotencyKey, Option<Instant>) {
        let mut kept = self
            .kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.retain(|(_, _, at)| at.elapsed() < KEY_TTL);
        match kept.iter().position(|(kept_id, _, _)| kept_id == id) {
            Some(at) => {
                let (_, key, kept_at) = kept.remove(at);
                (key, Some(kept_at))
            }
            None => (IdempotencyKey::generate(), None),
        }
    }

    /// The end of a keyed call.
    ///
    /// * A call that reached the daemon and **succeeded** forgets every kept key (a later press of
    ///   any of those buttons is a new action).
    /// * One that ended in an **unknown outcome** forgets the kept keys of every *other* action
    ///   (something else may have been applied since, so a replay of theirs would act as a no-op),
    ///   then keeps its own key for one retry, unless this already was the retry. It is reported as
    ///   [`ApiErrorKind::UnknownOutcome`].
    /// * A retry that failed **before anything was sent** (no connection) gives its key back, with
    ///   the time it was kept at, so a failed connect does not use up the one retry.
    fn settle_key<T>(
        &self,
        id: String,
        key: IdempotencyKey,
        kept_at: Option<Instant>,
        result: Result<T, Failure>,
    ) -> Result<T, Failure> {
        let mut kept = self
            .kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match result {
            Ok(value) => {
                kept.clear();
                Ok(value)
            }
            Err(failure) if failure.outcome_unknown() => {
                kept.retain(|(kept_id, _, _)| *kept_id == id);
                if kept_at.is_none() {
                    if kept.len() >= MAX_KEPT_KEYS {
                        kept.remove(0);
                    }
                    kept.push((id, key, Instant::now()));
                }
                Err(Failure::Api(
                    ApiError::new(ApiErrorKind::UnknownOutcome).with_code("unknown_outcome"),
                ))
            }
            Err(failure) => {
                if let Some(at) = kept_at
                    && failure.nothing_sent()
                {
                    kept.push((id, key, at));
                }
                Err(failure)
            }
        }
    }

    /// One keyed call of a method that needs no confirmation.
    async fn send(
        &self,
        method: &str,
        params: Value,
        key: &IdempotencyKey,
    ) -> Result<Value, Failure> {
        let mut slot = self.connected().await?;
        let result = Self::client_of(&mut slot)?
            .mutate(method, params, key)
            .await;
        Self::settle(slot, result)
    }

    /// Call a method that changes state. The name is a string literal at every call site
    /// (`tests/unconfirmed_calls.rs` reads it); one that needs a confirmation is refused by the
    /// facade, and goes through [`Session::mutate_confirmed`].
    pub(super) async fn mutate(&self, method: &str, params: Value) -> Result<Value, Failure> {
        let id = action_id(method, &params);
        let (key, kept_at) = self.key_for(&id);
        let result = self.send(method, params, &key).await;
        self.settle_key(id, key, kept_at, result)
    }

    /// Call a method the daemon does not confirm but the editor asks about first (BA-23): the proof
    /// of the native window must be for the kind that goes with `method` ([`asked_method_of`]) and
    /// for `target` (the batch the window was about, `daemon:3`), or nothing is sent.
    pub(super) async fn mutate_asked(
        &self,
        method: &str,
        params: Value,
        proof: &HostConfirmed,
        target: &str,
    ) -> Result<Value, Failure> {
        if asked_method_of(proof.kind()) != Some(method) || proof.operation().target() != target {
            return Err(Failure::Api(
                ApiError::new(ApiErrorKind::Refused).with_code("confirmation_mismatch"),
            ));
        }
        self.mutate(method, params).await
    }

    /// Call one of the five methods that need a person. The port is asked first, with no lock
    /// held; `None` from the port (the person said no, or answered too fast) sends nothing and
    /// gives `Ok(None)`. The confirmation is made from the answer by the mint point, for
    /// `operation` only, and consumed by the call: a retry asks a new dialog.
    ///
    /// `still_true` runs **after the dialog and before the answer is spent**: it reads again what
    /// the dialog stated (a run's change counter and held step) and says whether it is still so. If
    /// not, nothing is sent, the answer is dropped unspent and the call is refused with the code
    /// `changed` ("look again"). A call whose dialog states nothing that can change passes
    /// `async || true`.
    pub(super) async fn mutate_confirmed(
        &self,
        method: &str,
        params: Value,
        port: &dyn ConfirmPort,
        summary: ConfirmSummary,
        operation: &Operation,
        still_true: impl AsyncFnOnce() -> bool,
    ) -> Result<Option<Value>, Failure> {
        // The question the person is asked must be the one for this operation, and the call must be
        // the one the question is about: refuse any other pairing before the dialog, so a
        // confirmation for one thing is never shown for, or spent on, another.
        if method_of(operation.kind()) != Some(method)
            || !summary.operation.is_same_as(operation)
            || !params_name(method, &params, operation)
        {
            return Err(Failure::Api(
                ApiError::new(ApiErrorKind::Refused).with_code("confirmation_mismatch"),
            ));
        }
        let Some(answer) = port.ask(summary) else {
            if port.refused_by_gate() {
                return Err(Failure::Api(ApiError::dialog_busy()));
            }
            return Ok(None);
        };
        if !still_true().await {
            drop(answer);
            return Err(Failure::Api(
                ApiError::new(ApiErrorKind::Refused).with_code(CODE_CHANGED),
            ));
        }
        let Ok(confirmation) = origin::user_confirmation(answer, operation) else {
            // An answer for another operation: nothing is sent.
            return Ok(None);
        };
        let id = action_id(method, &params);
        let (key, kept_at) = self.key_for(&id);
        let result = async {
            let mut slot = self.connected().await?;
            let result = Self::client_of(&mut slot)?
                .mutate_confirmed(method, params, &key, confirmation)
                .await;
            Self::settle(slot, result)
        }
        .await;
        self.settle_key(id, key, kept_at, result).map(Some)
    }

    /// Make every kept key `by` older (tests: the expiry without waiting). The tests that use
    /// it talk to a fake service over a Unix socket, so they are Unix only.
    #[cfg(all(test, unix))]
    pub(super) fn age_kept(&self, by: Duration) {
        for (_, _, at) in self
            .kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter_mut()
        {
            *at = at.checked_sub(by).unwrap_or(*at);
        }
    }

    /// How many keys wait for a retry (tests; Unix only, like [`Self::age_kept`]).
    #[cfg(all(test, unix))]
    pub(super) fn kept_keys(&self) -> usize {
        self.kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}
