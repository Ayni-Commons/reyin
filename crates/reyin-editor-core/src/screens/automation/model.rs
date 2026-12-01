//! The state of the Automations hub screen, without any UI toolkit: which of its states
//! it is in, the flow rows read so far, a delete that waits for a person's answer, and what is
//! known about the pause of all automation. The screen holds one [`HubModel`] and changes it
//! with the answers of [`super::hub::HubApi`].

use super::hub::{CODE_NEEDS_APPROVAL, ConnectionRow, FlowId, FlowRow, HooksStatus, LastRun};
use super::inbound_model::queue_line;
use crate::screens::api::{ApiError, ApiErrorKind, Cursor, Page};
use crate::screens::nav::{ActionKind, StructuredAction};
use crate::screens::text::DisplayText;

/// The states of the flow list (the unavailable states of the whole workspace are
/// [`crate::screens::Availability`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubState {
    /// Reading the first page.
    Loading,
    /// Read, and there is no flow.
    Empty,
    /// The service answered with an error; the rows already read stay on screen.
    ErrorReading(ApiErrorKind),
    /// Flows to show.
    List,
}

impl HubState {
    /// The sentence for the state. The error sentence is the fixed one of its kind.
    #[must_use]
    pub fn reason(self) -> DisplayText {
        match self {
            Self::Loading => {
                DisplayText::fixed_sentence("Reading flows from the background service\u{2026}")
            }
            Self::Empty => DisplayText::fixed_sentence(
                "No flows yet. A flow says: when this happens, print this. Use Create a flow to make one. Bringing in a flow from a file is not in this version of the screen yet.",
            ),
            Self::ErrorReading(kind) => DisplayText::fixed_sentence(kind.sentence()),
            Self::List => DisplayText::fixed_sentence("Your flows."),
        }
    }

    /// The one thing a person can do. Only an error has one (empty offers none: the buttons
    /// that would start a flow come with the builder and the import).
    #[must_use]
    pub fn action(self) -> Option<StructuredAction> {
        match self {
            Self::ErrorReading(_) => Some(StructuredAction {
                kind: ActionKind::CheckAgain,
                label: "Try again",
            }),
            Self::Loading | Self::Empty | Self::List => None,
        }
    }
}

/// Where the first read stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Loading,
    Loaded,
    Failed(ApiErrorKind),
}

/// What is known about the pause of all automation. No call reads it: it is set by this
/// session's own pause or resume, or by a poller that says the engine is paused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PauseState {
    /// This session resumed (or never paused and saw nothing).
    Running,
    /// Paused.
    Paused,
    /// Nobody here said; both buttons show.
    #[default]
    Unknown,
}

/// Which pause buttons to draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PauseButtons {
    /// "Pause automation".
    pub pause: bool,
    /// "Resume automation".
    pub resume: bool,
}

impl PauseState {
    /// The buttons: Pause while running, Resume while paused, both when it is not known.
    #[must_use]
    pub const fn buttons(self) -> PauseButtons {
        match self {
            Self::Running => PauseButtons {
                pause: true,
                resume: false,
            },
            Self::Paused => PauseButtons {
                pause: false,
                resume: true,
            },
            Self::Unknown => PauseButtons {
                pause: true,
                resume: true,
            },
        }
    }

    /// The line under the buttons, if any.
    #[must_use]
    pub const fn note(self) -> Option<&'static str> {
        match self {
            Self::Paused => {
                Some("Automation is paused. No flow starts a new run until you resume.")
            }
            Self::Unknown => {
                Some("Reyin cannot tell whether automation is paused, so both buttons are shown.")
            }
            Self::Running => None,
        }
    }

    /// Take what a `hooks.status` says: a poller that reports the engine paused makes it
    /// [`PauseState::Paused`]; anything else leaves the state as it was.
    #[must_use]
    pub fn observe(self, status: &HooksStatus) -> Self {
        if status.engine_paused() {
            Self::Paused
        } else {
            self
        }
    }
}

/// The line after an action: fixed sentences only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubNotice {
    /// A flow was turned on.
    TurnedOn,
    /// A flow was turned off.
    TurnedOff,
    /// A flow cannot be turned on until it is approved.
    NeedsApproval,
    /// A flow was deleted.
    Deleted,
    /// Automation was paused.
    Paused,
    /// Automation runs again.
    Resumed,
    /// The person declined the confirmation: nothing was sent.
    NothingChanged,
    /// A connection was quarantined.
    Quarantined,
    /// A connection was released.
    Released,
    /// A flow was saved as a file.
    Exported,
    /// A call failed.
    Failed(ApiErrorKind),
}

impl HubNotice {
    /// The sentence.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::TurnedOn => "The flow is on.",
            Self::TurnedOff => "The flow is off.",
            Self::NeedsApproval => "This flow needs your approval before it can be turned on.",
            Self::Deleted => "The flow was deleted. Its run history is kept.",
            Self::Paused => "Automation is paused. Nothing starts a new run until you resume.",
            Self::Resumed => "Automation runs again.",
            Self::NothingChanged => "Nothing was changed.",
            Self::Quarantined => {
                "The connection is quarantined. Its deliveries are recorded but not printed."
            }
            Self::Released => "The connection delivers again.",
            Self::Exported => {
                "The flow was saved as a file. It leaves out secrets, connection addresses, printer ids, folder paths and the run history."
            }
            Self::Failed(kind) => kind.sentence(),
        }
    }

    /// The notice for a failed call: the approval code gets its own sentence.
    #[must_use]
    pub fn for_error(error: &ApiError) -> Self {
        if error.code == Some(CODE_NEEDS_APPROVAL) {
            Self::NeedsApproval
        } else {
            Self::Failed(error.kind)
        }
    }
}

/// The hub's flow list.
#[derive(Clone, Debug)]
pub struct HubModel {
    phase: Phase,
    rows: Vec<FlowRow>,
    next: Option<Cursor>,
    pending_delete: Option<FlowId>,
    /// What is known about the pause.
    pub pause: PauseState,
}

impl Default for HubModel {
    fn default() -> Self {
        Self::new()
    }
}

impl HubModel {
    /// A model that is about to read the first page.
    #[must_use]
    pub fn new() -> Self {
        Self {
            phase: Phase::Loading,
            rows: Vec::new(),
            next: None,
            pending_delete: None,
            pause: PauseState::Unknown,
        }
    }

    /// Which state to draw.
    #[must_use]
    pub fn state(&self) -> HubState {
        match self.phase {
            Phase::Failed(kind) => HubState::ErrorReading(kind),
            Phase::Loading if self.rows.is_empty() => HubState::Loading,
            Phase::Loaded if self.rows.is_empty() => HubState::Empty,
            Phase::Loading | Phase::Loaded => HubState::List,
        }
    }

    /// The rows read so far.
    #[must_use]
    pub fn rows(&self) -> &[FlowRow] {
        &self.rows
    }

    /// Where the next page starts (also where "Try again" continues after an error).
    #[must_use]
    pub fn next(&self) -> Option<&Cursor> {
        self.next.as_ref()
    }

    /// Whether there is another page to read.
    #[must_use]
    pub fn has_more(&self) -> bool {
        self.next.is_some()
    }

    /// A read is starting.
    pub fn begin_read(&mut self) {
        self.phase = Phase::Loading;
    }

    /// A page came: its rows join the list.
    pub fn apply_page(&mut self, page: Page<FlowRow>) {
        self.next = page.next.clone();
        // A page that was read twice (a double click, a retry) adds each flow once.
        for row in page.items() {
            if !self.rows.iter().any(|r| r.id == row.id) {
                self.rows.push(row.clone());
            }
        }
        self.phase = Phase::Loaded;
    }

    /// A read failed. The rows already read stay.
    pub fn fail(&mut self, error: &ApiError) {
        self.phase = Phase::Failed(error.kind);
    }

    /// Record the last run of a flow.
    pub fn set_last(&mut self, id: &FlowId, last: LastRun) {
        if let Some(row) = self.rows.iter_mut().find(|r| &r.id == id) {
            row.last = last;
        }
    }

    /// Record that a flow was switched on or off.
    pub fn set_enabled(&mut self, id: &FlowId, enabled: bool) {
        if let Some(row) = self.rows.iter_mut().find(|r| &r.id == id) {
            row.enabled = enabled;
        }
    }

    /// The row of `id`, if it is in the list.
    #[must_use]
    pub fn row(&self, id: &FlowId) -> Option<&FlowRow> {
        self.rows.iter().find(|r| &r.id == id)
    }

    /// The person pressed Delete on a row: nothing is deleted, the dialog is asked for.
    pub fn ask_delete(&mut self, id: &FlowId) {
        if self.row(id).is_some() {
            self.pending_delete = Some(id.clone());
        }
    }

    /// The person closed the dialog (Cancel, Escape).
    pub fn cancel_delete(&mut self) {
        self.pending_delete = None;
    }

    /// The row the dialog is about, if it is open.
    #[must_use]
    pub fn pending_delete(&self) -> Option<&FlowRow> {
        self.pending_delete.as_ref().and_then(|id| self.row(id))
    }

    /// The person confirmed in the dialog: the id to delete, once. `None` when no dialog was
    /// asked for, so a delete never goes out without it.
    pub fn confirm_delete(&mut self) -> Option<FlowId> {
        let id = self.pending_delete.take()?;
        self.row(&id).map(|_| id)
    }

    /// The daemon deleted the flow: drop its row.
    pub fn remove(&mut self, id: &FlowId) {
        self.rows.retain(|r| &r.id != id);
    }
}

/// Where the arrow keys move between the rows of the flow list: Down and Up one row, Home and
/// End the first and last. The ends do not wrap (a list is not a ring); `None` for any other key
/// or an empty list.
#[must_use]
pub fn row_step(len: usize, current: usize, key: &str) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let current = current.min(len - 1);
    match key {
        "ArrowDown" => Some((current + 1).min(len - 1)),
        "ArrowUp" => Some(current.saturating_sub(1)),
        "Home" => Some(0),
        "End" => Some(len - 1),
        _ => None,
    }
}

/// One connection of the hub's card: its row, whether it is quarantined and how many
/// deliveries are recorded but not printed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionView {
    /// The row of `connection.list`.
    pub row: ConnectionRow,
    /// Whether it is quarantined (`None` while not read).
    pub quarantined: Option<bool>,
    /// Recorded deliveries not yet handed to a flow, at most the daemon's scan cap (`None` when `hooks.status` does not list it).
    pub queue_depth: Option<u64>,
    /// Whether `queue_depth` is a lower bound because the daemon's scan stopped at its cap.
    pub queue_capped: bool,
}

impl ConnectionView {
    /// The chip, when there is one.
    #[must_use]
    pub const fn chip(&self) -> Option<&'static str> {
        match self.quarantined {
            Some(true) => Some("Quarantined"),
            _ => None,
        }
    }

    /// Whether Quarantine is offered: not while it is already quarantined.
    #[must_use]
    pub const fn can_quarantine(&self) -> bool {
        !matches!(self.quarantined, Some(true))
    }

    /// Whether Release is offered: only while quarantined.
    #[must_use]
    pub const fn can_release(&self) -> bool {
        matches!(self.quarantined, Some(true))
    }

    /// The queue in words: a count, or nothing when it is not known.
    #[must_use]
    pub fn queue_line(&self) -> Option<String> {
        self.queue_depth.map(|n| queue_line(n, self.queue_capped))
    }
}

/// Add the connections of a new page to `existing`, skipping any whose name is already there (a
/// page read twice adds each connection once). Returns the indices of the rows that were added.
pub fn merge_connections(
    existing: &mut Vec<ConnectionView>,
    new: Vec<ConnectionView>,
) -> Vec<usize> {
    let mut added = Vec::new();
    for view in new {
        if !existing.iter().any(|v| v.row.id == view.row.id) {
            existing.push(view);
            added.push(existing.len() - 1);
        }
    }
    added
}

#[cfg(test)]
mod tests {
    use super::super::hub::{ConnectionName, FlowRow};
    use super::*;
    use crate::screens::api::PageRequest;
    use crate::screens::text::display_text;

    fn page(rows: Vec<FlowRow>, next: Option<&str>) -> Page<FlowRow> {
        Page::new(
            rows,
            PageRequest::control(25),
            next.map(|n| Cursor::new(n.to_owned())),
            None,
        )
    }

    #[test]
    fn hub_states_each_have_reason_and_one_action() {
        let mut model = HubModel::new();
        assert_eq!(model.state(), HubState::Loading);
        model.apply_page(page(vec![], None));
        assert_eq!(model.state(), HubState::Empty);
        model.apply_page(page(vec![FlowRow::basic("a", "A", true)], Some("1")));
        assert_eq!(model.state(), HubState::List);
        // An error keeps the rows already read and offers Try again, which continues at the cursor.
        model.fail(&ApiError::new(ApiErrorKind::Transport));
        assert_eq!(
            model.state(),
            HubState::ErrorReading(ApiErrorKind::Transport)
        );
        assert_eq!(model.rows().len(), 1);
        assert!(model.has_more());
        model.begin_read();
        assert_eq!(
            model.state(),
            HubState::List,
            "rows stay while it reads more"
        );

        for state in [
            HubState::Loading,
            HubState::Empty,
            HubState::ErrorReading(ApiErrorKind::Busy),
            HubState::ErrorReading(ApiErrorKind::Transport),
            HubState::List,
        ] {
            assert!(!state.reason().is_empty(), "{state:?}");
            let one_action = state.action();
            match state {
                HubState::ErrorReading(kind) => {
                    let action = one_action.expect("an error offers Try again");
                    assert_eq!(
                        (action.kind, action.label),
                        (ActionKind::CheckAgain, "Try again")
                    );
                    assert_eq!(state.reason().as_str(), kind.sentence());
                }
                // Empty is an explanation only: its buttons wait for the builder and the import.
                _ => assert!(one_action.is_none(), "{state:?}"),
            }
        }
        // A first read that fails is the error state with no rows.
        let mut fresh = HubModel::new();
        fresh.fail(&ApiError::new(ApiErrorKind::Permission));
        assert_eq!(
            fresh.state(),
            HubState::ErrorReading(ApiErrorKind::Permission)
        );
        assert!(fresh.rows().is_empty() && !fresh.has_more());
    }

    #[test]
    fn paused_unknown_offers_both_buttons() {
        assert_eq!(PauseState::default(), PauseState::Unknown);
        assert_eq!(
            PauseState::Unknown.buttons(),
            PauseButtons {
                pause: true,
                resume: true
            }
        );
        assert_eq!(
            PauseState::Running.buttons(),
            PauseButtons {
                pause: true,
                resume: false
            }
        );
        assert_eq!(
            PauseState::Paused.buttons(),
            PauseButtons {
                pause: false,
                resume: true
            }
        );
        assert!(PauseState::Unknown.note().is_some() && PauseState::Running.note().is_none());
        // Only a poller that says the engine is paused changes what is known.
        let quiet = HooksStatus::listener_off();
        assert_eq!(PauseState::Unknown.observe(&quiet), PauseState::Unknown);
        assert_eq!(PauseState::Running.observe(&quiet), PauseState::Running);
        let mut paused = HooksStatus::listener_off();
        paused.connections.push(super::super::hub::HooksConnection {
            id: ConnectionName::new("c".into()),
            name: display_text("c", 80),
            last_verified_at: None,
            accepted: 0,
            duplicate: 0,
            rejected: Default::default(),
            secret_ok: true,
            queue_depth: 0,
            queue_depth_capped: false,
            expiring_soon: 0,
            clock_skew_ms: None,
            polling: vec![super::super::hub::PollerRow {
                topic: display_text("t", 80),
                role: super::super::hub::PollerRole::Poll,
                every_secs: None,
                state: super::super::hub::PollerState::NotRunning,
                reason: Some(super::super::hub::NotRunningReason::EnginePaused),
                consecutive_failures: 0,
                last_error: None,
                last_success_at: None,
                truncated_runs: 0,
                throttled_runs: 0,
            }],
            credential: None,
        });
        assert_eq!(PauseState::Unknown.observe(&paused), PauseState::Paused);
    }

    #[test]
    fn delete_needs_the_dialog_first() {
        let mut model = HubModel::new();
        model.apply_page(page(
            vec![
                FlowRow::basic("a", "A", true),
                FlowRow::basic("b", "B", true),
            ],
            None,
        ));
        let a = FlowId::new("a".into());
        // No dialog asked for: nothing to delete.
        assert!(model.confirm_delete().is_none());
        assert!(model.pending_delete().is_none());
        // Asking opens the dialog and deletes nothing; Cancel closes it.
        model.ask_delete(&a);
        assert_eq!(model.pending_delete().map(|r| r.name.as_str()), Some("A"));
        assert_eq!(model.rows().len(), 2);
        model.cancel_delete();
        assert!(model.confirm_delete().is_none());
        // Confirming gives the id once; the row goes only when the daemon said it was deleted.
        model.ask_delete(&a);
        assert_eq!(model.confirm_delete(), Some(a.clone()));
        assert!(model.confirm_delete().is_none(), "one dialog, one delete");
        assert_eq!(model.rows().len(), 2);
        model.remove(&a);
        assert_eq!(model.rows().len(), 1);
        // A row that is not in the list cannot be asked about.
        model.ask_delete(&a);
        assert!(model.pending_delete().is_none());
    }

    #[test]
    fn connections_merge_by_name() {
        let view = |name: &str| ConnectionView {
            row: ConnectionRow {
                id: ConnectionName::new(name.to_owned()),
                name: display_text(name, 80),
                preset: display_text("shop", 80),
                secret_present: true,
                flows: 0,
            },
            quarantined: None,
            queue_depth: None,
            queue_capped: false,
        };
        let mut list = vec![view("a"), view("b")];
        let added = merge_connections(&mut list, vec![view("b"), view("c"), view("c"), view("d")]);
        assert_eq!(added, [2, 3]);
        assert_eq!(list.len(), 4);
        assert!(merge_connections(&mut list, vec![view("a")]).is_empty());
    }

    #[test]
    fn a_page_read_twice_adds_each_flow_once() {
        let mut model = HubModel::new();
        let rows = vec![
            FlowRow::basic("a", "A", true),
            FlowRow::basic("b", "B", true),
        ];
        model.apply_page(page(rows.clone(), Some("2")));
        model.apply_page(page(rows, Some("2")));
        assert_eq!(model.rows().len(), 2);
        model.apply_page(page(vec![FlowRow::basic("c", "C", true)], None));
        assert_eq!(model.rows().len(), 3);
        assert!(!model.has_more());
    }

    #[test]
    fn arrow_keys_move_between_rows_without_wrapping() {
        assert_eq!(row_step(3, 0, "ArrowDown"), Some(1));
        assert_eq!(row_step(3, 2, "ArrowDown"), Some(2));
        assert_eq!(row_step(3, 0, "ArrowUp"), Some(0));
        assert_eq!(row_step(3, 2, "ArrowUp"), Some(1));
        assert_eq!(row_step(3, 1, "Home"), Some(0));
        assert_eq!(row_step(3, 1, "End"), Some(2));
        assert_eq!(
            row_step(3, 9, "ArrowUp"),
            Some(1),
            "a stale index is clamped"
        );
        assert_eq!(row_step(3, 1, "Enter"), None);
        assert_eq!(row_step(0, 0, "ArrowDown"), None);
    }

    #[test]
    fn notices_use_fixed_sentences_and_the_approval_code() {
        let approval = ApiError::new(ApiErrorKind::Refused).with_code(CODE_NEEDS_APPROVAL);
        assert_eq!(HubNotice::for_error(&approval), HubNotice::NeedsApproval);
        let busy = ApiError::new(ApiErrorKind::Busy);
        assert_eq!(
            HubNotice::for_error(&busy).sentence(),
            ApiErrorKind::Busy.sentence()
        );
        let mut model = HubModel::new();
        model.apply_page(page(vec![FlowRow::basic("a", "A", false)], None));
        let a = FlowId::new("a".into());
        model.set_enabled(&a, true);
        assert!(model.rows()[0].enabled);
        model.set_last(&a, LastRun::Never);
        assert_eq!(model.rows()[0].last, LastRun::Never);
    }

    #[test]
    fn a_connection_offers_quarantine_or_release_never_both() {
        let row = ConnectionRow {
            id: ConnectionName::new("c".into()),
            name: display_text("c", 80),
            preset: display_text("shop", 80),
            secret_present: true,
            flows: 2,
        };
        let mut view = ConnectionView {
            row,
            quarantined: Some(false),
            queue_depth: Some(3),
            queue_capped: false,
        };
        assert!(view.can_quarantine() && !view.can_release() && view.chip().is_none());
        assert_eq!(
            view.queue_line().as_deref(),
            Some("3 waiting to be handed to a flow")
        );
        view.quarantined = Some(true);
        assert!(!view.can_quarantine() && view.can_release());
        assert_eq!(view.chip(), Some("Quarantined"));
        view.queue_depth = Some(1);
        assert_eq!(
            view.queue_line().as_deref(),
            Some("1 waiting to be handed to a flow")
        );
        view.queue_depth = Some(1_023);
        assert_eq!(
            view.queue_line().as_deref(),
            Some("1023 waiting to be handed to a flow")
        );
        view.queue_depth = Some(1_024);
        assert_eq!(
            view.queue_line().as_deref(),
            Some("1,024 or more waiting to be handed to a flow")
        );
        view.queue_depth = Some(5_000);
        assert_eq!(
            view.queue_line().as_deref(),
            Some("1,024 or more waiting to be handed to a flow")
        );
        // The daemon marks the count capped: a share of the scan below 1,024 is "N or more" too.
        view.queue_depth = Some(400);
        view.queue_capped = true;
        assert_eq!(
            view.queue_line().as_deref(),
            Some("400 or more waiting to be handed to a flow")
        );
        view.queue_capped = false;
        view.queue_depth = None;
        assert!(view.queue_line().is_none());
        // Not read yet: quarantine is offered, release is not.
        view.quarantined = None;
        assert!(view.can_quarantine() && !view.can_release());
    }
}
