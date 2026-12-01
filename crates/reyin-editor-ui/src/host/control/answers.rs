//! The answers to waiting runs on the control API: `AnswerApi` for
//! [`ControlAutomationApi`].
//!
//! * **The inbox** is composed here from reads: `flow.list` (at most [`INBOX_FLOW_CAP`] flows), then
//!   one `flow.history` per flow with the two waiting states, one after the other, then one
//!   `flow.run_status` per waiting run for what it waits for. No call lists the runs that wait across
//!   flows, so this is the bounded way; it says so when it cuts.
//! * **`flow.confirm_run` and `flow.resolve_run` are confirmed, and the dialog shows what this file
//!   read.** The page passes a run id and nothing else. The host reads `flow.run_status` and
//!   `automation.status` itself, builds the [`Operation`] from the run's change counter, the held
//!   step and the step's label count, shows a dialog built from the same facts and sends the call
//!   only after an answer for that same operation (`session::Session::mutate_confirmed`). Every
//!   fact the dialog states is a number or a fixed sentence; the label count is "up to N for this
//!   step", never a total, because a later step is checked again.
//! * **The run is read again after the dialog and before the answer is spent.** The digest of the
//!   operation binds the answer to the dialog, not the dialog to the run: so after the person pressed
//!   Confirm the host reads `flow.run_status` once more and, if the change counter or what the run
//!   waits for differs from what the dialog said, spends nothing and answers "changed, look again"
//!   ([`NotNow::Changed`]). This narrows the window to the time of one read for one client. The daemon
//!   takes no expected counter, so a **second client** acting on the same run in that moment is still
//!   not guarded: a cloud-version concern (BA-25).
//! * **After the answer the run is read again** ([`AnswerDone`]); a run that parked again at a later
//!   step says so.
//! * **A refusal is explained by asking again** (the facade drops the daemon's slug): paused, the
//!   run no longer waiting, or the connection quarantined. Daemon text is never copied.
//! * `flow.cancel_run` (Stop) is not confirmed and is listed in `UNCONFIRMED_MUTATIONS` (BA-23). The
//!   daemon cancels any run it holds, so the host reads the run first and sends it only for a run that
//!   waits or was interrupted (it does not stop a script that calls the daemon, but the screen never
//!   stops a running job).

use super::ControlAutomationApi;
use super::history::parse_detail;
use super::hub::{array, list_params, next_cursor, num};
use super::session::{CODE_CHANGED, Failure};
use crate::host::confirm::{ConfirmKind, ConfirmSummary, Operation, SummaryNote};
use async_trait::async_trait;
use reyin_editor_core::screens::automation::answers::{
    AnswerApi, AnswerDone, AnswerOutcome, INBOX_FLOW_CAP, INBOX_ROW_CAP, INBOX_RUNS_PER_FLOW,
    Inbox, NotNow, WaitingRun,
};
use reyin_editor_core::screens::automation::history::{Hold, RunDetail, RunId};
use reyin_editor_core::screens::automation::hub::RunState;
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, CONTROL_LIST_CAP, DisplayText, PageRequest, display_text,
};
use serde_json::{Value, json};

/// The most runs remembered with their flow (so a dialog can name the flow of a run the person saw in
/// a list). A bound, not a promise.
const MAX_KNOWN_RUNS: usize = 256;
/// The most pages of flows read while filling the inbox.
const FLOW_PAGES: usize = 3;

impl ControlAutomationApi {
    /// Remember which flow each run of a list belongs to: its id and, when the list gave it, its
    /// name.
    pub(super) fn remember_runs(&self, flow: &str, name: Option<&str>, runs: &[RunId]) {
        let mut known = self
            .run_flows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for run in runs {
            known.retain(|(id, _, _)| id != run.as_str());
            known.push_back((
                run.as_str().to_owned(),
                flow.to_owned(),
                name.map(str::to_owned),
            ));
        }
        while known.len() > MAX_KNOWN_RUNS {
            known.pop_front();
        }
    }

    /// The flow a run was listed under (its name, else its id), if the host saw it in a list.
    fn flow_of(&self, run: &RunId) -> Option<String> {
        self.run_flows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(id, _, _)| id == run.as_str())
            .map(|(_, flow, name)| name.clone().unwrap_or_else(|| flow.clone()))
    }

    /// The flow of a run the host has not listed (or no longer remembers): look for it among the
    /// flows' waiting runs, one `flow.history` each (at most the inbox's 50 flows). `None` when no
    /// flow lists it.
    async fn find_flow_of(&self, run: &RunId) -> Option<String> {
        if let Some(known) = self.flow_of(run) {
            return Some(known);
        }
        let (flows, _) = self.inbox_flows().await.ok()?;
        for (id, name) in flows {
            let reply = self
                .session
                .read(
                    "flow.history",
                    json!({
                        "flow_id": id,
                        "states": ["awaiting_confirmation", "interrupted"],
                        "limit": INBOX_RUNS_PER_FLOW,
                    }),
                )
                .await
                .ok()?;
            let found = array(&reply, "runs")
                .iter()
                .any(|r| r.get("run_id").and_then(Value::as_str) == Some(run.as_str()));
            if found {
                self.remember_runs(&id, Some(&name), std::slice::from_ref(run));
                return Some(name);
            }
        }
        None
    }

    /// The line a dialog names a run by: the flow (its name) and the run's own id, both cleaned.
    async fn run_line(&self, run: &RunId) -> DisplayText {
        let flow = self.find_flow_of(run).await;
        let text = match flow {
            Some(flow) => format!("{flow}, run {}", run.as_str()),
            None => format!("run {}", run.as_str()),
        };
        display_text(&text, 120)
    }

    /// The run as the service reports it now.
    async fn read_run(&self, run: &RunId) -> Result<RunDetail, ApiError> {
        let reply = self
            .session
            .read("flow.run_status", json!({ "run_id": run.as_str() }))
            .await
            .map_err(Failure::into_call_error)?;
        Ok(parse_detail(&reply))
    }

    /// Whether all automation is paused (`automation.status`). A reply that does not say is an error:
    /// an answer is never offered on a guess about the kill switch.
    async fn is_paused(&self) -> Result<bool, ApiError> {
        self.kill_switch().await.map(|(paused, _)| paused)
    }

    /// `automation.status`: whether automation is paused, and whether any connection of the host is
    /// quarantined. The run's own connection is not named by any call, so the second is only a hint
    /// for explaining a refusal.
    async fn kill_switch(&self) -> Result<(bool, bool), ApiError> {
        let reply = self
            .session
            .read("automation.status", json!({}))
            .await
            .map_err(Failure::into_call_error)?;
        let paused = reply
            .get("paused")
            .and_then(Value::as_bool)
            .ok_or_else(|| ApiError::new(ApiErrorKind::Unavailable))?;
        let quarantined = !array(&reply, "quarantined").is_empty();
        Ok((paused, quarantined))
    }

    /// The run after an answer: read again, falling back to the state the answer reported.
    async fn after_answer(&self, run: &RunId, reply: &Value) -> AnswerOutcome {
        // A skip says `batches_untouched` (CA A-b): a batch the skipped step made is left going.
        let batches_untouched = match reply.get("batches_untouched") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Array(a)) => !a.is_empty(),
            _ => false,
        };
        match self.read_run(run).await {
            Ok(detail) => AnswerOutcome::Done(AnswerDone {
                state: detail.state,
                awaiting: detail.awaiting,
                batches_untouched,
            }),
            Err(_) => AnswerOutcome::Done(AnswerDone {
                state: RunState::parse(reply.get("state").and_then(Value::as_str).unwrap_or("")),
                awaiting: None,
                batches_untouched,
            }),
        }
    }

    /// Why a refused answer was refused, asked again: paused, not waiting any more, or held.
    async fn explain(
        &self,
        run: &RunId,
        error: ApiError,
        pause_matters: bool,
    ) -> Result<AnswerOutcome, ApiError> {
        if error.kind != ApiErrorKind::Refused {
            return Err(error);
        }
        let (paused, any_quarantined) = self.kill_switch().await.unwrap_or((false, false));
        if pause_matters && paused {
            return Ok(AnswerOutcome::NotNow(NotNow::Paused));
        }
        match self.read_run(run).await {
            Ok(detail) => match (detail.state, detail.awaiting.map(|a| a.hold)) {
                (RunState::AwaitingConfirmation, Some(Hold::Quarantined)) => {
                    Ok(AnswerOutcome::NotNow(NotNow::Quarantined))
                }
                // Still waiting, and a connection is quarantined: the service refuses an answer for a
                // run whose own connection is quarantined, which no call names.
                (RunState::AwaitingConfirmation, _) if pause_matters && any_quarantined => {
                    Ok(AnswerOutcome::NotNow(NotNow::Quarantined))
                }
                (RunState::AwaitingConfirmation | RunState::Interrupted, _) => Err(error),
                (state, _) => Ok(AnswerOutcome::NotNow(NotNow::NotWaiting(state))),
            },
            Err(_) => Err(error),
        }
    }

    /// The flows the inbox looks at: at most [`INBOX_FLOW_CAP`], and whether there are more.
    async fn inbox_flows(&self) -> Result<(Vec<(String, String)>, bool), ApiError> {
        let mut flows = Vec::new();
        let mut after = None;
        for _ in 0..FLOW_PAGES {
            let reply = self
                .session
                .read(
                    "flow.list",
                    list_params(PageRequest::control(CONTROL_LIST_CAP), after.as_ref()),
                )
                .await
                .map_err(Failure::into_call_error)?;
            for row in array(&reply, "flows") {
                let Some(id) = row.get("flow_id").and_then(Value::as_str) else {
                    continue;
                };
                if flows.len() == INBOX_FLOW_CAP {
                    return Ok((flows, true));
                }
                let name = row.get("name").and_then(Value::as_str).unwrap_or(id);
                flows.push((id.to_owned(), name.to_owned()));
            }
            match next_cursor(&reply) {
                Some(next) => after = Some(next),
                None => return Ok((flows, false)),
            }
        }
        Ok((flows, true))
    }
}

#[async_trait(?Send)]
impl AnswerApi for ControlAutomationApi {
    async fn awaiting_runs(&self) -> Result<Inbox, ApiError> {
        let (flows, more_flows) = self.inbox_flows().await?;
        let mut inbox = Inbox {
            rows: Vec::new(),
            more_flows,
            more_runs: false,
        };
        'flows: for (id, name) in flows {
            let reply = self
                .session
                .read(
                    "flow.history",
                    json!({
                        "flow_id": id,
                        "states": ["awaiting_confirmation", "interrupted"],
                        "limit": INBOX_RUNS_PER_FLOW,
                    }),
                )
                .await
                .map_err(Failure::into_call_error)?;
            if next_cursor(&reply).is_some() {
                inbox.more_runs = true;
            }
            for row in array(&reply, "runs")
                .iter()
                .take(INBOX_RUNS_PER_FLOW as usize)
            {
                let Some(run_id) = row
                    .get("run_id")
                    .and_then(Value::as_str)
                    .filter(|r| !r.is_empty())
                else {
                    continue;
                };
                let state = RunState::parse(row.get("state").and_then(Value::as_str).unwrap_or(""));
                if !matches!(
                    state,
                    RunState::AwaitingConfirmation | RunState::Interrupted
                ) {
                    continue;
                }
                if inbox.rows.len() == INBOX_ROW_CAP {
                    inbox.more_runs = true;
                    break 'flows;
                }
                let run = RunId::new(run_id.chars().take(64).collect());
                // What it waits for is only in `flow.run_status`, and only for a run the engine holds.
                let awaiting = if state == RunState::AwaitingConfirmation {
                    self.read_run(&run).await.ok().and_then(|d| d.awaiting)
                } else {
                    None
                };
                self.remember_runs(&id, Some(&name), std::slice::from_ref(&run));
                inbox.rows.push(WaitingRun::new(
                    run,
                    &name,
                    state,
                    num(row, "started_at"),
                    awaiting,
                ));
            }
        }
        Ok(inbox)
    }

    async fn confirm_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError> {
        // Everything the dialog says is read here, now.
        let detail = self.read_run(run).await?;
        if detail.state != RunState::AwaitingConfirmation {
            return Ok(AnswerOutcome::NotNow(NotNow::NotWaiting(detail.state)));
        }
        let Some(awaiting) = detail.awaiting.clone() else {
            return Ok(AnswerOutcome::NotNow(NotNow::HoldUnknown));
        };
        match awaiting.hold {
            Hold::Cap => {}
            Hold::Paused => return Ok(AnswerOutcome::NotNow(NotNow::Paused)),
            Hold::Quarantined => return Ok(AnswerOutcome::NotNow(NotNow::Quarantined)),
            Hold::Other => return Ok(AnswerOutcome::NotNow(NotNow::HoldUnknown)),
        }
        // The service refuses a confirmation while the kill switch is on.
        if self.is_paused().await? {
            return Ok(AnswerOutcome::NotNow(NotNow::Paused));
        }
        let facts = confirm_facts(&detail);
        let operation = Operation::new(
            ConfirmKind::ConfirmRun,
            run.as_str(),
            detail.seq,
            facts.clone(),
        );
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(self.run_line(run).await);
        summary.labels = awaiting.labels;
        summary.note = if awaiting.labels.is_some() {
            SummaryNote::UpToThisStep
        } else {
            SummaryNote::NotShown
        };
        let sent = self
            .session
            .mutate_confirmed(
                "flow.confirm_run",
                json!({ "run_id": run.as_str() }),
                self.port.as_ref(),
                summary,
                &operation,
                // After the dialog and before the answer is spent: is the run still what it said?
                async || {
                    self.read_run(run).await.is_ok_and(|now| {
                        now.state == RunState::AwaitingConfirmation
                            && now.awaiting.as_ref().is_some_and(|a| a.hold == Hold::Cap)
                            && now.seq == detail.seq
                            && confirm_facts(&now) == facts
                    })
                },
            )
            .await;
        self.finish(run, sent, true).await
    }

    async fn retry_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError> {
        self.resolve_run(run, Decision::Retry, SummaryNote::RetryStep)
            .await
    }

    async fn skip_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError> {
        self.resolve_run(run, Decision::Skip, SummaryNote::SkipStep)
            .await
    }

    async fn stop_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError> {
        // The daemon cancels any run it holds; the screen stops only one that waits or was
        // interrupted, and says so for any other.
        let now = self.read_run(run).await?;
        if !matches!(
            now.state,
            RunState::AwaitingConfirmation | RunState::Interrupted
        ) {
            return Ok(AnswerOutcome::NotNow(NotNow::NotWaiting(now.state)));
        }
        match self
            .session
            .mutate("flow.cancel_run", json!({ "run_id": run.as_str() }))
            .await
        {
            Ok(reply) => Ok(self.after_answer(run, &reply).await),
            Err(failure) => self.explain(run, failure.into_call_error(), false).await,
        }
    }
}

impl ControlAutomationApi {
    /// `flow.resolve_run` with the action of `choice` for an interrupted run,
    /// behind a native dialog with `note`. The action is the operation's digest, so an answer for one
    /// action cannot be spent on the other (`session::params_name`).
    async fn resolve_run(
        &self,
        run: &RunId,
        choice: Decision,
        note: SummaryNote,
    ) -> Result<AnswerOutcome, ApiError> {
        let detail = self.read_run(run).await?;
        if detail.state != RunState::Interrupted {
            return Ok(AnswerOutcome::NotNow(NotNow::NotWaiting(detail.state)));
        }
        // A decision is refused while printing is paused.
        if self.is_paused().await? {
            return Ok(AnswerOutcome::NotNow(NotNow::Paused));
        }
        let operation = Operation::new(
            ConfirmKind::ResolveRun,
            run.as_str(),
            detail.seq,
            choice.as_str(),
        );
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(self.run_line(run).await);
        summary.note = note;
        // The action is set by index: the same text as the operation's digest.
        let mut params = json!({ "run_id": run.as_str() });
        params["action"] = Value::from(choice.as_str());
        let sent = self
            .session
            .mutate_confirmed(
                "flow.resolve_run",
                params,
                self.port.as_ref(),
                summary,
                &operation,
                async || {
                    self.read_run(run).await.is_ok_and(|now| {
                        now.state == RunState::Interrupted && now.seq == detail.seq
                    })
                },
            )
            .await;
        self.finish(run, sent, true).await
    }

    /// The end of a confirmed answer: declined, done, changed while the dialog was open, or refused
    /// (and explained by asking again).
    async fn finish(
        &self,
        run: &RunId,
        sent: Result<Option<Value>, Failure>,
        pause_matters: bool,
    ) -> Result<AnswerOutcome, ApiError> {
        match sent {
            Ok(None) => Ok(AnswerOutcome::Declined),
            Ok(Some(reply)) => Ok(self.after_answer(run, &reply).await),
            Err(failure) => {
                let error = failure.into_call_error();
                if error.code == Some(CODE_CHANGED) {
                    return Ok(AnswerOutcome::NotNow(NotNow::Changed));
                }
                self.explain(run, error, pause_matters).await
            }
        }
    }
}

/// The decision for an interrupted run: the `action` of `flow.resolve_run` and the digest of its
/// dialog's operation, from the same text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    /// Do the interrupted step again.
    Retry,
    /// Go past the interrupted step.
    Skip,
}

impl Decision {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::Skip => "skip",
        }
    }
}

/// What a run's dialog states, as one text: the hold, the held step and the step's label count.
/// Two reads that give the same text said the same thing to the person.
fn confirm_facts(detail: &RunDetail) -> String {
    let (step, labels) = detail.awaiting.as_ref().map_or(("", None), |a| {
        (a.step.as_ref().map_or("", |s| s.as_str()), a.labels)
    });
    let labels = labels.map_or_else(|| "?".to_owned(), |n| n.to_string());
    format!("cap|{step}|{labels}")
}
