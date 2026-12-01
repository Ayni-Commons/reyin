//! The hub area's calls on the control API: `HubApi` for [`ControlAutomationApi`].
//!
//! * Every reply is parsed once, here: text goes through `display_text` (bounded), a name that
//!   must go back to the daemon is kept raw in an opaque type that is never shown, a state or a
//!   failure code is matched to an enum (a word this version does not know becomes `Other` and
//!   is never shown), and a list is cut to the rows the request asked for.
//! * **The error rule.** A failed call shows the fixed sentence of its kind. The facade drops the
//!   daemon's slug and issues, so "why" is decided by asking again: a refused
//!   `flow.set_enabled` re-reads `flow.list`, and `approved: false` becomes the code
//!   `needs_approval`. Daemon text is never copied into an error.
//! * `hooks.status` without a listener (`-32070`, which the facade maps to the busy class with
//!   the daemon's text) is [`HooksStatus::listener_off`], not an error. The facade drops the
//!   code, so the one fixed phrase of that handler is matched (test
//!   `the_listener_off_phrase_is_the_daemons`); any other busy answer stays an error.
//! * The two calls that need a person ask the port first: Resume sends nothing when the person
//!   declines, and Release builds its dialog from the name `connection.list` gives, not from
//!   anything the page holds.

use super::ControlAutomationApi;
use super::session::Failure;
use crate::host::confirm::{ConfirmKind, ConfirmSummary, Operation};
use async_trait::async_trait;
use reyin_editor_core::screens::automation::hub::{
    CODE_NEEDS_APPROVAL, ConnectionName, ConnectionRow, Credential, FlowId, FlowRow, FlowState,
    HooksConnection, HooksStatus, HubApi, LastRun, Listener, ListenerState, MAX_STATUS_ROWS,
    MAX_TRIGGERS, NAME_CHARS, NotRunningReason, Outcome, PollerRole, PollerRow, PollerState,
    Rejected, RunBrief, RunProblem, RunState, TEXT_CHARS, TriggerKind, TriggerSummary,
    WARNING_CHARS,
};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, CONTROL_LIST_CAP, Cursor, Page, PageRequest, display_text,
};
use reyin_model::ErrorCode;
use serde_json::{Value, json};

/// The phrase of the daemon's `hooks.status` when no listener runs (`hooks_methods.rs`, `status`).
pub(super) const LISTENER_OFF_PHRASE: &str = "no connection is configured";
/// The most pages read while looking for one flow or connection (a bound, not a promise).
const SEARCH_PAGES: usize = 20;
/// The most pollers kept per connection.
const MAX_POLLERS: usize = 16;

fn text(value: &Value, key: &str, max: usize) -> reyin_editor_core::screens::DisplayText {
    display_text(value.get(key).and_then(Value::as_str).unwrap_or(""), max)
}

fn opt_text(
    value: &Value,
    key: &str,
    max: usize,
) -> Option<reyin_editor_core::screens::DisplayText> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(|t| display_text(t, max))
}

pub(super) fn num(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

/// The `mode` word of a `flow.history` row (`live`, `dry`), empty when the service gives none.
pub(super) fn run_mode_word(value: &Value) -> &str {
    value.get("mode").and_then(Value::as_str).unwrap_or("")
}

pub(super) fn small(value: &Value, key: &str) -> Option<u32> {
    num(value, key).map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

pub(super) fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub(super) fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn parse_trigger(value: &Value) -> TriggerSummary {
    TriggerSummary {
        kind: TriggerKind::parse(value.get("kind").and_then(Value::as_str).unwrap_or("")),
        connection: opt_text(value, "connection", NAME_CHARS),
        topic: opt_text(value, "topic", NAME_CHARS),
        every_secs: small(value, "every_secs"),
        reconcile_secs: small(value, "reconcile_secs"),
    }
}

/// One row of `flow.list`; a row without an id is skipped (it could not be acted on).
fn parse_flow(value: &Value) -> Option<FlowRow> {
    let id = value.get("flow_id").and_then(Value::as_str)?;
    if id.is_empty() {
        return None;
    }
    Some(FlowRow {
        id: FlowId::new(id.to_owned()),
        name: text(value, "name", NAME_CHARS),
        revision: small(value, "revision").unwrap_or(0),
        enabled: flag(value, "enabled"),
        approved: flag(value, "approved"),
        held: flag(value, "held"),
        state: if value.get("state").and_then(Value::as_str) == Some("imported_inactive") {
            FlowState::ImportedInactive
        } else {
            FlowState::ActiveRevision
        },
        updated_at: num(value, "updated_at").unwrap_or(0),
        triggers: array(value, "triggers")
            .iter()
            .take(MAX_TRIGGERS)
            .map(parse_trigger)
            .collect(),
        last: LastRun::NotRead,
    })
}

pub(super) fn next_cursor(reply: &Value) -> Option<Cursor> {
    reply
        .get("next_cursor")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(|c| Cursor::new(c.to_owned()))
}

/// The params of a list call: the limit (never above the cap) and the cursor as it came.
pub(super) fn list_params(page: PageRequest, after: Option<&Cursor>) -> Value {
    let mut params = json!({ "limit": page.limit().min(CONTROL_LIST_CAP) });
    if let (Some(after), Some(object)) = (after, params.as_object_mut()) {
        object.insert("cursor".to_owned(), json!(after.as_str()));
    }
    params
}

fn parse_poller(value: &Value) -> PollerRow {
    PollerRow {
        topic: text(value, "topic", NAME_CHARS),
        role: match value.get("role").and_then(Value::as_str) {
            Some("poll") => PollerRole::Poll,
            Some("reconcile") => PollerRole::Reconcile,
            _ => PollerRole::Other,
        },
        every_secs: small(value, "every_secs"),
        state: match value.get("state").and_then(Value::as_str) {
            Some("idle") => PollerState::Idle,
            Some("backoff") => PollerState::Backoff,
            Some("paused") => PollerState::Paused,
            Some("not_running") => PollerState::NotRunning,
            _ => PollerState::Other,
        },
        reason: value
            .get("reason")
            .and_then(Value::as_str)
            .map(NotRunningReason::parse),
        consecutive_failures: small(value, "consecutive_failures").unwrap_or(0),
        last_error: opt_text(value, "last_error", NAME_CHARS),
        last_success_at: num(value, "last_success_at"),
        truncated_runs: num(value, "truncated_runs").unwrap_or(0),
        throttled_runs: num(value, "throttled_runs").unwrap_or(0),
    }
}

fn parse_rejected(value: Option<&Value>) -> Rejected {
    let mut rejected = Rejected::default();
    let Some(map) = value.and_then(Value::as_object) else {
        return rejected;
    };
    // The daemon's own keys (`REJECTED_KEYS`, the variants of `RejectClass` in snake case); any
    // other key is counted under `other`, never dropped.
    for (class, count) in map {
        let slot = rejected.slot(class);
        *slot = slot.saturating_add(count.as_u64().unwrap_or(0));
    }
    rejected
}

fn parse_hooks_connection(value: &Value) -> Option<HooksConnection> {
    let id = value.get("connection").and_then(Value::as_str)?;
    Some(HooksConnection {
        id: ConnectionName::new(id.to_owned()),
        name: display_text(id, NAME_CHARS),
        last_verified_at: num(value, "last_verified_at"),
        accepted: num(value, "accepted").unwrap_or(0),
        duplicate: num(value, "duplicate").unwrap_or(0),
        rejected: parse_rejected(value.get("rejected")),
        secret_ok: flag(value, "secret_ok"),
        queue_depth: num(value, "queue_depth").unwrap_or(0),
        // Additive: an older daemon leaves it out, and the count is then taken as exact below the cap.
        queue_depth_capped: flag(value, "queue_depth_capped"),
        expiring_soon: num(value, "expiring_soon").unwrap_or(0),
        clock_skew_ms: value.get("clock_skew_ms").and_then(Value::as_i64),
        polling: array(value, "polling")
            .iter()
            .take(MAX_POLLERS)
            .map(parse_poller)
            .collect(),
        credential: match value.get("credential").and_then(Value::as_str) {
            Some("separate") => Some(Credential::Separate),
            Some("shared") => Some(Credential::Shared),
            _ => None,
        },
    })
}

/// A whole `hooks.status` reply, parsed once.
fn parse_hooks(reply: &Value) -> HooksStatus {
    let listener = reply.get("listener").unwrap_or(&Value::Null);
    let state_word = listener.get("state").and_then(Value::as_str).unwrap_or("");
    let state = ListenerState::parse(state_word);
    HooksStatus {
        listener: Listener {
            state,
            // The daemon's word for a state this version does not know: for a Details line only.
            state_word: (state == ListenerState::Other && !state_word.is_empty())
                .then(|| display_text(state_word, TEXT_CHARS)),
            bind: opt_text(listener, "bind", TEXT_CHARS),
            tls: flag(listener, "tls"),
            tls_not_after: listener.get("tls_not_after").and_then(Value::as_i64),
            allow_non_loopback: flag(listener, "allow_non_loopback"),
        },
        tls_handshake_failures: num(reply, "tls_handshake_failures").unwrap_or(0),
        held_expiring: num(reply, "held_expiring").unwrap_or(0),
        expiring_window_secs: num(reply, "expiring_window_secs").unwrap_or(0),
        connections: array(reply, "connections")
            .iter()
            .take(MAX_STATUS_ROWS)
            .filter_map(parse_hooks_connection)
            .collect(),
        warnings: array(reply, "warnings")
            .iter()
            .filter_map(Value::as_str)
            .take(MAX_STATUS_ROWS)
            .map(|w| display_text(w, WARNING_CHARS))
            .collect(),
    }
}

/// Whether a failure is the daemon's "no listener" answer to `hooks.status`.
fn is_listener_off(failure: &Failure) -> bool {
    failure.daemon().is_some_and(|e| {
        e.code == ErrorCode::ETransportBusy && e.message.contains(LISTENER_OFF_PHRASE)
    })
}

impl ControlAutomationApi {
    /// Read pages of `method` (`flow.list` or `connection.list`) until `found` takes a row, at most
    /// [`SEARCH_PAGES`] pages. Used to ask again after a refusal, and to name a connection from
    /// the daemon's own list.
    pub(super) async fn search<T>(
        &self,
        method: &str,
        key: &str,
        mut found: impl FnMut(&Value) -> Option<T>,
    ) -> Result<Option<T>, ApiError> {
        let mut after: Option<Cursor> = None;
        for _ in 0..SEARCH_PAGES {
            let reply = self
                .session
                .read(
                    method,
                    list_params(PageRequest::control(CONTROL_LIST_CAP), after.as_ref()),
                )
                .await
                .map_err(Failure::into_call_error)?;
            if let Some(hit) = array(&reply, key)
                .iter()
                .take(CONTROL_LIST_CAP as usize)
                .find_map(&mut found)
            {
                return Ok(Some(hit));
            }
            match next_cursor(&reply) {
                Some(next) => after = Some(next),
                None => return Ok(None),
            }
        }
        Ok(None)
    }
}

#[async_trait(?Send)]
impl HubApi for ControlAutomationApi {
    async fn list_flows(
        &self,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<FlowRow>, ApiError> {
        let reply = self
            .session
            .read("flow.list", list_params(page, after.as_ref()))
            .await
            .map_err(Failure::into_call_error)?;
        let rows = array(&reply, "flows")
            .iter()
            .take(CONTROL_LIST_CAP as usize)
            .filter_map(parse_flow)
            .collect();
        Ok(Page::new(rows, page, next_cursor(&reply), None))
    }

    async fn last_run(&self, flow: &FlowId) -> Result<Option<RunBrief>, ApiError> {
        let reply = self
            .session
            .read(
                "flow.history",
                json!({ "flow_id": flow.as_str(), "limit": 1 }),
            )
            .await
            .map_err(Failure::into_call_error)?;
        Ok(array(&reply, "runs").first().map(|run| RunBrief {
            state: RunState::parse(run.get("state").and_then(Value::as_str).unwrap_or("")),
            problem: run
                .get("error_code")
                .and_then(Value::as_str)
                .map(RunProblem::from_code),
            started_at: num(run, "started_at"),
            ended_at: num(run, "ended_at"),
        }))
    }

    async fn set_flow_enabled(&self, flow: &FlowId, enabled: bool) -> Result<(), ApiError> {
        let result = self
            .session
            .mutate(
                "flow.set_enabled",
                json!({ "flow_id": flow.as_str(), "enabled": enabled }),
            )
            .await;
        let Err(failure) = result else {
            return Ok(());
        };
        let error = failure.into_call_error();
        if !(enabled && error.kind == ApiErrorKind::Refused) {
            return Err(error);
        }
        // Why was it refused? Ask again: a row that is not approved is the answer the person can
        // act on. Anything else stays the plain refusal (the daemon's text is not used).
        let id = flow.as_str();
        let unapproved = self
            .search("flow.list", "flows", |row| {
                (row.get("flow_id").and_then(Value::as_str) == Some(id))
                    .then(|| !flag(row, "approved"))
            })
            .await
            .ok()
            .flatten()
            .unwrap_or(false);
        Err(if unapproved {
            error.with_code(CODE_NEEDS_APPROVAL)
        } else {
            error
        })
    }

    async fn delete_flow(&self, flow: &FlowId) -> Result<(), ApiError> {
        self.session
            .mutate("flow.delete", json!({ "flow_id": flow.as_str() }))
            .await
            .map(|_| ())
            .map_err(Failure::into_call_error)
    }

    async fn hooks_status(&self) -> Result<HooksStatus, ApiError> {
        match self.session.read("hooks.status", json!({})).await {
            Ok(reply) => Ok(parse_hooks(&reply)),
            Err(failure) if is_listener_off(&failure) => Ok(HooksStatus::listener_off()),
            Err(failure) => Err(failure.into_call_error()),
        }
    }

    async fn automation_paused(&self) -> Result<bool, ApiError> {
        let reply = self
            .session
            .read("automation.status", json!({}))
            .await
            .map_err(Failure::into_call_error)?;
        // A reply without the answer is not read as "running": the kill switch must not lie.
        reply
            .get("paused")
            .and_then(Value::as_bool)
            .ok_or_else(|| ApiError::new(ApiErrorKind::Unavailable))
    }

    async fn pause_automation(&self) -> Result<(), ApiError> {
        self.session
            .mutate("automation.pause", json!({}))
            .await
            .map(|_| ())
            .map_err(Failure::into_call_error)
    }

    async fn resume_automation(&self) -> Result<Outcome, ApiError> {
        let operation = Operation::target_only(ConfirmKind::ResumeAutomation, "");
        let answer = self
            .session
            .mutate_confirmed(
                "automation.resume",
                json!({}),
                self.port.as_ref(),
                ConfirmSummary::new(operation.clone()),
                &operation,
                async || true,
            )
            .await
            .map_err(Failure::into_call_error)?;
        Ok(answer.map_or(Outcome::Declined, |_| Outcome::Done))
    }

    async fn list_connections(
        &self,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<ConnectionRow>, ApiError> {
        let reply = self
            .session
            .read("connection.list", list_params(page, after.as_ref()))
            .await
            .map_err(Failure::into_call_error)?;
        let rows = array(&reply, "connections")
            .iter()
            .take(CONTROL_LIST_CAP as usize)
            .filter_map(parse_connection)
            .collect();
        Ok(Page::new(rows, page, next_cursor(&reply), None))
    }

    async fn connection_quarantined(&self, name: &ConnectionName) -> Result<bool, ApiError> {
        let reply = self
            .session
            .read("connection.get", json!({ "connection": name.as_str() }))
            .await
            .map_err(Failure::into_call_error)?;
        // A daemon that does not say cannot be assumed to say "no".
        reply
            .get("quarantined")
            .and_then(Value::as_bool)
            .ok_or_else(|| ApiError::new(ApiErrorKind::Unavailable))
    }

    async fn quarantine_connection(&self, name: &ConnectionName) -> Result<(), ApiError> {
        self.session
            .mutate(
                "connection.quarantine",
                json!({ "connection": name.as_str() }),
            )
            .await
            .map(|_| ())
            .map_err(Failure::into_call_error)
    }

    async fn release_connection(&self, name: &ConnectionName) -> Result<Outcome, ApiError> {
        // The dialog names the connection the daemon lists, not a string from the page.
        let wanted = name.as_str();
        let host_side = self
            .search("connection.list", "connections", |row| {
                (row.get("connection").and_then(Value::as_str) == Some(wanted))
                    .then(|| text(row, "connection", NAME_CHARS))
            })
            .await?
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound).with_code("not_found"))?;
        let operation = Operation::target_only(ConfirmKind::ReleaseConnection, wanted);
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(host_side);
        let answer = self
            .session
            .mutate_confirmed(
                "connection.release",
                json!({ "connection": wanted }),
                self.port.as_ref(),
                summary,
                &operation,
                async || true,
            )
            .await
            .map_err(Failure::into_call_error)?;
        Ok(answer.map_or(Outcome::Declined, |_| Outcome::Done))
    }
}

fn parse_connection(value: &Value) -> Option<ConnectionRow> {
    let id = value.get("connection").and_then(Value::as_str)?;
    Some(ConnectionRow {
        id: ConnectionName::new(id.to_owned()),
        name: display_text(id, NAME_CHARS),
        preset: text(value, "preset", NAME_CHARS),
        secret_present: flag(value, "secret_present"),
        flows: small(value, "flows").unwrap_or(0),
    })
}
