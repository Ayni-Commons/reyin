//! Import review, approval and export on the control API: `ImportApi` for
//! [`ControlAutomationApi`].
//!
//! * **A flow file is read only after the native open dialog** (`PickedFiles`, the table of the
//!   host's picker), its size is taken from the file's metadata first (a file over 32 KiB is never
//!   read), then read through a limited reader and checked by the service (`flow.validate`). The
//!   text stays in the host (at most 16 entries, 15 minutes); the page holds an opaque id.
//! * **`flow.import` holds, stores nothing and needs no confirmation**: it is listed in
//!   `UNCONFIRMED_MUTATIONS` (BA-23). What it holds runs only after `flow.approve_import`.
//! * **The review is the service's own summary, unmodified** (`ReviewSummary::from_json`: cleaned and
//!   bounded, nothing computed here), with the hash that came with it. The host keeps the flow id,
//!   the revision, the bindings and that hash behind a [`ReviewHandle`] ([`ReviewEntry`]); the page
//!   holds the handle.
//! * **Approval sends what the review held and the dialog showed.** `approve` builds its parameters
//!   only from the entry, builds the dialog's counts from the same entry, and the call passes only
//!   with an answer bound to that flow, revision and hash. If the service says the summary is not the
//!   one that was shown, the host reads it again and returns the **new** review; the old hash is
//!   never sent a second time and nothing is approved without a new dialog.
//! * **Keep the old one discards exactly the reviewed draft.** `discard` sends `flow.discard_held`
//!   (unconfirmed: it only removes unapproved content) with the entry's revision, hash and bindings.
//!   A changed draft is read again like a refused approval; nothing held is "already gone".
//! * **Export** writes the document `flow.export` returns to the path the native save dialog
//!   returned, and only there.

use super::ControlAutomationApi;
use super::builder::parse_validation;
use super::hub::small;
use super::pending::Pending;
use super::session::Failure;
use crate::host::confirm::{ConfirmKind, ConfirmSummary, Operation, middle_cut};
use crate::host::pick::PickedEntry;
use async_trait::async_trait;
use reyin_editor_core::screens::automation::hub::FlowId;
use reyin_editor_core::screens::automation::import::{
    ApproveOutcome, Bindings, Candidate, DiscardOutcome, ExportOutcome, FLOW_FILE_MAX, FileFacts,
    FileProblem, ImportApi, ImportId, MAX_LINES, Opened, Origin, Requirements, ReviewHandle,
    ReviewOutcome, ReviewSummary, ReviewView, TEXT_CHARS,
};
use reyin_editor_core::screens::batch::data_step::{FileHint, PickedFile};
use reyin_editor_core::screens::{ApiError, ApiErrorKind, FileHandle, display_text};
use serde_json::{Value, json};
use std::io::Read as _;

/// What the host holds of a flow under review.
#[derive(Clone)]
pub(super) struct ImportEntry {
    /// The file's text (inline), or `None` for a flow the service already holds.
    text: Option<String>,
    /// The flow's id.
    flow: String,
    /// Its revision.
    revision: u32,
    /// The flow's name, cleaned.
    name: String,
    /// What it requires.
    requires: Requirements,
}

/// What the host holds of a review: **the only source** of the parameters of `flow.approve_import`.
#[derive(Clone)]
pub(super) struct ReviewEntry {
    /// The flow.
    flow: String,
    /// The revision under review.
    revision: u32,
    /// The hash of the summary the person was shown (the service's own).
    hash: String,
    /// What the dialog is bound to: the hash **and the bindings** (see [`approval_digest`]), so a
    /// review of the same flow with other connections is another operation.
    digest: String,
    /// The bindings the summary was computed with.
    bindings: Value,
    /// The connections of this computer the bindings name, `(the flow's name, this computer's)`.
    connections: Vec<(String, String)>,
    /// The flow's name, cleaned.
    name: String,
    /// The review's source in the import table.
    source: u64,
    /// The stored revision the review showed running beside the draft (`None`: none was stored).
    stored: Option<u32>,
    /// The counts the dialog states.
    counts: Counts,
}

/// The numbers a dialog states.
#[derive(Clone, Copy)]
struct Counts {
    destinations: u32,
    printers: u32,
    templates: u32,
    copies: u64,
    notifications: u32,
    /// A list of the summary was cut at [`MAX_LINES`]: a count at that number is "or more".
    cut: bool,
}

/// What an approval's dialog is bound to: the daemon's hash and the bindings the page chose (the
/// canonical text of the `bindings` member). The page picks the bindings, so the dialog must be
/// about them: it lists the connections, and a review with other bindings is another digest.
pub(super) fn approval_digest(hash: &str, bindings: &Value) -> String {
    format!("{hash}#{bindings}")
}

impl Counts {
    fn of(summary: &ReviewSummary) -> Self {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Self {
            destinations: summary.destination_count(),
            printers: count(summary.printers.len()),
            templates: count(summary.templates.len()),
            copies: u64::from(summary.copies_total),
            notifications: count(summary.notifications.len()),
            cut: summary.more,
        }
    }
}

/// The held flows and reviews of one adapter.
#[derive(Default)]
pub(super) struct ImportTables {
    pub(super) imports: Pending<ImportEntry>,
    pub(super) reviews: Pending<ReviewEntry>,
}

/// The `bindings` member of `flow.import`, `flow.get` and `flow.approve_import`: the person's
/// connections, and the same text for every printer and design (the service binds those to the
/// same name). `None` when the person's bindings do not fit the flow's requirements.
fn bindings_json(requires: &Requirements, bindings: &Bindings) -> Option<Value> {
    let mut connections = serde_json::Map::new();
    for required in &requires.connections {
        let (_, name) = bindings
            .connections
            .iter()
            .find(|(a, _)| *a == required.alias)?;
        if name.is_empty() || name.len() > 40 {
            return None;
        }
        connections.insert(required.alias.clone(), json!(name));
    }
    // A binding for a name the flow does not require is a mistake, not something to pass on.
    if bindings
        .connections
        .iter()
        .any(|(a, _)| !requires.connections.iter().any(|r| r.alias == *a))
    {
        return None;
    }
    let same = |names: &[String]| -> Value {
        names
            .iter()
            .map(|n| (n.clone(), json!(n)))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    Some(json!({
        "connections": connections,
        "printers": same(&requires.printers),
        "templates": same(&requires.templates),
    }))
}

/// Read at most [`FLOW_FILE_MAX`] bytes of `path` (one more, to see that there are more).
fn read_limited(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(FLOW_FILE_MAX + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The file name the save dialog offers: the flow's id with only letters, digits, dashes and
/// underscores (an id is the service's text), and `.json`.
fn suggested_name(flow: &str) -> String {
    let stem: String = flow
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(64)
        .collect();
    format!("{}.json", if stem.is_empty() { "flow" } else { &stem })
}

// Used by the Unix-only control tests (a fake service on a Unix socket).
#[cfg(all(test, unix))]
pub(super) fn suggested_name_for_tests(flow: &str) -> String {
    suggested_name(flow)
}

/// What a second read after a refused call found.
enum Reread {
    /// The same held summary: the refusal had another reason.
    Same,
    /// Nothing is held any more.
    Gone,
    /// The import the review came from expired.
    Expired,
    /// Another summary is held: this is its new review (the old handle is gone).
    Changed(Box<ReviewView>),
}

fn refused() -> ApiError {
    ApiError::new(ApiErrorKind::Refused).with_code("refused")
}

impl ControlAutomationApi {
    /// What `flow.get` says about a flow: `Ok(None)` when the service does not know it.
    async fn get_flow(
        &self,
        flow: &str,
        bindings: Option<&Value>,
    ) -> Result<Option<Value>, ApiError> {
        let mut params = json!({ "flow_id": flow });
        if let (Some(b), Some(object)) = (bindings, params.as_object_mut()) {
            object.insert("bindings".to_owned(), b.clone());
        }
        match self.session.read("flow.get", params).await {
            Ok(reply) => Ok(Some(reply)),
            Err(failure) => {
                let error = failure.into_call_error();
                if error.kind == ApiErrorKind::NotFound {
                    Ok(None)
                } else {
                    Err(error)
                }
            }
        }
    }

    /// Turn what the service said into a review the host holds (`summary`, `summary_hash`, the
    /// revision) and give its handle. `stored` is the summary of the stored revision, for the
    /// difference.
    fn hold_review(
        &self,
        source: u64,
        entry: &ImportEntry,
        bindings: &Value,
        held: &Value,
        stored: Option<&Value>,
        running: (Option<u32>, bool),
    ) -> Result<ReviewView, ApiError> {
        let hash = held
            .get("summary_hash")
            .and_then(Value::as_str)
            .filter(|h| !h.is_empty() && h.len() <= 128)
            .ok_or_else(|| ApiError::new(ApiErrorKind::Unavailable))?;
        let summary = ReviewSummary::from_json(held.get("summary").unwrap_or(&Value::Null));
        let revision = small(held, "revision").unwrap_or(entry.revision);
        let old = stored.map(ReviewSummary::from_json);
        let connections = bindings
            .get("connections")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(alias, host)| Some((alias.clone(), host.as_str()?.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let handle = self.tables.reviews.mint(ReviewEntry {
            flow: entry.flow.clone(),
            revision,
            hash: hash.to_owned(),
            digest: approval_digest(hash, bindings),
            connections,
            bindings: bindings.clone(),
            name: entry.name.clone(),
            source,
            stored: running.0,
            counts: Counts::of(&summary),
        });
        Ok(ReviewView {
            handle: ReviewHandle::issue(handle),
            name: display_text(&entry.name, TEXT_CHARS),
            revision,
            difference: summary.difference_from(old.as_ref()),
            summary,
            running: running.0,
            running_on: running.1,
        })
    }

    /// After a refusal of a call bound to `held`: ask again what is held, with the same bindings. A
    /// different hash or revision is "this changed": the old review is gone and the person is shown
    /// the new one; the old hash is never sent again. [`Reread::Same`] is a refusal for another
    /// reason (the computer's own settings, bindings that no longer apply).
    async fn reread_refused(
        &self,
        review: ReviewHandle,
        held: &ReviewEntry,
    ) -> Result<Reread, ApiError> {
        let Some(reply) = self.get_flow(&held.flow, Some(&held.bindings)).await? else {
            self.tables.reviews.remove(review.id());
            return Ok(Reread::Gone);
        };
        let now = reply
            .get("held")
            .filter(|h| h.is_object())
            .cloned()
            .or_else(|| {
                (reply.get("state").and_then(Value::as_str) == Some("imported_inactive"))
                    .then(|| reply.clone())
            });
        let Some(now) = now else {
            self.tables.reviews.remove(review.id());
            return Ok(Reread::Gone);
        };
        if now.get("summary_hash").and_then(Value::as_str) == Some(held.hash.as_str())
            && small(&now, "revision") == Some(held.revision)
        {
            return Ok(Reread::Same);
        }
        self.tables.reviews.remove(review.id());
        let Some(import) = self.tables.imports.get(held.source) else {
            return Ok(Reread::Expired);
        };
        let stored = (reply.get("state").and_then(Value::as_str) == Some("active_revision"))
            .then(|| reply.get("summary"))
            .flatten();
        let view = self.hold_review(
            held.source,
            &import,
            &held.bindings,
            &now,
            stored,
            (
                small(&reply, "revision").filter(|_| stored.is_some()),
                reply.get("enabled").and_then(Value::as_bool) == Some(true),
            ),
        )?;
        Ok(Reread::Changed(Box::new(view)))
    }

    /// Nothing is held for the flow of `held` any more: [`DiscardOutcome::Discarded`] only when the
    /// stored flow is still the revision the review showed beside the draft (or, with none shown,
    /// nothing is stored); otherwise something else (an approval) won and the person is told.
    async fn after_nothing_held(&self, held: &ReviewEntry) -> Result<DiscardOutcome, ApiError> {
        let now = self.get_flow(&held.flow, None).await?;
        let unchanged = match (&now, held.stored) {
            (None, None) => true,
            (Some(reply), Some(stored)) => {
                reply.get("state").and_then(Value::as_str) == Some("active_revision")
                    && small(reply, "revision") == Some(stored)
                    && !reply.get("held").is_some_and(Value::is_object)
            }
            _ => false,
        };
        Ok(if unchanged {
            DiscardOutcome::Discarded
        } else {
            DiscardOutcome::Gone
        })
    }

    /// The service's findings for a flow it refused: `flow.validate` again (the facade drops the
    /// issues of a refusal), as fixed sentences.
    async fn explain_import(&self, text: &str) -> Option<ReviewOutcome> {
        let reply = self
            .session
            .read("flow.validate", json!({ "flow": { "inline": text } }))
            .await
            .ok()?;
        let validation = parse_validation(&reply, false);
        (!validation.issues.is_empty()).then_some(ReviewOutcome::Refused(validation))
    }
}

#[async_trait(?Send)]
impl ImportApi for ControlAutomationApi {
    async fn pick_flow_file(&self, hint: Option<FileHint>) -> Result<Option<PickedFile>, ApiError> {
        self.flow_files.pick_flow(self.picker.as_ref(), hint).await
    }

    async fn open_file(&self, file: FileHandle) -> Result<Opened, ApiError> {
        // Flow files come from the flow dialog only; a bundled sample is never one.
        let Some(PickedEntry::File(entry)) = self.flow_files.entry(file) else {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        };
        // The size comes from the file's metadata first: a file over the limit is never read.
        let Some((len, modified)) = crate::host::pick::stat_blocking(&entry.path).await else {
            return Ok(Opened::Problem(FileProblem::Unreadable));
        };
        if len > FLOW_FILE_MAX {
            return Ok(Opened::Problem(FileProblem::TooLarge(len)));
        }
        if len != entry.len || modified != entry.modified {
            return Ok(Opened::Problem(FileProblem::Changed));
        }
        let path = entry.path.clone();
        let Ok(Ok(bytes)) = tokio::task::spawn_blocking(move || read_limited(&path)).await else {
            return Ok(Opened::Problem(FileProblem::Unreadable));
        };
        if bytes.len() as u64 > FLOW_FILE_MAX {
            return Ok(Opened::Problem(FileProblem::TooLarge(bytes.len() as u64)));
        }
        let Ok(text) = String::from_utf8(bytes) else {
            return Ok(Opened::Problem(FileProblem::NotAFlow));
        };
        let Ok(doc) = serde_json::from_str::<Value>(&text) else {
            return Ok(Opened::Problem(FileProblem::NotAFlow));
        };
        let facts = match FileFacts::from_json(&doc) {
            Ok(facts) => facts,
            Err(problem) => return Ok(Opened::Problem(problem)),
        };
        // The service reads it too, and its findings are shown; it holds nothing yet.
        let reply = self
            .session
            .read("flow.validate", json!({ "flow": { "inline": &text } }))
            .await
            .map_err(Failure::into_call_error)?;
        let validation = parse_validation(&reply, false);
        if !validation.valid {
            return Ok(Opened::Problem(FileProblem::Invalid(validation)));
        }
        // A stored flow takes only the next revision (the service checks it again at the hold).
        if let Some(stored) = self.get_flow(&facts.id, None).await? {
            let stored_revision = small(&stored, "revision").unwrap_or(0);
            if stored.get("state").and_then(Value::as_str) == Some("active_revision")
                && facts.revision != stored_revision.saturating_add(1)
            {
                return Ok(Opened::Problem(FileProblem::RevisionClash(stored_revision)));
            }
        }
        let name = facts.name.as_str().to_owned();
        let id = self.tables.imports.mint(ImportEntry {
            text: Some(text),
            flow: facts.id.clone(),
            revision: facts.revision,
            name: name.clone(),
            requires: facts.requires.clone(),
        });
        let file_name = entry
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Opened::Ready(Box::new(Candidate {
            id: ImportId::issue(id),
            name: facts.name,
            flow: FlowId::new(facts.id),
            revision: facts.revision,
            size_bytes: Some(len),
            origin: Origin::File(display_text(&file_name, TEXT_CHARS)),
            requires: facts.requires,
        })))
    }

    async fn open_held(&self, flow: &FlowId) -> Result<Opened, ApiError> {
        let Some(reply) = self.get_flow(flow.as_str(), None).await? else {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        };
        // A flow that is only held shows the held document at the top; a stored flow with a held
        // revision shows it under `held`.
        let held = if reply.get("state").and_then(Value::as_str) == Some("imported_inactive") {
            Some(&reply)
        } else {
            reply.get("held").filter(|h| h.is_object())
        };
        let Some(doc) = held.and_then(|h| h.get("flow")) else {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        };
        let facts = match FileFacts::from_json(doc) {
            Ok(facts) => facts,
            Err(problem) => return Ok(Opened::Problem(problem)),
        };
        let id = self.tables.imports.mint(ImportEntry {
            text: None,
            flow: facts.id.clone(),
            revision: facts.revision,
            name: facts.name.as_str().to_owned(),
            requires: facts.requires.clone(),
        });
        Ok(Opened::Ready(Box::new(Candidate {
            id: ImportId::issue(id),
            name: facts.name,
            flow: FlowId::new(facts.id),
            revision: facts.revision,
            size_bytes: None,
            origin: Origin::Held,
            requires: facts.requires,
        })))
    }

    async fn review(
        &self,
        source: ImportId,
        bindings: Bindings,
    ) -> Result<ReviewOutcome, ApiError> {
        let Some(entry) = self.tables.imports.get(source.id()) else {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        };
        // The bindings must fit what this flow requires, before anything is sent.
        let Some(bound) = bindings_json(&entry.requires, &bindings) else {
            return Err(refused().with_code("bindings"));
        };
        let stored = self.get_flow(&entry.flow, None).await?;
        let stored_summary = stored
            .as_ref()
            .filter(|s| s.get("state").and_then(Value::as_str) == Some("active_revision"))
            .and_then(|s| s.get("summary"));
        let stored_on = stored.as_ref().is_some_and(|s| {
            s.get("state").and_then(Value::as_str) == Some("active_revision")
                && s.get("enabled").and_then(Value::as_bool) == Some(true)
        });
        let stored_revision = stored
            .as_ref()
            .filter(|s| s.get("state").and_then(Value::as_str) == Some("active_revision"))
            .and_then(|s| small(s, "revision"));
        let held = match &entry.text {
            Some(text) => {
                let params = json!({ "flow": { "inline": text }, "bindings": &bound });
                match self.session.mutate("flow.import", params).await {
                    Ok(reply) => reply,
                    Err(failure) => {
                        let error = failure.into_call_error();
                        if error.kind == ApiErrorKind::Refused
                            && let Some(why) = self.explain_import(text).await
                        {
                            return Ok(why);
                        }
                        return Err(error);
                    }
                }
            }
            None => {
                let Some(reply) = self.get_flow(&entry.flow, Some(&bound)).await? else {
                    return Err(ApiError::new(ApiErrorKind::NotFound));
                };
                // With bindings the held revision is shown as approval would store it.
                match reply.get("held").filter(|h| h.is_object()) {
                    Some(held) => held.clone(),
                    None if reply.get("state").and_then(Value::as_str)
                        == Some("imported_inactive") =>
                    {
                        reply
                    }
                    None => return Err(ApiError::new(ApiErrorKind::NotFound)),
                }
            }
        };
        let view = self.hold_review(
            source.id(),
            &entry,
            &bound,
            &held,
            stored_summary,
            (stored_revision, stored_on),
        )?;
        Ok(ReviewOutcome::Review(Box::new(view)))
    }

    async fn approve(&self, review: ReviewHandle) -> Result<ApproveOutcome, ApiError> {
        // A handle the host did not make, or that expired or was used, is refused before any dialog.
        let Some(held) = self.tables.reviews.get(review.id()) else {
            return Ok(ApproveOutcome::Expired);
        };
        // Everything below comes from the entry: nothing the page can name reaches the call.
        let operation = Operation::new(
            ConfirmKind::ApproveImport,
            held.flow.as_str(),
            u64::from(held.revision),
            held.digest.as_str(),
        );
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(display_text(&held.name, 80));
        summary.destinations = Some(held.counts.destinations);
        summary.printers = Some(held.counts.printers);
        summary.templates = Some(held.counts.templates);
        summary.copies = Some(held.counts.copies);
        summary.notifications = Some(held.counts.notifications);
        summary.at_least = held.counts.cut.then_some(MAX_LINES as u32);
        // Names are cut in the middle, so two that share their first characters read differently; the
        // dialog marks such a line "(shortened)".
        for (alias, host) in &held.connections {
            let (alias, alias_cut) = middle_cut(alias, 40);
            let (host, host_cut) = middle_cut(host, 40);
            summary.connections.push((alias, host));
            summary.connections_cut.push(alias_cut || host_cut);
        }
        let params = json!({
            "flow_id": held.flow,
            "revision": held.revision,
            "summary_hash": held.hash,
            "bindings": held.bindings,
        });
        let sent = self
            .session
            .mutate_confirmed(
                "flow.approve_import",
                params,
                self.port.as_ref(),
                summary,
                &operation,
                // The service compares the hash itself; a changed summary is answered by reading it
                // again below.
                async || true,
            )
            .await;
        match sent {
            Ok(None) => Ok(ApproveOutcome::Declined),
            Ok(Some(reply)) => {
                self.tables.reviews.remove(review.id());
                Ok(ApproveOutcome::Approved {
                    revision: small(&reply, "revision").unwrap_or(held.revision),
                })
            }
            Err(failure) => {
                let error = failure.into_call_error();
                if error.kind != ApiErrorKind::Refused {
                    return Err(error);
                }
                Ok(match self.reread_refused(review, &held).await? {
                    Reread::Same => return Err(error),
                    Reread::Gone => ApproveOutcome::Gone,
                    Reread::Expired => ApproveOutcome::Expired,
                    Reread::Changed(view) => ApproveOutcome::Changed(view),
                })
            }
        }
    }

    async fn discard(&self, review: ReviewHandle) -> Result<DiscardOutcome, ApiError> {
        let Some(held) = self.tables.reviews.get(review.id()) else {
            return Ok(DiscardOutcome::Expired);
        };
        // Only what the review held: this revision, the hash the person was shown and the bindings
        // it was computed with. The service removes the held draft only when all of them still match.
        let params = json!({
            "flow_id": held.flow,
            "revision": held.revision,
            "summary_hash": held.hash,
            "bindings": held.bindings,
        });
        match self.session.mutate("flow.discard_held", params).await {
            Ok(_) => {
                self.tables.reviews.remove(review.id());
                Ok(DiscardOutcome::Discarded)
            }
            Err(failure) => {
                let error = failure.into_call_error();
                match error.kind {
                    // Nothing held (-32010): already gone only if the stored flow is still the one the
                    // review showed; an approval that won the race also leaves nothing held.
                    ApiErrorKind::NotFound => {
                        self.tables.reviews.remove(review.id());
                        self.after_nothing_held(&held).await
                    }
                    // The held draft changed (-32011), or the bindings no longer apply (-32050,
                    // -32054): the facade maps all three to a refusal. Read it again; never retry
                    // with another hash.
                    ApiErrorKind::Refused => Ok(match self.reread_refused(review, &held).await? {
                        Reread::Same => return Err(error),
                        Reread::Gone => self.after_nothing_held(&held).await?,
                        Reread::Expired => DiscardOutcome::Expired,
                        Reread::Changed(view) => DiscardOutcome::Changed(view),
                    }),
                    _ => Err(error),
                }
            }
        }
    }

    async fn export_flow(&self, flow: &FlowId) -> Result<ExportOutcome, ApiError> {
        let reply = self
            .session
            .read("flow.export", json!({ "flow_id": flow.as_str() }))
            .await
            .map_err(Failure::into_call_error)?;
        let Some(document) = reply.get("flow").filter(|d| d.is_object()) else {
            return Err(ApiError::new(ApiErrorKind::Unavailable));
        };
        let text = serde_json::to_string_pretty(document)
            .map_err(|_| ApiError::new(ApiErrorKind::Unavailable))?;
        let Some(path) = self
            .picker
            .save_flow(&suggested_name(flow.as_str()))
            .await?
        else {
            return Ok(ExportOutcome::Cancelled);
        };
        let target = path;
        tokio::task::spawn_blocking(move || std::fs::write(target, format!("{text}\n")))
            .await
            .map_err(|_| ApiError::new(ApiErrorKind::Unavailable))?
            .map_err(|_| ApiError::new(ApiErrorKind::Unavailable).with_code("E-IO"))?;
        Ok(ExportOutcome::Saved)
    }
}
