//! The Run history area's calls on the control API: `HistoryApi` for
//! [`ControlAutomationApi`].
//!
//! * `flow.history` and `flow.run_status` are reads. `flow.run` is the one call that changes state,
//!   and it is **always** sent with `mode: "dry"`: the literal is in this file once and no
//!   parameter, argument or screen state can change it (test `no_live_run_is_reachable`). The
//!   daemon's own default is a live run, so the mode is never left out. The call needs no
//!   confirmation and is listed in `UNCONFIRMED_MUTATIONS` (BA-23).
//! * Every reply is parsed once, here: text goes through `display_text` (bounded), a state or a
//!   failure code is matched to an enum (a word this version does not know is `Other` and is never
//!   shown as the sentence), a list is cut to the rows the request asked for, and a member this
//!   version does not know is never copied. A step carries no value of the run's data because the
//!   daemon sends none.
//! * **The sample is not kept.** It travels as the `trigger` member of the one request and is not
//!   written to a log or a `Debug` output. The session keeps a key for a retry after an unknown
//!   outcome under a digest of the parameters, not their text (`session::action_id`).
//! * **The error rule.** The facade drops the daemon's slug, so a refused dry run is explained by
//!   asking again: when `flow.list` says the flow is off, the error carries the code
//!   [`CODE_FLOW_OFF`]. Daemon text is never copied into an error.

use super::ControlAutomationApi;
use super::hub::{array, list_params, next_cursor, num, run_mode_word};
use super::session::Failure;
use async_trait::async_trait;
use reyin_editor_core::screens::automation::history::{
    Awaiting, BatchRow, CODE_FLOW_OFF, HistoryApi, MAX_BATCHES, MAX_STEPS, RunDetail, RunFilter,
    RunId, RunParts, RunRow, RunStart, RunWatch, SamplePayload, StepRow,
};
use reyin_editor_core::screens::automation::hub::{FlowId, RunState};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, CONTROL_LIST_CAP, Cursor, Page, PageRequest,
};
use serde_json::{Value, json};

/// The excerpt of a run as text: a string as it is, anything else as its JSON text (the daemon
/// cuts it to 1 KiB). Read only; `RunRow::from_parts` cleans and bounds it.
fn excerpt_text(value: &Value) -> Option<String> {
    match value.get("excerpt")? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// One run of `flow.history`; a run without an id is skipped (it could not be opened).
fn parse_run(value: &Value) -> Option<RunRow> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("");
    let id = text("run_id");
    if id.is_empty() {
        return None;
    }
    let excerpt = excerpt_text(value);
    let row = RunRow::from_parts(&RunParts {
        run_id: id,
        state: text("state"),
        trigger_kind: text("trigger_kind"),
        started_at: num(value, "started_at"),
        ended_at: num(value, "ended_at"),
        error_code: value.get("error_code").and_then(Value::as_str),
        excerpt: excerpt.as_deref(),
    });
    // A dry run is told from a live one; a service that does not say stays "not reported".
    Some(row.with_mode(run_mode_word(value)))
}

fn parse_step(value: &Value) -> StepRow {
    let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("");
    StepRow::from_parts(
        text("step"),
        text("state"),
        num(value, "attempts").unwrap_or(0),
        value.get("error_code").and_then(Value::as_str),
    )
}

fn parse_batch(value: &Value) -> BatchRow {
    let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("");
    BatchRow::from_parts(text("batch_id"), text("state"))
}

fn parse_awaiting(value: &Value) -> Option<Awaiting> {
    let awaiting = value.get("awaiting").filter(|a| a.is_object())?;
    Some(Awaiting::from_parts(
        awaiting.get("hold").and_then(Value::as_str).unwrap_or(""),
        awaiting.get("step").and_then(Value::as_str),
        num(awaiting, "labels"),
    ))
}

/// A whole `flow.run_status` reply, parsed once.
pub(super) fn parse_detail(reply: &Value) -> RunDetail {
    RunDetail::new(
        RunState::parse(reply.get("state").and_then(Value::as_str).unwrap_or("")),
        num(reply, "seq").unwrap_or(0),
        array(reply, "steps")
            .iter()
            .take(MAX_STEPS)
            .map(parse_step)
            .collect(),
        array(reply, "batches")
            .iter()
            .take(MAX_BATCHES)
            .map(parse_batch)
            .collect(),
        parse_awaiting(reply),
    )
}

impl ControlAutomationApi {
    /// Whether `flow.list` says the flow is switched off (`None`: the flow is not listed or the
    /// answer could not be read).
    async fn flow_is_off(&self, flow: &FlowId) -> Option<bool> {
        let id = flow.as_str();
        self.search("flow.list", "flows", |row| {
            (row.get("flow_id").and_then(Value::as_str) == Some(id))
                .then(|| row.get("enabled").and_then(Value::as_bool) == Some(false))
        })
        .await
        .ok()
        .flatten()
    }
}

#[async_trait(?Send)]
impl HistoryApi for ControlAutomationApi {
    async fn flow_history(
        &self,
        flow: &FlowId,
        filter: RunFilter,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<RunRow>, ApiError> {
        let mut params = list_params(page, after.as_ref());
        if let Some(object) = params.as_object_mut() {
            object.insert("flow_id".to_owned(), flow.as_str().into());
            let words: Vec<&str> = filter
                .states
                .iter()
                .filter_map(|s| RunFilter::word(*s))
                .collect();
            if !words.is_empty() {
                object.insert("states".to_owned(), words.into());
            }
        }
        let reply = self
            .session
            .read("flow.history", params)
            .await
            .map_err(Failure::into_call_error)?;
        let rows = array(&reply, "runs")
            .iter()
            .take(CONTROL_LIST_CAP as usize)
            .filter_map(parse_run)
            .collect::<Vec<_>>();
        let ids: Vec<RunId> = rows.iter().map(|r| r.id.clone()).collect();
        self.remember_runs(flow.as_str(), None, &ids);
        Ok(Page::new(rows, page, next_cursor(&reply), None))
    }

    async fn run_detail(&self, run: &RunId) -> Result<RunDetail, ApiError> {
        let reply = self
            .session
            .read("flow.run_status", json!({ "run_id": run.as_str() }))
            .await
            .map_err(Failure::into_call_error)?;
        Ok(parse_detail(&reply))
    }

    async fn watch_run(&self, run: &RunId, since_seq: u64) -> Result<RunWatch, ApiError> {
        let reply = self
            .session
            .read(
                "flow.run_status",
                json!({ "run_id": run.as_str(), "since_seq": since_seq }),
            )
            .await
            .map_err(Failure::into_call_error)?;
        if reply.get("changed").and_then(Value::as_bool) == Some(false) {
            return Ok(RunWatch::Unchanged);
        }
        Ok(RunWatch::Changed(parse_detail(&reply)))
    }

    async fn dry_run(
        &self,
        flow: &FlowId,
        payload: Option<SamplePayload>,
    ) -> Result<RunStart, ApiError> {
        // The mode is a literal of this file: a dry run is the only run this screen can start.
        let mut params = json!({ "flow_id": flow.as_str(), "mode": "dry" });
        if let (Some(payload), Some(object)) = (payload, params.as_object_mut()) {
            object.insert("trigger".to_owned(), payload.to_value());
        }
        let reply = match self.session.mutate("flow.run", params).await {
            Ok(reply) => reply,
            Err(failure) => {
                let error = failure.into_call_error();
                // The daemon refuses a dry run of a flow that is off, and the facade drops why.
                if error.kind == ApiErrorKind::Refused && self.flow_is_off(flow).await == Some(true)
                {
                    return Err(error.with_code(CODE_FLOW_OFF));
                }
                return Err(error);
            }
        };
        let run = reply
            .get("run_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            // A run the daemon made but did not name cannot be watched: the person looks in the list.
            .ok_or_else(|| ApiError::new(ApiErrorKind::UnknownOutcome).with_code("no_run_id"))?;
        Ok(RunStart {
            run: RunId::new(run.to_owned()),
            state: RunState::parse(reply.get("state").and_then(Value::as_str).unwrap_or("")),
            seq: num(&reply, "seq").unwrap_or(0),
        })
    }
}
