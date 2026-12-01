//! The flow builder's calls on the daemon's control API: [`BuilderApi`], what crosses
//! it, and its in-memory implementation for [`crate::screens::fakes::FakeAutomationApi`]. The
//! real adapter is in the desktop host (`reyin-editor-ui`, `host/control/builder.rs`).
//!
//! * `flow.get` ([`BuilderApi::flow_get`]) reads a flow into a draft, with the revisions the
//!   daemon holds and whether the stored one is approved.
//! * `flow.validate` ([`BuilderApi::flow_validate`]) checks the document the draft would save; the
//!   answer is a [`Validation`] whose issues are fixed sentences.
//! * `flow.put` ([`BuilderApi::flow_put`]) saves. **A save never activates anything.** The daemon
//!   decides, not the client, whether a put is a continuation of the approved flow: any other put
//!   (a new id, a change of a step, a literal, a condition, a limit, the name or the description) is
//!   *held* for approval and the stored revision keeps running (CA-20). So almost every save
//!   answers [`PutOutcome::Held`]; [`PutOutcome::Stored`] is for a pure continuation.
//! * A document over 32 KiB is refused here, before anything is sent ([`check_size`]).
//! * **The daemon never refuses a stale put**: it holds every put that is not a continuation in the
//!   flow's one held slot. So the adapter reads the flow (`flow.get`) before every put and compares
//!   the stored and held revisions with the draft's; a difference, or a new flow whose short name
//!   exists, answers [`PutOutcome::Conflict`] and nothing is sent. A put by another client between
//!   that read and the put is not detected (it needs an expected-revision guard on the held slot in
//!   the daemon, risk BA-26).
//! * The facade drops the daemon's error slug and issues, so after a refused put the adapter asks
//!   `flow.validate` for the issues and answers [`PutOutcome::Invalid`]; it never parses text.
//! * [`Choices`] lists what a step can pick: connections from `connection.list`, label designs and
//!   printers from the editor's own library and printer list (no control call lists the daemon's);
//!   the daemon's bound check stays the authority and says which names it does not know.

use super::builder::{Basis, FlowDraft, MAX_ROWS, ReadOnlyReason, Row};
use super::builder_checks::{Operand, is_alias, is_kind, is_variable_key};
use super::hub::FlowId;
use super::issues::{IssueView, Validation};
use crate::screens::api::{ApiError, ApiErrorKind};
use crate::screens::text::{DisplayText, display_text};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Mutex;

/// The longest label of a choice.
const LABEL_CHARS: usize = 80;
/// The most flows whose ids are listed to check a new short name against.
pub const MAX_KNOWN_FLOWS: usize = 500;

/// A connection a step can use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionChoice {
    /// The alias written into the flow (the connection's name).
    pub alias: String,
    /// The kind of the connection, written into `requires` (its preset).
    pub kind: String,
    /// What the list shows.
    pub label: DisplayText,
}

impl ConnectionChoice {
    /// A connection, if its name can be an alias. `kind` falls back to `http` when the preset's
    /// name does not fit the grammar of a kind.
    #[must_use]
    pub fn new(name: &str, preset: &str) -> Option<Self> {
        is_alias(name).then(|| Self {
            alias: name.to_owned(),
            kind: if is_kind(preset) { preset } else { "http" }.to_owned(),
            label: display_text(name, LABEL_CHARS),
        })
    }
}

/// A label design a step can print.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateChoice {
    /// The alias written into the flow.
    pub alias: String,
    /// What the list shows.
    pub label: DisplayText,
    /// The names of the design's fields, those that can be label field names.
    pub variables: Vec<String>,
}

impl TemplateChoice {
    /// A design, if its id can be an alias.
    #[must_use]
    pub fn new(alias: &str, label: &str, variables: &[String]) -> Option<Self> {
        is_alias(alias).then(|| Self {
            alias: alias.to_owned(),
            label: display_text(label, LABEL_CHARS),
            variables: variables
                .iter()
                .filter(|v| is_variable_key(v))
                .take(MAX_ROWS)
                .cloned()
                .collect(),
        })
    }
}

/// A printer a step can print on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterChoice {
    /// The alias written into the flow.
    pub alias: String,
    /// What the list shows.
    pub label: DisplayText,
}

impl PrinterChoice {
    /// A printer, if its id can be an alias.
    #[must_use]
    pub fn new(alias: &str, label: &str) -> Option<Self> {
        is_alias(alias).then(|| Self {
            alias: alias.to_owned(),
            label: display_text(label, LABEL_CHARS),
        })
    }
}

/// What the builder's pickers offer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choices {
    /// Connections (from the daemon).
    pub connections: Vec<ConnectionChoice>,
    /// Label designs (from the editor's library).
    pub templates: Vec<TemplateChoice>,
    /// Printers (from the editor's printer list).
    pub printers: Vec<PrinterChoice>,
    /// The ids of the flows that exist, to keep a new short name unique.
    pub flows: Vec<FlowId>,
}

impl Choices {
    /// The kind of connection `alias` names.
    #[must_use]
    pub fn kind_of(&self, alias: &str) -> Option<&str> {
        self.connections
            .iter()
            .find(|c| c.alias == alias)
            .map(|c| c.kind.as_str())
    }

    /// Whether the list has the connection.
    #[must_use]
    pub fn has_connection(&self, alias: &str) -> bool {
        self.connections.iter().any(|c| c.alias == alias)
    }

    /// Whether the list has the design.
    #[must_use]
    pub fn has_template(&self, alias: &str) -> bool {
        self.templates.iter().any(|c| c.alias == alias)
    }

    /// Whether the list has the printer.
    #[must_use]
    pub fn has_printer(&self, alias: &str) -> bool {
        self.printers.iter().any(|c| c.alias == alias)
    }

    /// The label fields of a design, as empty rows to fill.
    #[must_use]
    pub fn variables_of(&self, alias: &str) -> Vec<Row> {
        self.templates
            .iter()
            .find(|t| t.alias == alias)
            .map(|t| {
                t.variables
                    .iter()
                    .map(|v| Row {
                        key: v.clone(),
                        value: Operand::text(""),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A short name for a copy: `base-copy`, `base-copy-2`, ... not used by any flow, at most 64
    /// characters.
    #[must_use]
    pub fn free_slug(&self, base: &str) -> String {
        let stem: String = base.chars().take(50).collect();
        let stem = stem.trim_end_matches('-');
        let taken = |s: &str| self.flows.iter().any(|f| f.as_str() == s);
        let first = format!("{stem}-copy");
        if !taken(&first) {
            return first;
        }
        (2..)
            .map(|n| format!("{stem}-copy-{n}"))
            .find(|s| !taken(s))
            .unwrap_or(first)
    }
}

/// A flow as `flow.get` gave it.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowDocView {
    /// The flow's id.
    pub id: FlowId,
    /// The name, readable even when the document cannot be edited.
    pub title: DisplayText,
    /// The draft, or why the document is read-only.
    pub draft: Result<FlowDraft, ReadOnlyReason>,
    /// The revision of the document shown (the held one when there is one).
    pub revision: u32,
    /// The stored revision, if there is one.
    pub stored: Option<u32>,
    /// The revision held for approval, if there is one.
    pub held: Option<u32>,
    /// The flow is on.
    pub enabled: bool,
    /// The stored revision is approved.
    pub approved: bool,
}

impl FlowDocView {
    /// What the daemon holds, as the draft's basis.
    #[must_use]
    pub const fn basis(&self) -> Basis {
        Basis {
            stored: self.stored,
            held: self.held,
        }
    }
}

/// How a save ended.
#[derive(Clone, Debug, PartialEq)]
pub enum PutOutcome {
    /// A pure continuation of the approved flow: stored as the next revision.
    Stored {
        /// The revision stored.
        revision: u32,
        /// The flow was on and could not be turned on again: it stays off until it is turned on.
        reenable_failed: bool,
    },
    /// Held for approval. Nothing new runs; the stored revision, if any, keeps running.
    Held {
        /// The revision held.
        revision: u32,
        /// The stored revision that keeps running meanwhile.
        running_revision: Option<u32>,
        /// Whether that revision is on.
        running_enabled: Option<bool>,
    },
    /// Another version was saved first.
    Conflict {
        /// The newer version.
        newer: Box<FlowDocView>,
    },
    /// The service refused the flow; the issues say why.
    Invalid(Validation),
}

/// The builder's calls on the daemon.
#[async_trait(?Send)]
pub trait BuilderApi {
    /// `flow.get`: the flow as a draft with its revisions. A held revision is the version shown.
    async fn flow_get(&self, flow: &FlowId) -> Result<FlowDocView, ApiError>;

    /// `flow.validate` of the document the draft would save. A document over 32 KiB is refused
    /// here ([`ApiErrorKind::Limit`], code `too_large`) and nothing is sent.
    async fn flow_validate(&self, draft: &FlowDraft) -> Result<Validation, ApiError>;

    /// `flow.put` of the document the draft would save, with `expected_revision`. One action key
    /// per save: a repeat after an unknown outcome reads the flow first and does not send a put
    /// again when the read shows it was applied or that another version came first. The flow is read
    /// before every put; a put by another client between the read and the put is still held over
    /// that client's slot (risk BA-26).
    async fn flow_put(
        &self,
        draft: &FlowDraft,
        expected_revision: Option<u32>,
    ) -> Result<PutOutcome, ApiError>;

    /// What the pickers offer.
    async fn choices(&self) -> Result<Choices, ApiError>;
}

/// Refuse a document over 32 KiB before anything is sent.
///
/// # Errors
///
/// [`ApiErrorKind::Limit`] with the code `too_large`.
pub fn check_size(draft: &FlowDraft) -> Result<(), ApiError> {
    if draft.fits_the_limit() {
        Ok(())
    } else {
        Err(ApiError::new(ApiErrorKind::Limit).with_code("too_large"))
    }
}

// ---- the in-memory implementation ---------------------------------------------------------------

/// A flow of the fake daemon.
#[derive(Clone, Debug)]
pub struct FakeFlow {
    /// The id.
    pub id: FlowId,
    /// The stored revision's document.
    pub stored: Option<Value>,
    /// The held revision's document.
    pub held: Option<Value>,
    /// On.
    pub enabled: bool,
    /// The stored revision is approved.
    pub approved: bool,
}

/// Which call the fake was asked.
#[derive(Clone, Debug, PartialEq)]
pub enum BuilderCall {
    /// `flow_get`.
    Get,
    /// `flow_validate`, with the document it was asked about.
    Validate(Value),
    /// `flow_put`, with the document and the expected revision.
    Put {
        /// The document sent.
        document: Value,
        /// The expected revision.
        expected: Option<u32>,
    },
    /// `choices`.
    Choices,
}

/// The calls a script can make fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuilderCallKind {
    /// `flow_get`.
    Get,
    /// `flow_validate`.
    Validate,
    /// `flow_put`.
    Put,
    /// `choices`.
    Choices,
}

impl BuilderCall {
    const fn kind(&self) -> BuilderCallKind {
        match self {
            Self::Get => BuilderCallKind::Get,
            Self::Validate(_) => BuilderCallKind::Validate,
            Self::Put { .. } => BuilderCallKind::Put,
            Self::Choices => BuilderCallKind::Choices,
        }
    }
}

/// What the fake answers.
#[derive(Clone, Debug, Default)]
pub struct BuilderScript {
    /// The flows the fake daemon holds.
    pub flows: Vec<FakeFlow>,
    /// The answer of `flow_validate`; unset: valid, no issues.
    pub validation: Option<Validation>,
    /// The pickers.
    pub choices: Choices,
    /// A call that fails with this error whenever it is made.
    pub failing: Vec<(BuilderCallKind, ApiError)>,
    /// A put that applies but whose answer is lost: the next `flow_put` ends with an unknown
    /// outcome after the daemon applied it.
    pub lose_next_put_answer: bool,
}

/// The builder area of [`crate::screens::fakes::FakeAutomationApi`]: scripted replies, a small
/// in-memory daemon and a call log.
///
/// The in-memory daemon behaves like the real one: **it never refuses a stale put**. A put that is
/// not a continuation replaces the flow's single held slot. What the trait promises on top (a stale
/// basis or a taken short name answers `Conflict` and nothing is stored) is done as the real adapter
/// does it, by comparing the revisions before the put. As in the real one, a put by another client
/// between the read and the put is not detected (the daemon would need an expected-revision guard
/// on the held slot).
#[derive(Default)]
pub struct BuilderFake {
    script: Mutex<BuilderScript>,
    calls: Mutex<Vec<BuilderCall>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn revision_of(doc: &Value) -> u32 {
    doc.get("revision")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

/// The content of a document that decides whether a put is a continuation: everything except the
/// revision number and `meta` (CA-20).
fn content(doc: &Value) -> Value {
    let mut copy = doc.clone();
    if let Some(m) = copy.as_object_mut() {
        m.remove("revision");
        m.remove("meta");
    }
    copy
}

impl BuilderFake {
    /// Change the script.
    pub fn script(&self, change: impl FnOnce(&mut BuilderScript)) {
        change(&mut lock(&self.script));
    }

    /// The calls so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<BuilderCall> {
        lock(&self.calls).clone()
    }

    /// The flow of the fake daemon with this id (as a copy).
    #[must_use]
    pub fn flow(&self, id: &str) -> Option<FakeFlow> {
        lock(&self.script)
            .flows
            .iter()
            .find(|f| f.id.as_str() == id)
            .cloned()
    }

    /// Put a flow into the fake daemon: `stored` is the stored revision's document.
    pub fn seed_flow(&self, stored: &Value, enabled: bool, approved: bool) {
        let id = stored
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.script(|s| {
            s.flows.retain(|f| f.id.as_str() != id);
            s.flows.push(FakeFlow {
                id: FlowId::new(id),
                stored: Some(stored.clone()),
                held: None,
                enabled,
                approved,
            });
        });
    }

    fn enter(&self, call: BuilderCall) -> Result<(), ApiError> {
        let kind = call.kind();
        lock(&self.calls).push(call);
        match lock(&self.script).failing.iter().find(|(k, _)| *k == kind) {
            Some((_, error)) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// Seed every text field the builder shows with the corpus string `text`, in a flow, the
    /// pickers and the answer of `flow_validate`.
    pub fn seed_hostile(&self, text: &str) {
        let doc = serde_json::json!({
            "format": "reyin-flow", "format_version": 1, "id": "hostile", "name": text,
            "description": text, "revision": 1,
            "requires": {"connections": [{"alias": "shop", "kind": "http"}],
                         "printers": [{"alias": "p"}], "templates": [{"alias": "t"}]},
            "trigger": {"kind": "webhook", "connection": "shop", "topic": text,
                        "business_key": format!("trigger.payload.{text}")},
            "steps": [
                {"id": "s1", "kind": "print_label",
                 "when": {"all": [{"op": "eq", "path": format!("trigger.payload.{text}"), "value": text}]},
                 "params": {"template": "t", "printer": "p", "data": {"name": text}}},
                {"id": "s2", "kind": "http_request",
                 "params": {"connection": "shop", "method": "POST", "path": text,
                            "headers": {text: text}, "body": text}},
                {"id": "s3", "kind": "notify",
                 "params": {"connection": "local", "message": text}}
            ]
        });
        self.seed_flow(&doc, true, true);
        self.script(|s| {
            s.choices = Choices {
                connections: ConnectionChoice::new("shop", "http").into_iter().collect(),
                templates: TemplateChoice::new("t", text, &[text.to_owned()])
                    .into_iter()
                    .collect(),
                printers: PrinterChoice::new("p", text).into_iter().collect(),
                flows: vec![FlowId::new("hostile".to_owned())],
            };
            s.validation = Some(Validation {
                valid: true,
                runnable: Some(true),
                issues: vec![IssueView::from_daemon(
                    "unused_alias",
                    "/requires/printers/0",
                    text,
                    "warning",
                    false,
                    false,
                )],
                connections: vec![display_text(text, 80)],
            });
        });
    }
}

fn view_of(flow: &FakeFlow) -> FlowDocView {
    let stored_rev = flow.stored.as_ref().map(revision_of);
    let held_rev = flow.held.as_ref().map(revision_of);
    let shown = flow.held.as_ref().or(flow.stored.as_ref());
    let doc = shown.cloned().unwrap_or(Value::Null);
    let basis = Basis {
        stored: stored_rev,
        held: held_rev,
    };
    FlowDocView {
        id: flow.id.clone(),
        title: display_text(doc.get("name").and_then(Value::as_str).unwrap_or(""), 120),
        draft: FlowDraft::from_document(&doc, basis),
        revision: revision_of(&doc),
        stored: stored_rev,
        held: held_rev,
        enabled: flow.enabled,
        approved: flow.stored.is_some() && flow.approved,
    }
}

#[async_trait(?Send)]
impl BuilderApi for super::super::fakes::FakeAutomationApi {
    async fn flow_get(&self, flow: &FlowId) -> Result<FlowDocView, ApiError> {
        let fake = &self.builder;
        fake.enter(BuilderCall::Get)?;
        lock(&fake.script)
            .flows
            .iter()
            .find(|f| &f.id == flow)
            .map(view_of)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))
    }

    async fn flow_validate(&self, draft: &FlowDraft) -> Result<Validation, ApiError> {
        let fake = &self.builder;
        check_size(draft)?;
        fake.enter(BuilderCall::Validate(draft.for_save()))?;
        Ok(lock(&fake.script).validation.clone().unwrap_or(Validation {
            valid: true,
            runnable: Some(true),
            issues: Vec::new(),
            connections: Vec::new(),
        }))
    }

    async fn flow_put(
        &self,
        draft: &FlowDraft,
        expected_revision: Option<u32>,
    ) -> Result<PutOutcome, ApiError> {
        let fake = &self.builder;
        check_size(draft)?;
        let document = draft.for_save();
        fake.enter(BuilderCall::Put {
            document: document.clone(),
            expected: expected_revision,
        })?;
        let mut script = lock(&fake.script);
        if let Some(validation) = script.validation.clone()
            && !validation.valid
        {
            return Ok(PutOutcome::Invalid(validation));
        }
        let id = draft.id.clone();
        let at = script.flows.iter().position(|f| f.id.as_str() == id);
        // The stored revision must be the one the person edited, and a new id must be new.
        let stored_rev = at
            .and_then(|i| script.flows[i].stored.as_ref())
            .map(revision_of);
        let held_rev = at
            .and_then(|i| script.flows[i].held.as_ref())
            .map(revision_of);
        if stored_rev != expected_revision || held_rev != draft.basis.held {
            let newer = at.map(|i| view_of(&script.flows[i]));
            return match newer {
                Some(view) => Ok(PutOutcome::Conflict {
                    newer: Box::new(view),
                }),
                None => Err(ApiError::new(ApiErrorKind::NotFound)),
            };
        }
        let revision = revision_of(&document);
        let lose = std::mem::take(&mut script.lose_next_put_answer);
        let continuation = at.is_some_and(|i| {
            let flow = &script.flows[i];
            flow.approved
                && flow
                    .stored
                    .as_ref()
                    .is_some_and(|s| content(s) == content(&document))
        });
        let outcome = if continuation {
            let i = at.unwrap_or(0);
            // As the daemon does: a continuation never removes an older held entry.
            script.flows[i].stored = Some(document);
            PutOutcome::Stored {
                revision,
                reenable_failed: false,
            }
        } else {
            let (running_revision, running_enabled) = match at {
                Some(i) => (
                    script.flows[i].stored.as_ref().map(revision_of),
                    Some(script.flows[i].enabled),
                ),
                None => (None, None),
            };
            match at {
                Some(i) => script.flows[i].held = Some(document),
                None => script.flows.push(FakeFlow {
                    id: FlowId::new(id),
                    stored: None,
                    held: Some(document),
                    enabled: false,
                    approved: false,
                }),
            }
            PutOutcome::Held {
                revision,
                running_revision,
                running_enabled: running_enabled.filter(|_| running_revision.is_some()),
            }
        };
        if lose {
            return Err(ApiError::new(ApiErrorKind::UnknownOutcome).with_code("unknown_outcome"));
        }
        Ok(outcome)
    }

    async fn choices(&self) -> Result<Choices, ApiError> {
        let fake = &self.builder;
        fake.enter(BuilderCall::Choices)?;
        Ok(lock(&fake.script).choices.clone())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::screens::fakes::FakeAutomationApi;
    use serde_json::json;
    use std::future::Future;

    fn ready<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        loop {
            if let std::task::Poll::Ready(v) = future.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    pub(crate) fn flow_doc(id: &str, revision: u32) -> Value {
        json!({
            "format": "reyin-flow", "format_version": 1, "id": id, "name": "A flow",
            "revision": revision,
            "requires": {"printers": [{"alias": "p"}], "templates": [{"alias": "t"}]},
            "trigger": {"kind": "manual"},
            "steps": [{"id": "s1", "kind": "print_label",
                       "params": {"template": "t", "printer": "p", "data": {"a": "b"}}}]
        })
    }

    #[test]
    fn fake_builder_api_records_calls_and_scripts_replies() {
        let api = FakeAutomationApi::new();
        let fake = api.builder();
        fake.seed_flow(&flow_doc("one", 3), true, true);
        let view = ready(api.flow_get(&FlowId::new("one".into()))).unwrap();
        assert_eq!(
            (view.stored, view.held, view.enabled, view.approved),
            (Some(3), None, true, true)
        );
        let draft = view.draft.unwrap();
        assert_eq!(
            draft.basis,
            Basis {
                stored: Some(3),
                held: None
            }
        );
        assert_eq!(
            ready(api.flow_get(&FlowId::new("none".into())))
                .unwrap_err()
                .kind,
            ApiErrorKind::NotFound
        );

        // A put of changed content is held; the stored revision keeps running.
        let mut changed = draft.clone();
        changed.name = "Renamed".into();
        let outcome = ready(api.flow_put(&changed, changed.expected_revision())).unwrap();
        assert_eq!(
            outcome,
            PutOutcome::Held {
                revision: 4,
                running_revision: Some(3),
                running_enabled: Some(true)
            }
        );
        let view = ready(api.flow_get(&FlowId::new("one".into()))).unwrap();
        assert_eq!(
            (view.stored, view.held, view.revision),
            (Some(3), Some(4), 4)
        );

        // A put on a stale basis is a conflict with the newer version.
        let stale = ready(api.flow_put(&draft, draft.expected_revision())).unwrap();
        assert!(matches!(stale, PutOutcome::Conflict { .. }), "{stale:?}");

        // A pure continuation is stored.
        let fresh = FakeAutomationApi::new();
        fresh.builder().seed_flow(&flow_doc("two", 1), false, true);
        let d = ready(fresh.flow_get(&FlowId::new("two".into())))
            .unwrap()
            .draft
            .unwrap();
        let out = ready(fresh.flow_put(&d, d.expected_revision())).unwrap();
        assert_eq!(
            out,
            PutOutcome::Stored {
                revision: 2,
                reenable_failed: false
            }
        );

        // Scripted replies: a validation, a failing call, a lost answer.
        let calls = fake.calls();
        assert!(matches!(calls[0], BuilderCall::Get));
        assert!(calls.iter().any(|c| matches!(
            c,
            BuilderCall::Put {
                expected: Some(3),
                ..
            }
        )));
        fake.script(|s| {
            s.failing.push((
                BuilderCallKind::Choices,
                ApiError::new(ApiErrorKind::Transport),
            ));
            s.validation = Some(Validation {
                valid: false,
                runnable: None,
                issues: Vec::new(),
                connections: Vec::new(),
            });
        });
        assert_eq!(
            ready(api.choices()).unwrap_err().kind,
            ApiErrorKind::Transport
        );
        assert!(!ready(api.flow_validate(&draft)).unwrap().valid);
        assert!(matches!(
            ready(api.flow_put(&draft, None)).unwrap(),
            PutOutcome::Invalid(_)
        ));
        fake.script(|s| {
            s.validation = None;
            s.lose_next_put_answer = true;
        });
        let lost = ready(api.flow_put(&FlowDraft::new_flow(), None));
        assert_eq!(lost.unwrap_err().kind, ApiErrorKind::UnknownOutcome);
    }

    #[test]
    fn the_fake_daemon_holds_in_one_slot_never_refuses_and_a_taken_short_name_is_a_conflict() {
        let api = FakeAutomationApi::new();
        api.builder().seed_flow(&flow_doc("one", 3), true, true);
        let id = FlowId::new("one".into());
        let mut first = ready(api.flow_get(&id)).unwrap().draft.unwrap();
        first.name = "First".into();
        assert!(matches!(
            ready(api.flow_put(&first, first.expected_revision())).unwrap(),
            PutOutcome::Held { revision: 4, .. }
        ));
        // Read again (basis: stored 3, held 4) and put another change: the one held slot is
        // overwritten, the stored revision is untouched, and nothing is refused.
        let mut second = ready(api.flow_get(&id)).unwrap().draft.unwrap();
        assert_eq!(
            second.basis,
            Basis {
                stored: Some(3),
                held: Some(4)
            }
        );
        second.name = "Second".into();
        assert!(matches!(
            ready(api.flow_put(&second, second.expected_revision())).unwrap(),
            PutOutcome::Held { revision: 4, .. }
        ));
        let flow = api.builder().flow("one").unwrap();
        assert_eq!(flow.held.unwrap()["name"], json!("Second"));
        assert_eq!(flow.stored.unwrap()["name"], json!("A flow"));
        // A new flow that reuses the short name of an existing one is a conflict: nothing is put.
        let mut reuse = FlowDraft::new_flow();
        reuse.id = "one".into();
        reuse.name = "Reuses the name".into();
        let outcome = ready(api.flow_put(&reuse, None)).unwrap();
        assert!(
            matches!(outcome, PutOutcome::Conflict { .. }),
            "{outcome:?}"
        );
        assert_eq!(
            api.builder().flow("one").unwrap().held.unwrap()["name"],
            json!("Second")
        );
        // A put for a flow that vanished is NotFound, as the adapter answers it.
        let mut gone = first.clone();
        gone.id = "gone".into();
        gone.basis = Basis {
            stored: Some(3),
            held: None,
        };
        assert_eq!(
            ready(api.flow_put(&gone, Some(3))).unwrap_err().kind,
            ApiErrorKind::NotFound
        );
        // A continuation of the approved flow does not remove an older held entry (the daemon's).
        api.builder().seed_flow(&flow_doc("two", 1), false, true);
        api.builder().script(|s| {
            let f = s.flows.iter_mut().find(|f| f.id.as_str() == "two").unwrap();
            f.held = Some(flow_doc("two", 2));
        });
        let keep = FlowDraft::from_document(
            &flow_doc("two", 1),
            Basis {
                stored: Some(1),
                held: Some(2),
            },
        )
        .unwrap();
        assert!(matches!(
            ready(api.flow_put(&keep, Some(1))).unwrap(),
            PutOutcome::Stored { revision: 2, .. }
        ));
        assert!(api.builder().flow("two").unwrap().held.is_some());
    }

    #[test]
    fn over_32_kib_is_refused_locally() {
        let api = FakeAutomationApi::new();
        let mut draft = FlowDraft::new_flow();
        draft.id = "big".into();
        draft.name = "x".repeat(40 * 1024);
        assert!(!draft.fits_the_limit());
        for result in [
            ready(api.flow_validate(&draft)).map(|_| ()),
            ready(api.flow_put(&draft, None)).map(|_| ()),
        ] {
            let error = result.unwrap_err();
            assert_eq!(error.kind, ApiErrorKind::Limit);
            assert_eq!(error.code, Some("too_large"));
        }
        assert!(api.builder().calls().is_empty(), "nothing was sent");
        // Just under the limit goes through.
        draft.name = "x".repeat(20 * 1024);
        assert!(draft.fits_the_limit());
        assert!(ready(api.flow_validate(&draft)).is_ok());
    }

    #[test]
    fn choices_keep_only_names_a_flow_can_hold() {
        assert!(ConnectionChoice::new("harbor-shop", "shopify").is_some());
        assert!(ConnectionChoice::new("Harbor Shop", "shopify").is_none());
        assert_eq!(
            ConnectionChoice::new("shop", "Odd Kind").unwrap().kind,
            "http"
        );
        let t =
            TemplateChoice::new("shipping", "Shipping", &["name".into(), "Bad".into()]).unwrap();
        assert_eq!(t.variables, ["name"]);
        let choices = Choices {
            templates: vec![t],
            flows: vec![FlowId::new("a-copy".into())],
            ..Choices::default()
        };
        assert_eq!(choices.variables_of("shipping")[0].key, "name");
        assert!(choices.variables_of("other").is_empty());
        assert_eq!(choices.free_slug("a"), "a-copy-2");
        assert_eq!(choices.free_slug("b"), "b-copy");
        assert!(choices.free_slug(&"x".repeat(80)).chars().count() <= 64);
    }
}
