//! What the print queue drawer shows for batches and packs (mockup P-31 state 9, 13 and
//! the queue states of UI plan section 2a).
//!
//! The queue of the engine holds batches and pack runs; the editor's own queue of single labels is
//! a different one (`crate::queue`) and is not touched. Everything the drawer says is decided here,
//! without a toolkit: the items and groups as views, one fixed sentence for every state, the
//! disabling rule between the two lists, the confirmation the "Print all" button needs for a large
//! amount, and how often the drawer looks again.
//!
//! Every text that came from a pack, a file or a printer is a [`DisplayText`]. Ids are numbers the
//! host issues (an item, a printer): the page never names an item or a printer of the engine.

use crate::screens::api::PrinterChoice;
use crate::screens::batch::run_step::needs_large_confirmation;
use crate::screens::text::DisplayText;
use std::time::Duration;

/// The most items one page of the list holds (the engine's queue can hold 500).
pub const QUEUE_PAGE: u32 = 100;

/// The most items the queue holds.
pub const MAX_QUEUE_ITEMS: u64 = 500;

/// The most prints the queue holds.
pub const MAX_QUEUE_PRINTS: u64 = 200_000;

/// An item of the queue, named by a number the host made for this session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QueueItemRef(u64);

impl QueueItemRef {
    /// Make a handle. Host adapters and fakes only.
    #[must_use]
    pub const fn issue(id: u64) -> Self {
        Self(id)
    }

    /// The number, for the host's own table and for an element id.
    #[must_use]
    pub const fn id(self) -> u64 {
        self.0
    }
}

/// A label the Print screen keeps for later as its picture: what "Add to queue" hands the host.
/// The printer is the Print screen's own choice of printer; the host turns it into a printer of
/// the queue and never trusts an item id from the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PictureRequest {
    /// The PNG, as rendered for the printer.
    pub png: Vec<u8>,
    /// The label width, in micrometres.
    pub width_um: i32,
    /// The label length, in micrometres (0: continuous stock).
    pub length_um: i32,
    /// The resolution the picture was rendered at, in dots per inch.
    pub dpi: u32,
    /// Copies, at least 1.
    pub copies: u32,
    /// The title shown in the queue (never a field value).
    pub title: String,
    /// The Print screen's printer choice.
    pub printer: String,
    /// Raw adjustments, resolved against the printer only when it prints.
    pub adjust: reyin_model::queue::PrintAdjust,
    /// The label shows a Secret field: the queue keeps it in memory only, and it is gone after
    /// a restart.
    pub secret_present: bool,
}

/// What kind of thing waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueKindView {
    /// One label.
    Label,
    /// A batch.
    Batch,
    /// A pack run.
    Pack,
    /// A label kept as its picture (the Print screen's "Add to queue").
    Picture,
}

impl QueueKindView {
    /// The word on the row.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Label => "Label",
            Self::Batch => "Batch",
            Self::Pack => "Pack",
            Self::Picture => "Label",
        }
    }
}

/// Where an item, or its share on one printer, stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemStateView {
    /// Waits for its turn.
    Waiting,
    /// Waits for a value that is typed by a person.
    NeedsKey,
    /// Printing.
    Printing,
    /// Stopped by a printer problem, a restart or the person.
    Paused,
    /// Every label went out.
    Done,
    /// Ended with failures.
    Failed,
    /// Stopped for good.
    Canceled,
    /// Cannot be resumed after a restart: it can only be removed.
    NotResumable,
}

impl ItemStateView {
    /// The word on the state pill.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting",
            Self::NeedsKey => "Waiting for a key",
            Self::Printing => "Printing",
            Self::Paused => "Paused",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Canceled => "Canceled",
            Self::NotResumable => "Cannot be resumed",
        }
    }

    /// The word as a style name.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::NeedsKey => "needs-key",
            Self::Printing => "printing",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
            Self::NotResumable => "not-resumable",
        }
    }

    /// Whether the item has ended.
    #[must_use]
    pub const fn ended(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Canceled)
    }

    /// Whether the item has not started: only then can it move.
    #[must_use]
    pub const fn not_started(self) -> bool {
        matches!(self, Self::Waiting | Self::NeedsKey)
    }
}

/// What one printer takes from an item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareView {
    /// The printer, as a choice the host made.
    pub printer: PrinterChoice,
    /// Its name.
    pub printer_name: DisplayText,
    /// Prints on it.
    pub prints: u64,
    /// Prints already sent to it (never sent again).
    pub sent: u32,
    /// The item's state on this printer.
    pub state: ItemStateView,
}

/// One item of the queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueItemView {
    /// The item.
    pub item: QueueItemRef,
    /// Its place in the whole queue, from 1.
    pub number: u32,
    /// What it is.
    pub kind: QueueKindView,
    /// The title.
    pub title: DisplayText,
    /// Copies asked for (a label or a picture; 1 for a run).
    pub copies: u32,
    /// Copies already sent to the printers (never sent again).
    pub sent: u32,
    /// Prints in all.
    pub prints: u64,
    /// What each printer takes.
    pub shares: Vec<ShareView>,
    /// Where it stands.
    pub state: ItemStateView,
    /// Counter values are assigned when the labels print, not now.
    pub counter_when_printing: bool,
    /// The item holds a value that lives in memory only.
    pub secret_present: bool,
    /// Why it failed, when it did: a short reason with no value.
    pub failure: Option<DisplayText>,
    /// The item is a part of a run or a batch that can still print it: Clear leaves it.
    pub kept_by_clear: bool,
}

/// "Counter values are assigned when printing", under an item with a counter.
pub const COUNTER_SENTENCE: &str = "Counter numbers are given out when the labels print.";

/// The note of an item that holds a value kept in memory.
pub const MEMORY_ONLY_SENTENCE: &str = "Kept in memory only, cannot be resumed after a restart.";

/// The note of an item that cannot be resumed.
pub const REMOVE_ONLY_SENTENCE: &str =
    "This item cannot be resumed after a restart. You can only remove it.";

/// The note of an item whose run could not be read at this start.
pub const MAY_RECOVER_SENTENCE: &str = "Reyin could not read this item now. It tries again the next time it starts, so Clear queue leaves the item here. Remove cancels its labels.";

/// The note of a waiting part of a batch that can still go on from its own screen.
pub const BATCH_PART_SENTENCE: &str = "Part of a batch that has not finished. Continuing the batch prints it too, so Clear queue leaves the item here. Remove cancels its labels.";

/// Why copies cannot be changed here.
pub const COPIES_FIXED_SENTENCE: &str =
    "The copies of a batch or a pack are set when it is planned. Plan it again to change them.";

/// Whether copies can change for `kind` in `state` (a run's copies belong to its plan; a
/// secret label keeps its request only for the job, so the engine refuses it).
const fn copies_editable_for(
    kind: QueueKindView,
    state: ItemStateView,
    secret_present: bool,
) -> bool {
    match kind {
        QueueKindView::Picture => {
            matches!(state, ItemStateView::Waiting | ItemStateView::Failed)
        }
        QueueKindView::Label => !secret_present && matches!(state, ItemStateView::Waiting),
        QueueKindView::Pack | QueueKindView::Batch => false,
    }
}

/// The note under an item, if it has one.
fn note_for(
    state: ItemStateView,
    secret_present: bool,
    kept_by_clear: bool,
) -> Option<&'static str> {
    if state == ItemStateView::NotResumable && kept_by_clear {
        Some(MAY_RECOVER_SENTENCE)
    } else if state == ItemStateView::NotResumable {
        Some(REMOVE_ONLY_SENTENCE)
    } else if kept_by_clear && state == ItemStateView::Waiting {
        Some(BATCH_PART_SENTENCE)
    } else if secret_present {
        Some(MEMORY_ONLY_SENTENCE)
    } else {
        None
    }
}

impl QueueItemView {
    /// Whether the item can move: it has not started.
    #[must_use]
    pub fn movable(&self) -> bool {
        self.state.not_started()
    }

    /// Whether the item can be taken out: anything that is not printing right now.
    #[must_use]
    pub fn removable(&self) -> bool {
        self.state != ItemStateView::Printing
    }

    /// Whether the copies of the item can change here: a picture before it starts or after it
    /// failed, and a label the engine still holds (a run's copies are part of its plan).
    #[must_use]
    pub const fn copies_editable(&self) -> bool {
        copies_editable_for(self.kind, self.state, self.secret_present)
    }

    /// Why it failed, when it did.
    #[must_use]
    pub fn failure(&self) -> Option<&DisplayText> {
        self.failure.as_ref()
    }

    /// The note under the title, if the item has one.
    #[must_use]
    pub fn note(&self) -> Option<&'static str> {
        note_for(self.state, self.secret_present, self.kept_by_clear)
    }

    /// The label of the "Open" button: the run of a pack, or the key it waits for.
    #[must_use]
    pub fn can_open(&self) -> bool {
        self.kind == QueueKindView::Pack && self.state != ItemStateView::NeedsKey
    }
}

/// Why a printer's turn does not come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupStateView {
    /// Items are released in turn.
    Running,
    /// The person paused the queue.
    ByPerson,
    /// An item failed on this printer; the printer waits until the person goes on.
    AfterFailure,
    /// The next item needs another label size.
    MediaChange {
        /// The item that waits, as its place in the queue.
        item_number: u32,
        /// The size to load, for example `100 x 150 mm`.
        size: DisplayText,
    },
    /// The next item waits for a value a person types.
    NeedsKey {
        /// The item that waits, as its place in the queue.
        item_number: u32,
    },
    /// An item that cannot be resumed stopped in the middle of its labels: the printer prints
    /// nothing else until the person removes it.
    HeldByItem {
        /// The item to remove, as its place in the queue.
        item_number: u32,
    },
    /// A state this version does not know: nothing is released.
    Other,
}

impl GroupStateView {
    /// The sentence of the state; none while the printer goes on by itself.
    #[must_use]
    pub fn sentence(&self) -> Option<String> {
        match self {
            Self::Running => None,
            Self::ByPerson => {
                Some("Paused. Nothing more is sent to this printer until you continue.".to_owned())
            }
            Self::AfterFailure => {
                Some("Printer stopped after a failed label; continue when it is fixed.".to_owned())
            }
            Self::MediaChange { item_number, size } => Some(format!(
                "Load the roll for item {item_number} ({size}), then Continue."
            )),
            Self::NeedsKey { item_number } => Some(format!(
                "Item {item_number} is waiting for a key. This printer waits for it."
            )),
            Self::HeldByItem { item_number } => Some(format!(
                "Item {item_number} stopped in the middle and cannot go on, so this printer waits. Labels you send to it now print as soon as it is free. Remove item {item_number} to free the printer."
            )),
            Self::Other => Some("This printer is held. Nothing is sent to it.".to_owned()),
        }
    }

    /// Whether Continue is offered. A group that waits for a key goes on only when the key comes.
    #[must_use]
    pub fn can_continue(&self) -> bool {
        matches!(
            self,
            Self::ByPerson | Self::AfterFailure | Self::MediaChange { .. }
        )
    }

    /// Whether the printer is held for any reason.
    #[must_use]
    pub fn held(&self) -> bool {
        !matches!(self, Self::Running)
    }

    /// The word beside the printer's name.
    #[must_use]
    pub const fn word(&self) -> &'static str {
        match self {
            Self::Running => "Ready",
            Self::ByPerson => "Paused",
            Self::AfterFailure => "Stopped",
            Self::MediaChange { .. } => "Change the roll",
            Self::NeedsKey { .. } => "Waiting for a key",
            Self::HeldByItem { .. } | Self::Other => "Held",
        }
    }

    /// The word as a style name.
    #[must_use]
    pub const fn slug(&self) -> &'static str {
        match self {
            Self::Running => "ready",
            Self::ByPerson => "paused",
            Self::AfterFailure => "stopped",
            Self::MediaChange { .. } => "roll",
            Self::NeedsKey { .. } => "needs-key",
            Self::HeldByItem { .. } | Self::Other => "held",
        }
    }
}

/// One entry of a printer's list. It carries everything its row shows, so an item beyond the
/// page of `QueueView::items` still has its copies, failure and actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupEntry {
    /// The item.
    pub item: QueueItemRef,
    /// Its place in the whole queue.
    pub number: u32,
    /// What it is.
    pub kind: QueueKindView,
    /// Its title.
    pub title: DisplayText,
    /// Copies asked for (a label or a picture; 1 for a run).
    pub copies: u32,
    /// Copies already sent to this printer.
    pub sent: u32,
    /// What this printer takes from it.
    pub prints: u64,
    /// Its state on this printer.
    pub state: ItemStateView,
    /// Counter values are assigned when the labels print, not now.
    pub counter_when_printing: bool,
    /// The item holds a value that lives in memory only.
    pub secret_present: bool,
    /// Why it failed, when it did: a short reason with no value.
    pub failure: Option<DisplayText>,
    /// The item is a part of a run or a batch that can still print it: Clear leaves it.
    pub kept_by_clear: bool,
}

impl GroupEntry {
    /// Prints covered by a release of this printer, including retries of failed pictures. A run
    /// that stopped goes on only from its own panel, and an item that cannot be resumed never
    /// prints: a release covers neither.
    #[must_use]
    pub fn release_prints(&self, retry_failed: bool) -> u64 {
        if matches!(
            self.state,
            ItemStateView::Paused | ItemStateView::NotResumable
        ) {
            return 0;
        }
        if self.state.ended()
            && !(retry_failed
                && self.state == ItemStateView::Failed
                && self.kind == QueueKindView::Picture)
        {
            return 0;
        }
        if self.kind == QueueKindView::Picture {
            return self.prints.saturating_sub(u64::from(self.sent));
        }
        self.prints
    }

    /// Whether the item can move: it has not started.
    #[must_use]
    pub const fn movable(&self) -> bool {
        self.state.not_started() && self.sent == 0
    }

    /// Whether the item can be taken out: anything that is not printing right now.
    #[must_use]
    pub const fn removable(&self) -> bool {
        !matches!(self.state, ItemStateView::Printing)
    }

    /// Whether the copies can change here (a label or picture that has not started; not a
    /// secret label, and never a run).
    #[must_use]
    pub const fn copies_editable(&self) -> bool {
        copies_editable_for(self.kind, self.state, self.secret_present)
    }

    /// Whether **Try again** is safe here. Only a failed picture: making it wait again sends
    /// nothing and is the one retry that needs no native confirmation. A failed run is retried
    /// in its own run panel (and released by Continue), never here.
    #[must_use]
    pub const fn retryable(&self) -> bool {
        matches!(self.kind, QueueKindView::Picture) && matches!(self.state, ItemStateView::Failed)
    }

    /// Why it failed, when it did.
    #[must_use]
    pub fn failure(&self) -> Option<&DisplayText> {
        self.failure.as_ref()
    }

    /// The note under the title, if the item has one.
    #[must_use]
    pub fn note(&self) -> Option<&'static str> {
        note_for(self.state, self.secret_present, self.kept_by_clear)
    }

    /// Whether the item can be opened as a run.
    #[must_use]
    pub const fn can_open(&self) -> bool {
        matches!(self.kind, QueueKindView::Pack) && !matches!(self.state, ItemStateView::NeedsKey)
    }
}

/// The items of one printer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupView {
    /// The printer, as a choice the host made.
    pub printer: PrinterChoice,
    /// Its name.
    pub name: DisplayText,
    /// Whether it goes on or waits.
    pub state: GroupStateView,
    /// Its items, in order.
    pub entries: Vec<GroupEntry>,
}

impl GroupView {
    /// Prints this printer still has to make, without those a release does not cover.
    #[must_use]
    pub fn pending_prints(&self) -> u64 {
        self.entries
            .iter()
            .map(|entry| entry.release_prints(true))
            .sum()
    }
}

/// What the whole queue holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueTotals {
    /// Items that have not ended.
    pub items: u32,
    /// Prints that have not gone out.
    pub pending_prints: u64,
    /// Items that have not started (any of them can move or be cleared).
    pub movable: u32,
    /// Items that ended completed (Clear done removes those).
    pub done: u32,
}

/// What a "Print all" or a "Continue" came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueRelease {
    /// The person did not confirm in the operating system's window: nothing was released.
    Declined,
    /// The queue went on.
    Released,
    /// The queue changed while the window was open: nothing was released. Look again.
    Changed,
}

/// The sentence of a release that did not happen because the queue changed.
pub const QUEUE_CHANGED_SENTENCE: &str = "The queue changed. Look at it again before printing.";

/// Which printers a "Print all" covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintScopeView {
    /// Every printer.
    All,
    /// One printer.
    Printer(PrinterChoice),
}

/// A limit of the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueLimitHit {
    /// Too many items.
    Items,
    /// Too many prints.
    Prints,
    /// Too many bytes in the spool.
    Spool,
}

impl QueueLimitHit {
    /// Every limit, for tests.
    pub const ALL: [Self; 3] = [Self::Items, Self::Prints, Self::Spool];

    /// The code the host puts in an error for this limit.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Items => "queue_items",
            Self::Prints => "queue_prints",
            Self::Spool => "queue_spool",
        }
    }

    /// The limit a host error code names.
    #[must_use]
    pub fn of_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.code() == code)
    }

    /// The sentence, with the limit in it.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Items => "The queue holds 500 items. Print or remove some before adding more.",
            Self::Prints => {
                "The queue holds 200,000 prints. Print or remove some before adding more."
            }
            Self::Spool => {
                "The queue holds 1 GiB of waiting labels. Print or remove some before adding more."
            }
        }
    }

    /// The limit the totals have reached, if one.
    #[must_use]
    pub fn reached(totals: QueueTotals) -> Option<Self> {
        if u64::from(totals.items) >= MAX_QUEUE_ITEMS {
            Some(Self::Items)
        } else if totals.pending_prints >= MAX_QUEUE_PRINTS {
            Some(Self::Prints)
        } else {
            None
        }
    }
}

/// What the whole drawer section shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueView {
    /// The items of this page, in queue order.
    pub items: Vec<QueueItemView>,
    /// There are more items than this page holds.
    pub more: bool,
    /// The printers and what each waits for.
    pub groups: Vec<GroupView>,
    /// What the queue holds.
    pub totals: QueueTotals,
}

/// The state of the whole queue, as one sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawerState {
    /// Nothing waits.
    Empty,
    /// Items wait; nothing is sent until the person prints.
    Waiting,
    /// Labels are going out.
    Running,
    /// A printer stopped after a failed label.
    Failed,
    /// A printer waits for a roll of another size.
    RollChange,
    /// A restart stopped what was printing; nothing prints by itself.
    AfterRestart,
    /// The person paused the queue.
    Paused,
    /// Every item has ended.
    AllDone,
    /// The queue is full.
    Full(QueueLimitHit),
}

impl DrawerState {
    /// The state of `view`.
    #[must_use]
    pub fn of(view: &QueueView) -> Self {
        if view.items.is_empty() && view.totals.items == 0 {
            return Self::Empty;
        }
        let any_group = |f: fn(&GroupStateView) -> bool| view.groups.iter().any(|g| f(&g.state));
        if any_group(|s| matches!(s, GroupStateView::AfterFailure)) {
            return Self::Failed;
        }
        if any_group(|s| matches!(s, GroupStateView::MediaChange { .. })) {
            return Self::RollChange;
        }
        if view
            .items
            .iter()
            .any(|i| i.state == ItemStateView::Printing)
        {
            return Self::Running;
        }
        if let Some(limit) = QueueLimitHit::reached(view.totals) {
            return Self::Full(limit);
        }
        if any_group(|s| matches!(s, GroupStateView::ByPerson)) {
            return Self::Paused;
        }
        if view.items.iter().any(|i| i.state == ItemStateView::Paused) {
            return Self::AfterRestart;
        }
        if !view.items.is_empty() && view.items.iter().all(|i| i.state.ended()) {
            return Self::AllDone;
        }
        Self::Waiting
    }

    /// The sentence under the heading.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Empty => {
                "No batches or packs are waiting. A batch or a pack can be added to the queue from its own screen."
            }
            Self::Waiting => "Nothing is sent until you press Print all.",
            Self::Running => "Printing. Each item shows how far it is.",
            Self::Failed => {
                "A printer stopped after a failed label. The other printers go on; continue this one when it is fixed."
            }
            Self::RollChange => {
                "A printer waits for a roll of another size. Load it, then press Continue."
            }
            Self::AfterRestart => {
                "Printing stopped when Reyin closed. Nothing prints by itself. Print all sends only the items that wait; to continue a started pack, open it and press Continue."
            }
            Self::Paused => "Paused. Print all or Continue goes on.",
            Self::AllDone => "Every item has ended.",
            Self::Full(limit) => limit.sentence(),
        }
    }

    /// Whether labels are going out now.
    #[must_use]
    pub const fn printing(self) -> bool {
        matches!(self, Self::Running)
    }
}

/// How often the drawer looks at the queue again: fast while something prints, slowly while it
/// waits, never when it is empty (the next look is the person's own action).
#[must_use]
pub fn next_poll_delay(state: DrawerState) -> Option<Duration> {
    match state {
        DrawerState::Empty => None,
        DrawerState::Running => Some(Duration::from_secs(1)),
        _ => Some(Duration::from_secs(5)),
    }
}

/// The one sentence of a button that is switched off because the other list prints.
pub const OTHER_LIST_PRINTING_SENTENCE: &str = "The other list is printing. Wait until it has finished, so two lists do not send to one printer.";

/// Which "Print all" buttons are switched off while a list prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawerGate {
    /// The list of single labels may not start.
    pub labels_blocked: bool,
    /// The list of batches and packs may not start.
    pub packs_blocked: bool,
}

impl DrawerGate {
    /// The sentence to show beside a switched-off button.
    #[must_use]
    pub const fn sentence(self) -> Option<&'static str> {
        if self.labels_blocked || self.packs_blocked {
            Some(OTHER_LIST_PRINTING_SENTENCE)
        } else {
            None
        }
    }
}

/// While one list prints, the other list's Print all is off (the two could interleave on one
/// printer). `labels_running` is the editor's own queue, `packs_running` the engine's.
#[must_use]
pub const fn drawer_gate(labels_running: bool, packs_running: bool) -> DrawerGate {
    DrawerGate {
        labels_blocked: packs_running,
        packs_blocked: labels_running,
    }
}

/// Prints still to make in `scope`.
#[must_use]
pub fn pending_in_scope(view: &QueueView, scope: PrintScopeView) -> u64 {
    match scope {
        PrintScopeView::All => view.totals.pending_prints,
        PrintScopeView::Printer(printer) => view
            .groups
            .iter()
            .filter(|g| g.printer == printer)
            .map(GroupView::pending_prints)
            .sum(),
    }
}

/// Why Print all is not offered now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintBlock {
    /// Nothing waits in the scope.
    Nothing,
    /// The other list prints.
    OtherList,
    /// More than 1,000 prints and the box is not ticked.
    LargeNotChecked,
}

impl PrintBlock {
    /// The sentence.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Nothing => "Nothing is waiting to print here.",
            Self::OtherList => OTHER_LIST_PRINTING_SENTENCE,
            Self::LargeNotChecked => {
                "Tick \u{201c}I checked the printers and paper\u{201d} to print this many labels."
            }
        }
    }
}

/// Whether Print all may be pressed for `scope`. Above 1,000 prints in the scope the box "I
/// checked the printers and paper" must be ticked (the same rule as the batch's Print and the
/// pack's send); the native window states the exact count.
///
/// # Errors
/// The first [`PrintBlock`] that applies.
pub fn can_print_all(
    view: &QueueView,
    scope: PrintScopeView,
    gate: DrawerGate,
    checked_paper: bool,
) -> Result<(), PrintBlock> {
    if gate.packs_blocked {
        return Err(PrintBlock::OtherList);
    }
    let pending = pending_in_scope(view, scope);
    if pending == 0 {
        return Err(PrintBlock::Nothing);
    }
    if needs_large_confirmation(pending) && !checked_paper {
        return Err(PrintBlock::LargeNotChecked);
    }
    Ok(())
}

/// Which way an item moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveWay {
    /// Earlier in the queue.
    Earlier,
    /// Later in the queue.
    Later,
}

/// The "before" argument of a move of the item at `index` of the listed items: `Some(Some(x))`
/// moves it before `x`, `Some(None)` to the end, `None` when it cannot move that way (the end of
/// the list, an item that started, or a neighbour that started: an item cannot jump over one).
#[must_use]
pub fn move_target(
    items: &[QueueItemView],
    index: usize,
    way: MoveWay,
) -> Option<Option<QueueItemRef>> {
    let this = items.get(index)?;
    if !this.movable() {
        return None;
    }
    match way {
        MoveWay::Earlier => {
            let before = items.get(index.checked_sub(1)?)?;
            before.movable().then_some(Some(before.item))
        }
        MoveWay::Later => {
            let after = items.get(index + 1)?;
            if !after.movable() {
                return None;
            }
            Some(items.get(index + 2).map(|next| next.item))
        }
    }
}

/// The "before" argument of a move of the item at `index` of one printer's entries. Only that
/// printer's order changes; an item in another printer's group is never a target (the owner
/// refuses it). `Some(None)` moves the item to the end of its printer's group.
#[must_use]
pub fn move_target_in_group(
    entries: &[GroupEntry],
    index: usize,
    way: MoveWay,
) -> Option<Option<QueueItemRef>> {
    let this = entries.get(index)?;
    if !this.state.not_started() {
        return None;
    }
    match way {
        MoveWay::Earlier => {
            let before = entries.get(index.checked_sub(1)?)?;
            before.state.not_started().then_some(Some(before.item))
        }
        MoveWay::Later => {
            let after = entries.get(index + 1)?;
            if !after.state.not_started() {
                return None;
            }
            Some(entries.get(index + 2).map(|next| next.item))
        }
    }
}

#[cfg(test)]
mod tests;
