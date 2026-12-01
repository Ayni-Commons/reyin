//! Import review, approval and export of a flow: [`ImportApi`], what crosses it, the
//! pure reading of a flow file ([`FileFacts`]), the summary the service computes ([`ReviewSummary`])
//! with its difference from the stored revision, and the in-memory implementation for
//! [`crate::screens::fakes::FakeAutomationApi`]. The real adapter is in the desktop host
//! (`reyin-editor-ui`, `host/control/import.rs`); the wizard's state is in [`super::import_model`].
//!
//! **What the person approves is what the service computed.** The review shows the summary of
//! `flow.import` (or of `flow.get` with the same bindings for a flow that is already held) exactly as
//! the service sent it, and the Approve button sends the hash that came with that summary: both are
//! held in the host behind a [`ReviewHandle`] the host made, so the interface never holds, and
//! cannot change, a hash, a revision or a flow id. The native dialog is built from the same held
//! facts (counts only) and is bound to them (`Operation`): an answer for one summary cannot approve
//! another. If the service says the summary changed, the host reads it again and the person is asked
//! again about the new one; the old hash is never sent twice.
//!
//! * A flow file is read only from the native open dialog (a [`FileHandle`] of the host's picker),
//!   at most [`FLOW_FILE_MAX`] bytes (the one flow-document limit), and goes to the service inline.
//!   A file the person drops is only a hint for that dialog.
//! * `flow.import` holds the flow, stores nothing and is **not confirmed** (listed in
//!   `UNCONFIRMED_MUTATIONS`): a script can fire it and fill the held slot, but a held flow runs
//!   only after `flow.approve_import`, which asks the native dialog.
//! * Printers and label designs are bound to the same text ("binding_rename_unsupported"), so a
//!   flow that names a printer or design this computer does not have cannot be approved: the
//!   review says which name and points to the builder.
//! * Export writes the document the service returns through a native save dialog. The page never
//!   supplies a path.

use super::builder_api::Choices;
use super::hub::FlowId;
use super::issues::Validation;
use crate::screens::api::{ApiError, ApiErrorKind, FileHandle};
use crate::screens::batch::data_step::{FileHint, PickedFile};
use crate::screens::text::{DisplayText, display_text};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Mutex;

/// The largest flow file, in bytes: the one flow-document limit of the service (32 KiB). A larger
/// file is never read.
pub const FLOW_FILE_MAX: u64 = 32 * 1024;
/// The flow file format version this build reads.
pub const FORMAT_VERSION: u64 = 1;
/// The longest text kept from a summary or a file, in characters.
pub const TEXT_CHARS: usize = 120;
/// The most lines of any list of a summary that are kept.
pub const MAX_LINES: usize = 50;
/// The most names a file may require of each kind that are kept.
pub const MAX_REQUIRED: usize = 50;
/// The sentence about QR codes and barcodes that every review of a flow that prints carries (FL-71).
pub const QR_NOTICE: &str = "The content of QR codes and barcodes is chosen by whoever supplied the data. Reyin prints it as given and never follows a link.";

// ---- opaque handles -------------------------------------------------------------------------------

/// A flow the host read and holds for review: a file the person chose, or a flow held by the
/// service. Opaque like [`FileHandle`]; only the host's import table and the fakes call
/// [`ImportId::issue`] (scan test `import_handles_are_made_only_by_the_host_and_fakes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImportId(u64);

impl ImportId {
    /// Make an id. Host import table and fakes only (scan test).
    #[must_use]
    pub const fn issue(id: u64) -> Self {
        Self(id)
    }

    /// The number, for the host's own table.
    #[must_use]
    pub const fn id(self) -> u64 {
        self.0
    }
}

/// A review the host holds: the flow, revision, bindings and the hash the person was shown. The
/// only thing the interface can do with it is approve it. Opaque; made by the host and the fakes
/// only (scan test), forgotten after 15 minutes, at most 16 at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReviewHandle(u64);

impl ReviewHandle {
    /// Make a handle. Host pending table and fakes only (scan test).
    #[must_use]
    pub const fn issue(id: u64) -> Self {
        Self(id)
    }

    /// The number, for the host's own table.
    #[must_use]
    pub const fn id(self) -> u64 {
        self.0
    }
}

// ---- the file --------------------------------------------------------------------------------------

/// Why a file could not be taken as a flow.
#[derive(Clone, Debug, PartialEq)]
pub enum FileProblem {
    /// Over [`FLOW_FILE_MAX`]; nothing was read. The size is the file's.
    TooLarge(u64),
    /// A format version this build does not read (a newer one, as far as anyone can tell).
    UnknownVersion,
    /// Not a Reyin flow at all (not JSON, or not the flow format).
    NotAFlow,
    /// The service read it and found it invalid; its findings, in fixed sentences.
    Invalid(Validation),
    /// The file could not be read (gone, or no right to it).
    Unreadable,
    /// The file is not the one the person chose (its size or time changed since).
    Changed,
    /// A flow with this id is stored, and the file is not its next revision (the service takes
    /// only the revision after the stored one). The number is the stored revision.
    RevisionClash(u32),
}

impl FileProblem {
    /// The heading of the problem.
    #[must_use]
    pub const fn title(&self) -> &'static str {
        match self {
            Self::TooLarge(_) => "This file is too big.",
            Self::UnknownVersion => "Reyin cannot read this file.",
            Self::NotAFlow => "This is not a Reyin flow.",
            Self::Invalid(_) => "This flow has problems, so it cannot be imported.",
            Self::Unreadable => "Reyin could not read this file.",
            Self::Changed => "This file changed after you chose it.",
            Self::RevisionClash(_) => "A flow with this id already exists.",
        }
    }

    /// What it means and what to do, in fixed words.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Self::TooLarge(bytes) => format!(
                "It is {} KB; a flow file can be up to 32 KB. Nothing was read. A real flow is far smaller, so this file may not be a flow.",
                bytes.div_ceil(1024)
            ),
            Self::UnknownVersion => "It was made by a format this Reyin does not know. Update Reyin, or ask for the file to be exported again. Nothing was imported.".to_owned(),
            Self::NotAFlow => "Flow files are JSON files made by Reyin's export. Nothing was imported.".to_owned(),
            Self::Invalid(_) => "The checks below say what is wrong. Fix the file, or export it again. Nothing was imported.".to_owned(),
            Self::Unreadable => "Check that the file is still there, then choose it again. Nothing was imported.".to_owned(),
            Self::Changed => "Choose the file again. Nothing was imported.".to_owned(),
            Self::RevisionClash(stored) => format!(
                "The stored flow is at revision {stored}. A file is taken only as revision {}, or under a new id. Nothing was imported.",
                stored.saturating_add(1)
            ),
        }
    }
}

/// A connection a flow asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequiredConnection {
    /// The name the flow uses.
    pub alias: String,
    /// The kind it declares, when it does.
    pub kind: Option<String>,
}

/// What a flow file asks of this computer: names only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Requirements {
    /// Connections (`requires.connections`).
    pub connections: Vec<RequiredConnection>,
    /// Printer names (`requires.printers`).
    pub printers: Vec<String>,
    /// Label design names (`requires.templates`).
    pub templates: Vec<String>,
}

/// A flow ready to be connected and reviewed.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// The host's table entry of the file or the held flow.
    pub id: ImportId,
    /// The flow's name.
    pub name: DisplayText,
    /// The flow's id as the service will know it.
    pub flow: FlowId,
    /// The revision the file or the held flow carries.
    pub revision: u32,
    /// The size of the file, when it came from one.
    pub size_bytes: Option<u64>,
    /// Where it came from.
    pub origin: Origin,
    /// What it asks of this computer.
    pub requires: Requirements,
}

/// Where a flow under review came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A file the person chose, by its name.
    File(DisplayText),
    /// A flow the service already holds for approval (an import or a save of the builder).
    Held,
}

/// What opening a file or a held flow gave.
#[derive(Clone, Debug, PartialEq)]
pub enum Opened {
    /// Ready to connect.
    Ready(Box<Candidate>),
    /// It cannot be used.
    Problem(FileProblem),
}

/// What a flow file says about itself, read from its text (pure; the service checks the rest).
#[derive(Clone, Debug, PartialEq)]
pub struct FileFacts {
    /// The flow's id.
    pub id: String,
    /// Its name, cleaned.
    pub name: DisplayText,
    /// Its revision.
    pub revision: u32,
    /// What it requires.
    pub requires: Requirements,
}

/// Whether `text` could be an alias (what the service accepts as a name).
fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl FileFacts {
    /// Read the facts of a parsed document.
    ///
    /// # Errors
    /// [`FileProblem::NotAFlow`] when it is not a flow document, [`FileProblem::UnknownVersion`] when
    /// its format version is not [`FORMAT_VERSION`].
    pub fn from_json(doc: &Value) -> Result<Self, FileProblem> {
        let object = doc.as_object().ok_or(FileProblem::NotAFlow)?;
        if object.get("format").and_then(Value::as_str) != Some("reyin-flow") {
            return Err(FileProblem::NotAFlow);
        }
        match object.get("format_version").and_then(Value::as_u64) {
            Some(FORMAT_VERSION) => {}
            Some(_) => return Err(FileProblem::UnknownVersion),
            None => return Err(FileProblem::NotAFlow),
        }
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| is_name(id))
            .ok_or(FileProblem::NotAFlow)?;
        let revision = object
            .get("revision")
            .and_then(Value::as_u64)
            .and_then(|r| u32::try_from(r).ok())
            .filter(|r| *r >= 1)
            .ok_or(FileProblem::NotAFlow)?;
        let name = object.get("name").and_then(Value::as_str).unwrap_or(id);
        let requires = object.get("requires").and_then(Value::as_object);
        let list = |key: &str| -> Vec<&Value> {
            requires
                .and_then(|r| r.get(key))
                .and_then(Value::as_array)
                .map(|a| a.iter().take(MAX_REQUIRED).collect())
                .unwrap_or_default()
        };
        let alias_of = |v: &Value| {
            v.get("alias")
                .and_then(Value::as_str)
                .filter(|a| is_name(a))
                .map(str::to_owned)
        };
        let connections = list("connections")
            .into_iter()
            .filter_map(|c| {
                Some(RequiredConnection {
                    alias: alias_of(c)?,
                    kind: c
                        .get("kind")
                        .and_then(Value::as_str)
                        .filter(|k| is_name(k))
                        .map(str::to_owned),
                })
            })
            .collect();
        let names =
            |key: &str| -> Vec<String> { list(key).into_iter().filter_map(alias_of).collect() };
        Ok(Self {
            id: id.to_owned(),
            name: display_text(name, TEXT_CHARS),
            revision,
            requires: Requirements {
                connections,
                printers: names("printers"),
                templates: names("templates"),
            },
        })
    }
}

// ---- bindings --------------------------------------------------------------------------------------

/// The connections a person bound: the name the flow uses, then the name of this computer's
/// connection. Printers and label designs are bound to the same text by the host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bindings {
    /// `(alias, this computer's connection)`.
    pub connections: Vec<(String, String)>,
}

// ---- the summary the service computed ------------------------------------------------------------------

/// What starts the flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerLine {
    /// `manual`, `webhook`, `poll`, `schedule`, or a word this version does not know.
    pub kind: DisplayText,
    /// The connection that feeds it.
    pub connection: Option<DisplayText>,
    /// The topic or resource.
    pub topic: Option<DisplayText>,
    /// The interval in seconds.
    pub every_secs: Option<u32>,
}

/// A place the flow sends to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destination {
    /// The connection's name.
    pub alias: DisplayText,
    /// What the flow does there (`GET /orders`, `notify`).
    pub requests: Vec<DisplayText>,
}

/// A print step and its copies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintLine {
    /// The step.
    pub step: DisplayText,
    /// `print_label` or `run_batch`.
    pub kind: DisplayText,
    /// Copies of each label.
    pub copies: u32,
}

/// The fixed text a notify step sends or shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifyLine {
    /// The step.
    pub step: DisplayText,
    /// Where it goes.
    pub connection: DisplayText,
    /// The text, as written in the flow.
    pub message: DisplayText,
}

/// The plain summary of what a flow can do, exactly as the service computed it (all text cleaned and
/// bounded). Nothing in it is computed by the screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewSummary {
    /// What starts it.
    pub trigger: Option<TriggerLine>,
    /// Printer names it uses.
    pub printers: Vec<DisplayText>,
    /// Label design names it uses.
    pub templates: Vec<DisplayText>,
    /// Places it sends to.
    pub destinations: Vec<Destination>,
    /// Fields that leave this computer, as `(place, field)`.
    pub outbound: Vec<(DisplayText, DisplayText)>,
    /// How many steps of each kind.
    pub step_kinds: Vec<(DisplayText, u32)>,
    /// Whether any step prints.
    pub prints: bool,
    /// The flow's own lower cap per run.
    pub max_prints_per_run: Option<u32>,
    /// Each print step.
    pub print_steps: Vec<PrintLine>,
    /// The sum of copies over the print steps.
    pub copies_total: u32,
    /// Each notify step.
    pub notifications: Vec<NotifyLine>,
    /// Connections bound to a connection of another name: `(the flow's name, yours)`.
    pub renamed: Vec<(DisplayText, DisplayText)>,
    /// A list of the summary had more than [`MAX_LINES`] entries and was cut: the counts of the
    /// lists are "at least" what they say.
    pub more: bool,
}

impl ReviewSummary {
    /// Read the summary of a reply (`summary` of `flow.import` or `flow.get`). Every text is cleaned
    /// and bounded; a member this version does not know is not copied.
    #[must_use]
    pub fn from_json(summary: &Value) -> Self {
        let text = |v: &Value, key: &str| {
            display_text(v.get(key).and_then(Value::as_str).unwrap_or(""), TEXT_CHARS)
        };
        let opt = |v: &Value, key: &str| {
            v.get(key)
                .and_then(Value::as_str)
                .map(|t| display_text(t, TEXT_CHARS))
        };
        let list = |key: &str| -> Vec<&Value> {
            summary
                .get(key)
                .and_then(Value::as_array)
                .map(|a| a.iter().take(MAX_LINES).collect())
                .unwrap_or_default()
        };
        let strings = |key: &str| -> Vec<DisplayText> {
            list(key)
                .into_iter()
                .filter_map(Value::as_str)
                .map(|t| display_text(t, TEXT_CHARS))
                .collect()
        };
        let number = |v: &Value, key: &str| {
            v.get(key)
                .and_then(Value::as_u64)
                .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
        };
        let more = [
            "printers",
            "templates",
            "destinations",
            "outbound_fields",
            "print_steps",
            "notifications",
            "renamed_connections",
        ]
        .iter()
        .any(|key| {
            summary
                .get(key)
                .and_then(Value::as_array)
                .is_some_and(|a| a.len() > MAX_LINES)
        }) || summary
            .get("step_kinds")
            .and_then(Value::as_object)
            .is_some_and(|m| m.len() > MAX_LINES);
        Self {
            more,
            trigger: summary
                .get("trigger")
                .filter(|t| t.is_object())
                .map(|t| TriggerLine {
                    kind: text(t, "kind"),
                    connection: opt(t, "connection"),
                    topic: opt(t, "topic"),
                    every_secs: number(t, "every_secs"),
                }),
            printers: strings("printers"),
            templates: strings("templates"),
            destinations: list("destinations")
                .into_iter()
                .map(|d| Destination {
                    alias: text(d, "alias"),
                    requests: d
                        .get("requests")
                        .and_then(Value::as_array)
                        .map(|r| {
                            r.iter()
                                .take(MAX_LINES)
                                .filter_map(Value::as_str)
                                .map(|t| display_text(t, TEXT_CHARS))
                                .collect()
                        })
                        .unwrap_or_default(),
                })
                .collect(),
            outbound: list("outbound_fields")
                .into_iter()
                .map(|f| (text(f, "destination"), text(f, "path")))
                .collect(),
            step_kinds: summary
                .get("step_kinds")
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .take(MAX_LINES)
                        .map(|(k, n)| {
                            (
                                display_text(k, TEXT_CHARS),
                                n.as_u64()
                                    .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            prints: summary
                .get("prints")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            max_prints_per_run: number(summary, "max_prints_per_run"),
            print_steps: list("print_steps")
                .into_iter()
                .map(|p| PrintLine {
                    step: text(p, "step"),
                    kind: text(p, "kind"),
                    copies: number(p, "copies").unwrap_or(1),
                })
                .collect(),
            copies_total: number(summary, "copies_total").unwrap_or(0),
            notifications: list("notifications")
                .into_iter()
                .map(|n| NotifyLine {
                    step: text(n, "step"),
                    connection: text(n, "connection"),
                    message: text(n, "message"),
                })
                .collect(),
            renamed: list("renamed_connections")
                .into_iter()
                .map(|r| (text(r, "alias"), text(r, "host")))
                .collect(),
        }
    }

    /// How many places it sends to.
    #[must_use]
    pub fn destination_count(&self) -> u32 {
        u32::try_from(self.destinations.len()).unwrap_or(u32::MAX)
    }

    /// What this summary adds to `old`, the summary of the revision that is stored. With no old
    /// summary everything is new.
    #[must_use]
    pub fn difference_from(&self, old: Option<&Self>) -> Difference {
        let empty = Self::default();
        let old = old.unwrap_or(&empty);
        let has = |list: &[DisplayText], t: &DisplayText| list.iter().any(|o| o == t);
        let mut new_requests = Vec::new();
        let mut new_places = Vec::new();
        for place in &self.destinations {
            match old.destinations.iter().find(|o| o.alias == place.alias) {
                None => new_places.push(place.alias.clone()),
                Some(before) => {
                    for request in &place.requests {
                        if !has(&before.requests, request) {
                            new_requests.push((place.alias.clone(), request.clone()));
                        }
                    }
                }
            }
        }
        Difference {
            new_places,
            new_requests,
            new_printers: self
                .printers
                .iter()
                .filter(|p| !has(&old.printers, p))
                .cloned()
                .collect(),
            new_templates: self
                .templates
                .iter()
                .filter(|t| !has(&old.templates, t))
                .cloned()
                .collect(),
            new_fields: self
                .outbound
                .iter()
                .filter(|f| !old.outbound.contains(f))
                .cloned()
                .collect(),
            copies: (self.copies_total != old.copies_total)
                .then_some((old.copies_total, self.copies_total)),
            against_nothing: old == &empty,
        }
    }
}

/// What a flow under review adds to the stored revision (everything, for a new flow).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Difference {
    /// Places it did not send to before.
    pub new_places: Vec<DisplayText>,
    /// New requests at a place it already sent to.
    pub new_requests: Vec<(DisplayText, DisplayText)>,
    /// Printers it did not use before.
    pub new_printers: Vec<DisplayText>,
    /// Label designs it did not use before.
    pub new_templates: Vec<DisplayText>,
    /// Fields that did not leave this computer before, as `(place, field)`.
    pub new_fields: Vec<(DisplayText, DisplayText)>,
    /// `(before, now)` when the copies asked for in all changed.
    pub copies: Option<(u32, u32)>,
    /// There is no stored revision: the whole summary is new.
    pub against_nothing: bool,
}

impl Difference {
    /// Whether nothing is new.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.new_places.is_empty()
            && self.new_requests.is_empty()
            && self.new_printers.is_empty()
            && self.new_templates.is_empty()
            && self.new_fields.is_empty()
            && self.copies.is_none()
    }
}

/// A flow under review: the summary, what it adds and what is held for approval.
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewView {
    /// What approves it. Held by the host.
    pub handle: ReviewHandle,
    /// The flow's name.
    pub name: DisplayText,
    /// The revision under review.
    pub revision: u32,
    /// The summary the service computed.
    pub summary: ReviewSummary,
    /// What it adds to the stored revision.
    pub difference: Difference,
    /// The revision that keeps running meanwhile, when one is stored.
    pub running: Option<u32>,
    /// That revision is on (approving this one turns the flow off until it is turned on again).
    pub running_on: bool,
}

/// How a review ended.
#[derive(Clone, Debug, PartialEq)]
pub enum ReviewOutcome {
    /// Held by the service, ready to approve.
    Review(Box<ReviewView>),
    /// The service refused the flow or the bindings; the checks say why.
    Refused(Validation),
}

/// How an approval ended.
#[derive(Clone, Debug, PartialEq)]
pub enum ApproveOutcome {
    /// Approved and stored, switched off.
    Approved {
        /// The revision stored.
        revision: u32,
    },
    /// The person said no (or the dialog did not open).
    Declined,
    /// The summary changed after it was shown: this is the new one, and nothing was approved.
    Changed(Box<ReviewView>),
    /// This review is too old or was already used: open it again.
    Expired,
    /// The held flow is gone (approved or removed meanwhile).
    Gone,
}

/// How discarding a held draft ("Keep the old one") ended.
#[derive(Clone, Debug, PartialEq)]
pub enum DiscardOutcome {
    /// The reviewed draft is gone (removed now, or already gone); the stored revision stays.
    Discarded,
    /// The held draft changed after it was shown: this is the new one, and nothing was removed.
    Changed(Box<ReviewView>),
    /// Nothing is held any more, but the stored flow is not the one the review showed (an approval
    /// or another change won the race): nothing was removed by this call.
    Gone,
    /// This review is too old or was already used: open it again.
    Expired,
}

/// How an export ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportOutcome {
    /// Written to the file the person chose in the save dialog.
    Saved,
    /// The person closed the save dialog.
    Cancelled,
}

/// What an export leaves out, in fixed words.
pub const EXPORT_LEFT_OUT: &str = "An export holds the flow's steps and the names of the connections, printers and label designs it needs. It leaves out secrets, connection addresses, printer ids, folder paths, the run history and whether the flow is on.";

/// The calls of the import, approval and export of a flow.
#[async_trait(?Send)]
pub trait ImportApi {
    /// Show the native open dialog for a flow file. `Ok(None)`: the person cancelled. The hint only
    /// sets where the dialog starts; the page never names a path.
    async fn pick_flow_file(&self, hint: Option<FileHint>) -> Result<Option<PickedFile>, ApiError>;

    /// Read the file the person chose (at most [`FLOW_FILE_MAX`] bytes) and have the service check
    /// it (`flow.validate`). A problem is a value, not an error.
    async fn open_file(&self, file: FileHandle) -> Result<Opened, ApiError>;

    /// Read a flow the service already holds for approval (`flow.get`).
    async fn open_held(&self, flow: &FlowId) -> Result<Opened, ApiError>;

    /// Hold the flow with `bindings` and read the summary the service computed: `flow.import` for a
    /// file (not confirmed, held), `flow.get` with the bindings for a held flow (a read).
    async fn review(&self, source: ImportId, bindings: Bindings)
    -> Result<ReviewOutcome, ApiError>;

    /// `flow.approve_import` for the review: native dialog, then the call with the hash the dialog
    /// showed. The page supplies nothing else.
    async fn approve(&self, review: ReviewHandle) -> Result<ApproveOutcome, ApiError>;

    /// `flow.discard_held` for the review: remove exactly the held draft it showed (its revision,
    /// hash and bindings), keeping the stored revision. Not confirmed: it only removes content that
    /// was never approved. The page supplies nothing else.
    async fn discard(&self, review: ReviewHandle) -> Result<DiscardOutcome, ApiError>;

    /// `flow.export` written through the native save dialog.
    async fn export_flow(&self, flow: &FlowId) -> Result<ExportOutcome, ApiError>;
}

/// The names of `required` that `choices` does not offer: printers and label designs, which can
/// only be bound to the same text.
#[must_use]
pub fn missing_names(requires: &Requirements, choices: &Choices) -> (Vec<String>, Vec<String>) {
    let missing = |names: &[String], has: &dyn Fn(&str) -> bool| -> Vec<String> {
        let mut seen = BTreeSet::new();
        names
            .iter()
            .filter(|n| !has(n) && seen.insert((*n).clone()))
            .cloned()
            .collect()
    };
    (
        missing(&requires.printers, &|n| choices.has_printer(n)),
        missing(&requires.templates, &|n| choices.has_template(n)),
    )
}

// ---- the in-memory implementation ----------------------------------------------------------------------

/// One call the fake was asked.
#[derive(Clone, Debug, PartialEq)]
pub enum ImportCall {
    /// `pick_flow_file`.
    Pick,
    /// `open_file`.
    OpenFile,
    /// `open_held`.
    OpenHeld(FlowId),
    /// `review`, with the bindings.
    Review(Bindings),
    /// `approve`.
    Approve(ReviewHandle),
    /// `discard`.
    Discard(ReviewHandle),
    /// `export_flow`.
    Export(FlowId),
}

/// What the fake answers.
#[derive(Clone, Debug)]
pub struct ImportScript {
    /// What the file dialog returns.
    pub picked: Option<PickedFile>,
    /// What opening a file or a held flow answers.
    pub opened: Opened,
    /// What a review answers.
    pub review: ReviewOutcome,
    /// What an approval answers.
    pub approve: ApproveOutcome,
    /// What discarding a held draft answers.
    pub discard: DiscardOutcome,
    /// What an export answers.
    pub export: ExportOutcome,
    /// When set, every call fails with this error.
    pub failing: Option<ApiError>,
}

impl ImportScript {
    /// A flow that needs one connection, `shop`, and prints on `label-printer`.
    #[must_use]
    pub fn sample_candidate() -> Candidate {
        Candidate {
            id: ImportId::issue(1),
            name: display_text("Harbor paid-order label", TEXT_CHARS),
            flow: FlowId::new("harbor-label".to_owned()),
            revision: 1,
            size_bytes: Some(6 * 1024),
            origin: Origin::File(display_text("harbor-flow.json", TEXT_CHARS)),
            requires: Requirements {
                connections: vec![RequiredConnection {
                    alias: "shop".to_owned(),
                    kind: Some("shop".to_owned()),
                }],
                printers: vec!["label-printer".to_owned()],
                templates: vec!["shipping-label".to_owned()],
            },
        }
    }

    /// A review of that flow.
    #[must_use]
    pub fn sample_review(handle: u64) -> ReviewView {
        let summary = ReviewSummary {
            trigger: Some(TriggerLine {
                kind: display_text("webhook", TEXT_CHARS),
                connection: Some(display_text("shop", TEXT_CHARS)),
                topic: Some(display_text("orders/paid", TEXT_CHARS)),
                every_secs: None,
            }),
            printers: vec![display_text("label-printer", TEXT_CHARS)],
            templates: vec![display_text("shipping-label", TEXT_CHARS)],
            destinations: vec![Destination {
                alias: display_text("shop", TEXT_CHARS),
                requests: vec![display_text("GET /orders", TEXT_CHARS)],
            }],
            outbound: vec![(
                display_text("shop", TEXT_CHARS),
                display_text("trigger.payload.id", TEXT_CHARS),
            )],
            step_kinds: vec![(display_text("print_label", TEXT_CHARS), 1)],
            prints: true,
            max_prints_per_run: Some(5),
            print_steps: vec![PrintLine {
                step: display_text("label", TEXT_CHARS),
                kind: display_text("print_label", TEXT_CHARS),
                copies: 2,
            }],
            copies_total: 2,
            notifications: Vec::new(),
            renamed: Vec::new(),
            more: false,
        };
        ReviewView {
            handle: ReviewHandle::issue(handle),
            name: display_text("Harbor paid-order label", TEXT_CHARS),
            revision: 1,
            difference: summary.difference_from(None),
            summary,
            running: None,
            running_on: false,
        }
    }
}

impl Default for ImportScript {
    fn default() -> Self {
        Self {
            picked: Some(PickedFile {
                handle: FileHandle::issue(1),
                name: display_text("harbor-flow.json", TEXT_CHARS),
                size_bytes: Some(6 * 1024),
            }),
            opened: Opened::Ready(Box::new(Self::sample_candidate())),
            review: ReviewOutcome::Review(Box::new(Self::sample_review(1))),
            approve: ApproveOutcome::Approved { revision: 1 },
            discard: DiscardOutcome::Discarded,
            export: ExportOutcome::Saved,
            failing: None,
        }
    }
}

/// The import area of [`crate::screens::fakes::FakeAutomationApi`].
#[derive(Default)]
pub struct ImportFake {
    script: Mutex<ImportScript>,
    calls: Mutex<Vec<ImportCall>>,
    hints: Mutex<Vec<Option<FileHint>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl ImportFake {
    /// Change the script.
    pub fn script(&self, change: impl FnOnce(&mut ImportScript)) {
        change(&mut lock(&self.script));
    }

    /// The calls so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<ImportCall> {
        lock(&self.calls).clone()
    }

    /// The hint of each `pick_flow_file`, oldest first.
    #[must_use]
    pub fn hints(&self) -> Vec<Option<FileHint>> {
        lock(&self.hints).clone()
    }

    /// Seed every text field with the corpus string `text`.
    pub fn seed_hostile(&self, text: &str) {
        self.script(|s| {
            let t = |x: &str| display_text(x, TEXT_CHARS);
            let mut candidate = ImportScript::sample_candidate();
            candidate.name = t(text);
            candidate.origin = Origin::File(t(text));
            // What the flow file says it needs: the aliases and names are the file's own text.
            candidate.requires.connections[0].alias = text.to_owned();
            candidate.requires.printers = vec![text.to_owned()];
            candidate.requires.templates = vec![text.to_owned()];
            s.opened = Opened::Ready(Box::new(candidate));
            if let Some(picked) = &mut s.picked {
                picked.name = t(text);
            }
            let mut review = ImportScript::sample_review(1);
            review.name = t(text);
            review.summary = ReviewSummary {
                trigger: Some(TriggerLine {
                    kind: t(text),
                    connection: Some(t(text)),
                    topic: Some(t(text)),
                    every_secs: Some(60),
                }),
                printers: vec![t(text)],
                templates: vec![t(text)],
                destinations: vec![Destination {
                    alias: t(text),
                    requests: vec![t(text)],
                }],
                outbound: vec![(t(text), t(text))],
                step_kinds: vec![(t(text), 2)],
                prints: true,
                max_prints_per_run: Some(5),
                print_steps: vec![PrintLine {
                    step: t(text),
                    kind: t(text),
                    copies: 3,
                }],
                copies_total: 3,
                notifications: vec![NotifyLine {
                    step: t(text),
                    connection: t(text),
                    message: t(text),
                }],
                renamed: vec![(t(text), t(text))],
                more: false,
            };
            review.difference = review.summary.difference_from(None);
            s.review = ReviewOutcome::Review(Box::new(review));
        });
    }

    fn pick<T>(
        &self,
        call: ImportCall,
        answer: impl FnOnce(&ImportScript) -> T,
    ) -> Result<T, ApiError> {
        lock(&self.calls).push(call);
        let script = lock(&self.script);
        match &script.failing {
            Some(error) => Err(error.clone()),
            None => Ok(answer(&script)),
        }
    }
}

#[async_trait(?Send)]
impl ImportApi for super::super::fakes::FakeAutomationApi {
    async fn pick_flow_file(&self, hint: Option<FileHint>) -> Result<Option<PickedFile>, ApiError> {
        lock(&self.import.hints).push(hint);
        self.import.pick(ImportCall::Pick, |s| s.picked.clone())
    }

    async fn open_file(&self, _file: FileHandle) -> Result<Opened, ApiError> {
        self.import.pick(ImportCall::OpenFile, |s| s.opened.clone())
    }

    async fn open_held(&self, flow: &FlowId) -> Result<Opened, ApiError> {
        self.import
            .pick(ImportCall::OpenHeld(flow.clone()), |s| s.opened.clone())
    }

    async fn review(
        &self,
        _source: ImportId,
        bindings: Bindings,
    ) -> Result<ReviewOutcome, ApiError> {
        self.import
            .pick(ImportCall::Review(bindings), |s| s.review.clone())
    }

    async fn approve(&self, review: ReviewHandle) -> Result<ApproveOutcome, ApiError> {
        self.import
            .pick(ImportCall::Approve(review), |s| s.approve.clone())
    }

    async fn discard(&self, review: ReviewHandle) -> Result<DiscardOutcome, ApiError> {
        self.import
            .pick(ImportCall::Discard(review), |s| s.discard.clone())
    }

    async fn export_flow(&self, flow: &FlowId) -> Result<ExportOutcome, ApiError> {
        self.import
            .pick(ImportCall::Export(flow.clone()), |s| s.export.clone())
    }
}

/// The error for a review or flow the host does not know.
#[must_use]
pub fn gone() -> ApiError {
    ApiError::new(ApiErrorKind::NotFound)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc() -> Value {
        json!({
            "format": "reyin-flow", "format_version": 1, "id": "harbor-label",
            "name": "Harbor <b>label</b>", "revision": 2,
            "requires": {
                "connections": [{"alias": "shop", "kind": "shopify"}, {"alias": "Bad Alias!"}],
                "printers": [{"alias": "label-printer"}],
                "templates": [{"alias": "shipping-label"}]
            }
        })
    }

    #[test]
    fn a_file_is_read_for_its_name_and_requirements_only() {
        let facts = FileFacts::from_json(&doc()).unwrap();
        assert_eq!(facts.id, "harbor-label");
        assert_eq!(facts.revision, 2);
        assert_eq!(
            facts.requires.connections.len(),
            1,
            "a bad alias is dropped"
        );
        assert_eq!(facts.requires.connections[0].alias, "shop");
        assert_eq!(facts.requires.printers, ["label-printer"]);
        assert!(!facts.name.as_str().contains('\u{0}'));
    }

    #[test]
    fn unknown_flow_version_state() {
        let mut newer = doc();
        newer["format_version"] = json!(2);
        assert_eq!(
            FileFacts::from_json(&newer),
            Err(FileProblem::UnknownVersion)
        );
        let mut missing = doc();
        missing.as_object_mut().unwrap().remove("format_version");
        assert_eq!(FileFacts::from_json(&missing), Err(FileProblem::NotAFlow));
        let mut other = doc();
        other["format"] = json!("other");
        assert_eq!(FileFacts::from_json(&other), Err(FileProblem::NotAFlow));
        assert_eq!(
            FileFacts::from_json(&json!([1, 2])),
            Err(FileProblem::NotAFlow)
        );
        let mut bad_id = doc();
        bad_id["id"] = json!("../etc");
        assert_eq!(FileFacts::from_json(&bad_id), Err(FileProblem::NotAFlow));
    }

    #[test]
    fn flow_file_over_32_kib_is_not_read() {
        let problem = FileProblem::TooLarge(2_000_000);
        assert!(problem.detail().contains("2 MB") || problem.detail().contains("1954 KB"));
        assert!(problem.detail().contains("Nothing was read"));
        assert_eq!(FLOW_FILE_MAX, 32 * 1024);
    }

    #[test]
    fn requirements_are_bounded() {
        let mut big = doc();
        let many: Vec<Value> = (0..500)
            .map(|i| json!({"alias": format!("p{i}")}))
            .collect();
        big["requires"]["printers"] = Value::Array(many);
        let facts = FileFacts::from_json(&big).unwrap();
        assert_eq!(facts.requires.printers.len(), MAX_REQUIRED);
    }

    fn summary(destinations: &[(&str, &[&str])], printers: &[&str], copies: u32) -> ReviewSummary {
        let t = |x: &str| display_text(x, TEXT_CHARS);
        ReviewSummary {
            destinations: destinations
                .iter()
                .map(|(a, r)| Destination {
                    alias: t(a),
                    requests: r.iter().map(|x| t(x)).collect(),
                })
                .collect(),
            printers: printers.iter().map(|p| t(p)).collect(),
            copies_total: copies,
            ..ReviewSummary::default()
        }
    }

    #[test]
    fn summary_diff_names_new_destinations() {
        let old = summary(&[("shop", &["GET /orders"])], &["p1"], 1);
        let new = summary(
            &[
                ("shop", &["GET /orders", "POST /orders"]),
                ("rates", &["GET /r"]),
            ],
            &["p1", "p2"],
            3,
        );
        let diff = new.difference_from(Some(&old));
        assert_eq!(diff.new_places, [display_text("rates", 50)]);
        assert_eq!(diff.new_requests.len(), 1);
        assert_eq!(diff.new_printers, [display_text("p2", 50)]);
        assert_eq!(diff.copies, Some((1, 3)));
        assert!(!diff.against_nothing && !diff.is_empty());
        // Against nothing, everything is new.
        let fresh = new.difference_from(None);
        assert!(fresh.against_nothing);
        assert_eq!(fresh.new_places.len(), 2);
        // The same summary adds nothing.
        assert!(old.difference_from(Some(&old)).is_empty());
    }

    #[test]
    fn review_lists_destinations_printers_templates_copies_notifications() {
        let reply = json!({
            "trigger": {"kind": "webhook", "connection": "shop", "topic": "orders/paid"},
            "printers": ["label-printer"], "templates": ["shipping-label"],
            "destinations": [{"alias": "shop", "kind": "shopify", "requests": ["GET /orders"]}],
            "outbound_fields": [{"destination": "shop", "path": "trigger.payload.id"}],
            "step_kinds": {"print_label": 1, "notify": 1},
            "prints": true, "max_prints_per_run": 5,
            "print_steps": [{"step": "label", "kind": "print_label", "copies": 2}],
            "copies_total": 2,
            "notifications": [{"step": "n", "connection": "local", "message": "Done"}],
            "renamed_connections": [{"alias": "shop", "host": "harbor-shop"}],
            "unknown_member": "<script>"
        });
        let s = ReviewSummary::from_json(&reply);
        assert_eq!(s.destination_count(), 1);
        assert_eq!(s.printers.len(), 1);
        assert_eq!(s.templates.len(), 1);
        assert_eq!(s.copies_total, 2);
        assert_eq!(s.print_steps[0].copies, 2);
        assert_eq!(s.notifications[0].message.as_str(), "Done");
        assert_eq!(s.renamed.len(), 1);
        assert!(s.prints && s.max_prints_per_run == Some(5));
        assert_eq!(s.step_kinds.len(), 2);
    }

    #[test]
    fn a_cut_list_is_marked_so_a_count_can_say_or_more() {
        let many: Vec<Value> = (0..51).map(|i| json!(format!("p{i}"))).collect();
        let cut = ReviewSummary::from_json(&json!({"printers": many}));
        assert!(cut.more && cut.printers.len() == MAX_LINES);
        let exact: Vec<Value> = (0..50).map(|i| json!(format!("p{i}"))).collect();
        assert!(!ReviewSummary::from_json(&json!({"printers": exact})).more);
        assert!(!ReviewSummary::from_json(&json!({})).more);
    }

    #[test]
    fn a_hostile_summary_is_cleaned_and_bounded() {
        let evil = "<img src=x onerror=alert(1)>\u{202E}\n".repeat(40);
        let many: Vec<Value> = (0..500).map(|_| json!(evil)).collect();
        let s =
            ReviewSummary::from_json(&json!({"printers": many, "destinations": [{"alias": evil}]}));
        assert_eq!(s.printers.len(), MAX_LINES);
        assert!(s.printers[0].as_str().chars().count() <= TEXT_CHARS);
        assert!(!s.printers[0].as_str().contains('\u{202E}'));
    }

    #[test]
    fn printers_and_designs_the_computer_lacks_are_named() {
        let requires = Requirements {
            connections: Vec::new(),
            printers: vec!["label-printer".into(), "other".into(), "other".into()],
            templates: vec!["shipping-label".into()],
        };
        let mut choices = Choices::default();
        choices.printers.push(
            super::super::builder_api::PrinterChoice::new("label-printer", "Warehouse").unwrap(),
        );
        let (printers, templates) = missing_names(&requires, &choices);
        assert_eq!(printers, ["other"], "named once");
        assert_eq!(templates, ["shipping-label"]);
    }
}
