//! The flow builder's calls on the control API: `BuilderApi` for [`ControlAutomationApi`].
//!
//! * Every reply is parsed once, here. Text goes through `display_text`, a name that goes back to the
//!   daemon stays raw in an opaque type, a code is matched to a fixed sentence by the view-model
//!   (`issues::describe`), and an unknown code becomes the generic sentence.
//! * **A save never activates anything.** `flow.put` answers `imported_inactive` (held) for every
//!   put that is not a continuation of the approved flow (CA-20); the adapter reports it as
//!   `Held`, with the revision that keeps running.
//! * **A stale put is not sent when the read shows it.** The daemon does not refuse a put on a stale revision: every put
//!   that is not a continuation replaces the flow's one held slot (CA-20), and a new flow with a
//!   short name that exists would replace that flow's held revision. So before every put the adapter
//!   reads the flow (`flow.get`) and compares the stored and held revisions with the draft's basis;
//!   when they differ it answers `Conflict` with the newer version and sends nothing. A new flow
//!   whose short name exists is the same conflict. The window between the read and the put is not
//!   closed: a put by another client in those milliseconds is still held over the other's slot,
//!   because the daemon uses `expected_revision` only to recognise a continuation and never refuses a
//!   mismatch. Closing it needs an expected-revision guard on the held slot in the daemon (risk
//!   BA-26).
//! * **The error rule.** The facade drops the daemon's error slug and issues. When the put is refused
//!   (an invalid flow) the adapter asks `flow.validate` for the issues and answers `Invalid`. It
//!   never parses the daemon's text.
//! * **One key per save, and a re-read after a lost answer.** The session keeps the action key of a
//!   put whose answer was lost (the same document and revision repeat with the same key). The read
//!   before the next put tells whether the first put was applied (the held or stored revision is the
//!   one that was sent and the content is the same: answered from what was read, nothing sent; a different
//!   document means the put was not applied and goes out, with its own key), whether
//!   another version came first (conflict), or whether nothing changed (the put goes again).
//! * A document over 32 KiB is refused before anything is sent.
//! * `flow.put` is an unconfirmed mutation and is listed (`UNCONFIRMED_MUTATIONS`, BA-23): a click
//!   handler is not proof of a person, but nothing a put stores can run before `flow.approve_import`,
//!   which asks the native dialog.

use super::session::Failure;
use super::{ControlAutomationApi, hub};
use async_trait::async_trait;
use reyin_editor_core::screens::automation::builder::{Basis, FlowDraft};
use reyin_editor_core::screens::automation::builder_api::{
    BuilderApi, Choices, ConnectionChoice, FlowDocView, MAX_KNOWN_FLOWS, PutOutcome, check_size,
};
use reyin_editor_core::screens::automation::hub::FlowId;
use reyin_editor_core::screens::automation::issues::{IssueView, Validation};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, CONTROL_LIST_CAP, Cursor, PageRequest, display_text,
};
use serde_json::{Value, json};

/// The most pages read for the pickers (connections) and the known flows' ids.
const PICKER_PAGES: usize = 5;
/// The most issues kept from one answer.
const MAX_ISSUES: usize = 100;
/// The longest connection or flow name kept from a list.
const NAME_CHARS: usize = 80;

fn revision(value: &Value, key: &str) -> Option<u32> {
    hub::num(value, key).and_then(|n| u32::try_from(n).ok())
}

/// The view a `flow.get` reply stands for.
fn parse_view(id: &FlowId, reply: &Value) -> FlowDocView {
    let held_only = reply.get("state").and_then(Value::as_str) == Some("imported_inactive");
    let top = revision(reply, "revision");
    let (stored, held, doc) = if held_only {
        (None, top, reply.get("flow"))
    } else {
        let held = reply.get("held").filter(|h| h.is_object());
        (
            top,
            held.and_then(|h| revision(h, "revision")),
            // The version shown is the held one: it is the last the person saved.
            held.and_then(|h| h.get("flow"))
                .or_else(|| reply.get("flow")),
        )
    };
    let doc = doc.cloned().unwrap_or(Value::Null);
    let basis = Basis { stored, held };
    FlowDocView {
        id: id.clone(),
        title: display_text(doc.get("name").and_then(Value::as_str).unwrap_or(""), 120),
        draft: FlowDraft::from_document(&doc, basis),
        revision: revision(&doc, "revision").or(top).unwrap_or(0),
        stored,
        held,
        enabled: hub::flag(reply, "enabled"),
        approved: !held_only && hub::flag(reply, "approved"),
    }
}

/// What `flow.validate` said, mapped. `per_step` says the draft has conditions of each step.
pub(super) fn parse_validation(reply: &Value, per_step: bool) -> Validation {
    let valid = hub::flag(reply, "valid");
    let issues = hub::array(reply, "issues")
        .iter()
        .take(MAX_ISSUES)
        .map(|i| {
            let get = |k: &str| i.get(k).and_then(Value::as_str).unwrap_or("");
            IssueView::from_daemon(
                get("code"),
                get("path"),
                get("message"),
                get("severity"),
                per_step,
                !valid,
            )
        })
        .collect();
    Validation {
        valid,
        runnable: reply.get("runnable").and_then(Value::as_bool),
        issues,
        connections: hub::array(reply, "required_connections")
            .iter()
            .filter_map(|c| c.get("alias").and_then(Value::as_str))
            .take(MAX_ISSUES)
            .map(|a| display_text(a, NAME_CHARS))
            .collect(),
    }
}

/// A document as compared after a lost answer: without the revision number and `meta`.
fn content_of(mut document: Value) -> Value {
    if let Some(map) = document.as_object_mut() {
        map.remove("revision");
        map.remove("meta");
    }
    document
}

impl ControlAutomationApi {
    fn flow_params(draft: &FlowDraft, expected: Option<u32>) -> Value {
        let mut params = json!({ "flow": { "inline": draft.for_save().to_string() } });
        if let (Some(n), Some(object)) = (expected, params.as_object_mut()) {
            object.insert("expected_revision".to_owned(), json!(n));
        }
        params
    }

    fn remember_unknown(&self, id: Option<String>) {
        *self
            .unknown_put
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = id;
    }

    fn unknown_for(&self, id: &str) -> bool {
        self.unknown_put
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_deref()
            == Some(id)
    }

    /// The put answered with `reply`: stored or held.
    fn put_outcome(reply: &Value) -> PutOutcome {
        let revision = revision(reply, "revision").unwrap_or(0);
        if reply.get("state").and_then(Value::as_str) == Some("imported_inactive") {
            PutOutcome::Held {
                revision,
                running_revision: self::revision(reply, "running_revision"),
                running_enabled: reply.get("running_enabled").and_then(Value::as_bool),
            }
        } else {
            PutOutcome::Stored {
                revision,
                reenable_failed: hub::flag(reply, "reenable_failed"),
            }
        }
    }

    /// Before a put: read the flow and compare what the daemon holds with what the draft was read
    /// from. **The daemon never refuses a stale put**: any put that is not a continuation replaces
    /// the flow's single held slot, so a put on a stale basis would silently overwrite another
    /// session's held revision, and a "new" flow whose short name exists would overwrite that
    /// flow's held slot. So the adapter asks first and sends nothing when the revisions differ.
    ///
    /// `Some` answers the put without sending it: after a lost answer, when the document is
    /// already there (judged by the revision and the name, since the daemon keeps its own canonical
    /// form), or a conflict with the newer version. `None`: the basis is unchanged, send.
    async fn precheck(
        &self,
        id: &FlowId,
        draft: &FlowDraft,
    ) -> Result<Option<PutOutcome>, ApiError> {
        let is_new = draft.basis.stored.is_none() && draft.basis.held.is_none();
        let view = match self.flow_get(id).await {
            Ok(view) => view,
            // A new flow with a free short name: nothing to compare.
            Err(e) if e.kind == ApiErrorKind::NotFound && is_new => {
                self.remember_unknown(None);
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let revision = draft.save_revision();
        if self.unknown_for(&draft.id) {
            // Judged by content, not by the revision number: a flow that already holds a revision
            // keeps the same number in its one held slot whether or not the lost put was applied.
            // Both documents are compared without `revision` and `meta` (the daemon does not store
            // `meta` and keeps its own canonical form of the rest).
            let same_content = view
                .draft
                .as_ref()
                .is_ok_and(|d| content_of(d.to_document()) == content_of(draft.for_save()));
            let held_here = view.held == Some(revision) && view.stored == draft.basis.stored;
            let stored_here = view.held.is_none() && view.stored == Some(revision);
            if same_content && (held_here || stored_here) {
                self.remember_unknown(None);
                return Ok(Some(if held_here {
                    PutOutcome::Held {
                        revision,
                        running_revision: view.stored,
                        running_enabled: view.stored.map(|_| view.enabled),
                    }
                } else {
                    PutOutcome::Stored {
                        revision,
                        reenable_failed: false,
                    }
                }));
            }
        }
        if (view.stored, view.held) != (draft.basis.stored, draft.basis.held) {
            self.remember_unknown(None);
            return Ok(Some(PutOutcome::Conflict {
                newer: Box::new(view),
            }));
        }
        Ok(None)
    }

    /// After a refusal of the put (the flow could not be read): ask what is wrong.
    async fn explain_refusal(
        &self,
        draft: &FlowDraft,
        error: ApiError,
    ) -> Result<PutOutcome, ApiError> {
        match self.flow_validate(draft).await {
            Ok(v) if !v.valid || v.errors() > 0 => Ok(PutOutcome::Invalid(v)),
            _ => Err(error),
        }
    }
}

#[async_trait(?Send)]
impl BuilderApi for ControlAutomationApi {
    async fn flow_get(&self, flow: &FlowId) -> Result<FlowDocView, ApiError> {
        let reply = self
            .session
            .read("flow.get", json!({ "flow_id": flow.as_str() }))
            .await
            .map_err(Failure::into_call_error)?;
        Ok(parse_view(flow, &reply))
    }

    async fn flow_validate(&self, draft: &FlowDraft) -> Result<Validation, ApiError> {
        check_size(draft)?;
        let reply = self
            .session
            .read(
                "flow.validate",
                json!({ "flow": { "inline": draft.for_save().to_string() } }),
            )
            .await
            .map_err(Failure::into_call_error)?;
        Ok(parse_validation(&reply, draft.per_step_conditions))
    }

    async fn flow_put(
        &self,
        draft: &FlowDraft,
        expected_revision: Option<u32>,
    ) -> Result<PutOutcome, ApiError> {
        check_size(draft)?;
        let id = FlowId::new(draft.id.clone());
        if let Some(outcome) = self.precheck(&id, draft).await? {
            return Ok(outcome);
        }
        let result = self
            .session
            .mutate("flow.put", Self::flow_params(draft, expected_revision))
            .await;
        match result {
            Ok(reply) => {
                self.remember_unknown(None);
                Ok(Self::put_outcome(&reply))
            }
            Err(failure) => {
                let error = failure.into_call_error();
                match error.kind {
                    ApiErrorKind::UnknownOutcome => {
                        self.remember_unknown(Some(draft.id.clone()));
                        Err(error)
                    }
                    ApiErrorKind::Refused => {
                        self.remember_unknown(None);
                        self.explain_refusal(draft, error).await
                    }
                    _ => Err(error),
                }
            }
        }
    }

    async fn choices(&self) -> Result<Choices, ApiError> {
        let mut connections = Vec::new();
        let mut after: Option<Cursor> = None;
        for _ in 0..PICKER_PAGES {
            let reply = self
                .session
                .read(
                    "connection.list",
                    hub::list_params(PageRequest::control(CONTROL_LIST_CAP), after.as_ref()),
                )
                .await
                .map_err(Failure::into_call_error)?;
            connections.extend(hub::array(&reply, "connections").iter().filter_map(|c| {
                let name = c.get("connection").and_then(Value::as_str)?;
                ConnectionChoice::new(name, c.get("preset").and_then(Value::as_str).unwrap_or(""))
            }));
            match hub::next_cursor(&reply) {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        // The ids of the flows that exist: to warn about a new short name that is taken. A list cut
        // short is not a risk: `flow_put` reads the flow before it puts a new one and sends
        // nothing when the id exists.
        let mut flows: Vec<FlowId> = Vec::new();
        after = None;
        for _ in 0..PICKER_PAGES {
            let Ok(reply) = self
                .session
                .read(
                    "flow.list",
                    hub::list_params(PageRequest::control(CONTROL_LIST_CAP), after.as_ref()),
                )
                .await
            else {
                break;
            };
            flows.extend(
                hub::array(&reply, "flows")
                    .iter()
                    .filter_map(|f| f.get("flow_id").and_then(Value::as_str))
                    .map(|id| FlowId::new(id.to_owned())),
            );
            flows.truncate(MAX_KNOWN_FLOWS);
            match hub::next_cursor(&reply) {
                Some(next) if flows.len() < MAX_KNOWN_FLOWS => after = Some(next),
                _ => break,
            }
        }
        Ok(Choices {
            connections,
            templates: self.local.templates(),
            printers: self.local.printers(),
            flows,
        })
    }
}
