//! The state of the flow builder screen, without any UI toolkit: the draft being edited,
//! what the service said about it, how the last save ended, and which of the screen's states it is
//! in. The screen holds one [`BuilderModel`] and changes it with the answers of
//! [`super::builder_api::BuilderApi`].
//!
//! The states the screen can reach (each has a golden): a new flow, a valid flow, errors (Turn on
//! says why it is off), warnings, a refused secret, a name the computer does not know (with a
//! picker for the replacement), a newer version saved by someone else (with the difference),
//! read-only (the service is offline, or the document is not editable here), and saved for
//! approval. Left out because no call carries them or a later package builds them: the Dry run
//! button, the numbers of the computer's own print limits, and the "Review and approve"
//! button.
//!
//! **Saving never activates anything.** The service holds every changed flow for approval; the
//! notice after a save says so in a fixed sentence.

use super::builder::{Basis, Edit, EditOutcome, FlowDraft, ReadOnlyReason, Refusal};
use super::builder_api::{Choices, FlowDocView, PutOutcome};
use super::builder_checks::{DiffRow, draft_diff};
use super::hub::FlowId;
use super::issues::{IssueSeverity, IssueView, Validation, local_issues};
use super::model::HubNotice;
use crate::screens::api::{ApiError, ApiErrorKind};
use crate::screens::text::DisplayText;

/// How the screen was opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A new, empty flow.
    New,
    /// An existing flow.
    Edit,
    /// A copy of an existing flow, to be saved as a new one.
    Duplicate,
}

/// The line after a save or a turn-on: fixed sentences and numbers only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuilderNotice {
    /// Saved, and waiting for approval.
    SavedHeld {
        /// The revision held.
        revision: u32,
        /// The stored revision that stays as it is meanwhile.
        running: Option<u32>,
        /// Whether that revision is on (`None`: the service did not say).
        running_enabled: Option<bool>,
    },
    /// Saved as a continuation of the approved flow.
    SavedStored {
        /// The revision stored.
        revision: u32,
        /// The flow could not be turned on again.
        reenable_failed: bool,
    },
    /// The service did not take the flow.
    NotSaved {
        /// How many errors it found.
        errors: usize,
    },
    /// A call failed.
    Failed(ApiErrorKind),
    /// The result of turning the flow on.
    Hub(HubNotice),
}

impl BuilderNotice {
    /// The sentence shown.
    #[must_use]
    pub fn sentence(&self) -> String {
        match self {
            Self::SavedHeld {
                revision,
                running,
                running_enabled,
            } => {
                let mut s = format!(
                    "Saved as revision {revision}. It is waiting for your approval, and nothing changes until you approve it."
                );
                match (running, running_enabled) {
                    (Some(running), Some(true)) => {
                        s.push_str(&format!(
                            " Revision {running} keeps running in the meantime."
                        ));
                    }
                    (Some(running), Some(false)) => s.push_str(&format!(
                        " The flow is off; revision {running} stays as it is."
                    )),
                    (Some(running), None) => {
                        s.push_str(&format!(" Revision {running} stays as it is."));
                    }
                    (None, _) => {}
                }
                s
            }
            Self::SavedStored {
                revision,
                reenable_failed,
            } => {
                let mut s = format!("Saved as revision {revision}.");
                if *reenable_failed {
                    s.push_str(" The flow could not be turned on again and stays off until you turn it on.");
                }
                s
            }
            Self::NotSaved { errors } => format!(
                "Not saved. Reyin found {errors} {} it cannot accept.",
                if *errors == 1 { "problem" } else { "problems" }
            ),
            Self::Failed(kind) => kind.sentence().to_owned(),
            Self::Hub(notice) => notice.sentence().to_owned(),
        }
    }
}

/// Why Save is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveBlock {
    /// The flow is read-only.
    ReadOnly,
    /// A save is running.
    Saving,
    /// A newer version was saved first.
    Conflict,
    /// An existing flow with nothing changed: a save would only make a new revision of the same.
    Unchanged,
    /// The flow has problems the service would not accept.
    Problems(usize),
}

impl SaveBlock {
    /// The sentence shown beside the button.
    #[must_use]
    pub fn sentence(self) -> String {
        match self {
            Self::ReadOnly => "This flow is read-only.".to_owned(),
            Self::Saving => "Saving\u{2026}".to_owned(),
            Self::Conflict => "Save is unavailable until you load the newer revision. Only the current and the previous revision are kept.".to_owned(),
            Self::Unchanged => "There is nothing new to save.".to_owned(),
            Self::Problems(n) => format!(
                "Reyin saves only flows it can read. Fix {n} {} first.",
                if n == 1 { "problem" } else { "problems" }
            ),
        }
    }
}

/// What the Turn on button is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnOn {
    /// Not offered: the flow is new, on already, not approved, or has a held revision.
    Hidden,
    /// Offered, off, with the reason.
    Off(String),
    /// Offered and ready.
    Ready,
}

/// A newer version of the flow, saved while this one was being edited.
#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    /// The newer version.
    pub newer: Box<FlowDocView>,
    /// What differs, yours against theirs.
    pub diff: Vec<DiffRow>,
    /// The person chose "Keep editing": the banner is folded, Save stays off.
    pub folded: bool,
}

/// The builder's state.
#[derive(Clone, Debug, PartialEq)]
pub struct BuilderModel {
    /// How it was opened.
    pub mode: Mode,
    /// The flow's id at the daemon, once it has one.
    pub flow: Option<FlowId>,
    /// The name, readable even when the document is not editable.
    pub title: DisplayText,
    draft: FlowDraft,
    /// Why the screen is read-only, if it is.
    pub read_only: Option<ReadOnlyReason>,
    /// The pickers' lists.
    pub choices: Choices,
    /// What the service last said about the draft.
    pub validation: Option<Validation>,
    /// The check call failed with this kind (the issues shown may be old).
    pub check_failed: Option<ApiErrorKind>,
    /// The flow is on.
    pub enabled: bool,
    /// The stored revision is approved.
    pub approved: bool,
    /// The line after the last action.
    pub notice: Option<BuilderNotice>,
    /// What the last edit refused, if it did.
    pub refusal: Option<Refusal>,
    /// A newer version, if one was saved first.
    pub conflict: Option<Conflict>,
    saving: bool,
    validating: bool,
    /// Counts edits; a validation is current when it was asked for the latest count.
    edits: u64,
    validated_at: Option<u64>,
    /// The draft as last read or saved.
    saved: FlowDraft,
}

impl BuilderModel {
    /// A new, empty flow.
    #[must_use]
    pub fn new_flow(choices: Choices) -> Self {
        let draft = FlowDraft::new_flow();
        Self {
            mode: Mode::New,
            flow: None,
            title: DisplayText::default(),
            saved: draft.clone(),
            draft,
            read_only: None,
            choices,
            validation: None,
            check_failed: None,
            enabled: false,
            approved: false,
            notice: None,
            refusal: None,
            conflict: None,
            saving: false,
            validating: false,
            edits: 1,
            validated_at: None,
        }
    }

    /// An existing flow, as `flow.get` gave it. A document that cannot be edited opens read-only.
    #[must_use]
    pub fn from_view(view: FlowDocView, choices: Choices) -> Self {
        let mut model = Self::new_flow(choices);
        model.mode = Mode::Edit;
        model.flow = Some(view.id.clone());
        model.title = view.title.clone();
        model.enabled = view.enabled;
        model.approved = view.approved;
        match view.draft {
            Ok(draft) => {
                model.saved = draft.clone();
                model.draft = draft;
            }
            Err(reason) => model.read_only = Some(reason),
        }
        model
    }

    /// A copy of a flow, to be saved as a new one with the short name `slug`.
    #[must_use]
    pub fn duplicate_of(view: FlowDocView, slug: &str, choices: Choices) -> Self {
        let mut model = Self::from_view(view, choices);
        model.mode = Mode::Duplicate;
        model.flow = None;
        model.enabled = false;
        model.approved = false;
        if model.read_only.is_none() {
            model.draft = model.draft.duplicate_as(slug);
            // Nothing is saved yet: the copy is unsaved work.
            model.saved = FlowDraft::new_flow();
        }
        model
    }

    /// The same screen, read-only because the service is not reachable.
    pub fn go_offline(&mut self) {
        self.read_only = Some(ReadOnlyReason::ServiceOffline);
    }

    /// The draft.
    #[must_use]
    pub const fn draft(&self) -> &FlowDraft {
        &self.draft
    }

    /// Whether there are changes that were not saved.
    #[must_use]
    pub fn dirty(&self) -> bool {
        self.draft != self.saved
    }

    /// Change the draft. A read-only screen refuses; a refused edit shows its sentence.
    pub fn edit(&mut self, edit: Edit) -> EditOutcome {
        self.notice = None;
        self.refusal = None;
        if self.read_only.is_some() {
            self.refusal = Some(Refusal::ReadOnly);
            return EditOutcome::Refused(Refusal::ReadOnly);
        }
        let outcome = self.draft.apply(edit, &self.choices);
        match &outcome {
            EditOutcome::Applied => self.edits += 1,
            EditOutcome::Refused(refusal) => {
                // A refusal may have cleared a value from the draft.
                self.edits += 1;
                self.refusal = Some(refusal.clone());
            }
            EditOutcome::Ignored => {}
        }
        outcome
    }

    /// The issues: the builder's own, then the service's.
    #[must_use]
    pub fn issues(&self) -> Vec<IssueView> {
        // A read-only document is not checked here: nothing in it can be changed.
        let mut issues = if self.read_only.is_some() {
            Vec::new()
        } else {
            local_issues(&self.draft, &self.choices)
        };
        if let Some(validation) = &self.validation {
            // The service's issues about a field the builder already reported are not repeated.
            for issue in &validation.issues {
                if !issues
                    .iter()
                    .any(|l| l.field == issue.field && l.code == issue.code)
                {
                    issues.push(issue.clone());
                }
            }
        }
        issues
    }

    /// How many errors the issues hold.
    #[must_use]
    pub fn errors(&self) -> usize {
        self.issues()
            .iter()
            .filter(|i| i.severity == IssueSeverity::Error)
            .count()
    }

    /// How many warnings the issues hold.
    #[must_use]
    pub fn warnings(&self) -> usize {
        self.issues()
            .iter()
            .filter(|i| i.severity == IssueSeverity::Warning)
            .count()
    }

    /// Whether the service's last answer is for the draft as it is now.
    #[must_use]
    pub fn validation_current(&self) -> bool {
        self.validated_at == Some(self.edits)
    }

    /// Start a check if the last answer is old and none is running: the draft to ask about and the
    /// count to give back. Many edits in a row cost one check at a time.
    pub fn begin_validation(&mut self) -> Option<(u64, FlowDraft)> {
        if self.read_only.is_some() || self.validating || self.validation_current() {
            return None;
        }
        self.validating = true;
        Some((self.edits, self.draft.clone()))
    }

    /// Take the service's answer to a check begun with `begin_validation`.
    pub fn finish_validation(&mut self, at: u64, result: Result<Validation, ApiError>) {
        self.validating = false;
        match result {
            Ok(validation) => {
                self.validation = Some(validation);
                self.check_failed = None;
                self.validated_at = Some(at);
            }
            Err(error) => {
                self.check_failed = Some(error.kind);
                // Do not ask again for this draft until it changes.
                self.validated_at = Some(at);
            }
        }
    }

    /// Whether a check is running.
    #[must_use]
    pub const fn validating(&self) -> bool {
        self.validating
    }

    /// Why Save is off, if it is.
    #[must_use]
    pub fn save_block(&self) -> Option<SaveBlock> {
        if self.read_only.is_some() {
            return Some(SaveBlock::ReadOnly);
        }
        if self.saving {
            return Some(SaveBlock::Saving);
        }
        if self.conflict.is_some() {
            return Some(SaveBlock::Conflict);
        }
        if self.mode == Mode::Edit && !self.dirty() {
            return Some(SaveBlock::Unchanged);
        }
        let blocking = self.issues().iter().filter(|i| i.blocks_save).count();
        (blocking > 0).then_some(SaveBlock::Problems(blocking))
    }

    /// What the Turn on button is. It is offered only for an approved revision with no held one,
    /// and only for work that is saved.
    #[must_use]
    pub fn turn_on(&self) -> TurnOn {
        let held = self.draft.basis.held.is_some();
        if self.mode != Mode::Edit
            || self.read_only.is_some()
            || !self.approved
            || held
            || self.enabled
            || self.draft.basis.stored.is_none()
        {
            return TurnOn::Hidden;
        }
        let errors = self.errors();
        if errors > 0 {
            return TurnOn::Off(format!(
                "Cannot turn on while there {} {errors} {}.",
                if errors == 1 { "is" } else { "are" },
                if errors == 1 { "error" } else { "errors" }
            ));
        }
        if self.dirty() {
            return TurnOn::Off("Save your changes first.".to_owned());
        }
        if self.validation.as_ref().and_then(|v| v.runnable) == Some(false) {
            return TurnOn::Off("This computer cannot run this flow yet.".to_owned());
        }
        TurnOn::Ready
    }

    /// Start a save: the draft and the revision to expect. `None` when Save is off.
    pub fn begin_save(&mut self) -> Option<(FlowDraft, Option<u32>)> {
        if self.save_block().is_some() {
            return None;
        }
        self.saving = true;
        self.notice = None;
        Some((self.draft.clone(), self.draft.expected_revision()))
    }

    /// Take the answer of a save begun with [`BuilderModel::begin_save`] for the draft `sent`.
    pub fn finish_save(&mut self, sent: &FlowDraft, result: Result<PutOutcome, ApiError>) {
        self.saving = false;
        match result {
            Ok(PutOutcome::Stored {
                revision,
                reenable_failed,
            }) => {
                self.adopt(
                    sent,
                    Basis {
                        stored: Some(revision),
                        held: None,
                    },
                    revision,
                );
                self.enabled = self.enabled && !reenable_failed;
                self.notice = Some(BuilderNotice::SavedStored {
                    revision,
                    reenable_failed,
                });
            }
            Ok(PutOutcome::Held {
                revision,
                running_revision,
                running_enabled,
            }) => {
                let basis = Basis {
                    stored: sent.basis.stored,
                    held: Some(revision),
                };
                self.adopt(sent, basis, revision);
                self.notice = Some(BuilderNotice::SavedHeld {
                    revision,
                    running: running_revision,
                    running_enabled,
                });
            }
            Ok(PutOutcome::Conflict { newer }) => {
                let diff = newer
                    .draft
                    .as_ref()
                    .map(|theirs| draft_diff(&self.draft, theirs))
                    .unwrap_or_default();
                self.conflict = Some(Conflict {
                    newer,
                    diff,
                    folded: false,
                });
            }
            Ok(PutOutcome::Invalid(validation)) => {
                let errors = validation.errors();
                self.validation = Some(validation);
                self.validated_at = Some(self.edits);
                self.notice = Some(BuilderNotice::NotSaved { errors });
            }
            Err(error) => self.notice = Some(BuilderNotice::Failed(error.kind)),
        }
    }

    /// What the draft is after a successful save of `sent`: saved, with the new revisions. Edits
    /// made while the save ran stay as edits.
    fn adopt(&mut self, sent: &FlowDraft, basis: Basis, revision: u32) {
        let mut saved = sent.clone();
        saved.basis = basis;
        saved.revision = revision;
        if self.draft == *sent {
            self.draft = saved.clone();
        } else {
            self.draft.basis = basis;
            self.draft.revision = revision;
        }
        self.saved = saved;
        if self.flow.is_none() {
            self.flow = Some(FlowId::new(sent.id.clone()));
        }
        if self.mode != Mode::Edit {
            self.mode = Mode::Edit;
        }
        self.title = crate::screens::text::display_text(&sent.name, 120);
        self.validated_at = None;
    }

    /// Replace the draft with the newer version.
    pub fn load_newer(&mut self) {
        let Some(conflict) = self.conflict.take() else {
            return;
        };
        let view = *conflict.newer;
        self.enabled = view.enabled;
        self.approved = view.approved;
        self.title = view.title.clone();
        match view.draft {
            Ok(draft) => {
                self.saved = draft.clone();
                self.draft = draft;
                self.read_only = None;
            }
            Err(reason) => self.read_only = Some(reason),
        }
        self.validation = None;
        self.validated_at = None;
        self.edits += 1;
        self.notice = None;
    }

    /// Fold the newer-version banner and go on editing. Save stays off.
    pub fn keep_editing(&mut self) {
        if let Some(conflict) = &mut self.conflict {
            conflict.folded = true;
        }
    }

    /// Whether the screen is read-only.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.read_only.is_some()
    }

    /// The names of the unbound fields: those the service says do not exist on this computer.
    #[must_use]
    pub fn unbound_fields(&self) -> Vec<super::issues::FieldRef> {
        self.validation
            .iter()
            .flat_map(|v| &v.issues)
            .filter(|i| i.is_unbound())
            .map(|i| i.field.clone())
            .collect()
    }

    /// The state the screen is in, for naming (tests, goldens).
    #[must_use]
    pub fn state(&self) -> BuilderState {
        if let Some(reason) = self.read_only {
            return BuilderState::ReadOnly(reason);
        }
        if self.conflict.is_some() {
            return BuilderState::NewerVersion;
        }
        if matches!(self.refusal, Some(Refusal::SecretValue { .. })) {
            return BuilderState::SecretRefused;
        }
        if matches!(self.notice, Some(BuilderNotice::SavedHeld { .. })) && !self.dirty() {
            return BuilderState::SavedForApproval;
        }
        if !self.unbound_fields().is_empty() {
            return BuilderState::MissingReference;
        }
        if self.mode == Mode::New && !self.dirty() {
            return BuilderState::NewFlow;
        }
        match (self.errors(), self.warnings()) {
            (0, 0) => BuilderState::Valid,
            (0, _) => BuilderState::Warnings,
            _ => BuilderState::Errors,
        }
    }
}

/// The states of the screen, in the order of the mockup's switcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuilderState {
    /// A new flow, nothing chosen.
    NewFlow,
    /// All three blocks, nothing to fix.
    Valid,
    /// Errors: Turn on says why it is off.
    Errors,
    /// Warnings only.
    Warnings,
    /// A key or password was refused.
    SecretRefused,
    /// The flow names a connection, printer or design this computer does not have.
    MissingReference,
    /// A newer version was saved first.
    NewerVersion,
    /// Read-only.
    ReadOnly(ReadOnlyReason),
    /// Saved, waiting for approval.
    SavedForApproval,
}
