//! The state of the import wizard (mockup P-29), without any UI toolkit.
//!
//! Four steps: **Choose** a file (or open a flow the service already holds), **Connect** the names
//! it uses, **Review** what the service computed, and **Done** (stored, switched off). The wizard
//! never holds a hash, a revision or a flow id of a confirmed call: those live in the host behind
//! the [`ReviewHandle`](super::import::ReviewHandle) of the [`ReviewView`]. What it does hold is what a person chose: which of
//! this computer's connections stands for each name the flow uses.
//!
//! Printers and label designs are bound to the same text (the service cannot rename them), so a
//! flow that names a printer or design this computer does not have cannot be approved: the wizard
//! lists the missing names and says to fix the flow in the builder.

use super::builder_api::{Choices, ConnectionChoice};
use super::import::{Bindings, Candidate, FileProblem, ReviewOutcome, ReviewView, missing_names};
use super::issues::Validation;
use crate::screens::api::{ApiError, ApiErrorKind};
use crate::screens::text::{DisplayText, display_text};

/// The steps of the wizard, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportStep {
    /// Choose a file.
    Choose,
    /// Connect the names the flow uses to this computer's.
    Connect,
    /// Read what the flow can do and approve it.
    Review,
    /// Stored, switched off.
    Done,
}

impl ImportStep {
    /// The steps with their words, for the stepper.
    pub const ALL: [(Self, &'static str); 4] = [
        (Self::Choose, "Choose file"),
        (Self::Connect, "Connect names"),
        (Self::Review, "Review"),
        (Self::Done, "Saved, off"),
    ];
}

/// What the last action said, in a fixed sentence.
#[derive(Clone, Debug, PartialEq)]
pub enum ImportNotice {
    /// The person closed a dialog (or none opened).
    NotConfirmed,
    /// The review is too old or was used: it was opened again.
    ReviewExpired,
    /// The summary changed after it was shown: this is the new one.
    SummaryChanged,
    /// The held draft changed before "Keep the old one" removed it: this is the new one.
    DraftChanged,
    /// The flow is no longer held.
    Gone,
    /// A call failed.
    Failed(ApiError),
}

impl ImportNotice {
    /// The sentence shown.
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        match self {
            Self::NotConfirmed => DisplayText::fixed_sentence(
                "Not confirmed, so nothing was approved. If you did not press Cancel, wait a few seconds and try again.",
            ),
            Self::ReviewExpired => DisplayText::fixed_sentence(
                "This review was too old to use. Connect the names again to open it again.",
            ),
            Self::SummaryChanged => DisplayText::fixed_sentence(
                "The flow changed after you looked at it. Nothing was approved. Read it again below.",
            ),
            Self::DraftChanged => DisplayText::fixed_sentence(
                "The flow changed after you looked at it. Nothing was removed. Read it again below.",
            ),
            Self::Gone => DisplayText::fixed_sentence(
                "This flow is not waiting for approval any more. Read the flow list again.",
            ),
            Self::Failed(error) => error.message.clone(),
        }
    }
}

/// How one name the flow uses is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectState {
    /// Connected to one of this computer's.
    Connected,
    /// Not chosen yet.
    NotConnected,
    /// This computer has no connection of the kind the flow asks for.
    NoneOfThisKind,
}

impl ConnectState {
    /// The word of the state column.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::NotConnected => "Not connected",
            Self::NoneOfThisKind => "No connection of this kind",
        }
    }
}

/// One connection the flow uses, with the choices of this computer.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectRow {
    /// The name the flow uses.
    pub alias: String,
    /// What the list shows for it.
    pub name: DisplayText,
    /// The kind the flow declares.
    pub kind: Option<DisplayText>,
    /// This computer's connections it can be connected to: `(value, label)`.
    pub options: Vec<(String, DisplayText)>,
    /// The one chosen.
    pub selected: Option<String>,
    /// How it stands.
    pub state: ConnectState,
}

/// The wizard.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportModel {
    /// The step shown.
    pub step: ImportStep,
    /// Why the file chosen cannot be used (Choose step).
    pub problem: Option<FileProblem>,
    /// The flow being imported.
    pub candidate: Option<Candidate>,
    /// This computer's connections, printers and designs.
    pub choices: Choices,
    /// What was chosen for each connection: `(name the flow uses, this computer's connection)`.
    picks: Vec<(String, Option<String>)>,
    /// The review the service computed.
    pub review: Option<ReviewView>,
    /// The service refused the flow or the bindings; the checks say why.
    pub refused: Option<Validation>,
    /// A call is running.
    pub busy: bool,
    /// What the last action said.
    pub notice: Option<ImportNotice>,
    /// The revision stored after an approval.
    pub stored_revision: Option<u32>,
    /// The name of a flow file dropped on the window (cleaned), when the wizard was opened by a
    /// drop: the first step offers that file in the file dialog. Only a name; nothing was read.
    pub dropped: Option<DisplayText>,
}

impl Default for ImportModel {
    fn default() -> Self {
        Self::new()
    }
}

impl ImportModel {
    /// A wizard at the first step.
    #[must_use]
    pub fn new() -> Self {
        Self {
            step: ImportStep::Choose,
            problem: None,
            candidate: None,
            choices: Choices::default(),
            picks: Vec::new(),
            review: None,
            refused: None,
            busy: false,
            notice: None,
            stored_revision: None,
            dropped: None,
        }
    }

    /// The file or flow cannot be used.
    pub fn set_problem(&mut self, problem: FileProblem) {
        self.problem = Some(problem);
        self.candidate = None;
        self.step = ImportStep::Choose;
    }

    /// A flow is ready to connect: each name is connected to this computer's connection of the same
    /// name when there is one of the kind it asks for.
    pub fn set_candidate(&mut self, candidate: Candidate, choices: Choices) {
        self.problem = None;
        self.notice = None;
        self.refused = None;
        self.review = None;
        self.picks = candidate
            .requires
            .connections
            .iter()
            .map(|c| {
                let same = choices
                    .connections
                    .iter()
                    .find(|o| o.alias == c.alias && kind_fits(o, c.kind.as_deref()))
                    .map(|o| o.alias.clone());
                (c.alias.clone(), same)
            })
            .collect();
        self.candidate = Some(candidate);
        self.choices = choices;
        self.step = ImportStep::Connect;
    }

    /// Choose this computer's connection `host` (or none) for the name `alias`. A name the flow
    /// does not use, or a connection of the computer that is not offered for it, changes nothing.
    pub fn pick(&mut self, alias: &str, host: Option<&str>) {
        let offered = self
            .rows()
            .into_iter()
            .find(|r| r.alias == alias)
            .is_some_and(|r| host.is_none_or(|h| r.options.iter().any(|(v, _)| v == h)));
        if !offered {
            return;
        }
        if let Some(entry) = self.picks.iter_mut().find(|(a, _)| a == alias) {
            entry.1 = host.map(str::to_owned);
        }
    }

    /// The connections the flow uses, with the choices.
    #[must_use]
    pub fn rows(&self) -> Vec<ConnectRow> {
        let Some(candidate) = &self.candidate else {
            return Vec::new();
        };
        candidate
            .requires
            .connections
            .iter()
            .map(|c| {
                let options: Vec<(String, DisplayText)> = self
                    .choices
                    .connections
                    .iter()
                    .filter(|o| kind_fits(o, c.kind.as_deref()))
                    .map(|o| (o.alias.clone(), o.label.clone()))
                    .collect();
                let selected = self
                    .picks
                    .iter()
                    .find(|(a, _)| *a == c.alias)
                    .and_then(|(_, h)| h.clone());
                let state = if selected.is_some() {
                    ConnectState::Connected
                } else if options.is_empty() {
                    ConnectState::NoneOfThisKind
                } else {
                    ConnectState::NotConnected
                };
                ConnectRow {
                    alias: c.alias.clone(),
                    name: display_text(&c.alias, 80),
                    kind: c.kind.as_deref().map(|k| display_text(k, 40)),
                    options,
                    selected,
                    state,
                }
            })
            .collect()
    }

    /// The printers and designs the flow names that this computer does not have: they cannot be
    /// bound to anything else (`printers`, `designs`).
    #[must_use]
    pub fn missing(&self) -> (Vec<DisplayText>, Vec<DisplayText>) {
        let Some(candidate) = &self.candidate else {
            return (Vec::new(), Vec::new());
        };
        let (printers, templates) = missing_names(&candidate.requires, &self.choices);
        let show = |names: Vec<String>| names.iter().map(|n| display_text(n, 80)).collect();
        (show(printers), show(templates))
    }

    /// Whether Continue is offered: every connection is connected and no printer or design is
    /// missing.
    #[must_use]
    pub fn can_continue(&self) -> bool {
        let (printers, templates) = self.missing();
        self.candidate.is_some()
            && !self.busy
            && printers.is_empty()
            && templates.is_empty()
            && self.picks.iter().all(|(_, h)| h.is_some())
    }

    /// What the person chose, as the bindings of the call.
    #[must_use]
    pub fn bindings(&self) -> Bindings {
        Bindings {
            connections: self
                .picks
                .iter()
                .filter_map(|(a, h)| Some((a.clone(), h.clone()?)))
                .collect(),
        }
    }

    /// What the service said about the bindings.
    pub fn set_outcome(&mut self, outcome: ReviewOutcome) {
        self.notice = None;
        match outcome {
            ReviewOutcome::Review(view) => {
                self.refused = None;
                self.review = Some(*view);
                self.step = ImportStep::Review;
            }
            ReviewOutcome::Refused(why) => {
                self.refused = Some(why);
                self.review = None;
                self.step = ImportStep::Connect;
            }
        }
    }

    /// The summary changed: show the new one, with a note.
    pub fn set_changed(&mut self, view: ReviewView) {
        self.review = Some(view);
        self.notice = Some(ImportNotice::SummaryChanged);
        self.step = ImportStep::Review;
    }

    /// Back to connecting the names (a review is dropped; the held flow stays held).
    pub fn back(&mut self) {
        if self.step == ImportStep::Review {
            self.review = None;
            self.notice = None;
            self.step = ImportStep::Connect;
        } else if self.step == ImportStep::Connect {
            self.candidate = None;
            self.refused = None;
            self.step = ImportStep::Choose;
        }
    }

    /// Stored and switched off.
    pub fn approved(&mut self, revision: u32) {
        self.stored_revision = Some(revision);
        self.review = None;
        self.notice = None;
        self.step = ImportStep::Done;
    }

    /// An error of a call, as a notice (the step stays).
    pub fn fail(&mut self, error: ApiError) {
        self.notice = Some(ImportNotice::Failed(error));
    }

    /// The error kind of a failed call, for tests.
    #[must_use]
    pub fn failed_kind(&self) -> Option<ApiErrorKind> {
        match &self.notice {
            Some(ImportNotice::Failed(e)) => Some(e.kind),
            _ => None,
        }
    }
}

/// Whether a connection of this computer can stand for a name that asks for `kind`.
fn kind_fits(option: &ConnectionChoice, kind: Option<&str>) -> bool {
    kind.is_none_or(|k| option.kind == k)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::builder_api::{ConnectionChoice, PrinterChoice, TemplateChoice};
    use super::super::import::{ImportScript, Origin};
    use super::*;

    fn choices() -> Choices {
        Choices {
            connections: vec![
                ConnectionChoice::new("harbor-shop", "shop").unwrap(),
                ConnectionChoice::new("rates", "http").unwrap(),
            ],
            templates: vec![TemplateChoice::new("shipping-label", "Shipping", &[]).unwrap()],
            printers: vec![PrinterChoice::new("label-printer", "Warehouse").unwrap()],
            flows: Vec::new(),
        }
    }

    #[test]
    fn a_connection_is_offered_only_of_the_kind_the_flow_asks_for() {
        let mut model = ImportModel::new();
        model.set_candidate(ImportScript::sample_candidate(), choices());
        assert_eq!(model.step, ImportStep::Connect);
        let rows = model.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].options.len(), 1, "only the shop connection fits");
        assert_eq!(rows[0].state, ConnectState::NotConnected);
        assert!(!model.can_continue());
        // A choice that is not offered changes nothing.
        model.pick("shop", Some("rates"));
        assert_eq!(model.rows()[0].selected, None);
        model.pick("shop", Some("harbor-shop"));
        assert_eq!(model.rows()[0].state, ConnectState::Connected);
        assert!(model.can_continue());
        assert_eq!(
            model.bindings().connections,
            [("shop".to_owned(), "harbor-shop".to_owned())]
        );
        // A name the flow does not use is ignored.
        model.pick("other", Some("harbor-shop"));
        assert_eq!(model.bindings().connections.len(), 1);
    }

    #[test]
    fn a_connection_of_the_same_name_is_chosen_for_the_person() {
        let mut model = ImportModel::new();
        let mut choices = choices();
        choices.connections[0] = ConnectionChoice::new("shop", "shop").unwrap();
        model.set_candidate(ImportScript::sample_candidate(), choices);
        assert_eq!(model.rows()[0].selected.as_deref(), Some("shop"));
        assert!(model.can_continue());
    }

    #[test]
    fn no_connection_of_the_kind_is_a_state() {
        let mut model = ImportModel::new();
        let mut empty = choices();
        empty.connections.clear();
        model.set_candidate(ImportScript::sample_candidate(), empty);
        assert_eq!(model.rows()[0].state, ConnectState::NoneOfThisKind);
        assert!(!model.can_continue());
    }

    #[test]
    fn a_printer_or_design_the_computer_lacks_blocks_and_is_named() {
        let mut model = ImportModel::new();
        let mut c = choices();
        c.printers.clear();
        c.templates.clear();
        model.set_candidate(ImportScript::sample_candidate(), c);
        model.pick("shop", Some("harbor-shop"));
        let (printers, templates) = model.missing();
        assert_eq!(printers.len(), 1);
        assert_eq!(templates.len(), 1);
        assert!(!model.can_continue(), "it cannot be bound to another name");
    }

    #[test]
    fn the_steps_follow_the_outcome() {
        let mut model = ImportModel::new();
        model.set_candidate(ImportScript::sample_candidate(), choices());
        model.pick("shop", Some("harbor-shop"));
        model.set_outcome(ReviewOutcome::Review(Box::new(
            ImportScript::sample_review(1),
        )));
        assert_eq!(model.step, ImportStep::Review);
        model.back();
        assert_eq!(model.step, ImportStep::Connect);
        assert!(model.review.is_none());
        model.set_outcome(ReviewOutcome::Refused(Validation {
            valid: true,
            runnable: None,
            issues: Vec::new(),
            connections: Vec::new(),
        }));
        assert_eq!(model.step, ImportStep::Connect);
        assert!(model.refused.is_some());
        model.set_outcome(ReviewOutcome::Review(Box::new(
            ImportScript::sample_review(2),
        )));
        model.approved(1);
        assert_eq!(model.step, ImportStep::Done);
        assert_eq!(model.stored_revision, Some(1));
    }

    #[test]
    fn a_problem_returns_to_the_first_step() {
        let mut model = ImportModel::new();
        model.set_candidate(ImportScript::sample_candidate(), choices());
        model.set_problem(FileProblem::UnknownVersion);
        assert_eq!(model.step, ImportStep::Choose);
        assert!(model.candidate.is_none());
        let candidate = ImportScript::sample_candidate();
        assert!(matches!(candidate.origin, Origin::File(_)));
    }

    #[test]
    fn every_notice_has_a_fixed_sentence() {
        for notice in [
            ImportNotice::NotConfirmed,
            ImportNotice::ReviewExpired,
            ImportNotice::SummaryChanged,
            ImportNotice::DraftChanged,
            ImportNotice::Gone,
            ImportNotice::Failed(ApiError::new(ApiErrorKind::Transport)),
        ] {
            assert!(!notice.sentence().as_str().is_empty());
        }
    }
}
